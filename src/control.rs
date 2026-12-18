//! The control protocol of the `termy-probe` development tool: a session without a
//! window, driven over a Unix socket.
//!
//! A client connects, writes one [`Request`] as a line of JSON, reads one [`Response`]
//! as a line of JSON, and the connection is over. The socket file is readable and
//! writable by its owner only: whoever can write to it can type into the session.

use std::fmt::Write as _;
use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use regex_lite::RegexBuilder;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::input::{
    KeyInput, MouseButton, MouseInput, MouseKind, encode_key, encode_mouse, encode_paste,
    parse_chord, parse_mods,
};
use crate::pty::PtySize;
use crate::render::{Renderer, View, write_png};
use crate::session::{Modes, Session, SessionEvent, Snapshot};

/// How often `wait` looks at the screen.
const POLL: Duration = Duration::from_millis(25);

/// How long a client may take to send its request, or to take its answer. Requests are
/// served one at a time, so a client that connects and says nothing holds up the rest.
const CLIENT_PATIENCE: Duration = Duration::from_secs(2);

/// The longest request line read: enough for any paste, small enough that a client
/// sending garbage without end cannot exhaust memory.
const MAX_REQUEST: u64 = 64 << 20;

/// How many events are kept for `events`; older ones are dropped. A program that
/// animates its title would otherwise fill memory over a long run.
const MAX_EVENTS: usize = 1000;

/// What a client can ask of the probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Type `text`, exactly as given.
    Send {
        text: String,
    },
    /// Type the bytes written as hex digits; spaces between them are ignored.
    SendHex {
        hex: String,
    },
    /// Press keys, each named like a shortcut (`"shift+enter"`), encoded the way the
    /// running program asked for keys.
    Key {
        chords: Vec<String>,
    },
    /// Paste `text`, bracketed if the program asked for that.
    Paste {
        text: String,
    },
    /// A mouse action at a cell, counted from 0 at the top left. `button` is `left`,
    /// `middle`, `right`, `wheel-up`, `wheel-down`, `wheel-left`, `wheel-right` or
    /// `none`; `kind` is `press`, `release` or `motion`; `mods` is like `"shift+ctrl"`.
    Mouse {
        button: String,
        kind: String,
        col: usize,
        row: usize,
        #[serde(default)]
        mods: String,
    },
    /// Tell the program the window gained or lost focus.
    Focus {
        focused: bool,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    /// Wait until the screen matches the regular expression (`^` and `$` match at the
    /// ends of rows). Answers with the screen.
    Wait {
        pattern: String,
        timeout_ms: u64,
    },
    /// Wait until the screen has not changed for `quiet_ms`, counted from the request.
    /// Answers with the screen.
    WaitIdle {
        quiet_ms: u64,
        timeout_ms: u64,
    },
    /// The screen as text, with the scrollback above it if `history`.
    Text {
        #[serde(default)]
        history: bool,
    },
    /// The program's output since the last `clear`, made readable by [`escape_bytes`].
    Raw {
        #[serde(default)]
        clear: bool,
    },
    /// The modes the program has set, as a JSON object.
    Modes,
    /// What the session reported, one event per line; redraws are left out.
    Events {
        #[serde(default)]
        clear: bool,
    },
    /// Process id, size, the size of a cell in pixels, cursor position and exit
    /// code, as a JSON object.
    Status,
    /// Save a picture of the screen as a PNG file at `path`, which must be absolute:
    /// the probe's working directory is not the client's. Answers with the size of
    /// the picture in pixels, as `WIDTHxHEIGHT`.
    Png {
        path: String,
    },
    /// End the session and the server.
    Kill,
}

/// The probe's answer. When `ok` is false, `output` says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub output: String,
}

/// Serves one session on one socket.
pub struct Server {
    listener: UnixListener,
    socket: PathBuf,
    session: Session,
    log: Arc<Mutex<Log>>,
    /// Output taken from the session and not yet cleared by a `raw` request.
    raw: Vec<u8>,
    /// What pictures of the screen are drawn with: fonts, colors and padding, and
    /// how many pixels a point has.
    config: Config,
    scale: f32,
}

/// What the session has reported so far.
#[derive(Default)]
struct Log {
    /// Everything but redraws, oldest first.
    events: Vec<SessionEvent>,
    last_redraw: Option<Instant>,
}

impl Server {
    /// Starts listening on `socket`, a path that only this user can then connect to.
    ///
    /// A socket file left behind by a probe that is gone is replaced; one that still
    /// answers, or a file of another kind, is an error and stays as it is.
    ///
    /// Pictures of the screen are drawn with `config` at `scale` pixels a point.
    pub fn bind(
        socket: &Path,
        session: Session,
        events: Receiver<SessionEvent>,
        config: Config,
        scale: f32,
    ) -> io::Result<Server> {
        let server = Server {
            listener: listen_privately(socket)?,
            socket: socket.to_owned(),
            session,
            log: Arc::default(),
            raw: Vec::new(),
            config,
            scale,
        };
        let log = Arc::clone(&server.log);
        // Ends when the session is gone and nothing can report any more.
        thread::Builder::new()
            .name("termy-probe-events".into())
            .spawn(move || {
                for event in events {
                    let mut log = lock(&log);
                    match event {
                        SessionEvent::Wake => log.last_redraw = Some(Instant::now()),
                        other => {
                            if log.events.len() == MAX_EVENTS {
                                log.events.remove(0);
                            }
                            log.events.push(other);
                        }
                    }
                }
            })?;
        Ok(server)
    }

    /// Answers requests, one connection at a time, until one of them is `Kill`. The
    /// session ends and the socket file is removed when this returns.
    pub fn run(mut self) -> io::Result<()> {
        // Made when the first picture is asked for, so that a Mac that cannot draw
        // one still does everything else; and kept here, as it stays on its thread.
        let mut renderer = None;
        loop {
            let stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            if self.serve(&stream, &mut renderer) {
                return Ok(());
            }
        }
    }

    /// Serves one connection. True when it asked for the server to end.
    fn serve(&mut self, stream: &UnixStream, renderer: &mut Option<Renderer>) -> bool {
        let _ = stream.set_read_timeout(Some(CLIENT_PATIENCE));
        let _ = stream.set_write_timeout(Some(CLIENT_PATIENCE));
        let mut line = Vec::new();
        let read = BufReader::new(stream)
            .take(MAX_REQUEST)
            .read_until(b'\n', &mut line);
        let (answer, last) = match read {
            // Connected and left again: somebody checking whether a probe is here.
            Ok(0) => return false,
            Ok(_) => match serde_json::from_slice::<Request>(&line) {
                Ok(request) => {
                    let last = request == Request::Kill;
                    (self.answer(request, renderer), last)
                }
                Err(error) => (Err(format!("invalid request: {error}")), false),
            },
            Err(error) => (Err(format!("invalid request: {error}")), false),
        };
        let response = match answer {
            Ok(output) => Response { ok: true, output },
            Err(output) => Response { ok: false, output },
        };
        if let Ok(mut line) = serde_json::to_vec(&response) {
            line.push(b'\n');
            // The client may be gone; its loss.
            let mut stream = stream;
            let _ = stream.write_all(&line);
        }
        last
    }

    fn answer(
        &mut self,
        request: Request,
        renderer: &mut Option<Renderer>,
    ) -> Result<String, String> {
        match request {
            Request::Send { text } => self.type_in(&[text.into_bytes()]).map(drop_output),
            Request::SendHex { hex } => self.type_in(&[unhex(&hex)?]).map(drop_output),
            Request::Key { chords } => {
                let mode = self.session.modes().keys;
                let mut keys = Vec::with_capacity(chords.len());
                for chord in &chords {
                    let (mods, key) = parse_chord(chord)?;
                    let bytes = encode_key(&KeyInput::press(key, mods), mode)
                        .ok_or_else(|| format!("\"{chord}\" sends nothing to the program"))?;
                    keys.push(bytes);
                }
                self.type_in(&keys)
            }
            Request::Paste { text } => {
                let bracketed = self.session.modes().bracketed_paste;
                self.type_in(&[encode_paste(&text, bracketed)])
            }
            Request::Mouse {
                button,
                kind,
                col,
                row,
                mods,
            } => {
                let input = MouseInput {
                    button: button_named(&button)?,
                    kind: kind_named(&kind)?,
                    mods: parse_mods(&mods)?,
                    col,
                    row,
                };
                let mode = self.session.modes().mouse;
                if !mode.any() {
                    return Err("mouse reporting is off".into());
                }
                let report = encode_mouse(&input, mode).ok_or(
                    "the program did not ask for this kind of mouse event, or its way of \
                     reporting cannot express it",
                )?;
                self.type_in(&[report])
            }
            Request::Focus { focused } => {
                if !self.session.modes().focus_events {
                    return Err("focus reporting is off".into());
                }
                let report: &[u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
                self.type_in(&[report.to_vec()])
            }
            Request::Resize { cols, rows } => {
                self.session.resize(PtySize {
                    cols,
                    rows,
                    ..self.session.size()
                });
                // While output is being parsed the size changes a moment later.
                self.session.settle(CLIENT_PATIENCE);
                let size = self.session.size();
                Ok(format!("{}x{}", size.cols, size.rows))
            }
            Request::Wait {
                pattern,
                timeout_ms,
            } => self.wait(&pattern, Duration::from_millis(timeout_ms)),
            Request::WaitIdle {
                quiet_ms,
                timeout_ms,
            } => self.wait_idle(
                Duration::from_millis(quiet_ms),
                Duration::from_millis(timeout_ms),
            ),
            Request::Text { history: false } => Ok(self.session.screen_text()),
            Request::Text { history: true } => Ok(self.session.history_text()),
            Request::Raw { clear } => {
                self.raw.extend(self.session.take_raw());
                let text = escape_bytes(&self.raw);
                if clear {
                    self.raw.clear();
                }
                Ok(text)
            }
            Request::Modes => Ok(modes_json(self.session.modes()).to_string()),
            Request::Events { clear } => {
                let mut log = lock(&self.log);
                let lines: Vec<String> = log
                    .events
                    .iter()
                    .map(|event| format!("{event:?}"))
                    .collect();
                if clear {
                    log.events.clear();
                }
                Ok(lines.join("\n"))
            }
            Request::Status => {
                let (size, cursor) = (self.session.size(), self.session.cursor());
                let exit_code = self.session.exit_code();
                let status = json!({
                    "pid": self.session.pid(),
                    "cols": size.cols,
                    "rows": size.rows,
                    "cell_width": size.cell_width,
                    "cell_height": size.cell_height,
                    "exited": exit_code.is_some(),
                    "exit_code": exit_code,
                    "cursor_row": cursor.row,
                    "cursor_col": cursor.col,
                    "cursor_visible": cursor.visible,
                });
                Ok(status.to_string())
            }
            Request::Png { path } => {
                let path = Path::new(&path);
                if !path.is_absolute() {
                    return Err("the path must be absolute".into());
                }
                let renderer = match renderer {
                    Some(renderer) => renderer,
                    None => renderer.insert(Renderer::new(&self.config, self.scale)?.0),
                };
                let mut screen = Snapshot::default();
                self.session.snapshot(&mut screen);
                let image = renderer.image(&screen, View::default())?;
                write_png(&image, path)
                    .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
                Ok(format!("{}x{}", image.width, image.height))
            }
            Request::Kill => Ok(String::new()),
        }
    }

    /// Sends input to the program, each piece in a write of its own as separate key
    /// presses would arrive. Answers with what was sent, made readable.
    fn type_in(&self, pieces: &[Vec<u8>]) -> Result<String, String> {
        if let Some(code) = self.session.exit_code() {
            return Err(format!("the program has exited (code {code})"));
        }
        let mut sent = Vec::new();
        for piece in pieces {
            sent.extend_from_slice(piece);
            self.session.write(piece.clone());
        }
        Ok(escape_bytes(&sent))
    }

    fn wait(&self, pattern: &str, timeout: Duration) -> Result<String, String> {
        let regex = RegexBuilder::new(pattern)
            .multi_line(true)
            .build()
            .map_err(|error| format!("invalid pattern \"{pattern}\": {error}"))?;
        let asked = Instant::now();
        loop {
            // Asked before the screen is read: a program that has exited by now has
            // nothing more to show, so the screen read next is its last word.
            let exit_code = self.session.exit_code();
            let screen = self.session.screen_text();
            if regex.is_match(&screen) {
                return Ok(screen);
            }
            if let Some(code) = exit_code {
                return Err(format!(
                    "the program exited (code {code}) without showing the pattern\n{screen}"
                ));
            }
            let left = timeout.saturating_sub(asked.elapsed());
            if left.is_zero() {
                return Err(format!(
                    "timeout after {} ms\n{screen}",
                    timeout.as_millis()
                ));
            }
            thread::sleep(POLL.min(left));
        }
    }

    fn wait_idle(&self, quiet: Duration, timeout: Duration) -> Result<String, String> {
        let asked = Instant::now();
        loop {
            // Only quiet since the request counts: the program may be about to react
            // to what it was just sent.
            let last_redraw = lock(&self.log).last_redraw;
            let quiet_since = last_redraw.map_or(asked, |redraw| redraw.max(asked));
            let until_quiet = quiet.saturating_sub(quiet_since.elapsed());
            if until_quiet.is_zero() {
                return Ok(self.session.screen_text());
            }
            let left = timeout.saturating_sub(asked.elapsed());
            if left.is_zero() {
                return Err(format!(
                    "timeout after {} ms\n{}",
                    timeout.as_millis(),
                    self.session.screen_text()
                ));
            }
            thread::sleep(until_quiet.min(left));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Sends one request to the probe listening on `socket` and waits for its answer.
pub fn request(socket: &Path, req: &Request) -> io::Result<Response> {
    let mut stream = UnixStream::connect(socket)?;
    let mut line = serde_json::to_vec(req)?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut answer = Vec::new();
    BufReader::new(&stream).read_until(b'\n', &mut answer)?;
    if answer.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the probe closed the connection without answering",
        ));
    }
    Ok(serde_json::from_slice(&answer)?)
}

/// Makes terminal output readable, and harmless to print: text stays as it is, and
/// what a terminal would act on is written out as `\x1b`, `\r`, `\n`, `\t`, `\\` or
/// `\xNN`. A real line break follows each `\n`, so the lines of the output stay lines.
pub fn escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 4);
    let mut rest = bytes;
    while !rest.is_empty() {
        // The text up to the first byte that is not UTF-8, then that byte's sequence.
        let (text, broken) = match std::str::from_utf8(rest) {
            Ok(text) => (text, 0),
            Err(error) => {
                let (text, after) = rest.split_at(error.valid_up_to());
                let broken = error.error_len().unwrap_or(after.len());
                (std::str::from_utf8(text).unwrap_or_default(), broken)
            }
        };
        for character in text.chars() {
            match character {
                '\r' => out.push_str("\\r"),
                '\n' => out.push_str("\\n\n"),
                '\t' => out.push_str("\\t"),
                '\\' => out.push_str("\\\\"),
                // Includes the C1 controls, which some terminals act on.
                control if control.is_control() => {
                    for byte in control.encode_utf8(&mut [0; 4]).bytes() {
                        let _ = write!(out, "\\x{byte:02x}");
                    }
                }
                other => out.push(other),
            }
        }
        for byte in &rest[text.len()..text.len() + broken] {
            let _ = write!(out, "\\x{byte:02x}");
        }
        rest = &rest[text.len() + broken..];
    }
    out
}

/// Reads the notation `termy-probe send` takes: text with `\n`, `\r`, `\t`, `\e` (the
/// escape character), `\xNN` (any byte) and `\\`. Everything else stands for itself.
pub fn unescape(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            out.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        match characters.next() {
            Some('n') => out.push(b'\n'),
            Some('r') => out.push(b'\r'),
            Some('t') => out.push(b'\t'),
            Some('e') => out.push(0x1b),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let digits: String = characters.by_ref().take(2).collect();
                match unhex(&digits) {
                    Ok(byte) if digits.len() == 2 && byte.len() == 1 => out.push(byte[0]),
                    _ => {
                        return Err(format!(
                            "\\x needs two hex digits, but \"\\x{digits}\" was given"
                        ));
                    }
                }
            }
            Some(other) => {
                return Err(format!(
                    "unknown escape \"\\{other}\" (there are \\n \\r \\t \\e \\xNN and \\\\)"
                ));
            }
            None => return Err("a single \\ at the end (write \\\\ for a backslash)".into()),
        }
    }
    Ok(out)
}

fn unhex(hex: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<u8> = hex
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if digits.len() % 2 != 0 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(format!(
            "\"{hex}\" is not hex: it takes two of the digits 0-9 and a-f for each byte"
        ));
    }
    let value = |digit: u8| (digit as char).to_digit(16).unwrap_or(0) as u8;
    Ok(digits
        .chunks(2)
        .map(|pair| (value(pair[0]) << 4) | value(pair[1]))
        .collect())
}

fn drop_output(_: String) -> String {
    String::new()
}

fn button_named(name: &str) -> Result<MouseButton, String> {
    Ok(match name {
        "left" => MouseButton::Left,
        "middle" => MouseButton::Middle,
        "right" => MouseButton::Right,
        "wheel-up" => MouseButton::WheelUp,
        "wheel-down" => MouseButton::WheelDown,
        "wheel-left" => MouseButton::WheelLeft,
        "wheel-right" => MouseButton::WheelRight,
        "none" => MouseButton::None,
        _ => {
            return Err(format!(
                "unknown mouse button \"{name}\" (there are left, middle, right, wheel-up, \
                 wheel-down, wheel-left, wheel-right and none)"
            ));
        }
    })
}

fn kind_named(name: &str) -> Result<MouseKind, String> {
    Ok(match name {
        "press" => MouseKind::Press,
        "release" => MouseKind::Release,
        "motion" => MouseKind::Motion,
        _ => {
            return Err(format!(
                "unknown mouse action \"{name}\" (there are press, release and motion)"
            ));
        }
    })
}

fn modes_json(modes: Modes) -> serde_json::Value {
    json!({
        "alt_screen": modes.alt_screen,
        "bracketed_paste": modes.bracketed_paste,
        "focus_events": modes.focus_events,
        "alternate_scroll": modes.alternate_scroll,
        "show_cursor": modes.show_cursor,
        "keys": {
            "app_cursor": modes.keys.app_cursor,
            "app_keypad": modes.keys.app_keypad,
            "kitty": modes.keys.kitty.bits(),
        },
        "mouse": {
            "click": modes.mouse.click,
            "drag": modes.mouse.drag,
            "motion": modes.mouse.motion,
            "sgr": modes.mouse.sgr,
            "utf8": modes.mouse.utf8,
        },
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A listening socket at `path` that only its owner can connect to.
///
/// The file gets its permissions between `bind`, which creates it, and `listen`,
/// before which nobody can connect: there is no moment at which it accepts a
/// connection with looser permissions.
fn listen_privately(path: &Path) -> io::Result<UnixListener> {
    let (address, length) = address_of(path)?;
    let socket = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if socket == -1 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(socket) };
    let fd = socket.as_raw_fd();
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }

    let bind = || match unsafe { libc::bind(fd, (&raw const address).cast(), length) } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    if let Err(error) = bind() {
        if error.kind() != io::ErrorKind::AddrInUse {
            return Err(error);
        }
        remove_if_left_behind(path)?;
        bind()?;
    }

    let made_private =
        std::fs::set_permissions(path, Permissions::from_mode(0o600)).and_then(|()| {
            match unsafe { libc::listen(fd, 128) } {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        });
    if let Err(error) = made_private {
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(UnixListener::from(socket))
}

fn address_of(path: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidInput, message);
    let bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // The path is stored with a NUL after it.
    let limit = address.sun_path.len() - 1;
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(invalid(format!(
            "not a usable socket path: {}",
            path.display()
        )));
    }
    if bytes.len() > limit {
        return Err(invalid(format!(
            "socket path is too long ({} bytes, and the system takes {limit}): {}",
            bytes.len(),
            path.display()
        )));
    }
    let length = size_of::<libc::sockaddr_un>() as libc::socklen_t;
    address.sun_len = length as u8;
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as libc::c_char;
    }
    Ok((address, length))
}

/// Removes the socket file of a probe that is gone. A probe that still answers, or a
/// file that is no socket, is an error and is left as it is.
fn remove_if_left_behind(path: &Path) -> io::Result<()> {
    if !std::fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists and is not a socket", path.display()),
        ));
    }
    match UnixStream::connect(path) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("another probe is listening on {}", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            std::fs::remove_file(path)
        }
        Err(error) => Err(error),
    }
}

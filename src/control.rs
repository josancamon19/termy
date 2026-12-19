//! The control protocol of the `termy-probe` development tool, which runs a session
//! without a window, and of the Termy app built with the `automation` feature: both
//! are driven over a Unix socket.
//!
//! A client connects, writes one [`Request`] as a line of JSON, reads one [`Response`]
//! as a line of JSON, and the connection is over. The socket file is readable and
//! writable by its owner only: whoever can write to it can type into the session.

use std::collections::VecDeque;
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
use crate::session::{EventSink, Modes, Session, SessionEvent, Side, Snapshot};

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

/// What a client can ask: of the probe, or of the app built with `automation`.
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
    /// `side` is the half of the cell the pointer is in, `left` or `right`, and the
    /// left one when left out: only a window, which selects text, tells them apart.
    Mouse {
        button: String,
        kind: String,
        col: usize,
        row: usize,
        #[serde(default)]
        mods: String,
        #[serde(default)]
        side: String,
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
    /// The window: its size, grid, cell, font size, title, focus, and the frames it
    /// has shown, as a JSON object. Only the app answers it.
    Window,
    /// A key event as macOS gives it to the window: the virtual key `code`, the text
    /// it typed (`chars`: layout, modifiers and dead keys applied; empty for a dead
    /// key), the text it types without modifiers (`plain`), modifiers like
    /// `"shift+alt"`, whether the key went up, and whether it comes again because the
    /// key is held. Only the app answers it.
    NsKey {
        code: u16,
        chars: String,
        plain: String,
        #[serde(default)]
        mods: String,
        #[serde(default)]
        up: bool,
        #[serde(default)]
        repeat: bool,
    },
    /// Do what a shortcut does, named as in the config (`copy`, `font_bigger`, ...).
    /// Only the app answers it.
    Action {
        name: String,
    },
    /// The text on the app's pasteboard, after putting `set` there when it is given.
    /// Only the app answers it.
    Clipboard {
        #[serde(default)]
        set: Option<String>,
    },
    /// Turn the scroll wheel over a cell by `lines`: up, towards what scrolled away,
    /// when positive. Only the app answers it.
    Wheel {
        lines: i32,
        col: usize,
        row: usize,
        #[serde(default)]
        mods: String,
    },
    /// Save what the window server shows of the window, its title bar included, as a
    /// PNG file at `path`, which must be absolute: the frame as it reached the screen.
    /// Only the app answers it.
    Shot {
        path: String,
    },
    /// List the tabs, window by window, as their tab bars order them, and the Dock
    /// badge. Only the app answers it.
    Tabs,
    /// Make the tab with this number the one the user is in, shown in its window.
    /// Only the app answers it.
    Select {
        tab: u64,
    },
    /// The commands the app would have run to open links since this was asked last,
    /// one a line: a build that answers the socket opens nothing. Only the app
    /// answers it.
    Opened,
    /// Files dropped on the window of the tab the user is in. Only the app answers
    /// it.
    Drop {
        paths: Vec<String>,
    },
}

impl Request {
    /// What the request is called on the wire: its `cmd`.
    pub fn name(&self) -> &'static str {
        match self {
            Request::Send { .. } => "send",
            Request::SendHex { .. } => "send_hex",
            Request::Key { .. } => "key",
            Request::Paste { .. } => "paste",
            Request::Mouse { .. } => "mouse",
            Request::Focus { .. } => "focus",
            Request::Resize { .. } => "resize",
            Request::Wait { .. } => "wait",
            Request::WaitIdle { .. } => "wait_idle",
            Request::Text { .. } => "text",
            Request::Raw { .. } => "raw",
            Request::Modes => "modes",
            Request::Events { .. } => "events",
            Request::Status => "status",
            Request::Png { .. } => "png",
            Request::Kill => "kill",
            Request::Window => "window",
            Request::NsKey { .. } => "ns_key",
            Request::Action { .. } => "action",
            Request::Clipboard { .. } => "clipboard",
            Request::Wheel { .. } => "wheel",
            Request::Shot { .. } => "shot",
            Request::Tabs => "tabs",
            Request::Select { .. } => "select",
            Request::Opened => "opened",
            Request::Drop { .. } => "drop",
        }
    }
}

/// The answer. When `ok` is false, `output` says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub output: String,
}

/// The half of a cell a `mouse` request names: `left` or `right`, and the left one
/// when it names none.
pub fn side_named(name: &str) -> Result<Side, String> {
    match name {
        "" | "left" => Ok(Side::Left),
        "right" => Ok(Side::Right),
        _ => Err(format!(
            "unknown side \"{name}\" of a cell (there are left and right)"
        )),
    }
}

/// A socket that only its owner can connect to, where clients are answered one at a
/// time. Its file is removed when the listener is dropped.
pub struct Listener {
    listener: UnixListener,
    socket: PathBuf,
}

impl Listener {
    /// Starts listening on `socket`.
    ///
    /// A socket file left behind by a listener that is gone is replaced; one that
    /// still answers, or a file of another kind, is an error and stays as it is.
    pub fn bind(socket: &Path) -> io::Result<Listener> {
        Ok(Listener {
            listener: listen_privately(socket)?,
            socket: socket.to_owned(),
        })
    }

    /// Waits for a client, reads its request and answers it with what `answer`
    /// gives. Gives the request back once it is answered; `None` when the client sent
    /// nothing that is a request, which it is told unless it sent nothing at all.
    ///
    /// A client has [`CLIENT_PATIENCE`] to send its request, and as long to take the
    /// answer: a client that says nothing holds up the next ones no longer.
    pub fn serve(
        &self,
        answer: impl FnOnce(&Request) -> Result<String, String>,
    ) -> io::Result<Option<Request>> {
        let stream = self.accept()?;
        let _ = stream.set_read_timeout(Some(CLIENT_PATIENCE));
        let _ = stream.set_write_timeout(Some(CLIENT_PATIENCE));
        let mut line = Vec::new();
        let read = BufReader::new(&stream)
            .take(MAX_REQUEST)
            .read_until(b'\n', &mut line);
        let (answered, request) = match read {
            // Connected and left again: somebody checking whether a listener is here.
            Ok(0) => return Ok(None),
            Ok(_) => match serde_json::from_slice::<Request>(&line) {
                Ok(request) => (answer(&request), Some(request)),
                Err(error) => (Err(format!("invalid request: {error}")), None),
            },
            Err(error) => (Err(format!("invalid request: {error}")), None),
        };
        let response = match answered {
            Ok(output) => Response { ok: true, output },
            Err(output) => Response { ok: false, output },
        };
        if let Ok(mut line) = serde_json::to_vec(&response) {
            line.push(b'\n');
            // The client may be gone; its loss.
            let _ = (&stream).write_all(&line);
        }
        Ok(request)
    }

    fn accept(&self) -> io::Result<UnixStream> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => return Ok(stream),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                    ) => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// What a session reported, kept for `events` and `wait_idle`: the most recent
/// [`MAX_EVENTS`] events but redraws, and when the last redraw was asked for.
#[derive(Default)]
pub struct EventLog {
    log: Mutex<Log>,
}

#[derive(Default)]
struct Log {
    /// Everything but redraws, oldest first.
    events: VecDeque<SessionEvent>,
    last_redraw: Option<Instant>,
}

impl EventLog {
    /// The events kept, one a line, oldest first; forgotten when `clear`.
    fn lines(&self, clear: bool) -> String {
        // Written out after the lock is let go: the session waits for it.
        let events: Vec<SessionEvent> = {
            let mut log = lock(&self.log);
            if clear {
                log.events.drain(..).collect()
            } else {
                log.events.iter().cloned().collect()
            }
        };
        let lines: Vec<String> = events.iter().map(|event| format!("{event:?}")).collect();
        lines.join("\n")
    }

    /// When the session last said its screen changed.
    fn last_redraw(&self) -> Option<Instant> {
        lock(&self.log).last_redraw
    }
}

impl EventSink for EventLog {
    fn send(&self, event: SessionEvent) {
        let mut log = lock(&self.log);
        match event {
            SessionEvent::Wake => log.last_redraw = Some(Instant::now()),
            other => {
                if log.events.len() == MAX_EVENTS {
                    log.events.pop_front();
                }
                log.events.push_back(other);
            }
        }
    }
}

/// Answers a request that concerns only a session: `send`, `send_hex`, `wait`,
/// `wait_idle`, `text`, `raw`, `modes`, `events` and `status`. `None` for the others,
/// which whoever serves the socket answers.
///
/// `log` holds what the session reported, and `raw` the output taken from it that no
/// `raw` request has cleared yet. `wait` and `wait_idle` take as long as they wait.
pub fn answer_session(
    session: &Session,
    log: &EventLog,
    raw: &mut Vec<u8>,
    request: &Request,
) -> Option<Result<String, String>> {
    let answer = match request {
        Request::Send { text } => type_in(session, &[text.as_bytes().to_vec()]).map(drop_output),
        Request::SendHex { hex } => unhex(hex)
            .and_then(|bytes| type_in(session, &[bytes]))
            .map(drop_output),
        Request::Wait {
            pattern,
            timeout_ms,
        } => wait(session, pattern, Duration::from_millis(*timeout_ms)),
        Request::WaitIdle {
            quiet_ms,
            timeout_ms,
        } => wait_idle(
            session,
            log,
            Duration::from_millis(*quiet_ms),
            Duration::from_millis(*timeout_ms),
        ),
        Request::Text { history: false } => Ok(session.screen_text()),
        Request::Text { history: true } => Ok(session.history_text()),
        Request::Raw { clear } => {
            raw.extend(session.take_raw());
            let text = escape_bytes(raw);
            if *clear {
                raw.clear();
            }
            Ok(text)
        }
        Request::Modes => Ok(modes_json(session.modes()).to_string()),
        Request::Events { clear } => Ok(log.lines(*clear)),
        Request::Status => Ok(status_json(session).to_string()),
        Request::Key { .. }
        | Request::Paste { .. }
        | Request::Mouse { .. }
        | Request::Focus { .. }
        | Request::Resize { .. }
        | Request::Png { .. }
        | Request::Kill
        | Request::Window
        | Request::NsKey { .. }
        | Request::Action { .. }
        | Request::Clipboard { .. }
        | Request::Wheel { .. }
        | Request::Shot { .. }
        | Request::Tabs
        | Request::Select { .. }
        | Request::Opened
        | Request::Drop { .. } => return None,
    };
    Some(answer)
}

/// Sends input to the program, each piece in a write of its own as separate key
/// presses would arrive. Answers with what was sent, made readable.
fn type_in(session: &Session, pieces: &[Vec<u8>]) -> Result<String, String> {
    if let Some(code) = session.exit_code() {
        return Err(format!("the program has exited (code {code})"));
    }
    let mut sent = Vec::new();
    for piece in pieces {
        sent.extend_from_slice(piece);
        session.write(piece.clone());
    }
    Ok(escape_bytes(&sent))
}

fn wait(session: &Session, pattern: &str, timeout: Duration) -> Result<String, String> {
    let regex = RegexBuilder::new(pattern)
        .multi_line(true)
        .build()
        .map_err(|error| format!("invalid pattern \"{pattern}\": {error}"))?;
    let asked = Instant::now();
    loop {
        // Asked before the screen is read: a program that has exited by now has
        // nothing more to show, so the screen read next is its last word.
        let exit_code = session.exit_code();
        let screen = session.screen_text();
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

fn wait_idle(
    session: &Session,
    log: &EventLog,
    quiet: Duration,
    timeout: Duration,
) -> Result<String, String> {
    let asked = Instant::now();
    loop {
        // Only quiet since the request counts: the program may be about to react to
        // what it was just sent.
        let quiet_since = log.last_redraw().map_or(asked, |redraw| redraw.max(asked));
        let until_quiet = quiet.saturating_sub(quiet_since.elapsed());
        if until_quiet.is_zero() {
            return Ok(session.screen_text());
        }
        let left = timeout.saturating_sub(asked.elapsed());
        if left.is_zero() {
            return Err(format!(
                "timeout after {} ms\n{}",
                timeout.as_millis(),
                session.screen_text()
            ));
        }
        thread::sleep(until_quiet.min(left));
    }
}

fn status_json(session: &Session) -> serde_json::Value {
    let (size, cursor) = (session.size(), session.cursor());
    let exit_code = session.exit_code();
    json!({
        "pid": session.pid(),
        "cols": size.cols,
        "rows": size.rows,
        "cell_width": size.cell_width,
        "cell_height": size.cell_height,
        "exited": exit_code.is_some(),
        "exit_code": exit_code,
        "cursor_row": cursor.row,
        "cursor_col": cursor.col,
        "cursor_visible": cursor.visible,
    })
}

/// Serves one session without a window on one socket: the `termy-probe` tool.
pub struct Server {
    listener: Listener,
    probe: Probe,
}

/// What the probe answers with.
struct Probe {
    session: Session,
    log: Arc<EventLog>,
    /// Output taken from the session and not yet cleared by a `raw` request.
    raw: Vec<u8>,
    /// What pictures of the screen are drawn with: fonts, colors and padding, and
    /// how many pixels a point has.
    config: Config,
    scale: f32,
}

impl Server {
    /// Starts listening on `socket`, a path that only this user can then connect to:
    /// see [`Listener::bind`]. `events` are what `session` reports.
    ///
    /// Pictures of the screen are drawn with `config` at `scale` pixels a point.
    pub fn bind(
        socket: &Path,
        session: Session,
        events: Receiver<SessionEvent>,
        config: Config,
        scale: f32,
    ) -> io::Result<Server> {
        let listener = Listener::bind(socket)?;
        let log = Arc::new(EventLog::default());
        let kept = Arc::clone(&log);
        // Ends when the session is gone and nothing can report any more.
        thread::Builder::new()
            .name("termy-probe-events".into())
            .spawn(move || {
                for event in events {
                    kept.send(event);
                }
            })?;
        Ok(Server {
            listener,
            probe: Probe {
                session,
                log,
                raw: Vec::new(),
                config,
                scale,
            },
        })
    }

    /// Answers requests, one connection at a time, until one of them is `Kill`. The
    /// session ends and the socket file is removed when this returns.
    pub fn run(self) -> io::Result<()> {
        let Server {
            listener,
            mut probe,
        } = self;
        // Made when the first picture is asked for, so that a Mac that cannot draw
        // one still does everything else.
        let mut renderer = None;
        loop {
            let served = listener.serve(|request| probe.answer(request, &mut renderer))?;
            if served == Some(Request::Kill) {
                return Ok(());
            }
        }
    }
}

impl Probe {
    fn answer(
        &mut self,
        request: &Request,
        renderer: &mut Option<Renderer>,
    ) -> Result<String, String> {
        if let Some(answer) = answer_session(&self.session, &self.log, &mut self.raw, request) {
            return answer;
        }
        let session = &self.session;
        match request {
            Request::Key { chords } => {
                let mode = session.modes().keys;
                let mut keys = Vec::with_capacity(chords.len());
                for chord in chords {
                    let (mods, key) = parse_chord(chord)?;
                    let bytes = encode_key(&KeyInput::press(key, mods), mode)
                        .ok_or_else(|| format!("\"{chord}\" sends nothing to the program"))?;
                    keys.push(bytes);
                }
                type_in(session, &keys)
            }
            Request::Paste { text } => {
                let bracketed = session.modes().bracketed_paste;
                type_in(session, &[encode_paste(text, bracketed)])
            }
            Request::Mouse {
                button,
                kind,
                col,
                row,
                mods,
                side,
            } => {
                let input = MouseInput {
                    button: button_named(button)?,
                    kind: kind_named(kind)?,
                    mods: parse_mods(mods)?,
                    col: *col,
                    row: *row,
                };
                // Reported by cells, where the half of one changes nothing.
                side_named(side)?;
                let mode = session.modes().mouse;
                if !mode.any() {
                    return Err("mouse reporting is off".into());
                }
                let report = encode_mouse(&input, mode).ok_or(
                    "the program did not ask for this kind of mouse event, or its way of \
                     reporting cannot express it",
                )?;
                type_in(session, &[report])
            }
            Request::Focus { focused } => {
                if !session.modes().focus_events {
                    return Err("focus reporting is off".into());
                }
                let report: &[u8] = if *focused { b"\x1b[I" } else { b"\x1b[O" };
                type_in(session, &[report.to_vec()])
            }
            Request::Resize { cols, rows } => {
                session.resize(PtySize {
                    cols: *cols,
                    rows: *rows,
                    ..session.size()
                });
                // While output is being parsed the size changes a moment later.
                session.settle(CLIENT_PATIENCE);
                let size = session.size();
                Ok(format!("{}x{}", size.cols, size.rows))
            }
            Request::Png { path } => {
                let path = Path::new(path);
                if !path.is_absolute() {
                    return Err("the path must be absolute".into());
                }
                let renderer = match renderer {
                    Some(renderer) => renderer,
                    None => renderer.insert(Renderer::new(&self.config, self.scale)?.0),
                };
                let mut screen = Snapshot::default();
                session.snapshot(&mut screen);
                let image = renderer.image(&screen, View::default())?;
                write_png(&image, path)
                    .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
                Ok(format!("{}x{}", image.width, image.height))
            }
            Request::Kill => Ok(String::new()),
            Request::Window
            | Request::NsKey { .. }
            | Request::Action { .. }
            | Request::Clipboard { .. }
            | Request::Wheel { .. }
            | Request::Shot { .. }
            | Request::Tabs
            | Request::Select { .. }
            | Request::Opened
            | Request::Drop { .. } => Err(format!("only the app answers \"{}\"", request.name())),
            // Answered above.
            Request::Send { .. }
            | Request::SendHex { .. }
            | Request::Wait { .. }
            | Request::WaitIdle { .. }
            | Request::Text { .. }
            | Request::Raw { .. }
            | Request::Modes
            | Request::Events { .. }
            | Request::Status => Err(format!("\"{}\" went unanswered", request.name())),
        }
    }
}

/// Sends one request to whatever listens on `socket`, and waits for its answer.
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
            "the connection was closed without an answer",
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

/// Removes the socket file of a listener that is gone. One that still answers, or a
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
            format!("something else is listening on {}", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
            std::fs::remove_file(path)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns_key(code: u16, chars: &str, plain: &str) -> Request {
        Request::NsKey {
            code,
            chars: chars.into(),
            plain: plain.into(),
            mods: String::new(),
            up: false,
            repeat: false,
        }
    }

    fn mouse(side: &str) -> Request {
        Request::Mouse {
            button: "left".into(),
            kind: "press".into(),
            col: 3,
            row: 1,
            mods: String::new(),
            side: side.into(),
        }
    }

    #[test]
    fn the_new_requests_are_json() {
        for request in [
            Request::Window,
            Request::NsKey {
                code: 36,
                chars: "\r".into(),
                plain: "\r".into(),
                mods: "shift+cmd".into(),
                up: true,
                repeat: true,
            },
            Request::Action {
                name: "copy".into(),
            },
            Request::Clipboard { set: None },
            Request::Clipboard {
                set: Some("two\nlines".into()),
            },
            Request::Wheel {
                lines: -3,
                col: 4,
                row: 5,
                mods: "ctrl".into(),
            },
            Request::Shot {
                path: "/tmp/shot.png".into(),
            },
            mouse("right"),
            mouse(""),
        ] {
            let line = serde_json::to_string(&request).unwrap();
            assert_eq!(
                serde_json::from_str::<Request>(&line).unwrap(),
                request,
                "{line}"
            );
        }
        // Written by hand, as a script would: what has a usual value can be left out.
        for (line, request) in [
            (r#"{"cmd":"window"}"#, Request::Window),
            (
                r#"{"cmd":"ns_key","code":0,"chars":"a","plain":"a"}"#,
                ns_key(0, "a", "a"),
            ),
            (
                r#"{"cmd":"ns_key","code":50,"chars":"","plain":"`"}"#,
                ns_key(50, "", "`"),
            ),
            (
                r#"{"cmd":"action","name":"paste"}"#,
                Request::Action {
                    name: "paste".into(),
                },
            ),
            (r#"{"cmd":"clipboard"}"#, Request::Clipboard { set: None }),
            (
                r#"{"cmd":"clipboard","set":""}"#,
                Request::Clipboard {
                    set: Some(String::new()),
                },
            ),
            (
                r#"{"cmd":"wheel","lines":2,"col":0,"row":7}"#,
                Request::Wheel {
                    lines: 2,
                    col: 0,
                    row: 7,
                    mods: String::new(),
                },
            ),
            // As plan 2's clients send it, without a side.
            (
                r#"{"cmd":"mouse","button":"left","kind":"press","col":3,"row":1}"#,
                mouse(""),
            ),
            (
                r#"{"cmd":"mouse","button":"left","kind":"press","col":3,"row":1,"side":"right"}"#,
                mouse("right"),
            ),
        ] {
            assert_eq!(
                serde_json::from_str::<Request>(line).unwrap(),
                request,
                "{line}"
            );
        }
        // What a request is about cannot be left out, nor be out of its range.
        for line in [
            r#"{"cmd":"ns_key","chars":"a","plain":"a"}"#,
            r#"{"cmd":"ns_key","code":0,"plain":"a"}"#,
            r#"{"cmd":"ns_key","code":65536,"chars":"a","plain":"a"}"#,
            r#"{"cmd":"action"}"#,
            r#"{"cmd":"wheel","col":0,"row":0}"#,
            r#"{"cmd":"wheel","lines":1.5,"col":0,"row":0}"#,
        ] {
            assert!(serde_json::from_str::<Request>(line).is_err(), "{line}");
        }
    }

    #[test]
    fn every_request_is_named_as_on_the_wire() {
        for request in [
            Request::Send {
                text: String::new(),
            },
            Request::SendHex { hex: String::new() },
            Request::Key { chords: Vec::new() },
            Request::Paste {
                text: String::new(),
            },
            mouse(""),
            Request::Focus { focused: true },
            Request::Resize { cols: 1, rows: 1 },
            Request::Wait {
                pattern: String::new(),
                timeout_ms: 0,
            },
            Request::WaitIdle {
                quiet_ms: 0,
                timeout_ms: 0,
            },
            Request::Text { history: false },
            Request::Raw { clear: false },
            Request::Modes,
            Request::Events { clear: false },
            Request::Status,
            Request::Png {
                path: String::new(),
            },
            Request::Kill,
            Request::Window,
            ns_key(0, "", ""),
            Request::Action {
                name: String::new(),
            },
            Request::Clipboard { set: None },
            Request::Wheel {
                lines: 0,
                col: 0,
                row: 0,
                mods: String::new(),
            },
            Request::Shot {
                path: String::new(),
            },
        ] {
            let json = serde_json::to_value(&request).unwrap();
            assert_eq!(json["cmd"], request.name(), "{request:?}");
        }
    }

    #[test]
    fn a_side_of_a_cell_is_left_unless_said() {
        assert_eq!(side_named(""), Ok(Side::Left));
        assert_eq!(side_named("left"), Ok(Side::Left));
        assert_eq!(side_named("right"), Ok(Side::Right));
        for wrong in ["middle", "Left", " right"] {
            let error = side_named(wrong).unwrap_err();
            assert!(error.contains(&format!("\"{wrong}\"")), "{error}");
        }
    }

    #[test]
    fn the_event_log_keeps_the_most_recent_events_and_no_redraws() {
        let log = EventLog::default();
        assert_eq!(log.lines(false), "");
        assert_eq!(log.last_redraw(), None);
        for i in 0..1500 {
            log.send(SessionEvent::Title(Some(format!("t{i}"))));
            log.send(SessionEvent::Wake);
        }
        let before = Instant::now();
        log.send(SessionEvent::Wake);
        assert!(log.last_redraw().is_some_and(|redraw| redraw >= before));
        let listed = log.lines(false);
        let lines: Vec<_> = listed.lines().collect();
        assert_eq!(lines.len(), MAX_EVENTS);
        assert_eq!(
            (lines[0], lines[MAX_EVENTS - 1]),
            ("Title(Some(\"t500\"))", "Title(Some(\"t1499\"))")
        );
        // Listed until cleared.
        assert_eq!(log.lines(true), listed);
        assert_eq!(log.lines(false), "");
        log.send(SessionEvent::Exited(3));
        assert_eq!(log.lines(false), "Exited(3)");
    }
}

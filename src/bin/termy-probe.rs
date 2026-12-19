//! `termy-probe`: runs a program in a Termy session that has no window, and lets
//! scripts type into it and read its screen. A development tool.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use termy::config::Config;
use termy::control::{Request, Server, request, side_named, unescape};
use termy::pty::{PtySize, SpawnOptions};
use termy::render::font::Fonts;
use termy::session::palette::Palette;
use termy::session::{Session, SessionOptions};

const USAGE: &str = "\
termy-probe runs a program in a Termy session without a window, for scripts and tests.

Start a session (stays in the foreground; prints \"ready\" once it can be used):
  termy-probe start [--socket PATH] [--cols N] [--rows N] [--cwd DIR] [--env NAME=VALUE]...
                    [--unset NAME]... [--scrollback N] [--lifetime SECONDS] [--log FILE]
                    [--config FILE] [--scale N] -- PROGRAM [ARGS...]
  With --lifetime the session ends by itself after that long, so that a script that
  fails half-way cannot leave it running. With --log, what the terminal answered to
  the program's questions, and what it did not understand, is added to FILE.
  With --config, colors, cursor, fonts and padding are those of that Termy config file
  in place of the defaults. --scale says how many pixels a point has: 1, or 2 as on a
  Retina display.

Use it, from anywhere:
  termy-probe send TEXT             type text; \\n \\r \\t \\e \\xNN \\\\ are understood
  termy-probe send-hex HEX...       type bytes given as hex digits
  termy-probe key CHORD...          press keys, such as: enter  shift+enter  ctrl+c  up
  termy-probe paste TEXT            paste text
  termy-probe mouse BUTTON ACTION COL ROW [MODS] [--side left|right]
                                    BUTTON: left middle right wheel-up wheel-down
                                    wheel-left wheel-right none; ACTION: press release
                                    motion; COL and ROW count from 0; --side is the
                                    half of the cell, for selecting in the app
  termy-probe focus in|out          tell the program the window gained or lost focus
  termy-probe resize COLS ROWS
  termy-probe wait PATTERN [--timeout MS]
                                    wait until the screen matches the regular expression
  termy-probe wait-idle [--quiet MS] [--timeout MS]
                                    wait until the screen stops changing
  termy-probe text [--history]      the screen as text
  termy-probe raw [--clear]         the program's output, escape sequences spelled out
  termy-probe modes                 the modes the program has set
  termy-probe events [--clear]      titles, bells and the like that the program caused
  termy-probe status                process id, size, cursor, exit code
  termy-probe png FILE              save a picture of the screen as a PNG file
  termy-probe kill                  end the session

Only the Termy app answers these (a build with the automation feature):
  termy-probe window                the window: size, grid, font, title, focus, frames
  termy-probe ns-key CODE CHARS PLAIN [--mods MODS] [--up] [--repeat]
                                    a key event as macOS gives it: the virtual key
                                    code, the text typed and the text without
                                    modifiers, written as for send
  termy-probe action NAME           do what a shortcut does: copy, paste, clear...
  termy-probe clipboard [--set TEXT]
                                    the text on the app's pasteboard, after setting it
  termy-probe wheel LINES COL ROW [--mods MODS]
                                    turn the wheel over a cell: up when LINES is
                                    positive, down when it is negative
  termy-probe shot FILE             save what the window server shows of the window,
                                    as a PNG file
  termy-probe tabs                  list the tabs, window by window
  termy-probe select TAB            make tab TAB (its number) the one the user is in
  termy-probe opened                say what the app would have run to open links
  termy-probe drop PATH...          drop files on the window

Every command takes --socket PATH; without it the socket is $TERMY_PROBE_SOCKET.
An argument that starts with -- goes after a single \"--\".
Exit status: 0 done, 1 refused or timed out, 2 misuse or no probe to talk to.
";

/// How many pixels a point may have.
const SCALES: std::ops::RangeInclusive<f32> = 0.5..=4.0;

/// How much of the program's output is kept for `raw`.
const CAPTURE: usize = 16 << 20;

const WAIT_TIMEOUT_MS: u64 = 10_000;
const QUIET_MS: u64 = 300;

/// How a run ends when it does not end well.
enum Failure {
    /// The probe answered, and the answer was no. Exit status 1.
    Refused(String),
    /// Misuse, or no probe to talk to. Exit status 2.
    Unusable(String),
}

fn main() -> ExitCode {
    let args: Option<Vec<String>> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().ok())
        .collect();
    let outcome = match args {
        Some(args) => run(&args),
        None => Err(Failure::Unusable("arguments must be text".into())),
    };
    match outcome {
        Ok(output) => {
            print(&output, &mut std::io::stdout().lock());
            ExitCode::SUCCESS
        }
        Err(Failure::Refused(reason)) => {
            print(&reason, &mut std::io::stderr().lock());
            ExitCode::from(1)
        }
        Err(Failure::Unusable(reason)) => {
            let reason = format!("termy-probe: {reason}\nTry: termy-probe --help");
            print(&reason, &mut std::io::stderr().lock());
            ExitCode::from(2)
        }
    }
}

/// Writes `text` and ends the line if it does not end one. A reader that has gone
/// away (`| head`) is not an error.
fn print(text: &str, to: &mut impl Write) {
    let _ = to.write_all(text.as_bytes());
    if !text.is_empty() && !text.ends_with('\n') {
        let _ = to.write_all(b"\n");
    }
    let _ = to.flush();
}

fn run(args: &[String]) -> Result<String, Failure> {
    let Some((command, rest)) = args.split_first() else {
        return Err(Failure::Unusable("no command given".into()));
    };
    match command.as_str() {
        "--help" | "-h" | "help" => Ok(USAGE.into()),
        "start" => start(rest).map(|()| String::new()),
        _ => {
            let (socket, request_) = client_request(command, rest).map_err(Failure::Unusable)?;
            let response = request(&socket, &request_).map_err(|error| {
                Failure::Unusable(format!(
                    "cannot reach a probe at {}: {error}",
                    socket.display()
                ))
            })?;
            if response.ok {
                Ok(response.output)
            } else {
                Err(Failure::Refused(response.output))
            }
        }
    }
}

fn start(args: &[String]) -> Result<(), Failure> {
    let unusable = Failure::Unusable;
    let (options, program) = match args.iter().position(|arg| arg == "--") {
        Some(at) => (&args[..at], &args[at + 1..]),
        None => (args, &[][..]),
    };
    let mut parsed = Parsed::of(
        options,
        &[
            "socket",
            "cols",
            "rows",
            "cwd",
            "env",
            "unset",
            "scrollback",
            "lifetime",
            "log",
            "config",
            "scale",
        ],
        &[],
    )
    .map_err(unusable)?;
    if let Some(stray) = parsed.positional.first() {
        return Err(unusable(format!(
            "\"{stray}\" is not an option of start; the program to run goes after \"--\""
        )));
    }
    let Some((program, program_args)) = program.split_first() else {
        return Err(unusable(
            "start needs a program to run, after \"--\"".into(),
        ));
    };

    let socket = parsed.socket().map_err(unusable)?;
    let config = match parsed.one("config").map_err(unusable)? {
        Some(path) => config_at(&path).map_err(unusable)?,
        None => Config::default(),
    };
    let scale: f32 = parsed.number("scale", 1.0).map_err(unusable)?;
    if !SCALES.contains(&scale) {
        return Err(unusable(format!(
            "--scale takes a number from {} to {}, not {scale}",
            SCALES.start(),
            SCALES.end()
        )));
    }
    // Programs are told the size of the cells they would be drawn in.
    let (fonts, warning) = Fonts::load(&config.font, scale);
    if let Some(warning) = warning {
        print(
            &format!("termy-probe: {warning}"),
            &mut std::io::stderr().lock(),
        );
    }
    let metrics = fonts.metrics();
    let pixels = |size: u32| u16::try_from(size).unwrap_or(u16::MAX);
    let size = PtySize {
        cols: parsed.number("cols", 80).map_err(unusable)?,
        rows: parsed.number("rows", 24).map_err(unusable)?,
        cell_width: pixels(metrics.cell_width),
        cell_height: pixels(metrics.cell_height),
    };
    let scrollback = parsed
        .number("scrollback", config.scrollback.lines)
        .map_err(unusable)?;
    let lifetime: Option<u64> = match parsed.one("lifetime").map_err(unusable)? {
        Some(seconds) => Some(number("--lifetime", &seconds).map_err(unusable)?),
        None => None,
    };
    if let Some(path) = parsed.one("log").map_err(unusable)? {
        log_to(&path).map_err(|error| unusable(format!("cannot log to {path}: {error}")))?;
    }
    let mut env = Vec::new();
    for pair in parsed.all("env") {
        match pair.split_once('=') {
            Some((name, value)) if !name.is_empty() => env.push((name.into(), value.into())),
            _ => return Err(unusable(format!("--env takes NAME=VALUE, not \"{pair}\""))),
        }
    }
    let options = SessionOptions {
        spawn: SpawnOptions {
            program: program.clone(),
            args: program_args.to_vec(),
            cwd: parsed.one("cwd").map_err(unusable)?.map(PathBuf::from),
            env,
            unset: parsed.all("unset"),
            size,
        },
        scrollback,
        palette: Palette::from_config(&config.colors),
        cursor: config.cursor,
        capture_raw: CAPTURE,
    };

    let (sender, events) = mpsc::channel();
    let session = Session::spawn(options, Arc::new(sender))
        .map_err(|error| unusable(format!("cannot start {program}: {error}")))?;
    let server = Server::bind(&socket, session, events, config, scale)
        .map_err(|error| unusable(format!("cannot listen on {}: {error}", socket.display())))?;
    if let Some(seconds) = lifetime {
        let socket = socket.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(seconds));
            let _ = request(&socket, &Request::Kill);
        });
    }
    print("ready", &mut std::io::stdout().lock());
    server
        .run()
        .map_err(|error| unusable(format!("stopped serving: {error}")))
}

/// The config in the file at `path`. Unlike the config Termy looks for by itself,
/// one that was asked for by name has to be there.
fn config_at(path: &str) -> Result<Config, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read the config {path}: {error}"))?;
    termy::config::parse(&text).map_err(|error| format!("cannot use the config {path}: {error}"))
}

/// Appends what the library logs to the file at `path`, a line each.
fn log_to(path: &str) -> std::io::Result<()> {
    struct FileLog(Mutex<File>);

    impl log::Log for FileLog {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            metadata.level() <= log::Level::Debug
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata()) {
                let mut file = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = writeln!(
                    file,
                    "{} {}: {}",
                    record.level(),
                    record.target(),
                    record.args()
                );
            }
        }

        fn flush(&self) {}
    }

    static LOG: OnceLock<FileLog> = OnceLock::new();
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    if log::set_logger(LOG.get_or_init(|| FileLog(Mutex::new(file)))).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    Ok(())
}

/// Turns a client command and its arguments into the socket to ask and what to ask.
fn client_request(command: &str, args: &[String]) -> Result<(PathBuf, Request), String> {
    let (valued, flags): (&[&str], &[&str]) = match command {
        "wait" => (&["socket", "timeout"], &[]),
        "wait-idle" => (&["socket", "quiet", "timeout"], &[]),
        "text" => (&["socket"], &["history"]),
        "raw" | "events" => (&["socket"], &["clear"]),
        "mouse" => (&["socket", "side"], &[]),
        "ns-key" => (&["socket", "mods"], &["up", "repeat"]),
        "wheel" => (&["socket", "mods"], &[]),
        "clipboard" => (&["socket", "set"], &[]),
        "send" | "send-hex" | "key" | "paste" | "focus" | "resize" | "modes" | "status" | "png"
        | "kill" | "window" | "action" | "shot" | "tabs" | "select" | "opened" | "drop" => {
            (&["socket"], &[])
        }
        _ => return Err(format!("unknown command \"{command}\"")),
    };
    let mut parsed = Parsed::of(args, valued, flags)?;
    let given = std::mem::take(&mut parsed.positional);
    let wrong = |takes: &str| Err(format!("{command} takes {takes}"));

    let request = match (command, given.as_slice()) {
        ("send", [text]) => {
            let bytes = unescape(text)?;
            match String::from_utf8(bytes) {
                Ok(text) => Request::Send { text },
                // Not text: the bytes travel as hex.
                Err(error) => Request::SendHex {
                    hex: hex(error.as_bytes()),
                },
            }
        }
        ("send", _) => return wrong("one argument, the text to type"),
        ("send-hex", []) => return wrong("hex digits"),
        ("send-hex", digits) => Request::SendHex {
            hex: digits.join(" "),
        },
        ("key", []) => return wrong("one or more keys, such as: shift+enter"),
        ("key", chords) => Request::Key {
            chords: chords.to_vec(),
        },
        ("paste", [text]) => Request::Paste { text: text.clone() },
        ("paste", _) => return wrong("one argument, the text to paste"),
        ("mouse", [button, kind, col, row, mods @ ..]) if mods.len() <= 1 => {
            let side = parsed.one("side")?.unwrap_or_default();
            side_named(&side)?;
            Request::Mouse {
                button: button.clone(),
                kind: kind.clone(),
                col: number("COL", col)?,
                row: number("ROW", row)?,
                mods: mods.first().cloned().unwrap_or_default(),
                side,
            }
        }
        ("mouse", _) => return wrong("BUTTON ACTION COL ROW and optionally modifiers"),
        ("focus", [state]) if state == "in" => Request::Focus { focused: true },
        ("focus", [state]) if state == "out" => Request::Focus { focused: false },
        ("focus", _) => return wrong("\"in\" or \"out\""),
        ("resize", [cols, rows]) => Request::Resize {
            cols: number("COLS", cols)?,
            rows: number("ROWS", rows)?,
        },
        ("resize", _) => return wrong("COLS and ROWS"),
        ("wait", [pattern]) => Request::Wait {
            pattern: pattern.clone(),
            timeout_ms: parsed.number("timeout", WAIT_TIMEOUT_MS)?,
        },
        ("wait", _) => return wrong("one argument, the pattern to wait for"),
        ("wait-idle", []) => Request::WaitIdle {
            quiet_ms: parsed.number("quiet", QUIET_MS)?,
            timeout_ms: parsed.number("timeout", WAIT_TIMEOUT_MS)?,
        },
        ("text", []) => Request::Text {
            history: parsed.flag("history"),
        },
        ("raw", []) => Request::Raw {
            clear: parsed.flag("clear"),
        },
        ("events", []) => Request::Events {
            clear: parsed.flag("clear"),
        },
        ("modes", []) => Request::Modes,
        ("status", []) => Request::Status,
        ("png", [file]) => Request::Png {
            path: absolute(file)?,
        },
        ("png", _) => return wrong("one argument, the file to write"),
        ("shot", [file]) => Request::Shot {
            path: absolute(file)?,
        },
        ("shot", _) => return wrong("one argument, the file to write"),
        ("tabs", []) => Request::Tabs,
        ("opened", []) => Request::Opened,
        ("drop", []) => return wrong("the files to drop"),
        ("drop", paths) => Request::Drop {
            paths: paths.iter().map(|path| path.to_string()).collect(),
        },
        ("opened", _) => return wrong("no arguments"),
        ("tabs", _) => return wrong("no arguments"),
        ("select", [tab]) => Request::Select {
            tab: tab
                .parse()
                .map_err(|_| format!("\"{tab}\" is not the number of a tab"))?,
        },
        ("select", _) => return wrong("one argument, the number of a tab"),
        ("kill", []) => Request::Kill,
        ("window", []) => Request::Window,
        ("ns-key", [code, chars, plain]) => Request::NsKey {
            code: number("CODE", code)?,
            chars: text_of("CHARS", chars)?,
            plain: text_of("PLAIN", plain)?,
            mods: parsed.one("mods")?.unwrap_or_default(),
            up: parsed.flag("up"),
            repeat: parsed.flag("repeat"),
        },
        ("ns-key", _) => return wrong("CODE CHARS PLAIN"),
        ("action", [name]) => Request::Action { name: name.clone() },
        ("action", _) => return wrong("one argument, the name of the action"),
        ("clipboard", []) => Request::Clipboard {
            set: parsed.one("set")?,
        },
        ("wheel", [lines, col, row]) => Request::Wheel {
            lines: number("LINES", lines)?,
            col: number("COL", col)?,
            row: number("ROW", row)?,
            mods: parsed.one("mods")?.unwrap_or_default(),
        },
        ("wheel", _) => return wrong("LINES COL ROW"),
        _ => return wrong("no arguments"),
    };
    Ok((parsed.socket()?, request))
}

/// Text written as for `send`, which has to come out as text.
fn text_of(what: &str, written: &str) -> Result<String, String> {
    String::from_utf8(unescape(written)?)
        .map_err(|_| format!("{what} has to be text, and \"{written}\" is not"))
}

/// A file named on the command line, as an absolute path: whoever answers has a
/// working directory of its own.
fn absolute(file: &str) -> Result<String, String> {
    std::path::absolute(file)
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| format!("\"{file}\" is no name for a file"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn number<T: std::str::FromStr>(what: &str, text: &str) -> Result<T, String> {
    text.parse()
        .map_err(|_| format!("{what} takes a number, not \"{text}\""))
}

/// Command-line arguments sorted into options and the rest.
struct Parsed {
    /// Options that take a value, by name without the dashes, in the order given.
    values: HashMap<String, Vec<String>>,
    flags: Vec<String>,
    positional: Vec<String>,
}

impl Parsed {
    /// Sorts `args`: `--name value` for each name in `valued`, `--name` for each in
    /// `flags`, and everything else as it comes. After a `--`, nothing is an option.
    fn of(args: &[String], valued: &[&str], flags: &[&str]) -> Result<Parsed, String> {
        let mut parsed = Parsed {
            values: HashMap::new(),
            flags: Vec::new(),
            positional: Vec::new(),
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let Some(name) = arg.strip_prefix("--") else {
                parsed.positional.push(arg.clone());
                continue;
            };
            if name.is_empty() {
                parsed.positional.extend(args.cloned());
                break;
            }
            if flags.contains(&name) {
                parsed.flags.push(name.into());
            } else if valued.contains(&name) {
                let Some(value) = args.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                parsed
                    .values
                    .entry(name.into())
                    .or_default()
                    .push(value.clone());
            } else {
                return Err(format!(
                    "unknown option {arg} (an argument that starts with -- goes after \"--\")"
                ));
            }
        }
        Ok(parsed)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }

    fn all(&mut self, name: &str) -> Vec<String> {
        self.values.remove(name).unwrap_or_default()
    }

    /// The value of an option that makes sense only once.
    fn one(&mut self, name: &str) -> Result<Option<String>, String> {
        let mut values = self.all(name);
        match values.len() {
            0 | 1 => Ok(values.pop()),
            _ => Err(format!("--{name} was given more than once")),
        }
    }

    fn number<T: std::str::FromStr>(&mut self, name: &str, default: T) -> Result<T, String> {
        match self.one(name)? {
            Some(text) => number(&format!("--{name}"), &text),
            None => Ok(default),
        }
    }

    fn socket(&mut self) -> Result<PathBuf, String> {
        let named = self.one("socket")?.map(PathBuf::from);
        named
            .or_else(|| std::env::var_os("TERMY_PROBE_SOCKET").map(PathBuf::from))
            .filter(|path| !path.as_os_str().is_empty())
            .ok_or_else(|| "no socket: give --socket PATH or set TERMY_PROBE_SOCKET".to_string())
    }
}

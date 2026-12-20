//! What the command line asks for, and the thread that starts the program and makes
//! the renderer while AppKit starts.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;

use termy::config::Config;
use termy::platform;
use termy::pty::PtySize;
use termy::render::Renderer;
use termy::render::font::Fonts;
use termy::session::{EventSink, Session, SessionOptions};

use super::trace;

pub const USAGE: &str = "\
termy, a terminal.

  termy [--config FILE] [--cwd DIR] [-- PROGRAM [ARGS...]]
  termy --version | --help

  --config FILE  the config file to read, in place of $TERMY_CONFIG or
                 ~/.config/termy/config.toml
  --cwd DIR      where the program starts, in place of the home folder
  PROGRAM        what runs in the window, in place of the config's shell or the
                 login shell
";

#[cfg(feature = "automation")]
pub const AUTOMATION_USAGE: &str = "
Built with automation, for tests:
  --automation SOCKET  answer termy-probe's requests on SOCKET
  --hidden             never show the window, never become the active app
  --inactive           show the window without becoming the active app
  --pasteboard NAME    use a pasteboard of this name in place of the clipboard
";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub enum Command {
    Run(Args),
    Help,
    Version,
}

/// How to run.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub config: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    /// The program and its arguments.
    pub program: Option<(String, Vec<String>)>,
    #[cfg(feature = "automation")]
    pub automation: Automation,
}

/// How a build with the `automation` feature is driven.
#[cfg(feature = "automation")]
#[derive(Debug, Default, PartialEq)]
pub struct Automation {
    /// Where to answer requests.
    pub socket: Option<PathBuf>,
    /// The window is never shown, and the app is never the active one.
    pub hidden: bool,
    /// The window is shown, and the app is not made the active one.
    pub inactive: bool,
    /// The pasteboard to use in place of the general one.
    pub pasteboard: Option<String>,
}

/// Reads the arguments that come after the app's name. `--help` and `--version` win
/// wherever they are before `--`; a mistake before them is said first.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut parsed = Args::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .cloned()
                .ok_or_else(|| format!("{arg} needs a value"))
        };
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help),
            "--version" => return Ok(Command::Version),
            "--config" => once(&mut parsed.config, arg, PathBuf::from(value()?))?,
            "--cwd" => once(&mut parsed.cwd, arg, PathBuf::from(value()?))?,
            #[cfg(feature = "automation")]
            "--automation" => once(&mut parsed.automation.socket, arg, PathBuf::from(value()?))?,
            #[cfg(feature = "automation")]
            "--pasteboard" => once(&mut parsed.automation.pasteboard, arg, value()?)?,
            #[cfg(feature = "automation")]
            "--hidden" => flag(&mut parsed.automation.hidden, arg)?,
            #[cfg(feature = "automation")]
            "--inactive" => flag(&mut parsed.automation.inactive, arg)?,
            "--" => {
                let Some(program) = args.next() else {
                    return Err("nothing to run after --".into());
                };
                parsed.program = Some((program.clone(), args.cloned().collect()));
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option {other}"));
            }
            other => {
                return Err(format!(
                    "\"{other}\" is not an option: a program to run goes after \"--\""
                ));
            }
        }
    }
    #[cfg(feature = "automation")]
    if parsed.automation.hidden && parsed.automation.inactive {
        return Err("--hidden and --inactive do not go together".into());
    }
    Ok(Command::Run(parsed))
}

/// Takes the value of an option that makes sense once.
fn once<T>(slot: &mut Option<T>, name: &str, value: T) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{name} was given more than once"));
    }
    *slot = Some(value);
    Ok(())
}

/// Takes an option without a value, which makes sense once.
#[cfg(feature = "automation")]
fn flag(slot: &mut bool, name: &str) -> Result<(), String> {
    if *slot {
        return Err(format!("{name} was given more than once"));
    }
    *slot = true;
    Ok(())
}

/// What the starter thread hands over, in this order: the program, then what draws.
pub enum Started {
    /// The program runs.
    Session(Arc<Session>),
    /// What draws, at this many pixels a point, with a sentence for the user when the
    /// font is not the one the config asks for.
    Renderer(Box<Renderer>, f64, Option<String>),
    /// Why the app cannot go on, in a sentence.
    Failed(String),
}

/// Starts the program and makes the renderer on a thread of its own, so that the
/// shell starts while AppKit does. The program is told the size of `config`'s
/// window in cells of `config`'s font on the main display, reports to `sink`, and
/// keeps `capture_raw` bytes of its output for `raw`.
pub fn start(
    config: Config,
    cwd: Option<PathBuf>,
    program: Option<(String, Vec<String>)>,
    sink: Arc<dyn EventSink>,
    capture_raw: usize,
) -> Receiver<Started> {
    let (hand, started) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("termy-starter".into())
        .spawn(move || {
            let scale = platform::main_display_scale();
            let mut started = false;
            let (fonts, warning) =
                Fonts::load_with_metrics(&config.font, scale as f32, |metrics| {
                    trace::step("metrics");
                    let pixels = |size: u32| u16::try_from(size).unwrap_or(u16::MAX);
                    let size = PtySize {
                        cols: config.window.columns,
                        rows: config.window.rows,
                        cell_width: pixels(metrics.cell_width),
                        cell_height: pixels(metrics.cell_height),
                    };
                    let mut options = SessionOptions::for_window(&config, size, cwd, program);
                    options.capture_raw = capture_raw;
                    let name = options.spawn.program.clone();
                    match Session::spawn(options, sink) {
                        Ok(session) => {
                            trace::step("program started");
                            started = hand.send(Started::Session(Arc::new(session))).is_ok();
                        }
                        Err(error) => {
                            let _ =
                                hand.send(Started::Failed(format!("cannot start {name}: {error}")));
                        }
                    }
                });
            if !started {
                return;
            }
            trace::step("fonts");
            match Renderer::from_fonts(&config, scale as f32, fonts) {
                Ok(renderer) => {
                    trace::step("renderer");
                    let _ = hand.send(Started::Renderer(Box::new(renderer), scale, warning));
                }
                Err(error) => {
                    let _ = hand.send(Started::Failed(error));
                }
            }
        });
    if let Err(error) = thread {
        let (failed, started) = mpsc::channel();
        let _ = failed.send(Started::Failed(format!(
            "cannot start a thread to start the program: {error}"
        )));
        return started;
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command, String> {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        parse(&args)
    }

    fn run(args: &[&str]) -> Args {
        match parsed(args) {
            Ok(Command::Run(args)) => args,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn arguments_say_what_to_run() {
        assert_eq!(run(&[]), Args::default());
        let args = run(&[
            "--config", "/c.toml", "--cwd", "/tmp", "--", "/bin/sh", "-c", "--help",
        ]);
        assert_eq!(args.config, Some(PathBuf::from("/c.toml")));
        assert_eq!(args.cwd, Some(PathBuf::from("/tmp")));
        assert_eq!(
            args.program,
            Some(("/bin/sh".into(), vec!["-c".into(), "--help".into()]))
        );
        let bare = run(&["--", "vim"]);
        assert_eq!(bare.program, Some(("vim".into(), Vec::new())));

        assert_eq!(parsed(&["--version"]), Ok(Command::Version));
        assert_eq!(parsed(&["--help"]), Ok(Command::Help));
        assert_eq!(parsed(&["-h"]), Ok(Command::Help));
        assert_eq!(parsed(&["--cwd", "/", "--version"]), Ok(Command::Version));
    }

    #[test]
    fn a_mistake_is_named() {
        for (args, named) in [
            (&["--nope"][..], "--nope"),
            (&["vim"], "vim"),
            (&["--config"], "--config"),
            (&["--cwd"], "--cwd"),
            (&["--config", "a", "--config", "b"], "--config"),
            (&["--"], "--"),
            (&["--nope", "--version"], "--nope"),
        ] {
            let error = parsed(args).unwrap_err();
            assert!(error.contains(named), "{args:?}: {error}");
            assert!(!error.contains('\n'), "{args:?}: {error}");
        }
    }

    #[cfg(feature = "automation")]
    #[test]
    fn automation_is_asked_for_on_the_command_line() {
        let args = run(&[
            "--automation",
            "/tmp/a.sock",
            "--hidden",
            "--pasteboard",
            "test",
        ]);
        assert_eq!(
            args.automation,
            Automation {
                socket: Some(PathBuf::from("/tmp/a.sock")),
                hidden: true,
                inactive: false,
                pasteboard: Some("test".into()),
            }
        );
        assert!(run(&["--inactive"]).automation.inactive);
        for args in [
            &["--hidden", "--inactive"][..],
            &["--automation"],
            &["--pasteboard"],
            &["--hidden", "--hidden"],
        ] {
            assert!(parsed(args).is_err(), "{args:?}");
        }
    }
}

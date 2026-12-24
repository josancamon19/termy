#![cfg(feature = "automation")]

//! The `termy` app, started hidden with a program of the test's and driven over its
//! automation socket. Nothing shows on screen, nothing takes the keyboard, and the
//! user's shell, config and clipboard are left alone: every app here has a folder,
//! a config path and a pasteboard of its own.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

mod common;
use common::*;
use termy::config::{Config, parse};
use termy::control::Request;
use termy::platform::{Pasteboard, main_display_scale};
use termy::render::{Renderer, View, read_png, write_png};
use termy::session::palette::Palette;
use termy::session::{CellFlags, replay_snapshot};

/// A renderer as the app makes one for `config` on the main display.
fn renderer(config: &Config) -> Renderer {
    Renderer::new(config, main_display_scale() as f32)
        .unwrap()
        .0
}

#[test]
fn the_app_runs_a_program_and_draws_it() {
    let output = "hello \x1b[41m red \x1b[0m";
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r#"printf "hello \033[41m red \033[0m"; sleep 30"#,
        ],
    );
    app.wait("hello");
    let text = app.ok(&Request::Text { history: false });
    assert!(text.starts_with("hello  red"), "{text}");

    let shot = app.folder.join("shot.png");
    let size = app.ok(&Request::Png {
        path: shot.to_str().unwrap().into(),
    });
    let config = Config::default();
    let mut renderer = renderer(&config);
    let (width, height) = renderer.size_for(120, 36);
    assert_eq!(size, format!("{width}x{height}"));
    let screen = replay_snapshot(
        output.as_bytes(),
        120,
        36,
        config.scrollback.lines,
        &Palette::from_config(&config.colors),
        config.cursor,
    );
    // A window that never had the keyboard: the cursor is hollow.
    let unfocused = View {
        cursor_shown: true,
        focused: false,
    };
    let expected = renderer.image(&screen, unfocused).unwrap();
    let expected_file = app.folder.join("expected.png");
    write_png(&expected, &expected_file).unwrap();
    assert!(
        std::fs::read(&shot).unwrap() == std::fs::read(&expected_file).unwrap(),
        "the window does not show the screen"
    );

    let window = app.window();
    assert!(number(&window["frames"]) >= 1, "{window}");
    assert_eq!(window["visible"], false, "{window}");
    assert_eq!(window["background"], "#0f1112", "{window}");
    assert_eq!(
        (number(&window["width"]), number(&window["height"])),
        (u64::from(width), u64::from(height))
    );
}

#[test]
fn the_window_fits_the_configured_grid() {
    let text = "[window]\ncolumns = 100\nrows = 30\npadding = [4, 6]\n\n[font]\nsize = 12\n";
    let app = App::start(Some(text), &["/bin/sh", "-c", "stty size; sleep 30"]);
    app.wait("^30 100$");
    let window = app.window();
    assert_eq!(
        (number(&window["cols"]), number(&window["rows"])),
        (100, 30),
        "{window}"
    );
    let status: Value = serde_json::from_str(&app.ok(&Request::Status)).unwrap();
    assert_eq!(
        (number(&status["cols"]), number(&status["rows"])),
        (100, 30)
    );
    let config = parse(text).unwrap();
    let (width, height) = renderer(&config).size_for(100, 30);
    assert_eq!(
        (number(&window["width"]), number(&window["height"])),
        (u64::from(width), u64::from(height))
    );
    assert_eq!(window["font_size"], 12.0, "{window}");
}

#[test]
fn resizing_the_window_resizes_the_program() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            "trap 'stty size' WINCH; echo ready; while :; do sleep 0.05; done",
        ],
    );
    app.wait("^ready$");
    assert_eq!(app.ok(&Request::Resize { cols: 90, rows: 20 }), "90x20");
    app.wait("^20 90$");
    let window = app.window();
    let (width, height) = renderer(&Config::default()).size_for(90, 20);
    assert_eq!(
        (number(&window["width"]), number(&window["height"])),
        (u64::from(width), u64::from(height))
    );
    assert_eq!((number(&window["cols"]), number(&window["rows"])), (90, 20));
}

#[test]
fn the_app_quits_when_the_program_exits() {
    let mut app = App::start(None, &["/bin/sh", "-c", "exit 3"]);
    let status = app
        .ended_within(Duration::from_secs(3))
        .expect("the app is still running");
    assert_eq!(status.code(), Some(0), "{}", app.stderr());
    assert!(!app.socket.exists(), "the socket is left behind");
}

#[test]
fn closing_the_window_ends_the_program() {
    let mut app = App::start(None, &["/bin/sh", "-c", "echo \"pid $$\"; exec sleep 30"]);
    let screen = app.wait(r"^pid \d+$");
    let pid: i32 = screen
        .lines()
        .find_map(|line| line.strip_prefix("pid "))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    app.ok(&Request::Kill);
    let status = app
        .ended_within(Duration::from_secs(3))
        .expect("the app is still running");
    assert!(status.success(), "{status:?}");
    let deadline = Instant::now() + Duration::from_secs(3);
    // SAFETY: signal 0 only asks whether the process is there.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < deadline, "the program is still running");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!app.socket.exists(), "the socket is left behind");
}

#[test]
fn a_program_that_cannot_be_started_is_said() {
    let mut app = App::start(None, &["/nonexistent/program"]);
    let status = app
        .ended_within(Duration::from_secs(3))
        .expect("the app is still running");
    assert_eq!(status.code(), Some(1));
    let said = app.stderr();
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(said.contains("/nonexistent/program"), "{said}");
}

#[test]
fn a_config_that_does_not_parse_is_said_and_the_defaults_are_used() {
    let app = App::start(Some("this is not toml"), &["/bin/sh", "-c", "sleep 30"]);
    let said = app.wait_for_stderr("line 1, column");
    assert!(said.contains("config.toml"), "{said}");
    let window = app.window();
    // The defaults' grid, less the bottom row, where the window says what is wrong.
    assert_eq!(
        (number(&window["cols"]), number(&window["rows"])),
        (120, 35)
    );
    let message = window["message"].as_str().expect("a message");
    assert!(
        message.starts_with("config.toml: line 1, column")
            && message.ends_with("(the defaults are in use)"),
        "{message}"
    );
    // The file is left as it was.
    assert_eq!(
        std::fs::read_to_string(&app.config).unwrap(),
        "this is not toml"
    );
}

#[test]
fn a_missing_config_file_is_written_at_the_first_start() {
    let app = App::start(None, &["/bin/sh", "-c", "sleep 30"]);
    let written = std::fs::read_to_string(&app.config).expect("no config file");
    assert_eq!(parse(&written).unwrap(), Config::default());
    assert_eq!(app.stderr(), "");
}

#[test]
fn startup_steps_are_said() {
    // The program writes once the window is drawn, so that the first frame and the
    // first one with its output are two.
    let app = App::start_with(
        None,
        &[("TERMY_TRACE_STARTUP", "1")],
        &["/bin/sh", "-c", "read line; printf hello; sleep 30"],
    );
    app.wait_for_stderr("] first frame");
    app.ok(&Request::Send { text: "\n".into() });
    app.wait("hello");
    let said = app.wait_for_stderr("] first output");
    let steps: Vec<&str> = said
        .lines()
        .filter_map(|line| line.split_once(" ms] ").map(|(_, step)| step))
        .collect();
    let at = |step: &str| {
        let found: Vec<usize> = (0..steps.len()).filter(|at| steps[*at] == step).collect();
        assert_eq!(found.len(), 1, "{step} said {} times: {said}", found.len());
        found[0]
    };
    let main = [
        "main",
        "config",
        "event loop",
        "resumed",
        "window",
        "first frame",
    ];
    // The PTY needs accurate metrics, but the shell can start while the other faces load.
    let starter = ["metrics", "program started", "fonts", "renderer"];
    for steps in [&main[..], &starter[..]] {
        for pair in steps.windows(2) {
            assert!(at(pair[0]) < at(pair[1]), "{pair:?}: {said}");
        }
    }
    assert!(at("renderer") < at("first frame"), "{said}");
    assert!(at("program started") < at("first output"), "{said}");
    assert!(at("first frame") < at("first output"), "{said}");
}

#[test]
fn the_window_stays_live_under_a_flood() {
    let mut app = App::start(None, &["/bin/sh", "-c", "yes 0123456789"]);
    let first = number(&app.window()["frames"]);
    let started = Instant::now();
    let mut slowest = Duration::ZERO;
    while started.elapsed() < Duration::from_secs(2) {
        let asked = Instant::now();
        app.window();
        slowest = slowest.max(asked.elapsed());
        thread::sleep(Duration::from_millis(20));
    }
    let last = number(&app.window()["frames"]);
    assert!(
        slowest < Duration::from_millis(200),
        "the window took {slowest:?} to answer"
    );
    assert!(last >= first + 20, "{} frames in 2 s", last - first);
    app.ok(&Request::Kill);
    assert!(
        app.ended_within(Duration::from_secs(3)).is_some(),
        "the app is still running"
    );
}

#[test]
fn new_characters_are_drawn_in_the_frames_that_follow_and_then_the_window_rests() {
    // 2,000 characters no font has: finding that out takes some 250 ms, more than a
    // frame has, so the frames after the first finish the screen.
    let text: String = (0xE8000..0xE8000 + 2000)
        .filter_map(char::from_u32)
        .collect();
    let file =
        std::env::temp_dir().join(format!("termy-test-app-no-font-{}.txt", std::process::id()));
    std::fs::write(&file, &text).unwrap();
    let script = format!(
        "read line; cat '{}'; echo; echo done; exec sleep 30",
        file.display()
    );
    let app = App::start(None, &["/bin/sh", "-c", &script]);
    let before = number(&app.window()["frames"]);
    app.ok(&Request::Send { text: "\n".into() });
    app.wait("^done$");
    std::fs::remove_file(&file).unwrap();
    // Wait for the actual final frame. A VM can take over a second to
    // exhaust its font fallbacks. The idle assertion below still has to hold.
    let settled =
        app.wait_for_window(|w| number(&w["frames"]) >= before + 10 && w["unfinished"] == false);
    let after = number(&settled["frames"]);
    // Nothing new: no more frames.
    thread::sleep(Duration::from_millis(500));
    assert_eq!(number(&app.window()["frames"]), after);
}

#[test]
fn titles_reach_the_window() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033]2;build\007'; read line; printf '\033]1;tab\007'; sleep 30",
        ],
    );
    app.wait_for_window(|window| window["title"] == "build");
    app.ok(&Request::Send { text: "\n".into() });
    app.wait_for_window(|window| window["title"] == "tab");
}

fn chords(app: &App, names: &[&str]) {
    app.ok(&Request::Key {
        chords: names.iter().map(|name| name.to_string()).collect(),
    });
}

#[test]
fn rename_tab_is_local_and_keeps_following_the_program_in_the_background() {
    let app = App::start(
        Some(SHELL),
        &[
            "/bin/sh",
            "-c",
            r"printf '\033]2;build\007ready'; read line; printf '\033]1;tests\007\007done'; sleep 30",
        ],
    );
    app.wait("ready");
    let rows = app.window()["rows"].clone();
    app.act("rename_tab");
    app.ok(&Request::Paste {
        text: "  API 🚀\n\u{202e}  ".into(),
    });
    chords(&app, &["enter"]);
    assert_eq!(app.window()["title"], "API 🚀");
    assert_eq!(app.window()["rows"], rows);
    assert_eq!(app.ok(&Request::Text { history: false }).trim(), "ready");
    app.act("new_tab");
    assert_ne!(app.window()["title"], "API 🚀");
    app.ok(&Request::Select { tab: 1 });
    app.ok(&Request::Send { text: "\n".into() });
    app.wait("done");
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
    assert_eq!(tab_of(&app, 1).0, "● API 🚀");
    app.ok(&Request::Focus { focused: true });
    assert_eq!(app.window()["title"], "API 🚀");
    chords(&app, &["cmd+shift+r", "x", "escape"]);
    assert_eq!(app.window()["title"], "API 🚀");
    chords(&app, &["cmd+shift+r", "cmd+a", "backspace", "enter"]);
    assert_eq!(app.window()["title"], "tests");
}

#[test]
fn rename_tab_shortcut_edits_without_typing_into_the_pty() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    let rows = app.window()["rows"].clone();
    tap(&app, 15, "R", "R", "cmd+shift");
    chords(&app, &["a", "c", "left", "b"]);
    assert_eq!(app.window()["rows"], rows);
    tap(&app, code::RETURN, "\r", "\r", "");
    app.wait_for_window(|w| w["title"] == "abc");
    tap(&app, code::Z, "z", "z", "");
    app.wait("^readyz$");
}

#[test]
fn tab_names_distinguish_agents_and_follow_the_reported_folder() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033]7;file://localhost/work/My%%20Project\007\033]1;codex\007'; read a; printf '\033]7;file://localhost/work/other\007'; read b; printf '\033]1;Release notes\007'; sleep 30",
        ],
    );
    app.wait_for_window(|w| w["title"] == "My Project · Codex");
    app.ok(&Request::Send { text: "\n".into() });
    app.wait_for_window(|w| w["title"] == "other · Codex");
    app.ok(&Request::Send { text: "\n".into() });
    app.wait_for_window(|w| w["title"] == "Release notes");
}

#[test]
fn tab_names_follow_cd_in_a_plain_shell_without_title_sequences() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.wait(PROMPT);
    app.ok(&Request::Paste {
        text: "mkdir demo && cd demo".into(),
    });
    chords(&app, &["enter"]);
    app.wait_for_window(|w| w["title"] == "demo");
}

#[test]
fn rename_tab_can_be_rebound_without_leaving_a_menu_shortcut() {
    let config = "[keys.bindings]\n\"cmd+shift+r\" = \"none\"\n\"cmd+i\" = \"rename_tab\"\n";
    let app = App::start(Some(config), &SHOWN);
    app.wait("ready");
    assert!(
        app.window()["menus"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "Window: Rename Tab…")
    );
    chords(&app, &["cmd+i", "a", "enter"]);
    assert_eq!(app.window()["title"], "a");
    chords(&app, &["cmd+shift+r", "z"]);
    app.wait("^readyz$");
}

#[test]
fn an_argument_that_is_not_one_is_said() {
    let folder = std::env::temp_dir().join(format!("termy-test-args-{}", std::process::id()));
    let run = |args: &[&str]| {
        // Hidden, and with a program that ends at once, should the arguments be read
        // as something to run.
        Command::new(env!("CARGO_BIN_EXE_termy"))
            .arg("--hidden")
            .args(args)
            .args(["--", "/usr/bin/true"])
            .env("TERMY_CONFIG", folder.join("config.toml"))
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let wrong = run(&["--nope"]);
    assert_eq!(wrong.status.code(), Some(2));
    let said = String::from_utf8_lossy(&wrong.stderr);
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(said.contains("--nope"), "{said}");
    assert!(wrong.stdout.is_empty());

    let version = run(&["--version"]);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&version.stdout), "termy 0.1.0\n");
    assert!(version.stderr.is_empty());
    assert!(!folder.exists(), "the arguments were not read alone");
}

/// A program that shows each byte it is sent, as `cat -v` writes it.
const SHOWN: [&str; 3] = ["/bin/sh", "-c", "stty raw -echo; printf ready; exec cat -v"];

#[test]
fn typed_keys_reach_the_program() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    tap(&app, code::L, "l", "l", "");
    tap(&app, code::S, "s", "s", "");
    tap(&app, code::RETURN, "\r", "\r", "");
    app.wait(r"^readyls\^M$");
}

#[test]
fn control_and_option_do_what_they_do_on_a_mac() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    tap(&app, code::C, "\u{3}", "c", "ctrl");
    tap(&app, code::V, "\u{16}", "v", "ctrl");
    // Option types a character of its own.
    tap(&app, code::G, "©", "g", "alt");
    tap(&app, code::A, "A", "A", "shift");
    // In a UTF-8 locale `cat -v` shows © as it is.
    app.wait(r"^ready\^C\^V©A$");
}

#[test]
fn editing_shortcuts_send_what_readline_wants() {
    // `cat -vet` also shows where a line feed was, as `$`.
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            "stty raw -echo; printf ready; exec cat -vet",
        ],
    );
    app.wait("ready");
    tap(&app, code::LEFT, LEFT, LEFT, "alt");
    tap(&app, code::RIGHT, RIGHT, RIGHT, "alt");
    tap(&app, code::LEFT, LEFT, LEFT, "cmd");
    tap(&app, code::RIGHT, RIGHT, RIGHT, "cmd");
    tap(&app, code::BACKSPACE, "\u{7f}", "\u{7f}", "alt");
    tap(&app, code::BACKSPACE, "\u{7f}", "\u{7f}", "cmd");
    tap(&app, code::RETURN, "\r", "\r", "shift");
    app.wait(r"^ready\^\[b\^\[f\^A\^E\^\[\^\?\^U\$$");
}

#[test]
fn the_keyboard_protocol_is_spoken_when_asked() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[>1u'; stty raw -echo; printf ready; exec cat -v",
        ],
    );
    app.wait("ready");
    tap(&app, code::RETURN, "\r", "\r", "shift");
    app.wait(r"^ready\^\[\[13;2u$");

    // Key releases too.
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[>3u'; stty raw -echo; printf ready; exec cat -v",
        ],
    );
    app.wait("ready");
    tap(&app, code::A, "a", "a", "");
    app.wait(r"^readya\^\[\[97;1:3u$");
}

#[test]
fn a_held_key_repeats() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    app.ok(&ns_key(code::A, "a", "a", "", false, false));
    for _ in 0..3 {
        app.ok(&ns_key(code::A, "a", "a", "", false, true));
    }
    app.ok(&ns_key(code::A, "a", "a", "", true, false));
    app.wait("^readyaaaa$");
}

#[test]
fn a_shortcut_from_the_config_wins() {
    let config = "[keys.bindings]\n\"ctrl+shift+x\" = { send = \"hi\" }\n\"cmd+left\" = \"none\"\n";
    let app = App::start(Some(config), &SHOWN);
    app.wait("ready");
    tap(&app, code::X, "\u{18}", "X", "ctrl+shift");
    // No longer a shortcut: Cmd+Left goes to the program as the encoder has it,
    // which is not at all without the keyboard protocol.
    tap(&app, code::LEFT, LEFT, LEFT, "cmd");
    tap(&app, code::Z, "z", "z", "");
    app.wait("^readyhiz$");
}

#[test]
fn keys_named_on_the_socket_go_through_the_shortcuts() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    app.ok(&Request::Key {
        chords: vec!["cmd+left".into(), "ctrl+c".into(), "a".into()],
    });
    app.wait(r"^ready\^A\^Ca$");
    let unknown = app.ask(&Request::Action { name: "fly".into() });
    assert!(!unknown.ok && unknown.output.contains("fly"), "{unknown:?}");
}

#[test]
fn option_can_be_alt() {
    let app = App::start(Some("[keys]\noption_as_alt = \"both\"\n"), &SHOWN);
    app.wait("ready");
    // As the keyboard has it: Option+G types ©, which winit takes back for Alt.
    tap(&app, code::G, "©", "g", "alt");
    // With Shift too: Alt with the shifted character.
    tap(&app, 18, "⁄", "!", "shift+alt");
    app.wait(r"^ready\^\[g\^\[!$");
}

/// A mouse request at a half of a cell.
fn mouse(button: &str, kind: &str, row: usize, col: usize, side: &str) -> Request {
    Request::Mouse {
        button: button.into(),
        kind: kind.into(),
        col,
        row,
        mods: String::new(),
        side: side.into(),
    }
}

#[test]
fn a_drag_shows_as_a_selection() {
    let app = App::start(None, &["/bin/sh", "-c", "printf 'hello world'; sleep 30"]);
    app.wait("hello world");
    app.ok(&mouse("left", "press", 0, 0, "left"));
    app.ok(&mouse("left", "motion", 0, 4, "right"));
    app.ok(&mouse("left", "release", 0, 4, "right"));
    let shot = app.folder.join("selected.png");
    app.ok(&Request::Png {
        path: shot.to_str().unwrap().into(),
    });
    // The same screen with its first five cells selected.
    let config = Config::default();
    let mut screen = replay_snapshot(
        b"hello world",
        120,
        36,
        config.scrollback.lines,
        &Palette::from_config(&config.colors),
        config.cursor,
    );
    for cell in &mut screen.cells[..5] {
        cell.flags |= CellFlags::SELECTED;
    }
    let unfocused = View {
        cursor_shown: true,
        focused: false,
    };
    let expected = renderer(&config).image(&screen, unfocused).unwrap();
    let expected_file = app.folder.join("expected.png");
    write_png(&expected, &expected_file).unwrap();
    assert!(
        std::fs::read(&shot).unwrap() == std::fs::read(&expected_file).unwrap(),
        "the selection is not what the window shows"
    );
}

#[test]
fn clicks_reach_a_program_that_asked() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[?1000h\033[?1006h'; stty raw -echo; printf ready; exec cat -v",
        ],
    );
    app.wait("ready");
    app.ok(&mouse("left", "press", 2, 3, ""));
    app.ok(&mouse("left", "release", 2, 3, ""));
    app.wait(r"^ready\^\[\[<0;4;3M\^\[\[<0;4;3m$");
}

#[test]
fn the_wheel_goes_into_history() {
    let app = App::start(None, &["/bin/sh", "-c", "seq 1 200; sleep 30"]);
    app.wait("^200$");
    for _ in 0..3 {
        app.ok(&Request::Wheel {
            lines: 3,
            col: 0,
            row: 0,
            mods: String::new(),
        });
    }
    app.wait_for_window(|window| window["scrolled_back"] == 9);
}

/// What the app's pasteboard holds, as the socket reads it.
fn clipboard(app: &App) -> String {
    app.ok(&Request::Clipboard { set: None })
}

/// Waits until the app's pasteboard holds `text`.
fn wait_for_clipboard(app: &App, text: &str) {
    let deadline = Instant::now() + PATIENCE;
    while clipboard(app) != text {
        assert!(
            Instant::now() < deadline,
            "the pasteboard holds {:?}",
            clipboard(app)
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Selects the first five cells with the mouse.
fn drag_over_hello(app: &App) {
    app.ok(&mouse("left", "press", 0, 0, "left"));
    app.ok(&mouse("left", "motion", 0, 4, "right"));
    app.ok(&mouse("left", "release", 0, 4, "right"));
}

#[test]
fn a_selection_is_copied_when_the_button_is_released() {
    let hello = ["/bin/sh", "-c", "printf 'hello world'; sleep 30"];
    let app = App::start(None, &hello);
    app.wait("hello world");
    drag_over_hello(&app);
    wait_for_clipboard(&app, "hello");

    // Without copy on select, Cmd+C copies.
    let app = App::start(Some("[mouse]\ncopy_on_select = false\n"), &hello);
    app.wait("hello world");
    drag_over_hello(&app);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(clipboard(&app), "");
    app.ok(&Request::Key {
        chords: vec!["cmd+c".into()],
    });
    wait_for_clipboard(&app, "hello");
}

#[test]
fn copying_nothing_leaves_the_clipboard() {
    let app = App::start(None, &["/bin/sh", "-c", "printf 'hello world'; sleep 30"]);
    app.wait("hello world");
    app.ok(&Request::Clipboard {
        set: Some("kept".into()),
    });
    app.ok(&Request::Key {
        chords: vec!["cmd+c".into()],
    });
    thread::sleep(Duration::from_millis(200));
    assert_eq!(clipboard(&app), "kept");
}

/// A program that shows each byte it is sent, line feeds as `$`.
const SHOWN_LINES: [&str; 3] = [
    "/bin/sh",
    "-c",
    "stty raw -echo; printf ready; exec cat -vet",
];

#[test]
fn paste_brackets_when_asked_and_turns_newlines_otherwise() {
    let app = App::start(None, &SHOWN_LINES);
    app.wait("ready");
    app.ok(&Request::Clipboard {
        set: Some("a\nb".into()),
    });
    app.ok(&Request::Key {
        chords: vec!["cmd+v".into()],
    });
    app.wait(r"^readya\^Mb$");

    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[?2004h'; stty raw -echo; printf ready; exec cat -vet",
        ],
    );
    app.wait("ready");
    app.ok(&Request::Clipboard {
        set: Some("a\nb".into()),
    });
    app.ok(&Request::Key {
        chords: vec!["cmd+v".into()],
    });
    // Raw, a line feed goes down without going back to the left.
    app.wait(r"^ready\^\[\[200~a\$\n +b\^\[\[201~$");
}

#[test]
fn pasted_text_cannot_end_the_paste() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[?2004h'; stty raw -echo; printf ready; exec cat -v",
        ],
    );
    app.wait("ready");
    app.ok(&Request::Clipboard {
        set: Some("x\u{1b}[201~y\u{1b}z".into()),
    });
    app.ok(&Request::Key {
        chords: vec!["cmd+v".into()],
    });
    // One end of the paste, at its end, and no escape in the text.
    app.wait(r"^ready\^\[\[200~x\[201~yz\^\[\[201~$");
}

#[test]
fn a_large_paste_arrives_whole() {
    // The program stays after it has counted: the app ends with its program. No echo:
    // under a megabyte of input the terminal driver drops some of its echo, which is
    // not what is counted here.
    let app = App::start(
        None,
        &["/bin/sh", "-c", "stty -echo; printf ready; wc -c; sleep 30"],
    );
    app.wait("ready");
    let line = format!("{}\n", "0123456789".repeat(6));
    let text = line.repeat((1 << 20) / line.len());
    app.ok(&Request::Paste { text: text.clone() });
    // The end of what is typed: Ctrl+D at the start of a line.
    app.ok(&Request::Send {
        text: "\u{4}".into(),
    });
    app.wait(&format!(r"\s{}$", text.len()));
}

#[test]
fn a_program_sets_the_clipboard_only_in_the_window_the_user_is_in() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"read line; printf '\033]52;c;aGVsbG8=\a'; read line; printf '\033]52;c;d29ybGQ=\a'; read line; printf '\033]52;c;?\a'; stty raw -echo; printf asked; exec cat -v",
        ],
    );
    app.ok(&Request::Focus { focused: true });
    app.ok(&Request::Send { text: "\n".into() });
    wait_for_clipboard(&app, "hello");
    // Not the window the user is in: the program's wish is dropped.
    app.ok(&Request::Focus { focused: false });
    app.ok(&Request::Send { text: "\n".into() });
    thread::sleep(Duration::from_millis(300));
    assert_eq!(clipboard(&app), "hello");
    // Asking what is on the clipboard is answered with nothing.
    app.ok(&Request::Focus { focused: true });
    app.ok(&Request::Send { text: "\n".into() });
    app.wait("asked");
    thread::sleep(Duration::from_millis(300));
    let screen = app.ok(&Request::Text { history: false });
    assert!(!screen.contains("52;"), "{screen}");
    assert_eq!(clipboard(&app), "hello");
}

#[test]
fn the_page_keys_scroll_and_typing_returns() {
    let app = App::start(
        None,
        &["/bin/sh", "-c", "seq 1 200; stty raw -echo; exec cat -v"],
    );
    app.wait("^200$");
    app.ok(&Request::Key {
        chords: vec!["shift+pageup".into()],
    });
    let rows = number(&app.window()["rows"]);
    app.wait_for_window(|window| window["scrolled_back"] == rows);
    app.ok(&Request::Key {
        chords: vec!["a".into()],
    });
    app.wait_for_window(|window| window["scrolled_back"] == 0);
}

#[test]
fn clear_leaves_the_prompt() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            "seq 1 100; printf 'prompt> '; stty raw -echo; exec cat -v",
        ],
    );
    // The screen's text leaves out the spaces at the end of a row.
    app.wait("^prompt>$");
    app.ok(&Request::Key {
        chords: vec!["cmd+k".into()],
    });
    let history = app.ok(&Request::Text { history: true });
    assert!(history.starts_with("prompt>\n"), "{history}");
    // Nothing went to the program, which would show it.
    thread::sleep(Duration::from_millis(200));
    let screen = app.ok(&Request::Text { history: false });
    assert!(screen.starts_with("prompt>\n"), "{screen}");
}

#[test]
fn zoom_changes_the_cell_and_the_grid_not_the_window() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            "trap 'stty size' WINCH; echo ready; while :; do sleep 0.05; done",
        ],
    );
    app.wait("^ready$");
    let before = app.window();
    app.ok(&Request::Key {
        chords: vec!["cmd+=".into()],
    });
    let bigger = app.wait_for_window(|window| window["font_size"] == 15.0);
    assert!(number(&bigger["cell_height"]) > number(&before["cell_height"]));
    assert!(number(&bigger["cols"]) < number(&before["cols"]));
    assert!(number(&bigger["rows"]) < number(&before["rows"]));
    assert_eq!(
        (&bigger["width"], &bigger["height"]),
        (&before["width"], &before["height"])
    );
    app.wait(&format!("^{} {}$", bigger["rows"], bigger["cols"]));

    app.ok(&Request::Key {
        chords: vec!["cmd+0".into()],
    });
    let back = app.wait_for_window(|window| window["font_size"] == 14.0);
    for what in [
        "cell_width",
        "cell_height",
        "cols",
        "rows",
        "width",
        "height",
    ] {
        assert_eq!(back[what], before[what], "{what}");
    }
    app.ok(&Request::Key {
        chords: vec!["cmd+minus".into(); 300],
    });
    app.wait_for_window(|window| window["font_size"] == 6.0);
}

#[test]
fn focus_is_told_to_a_program_that_asked_and_shown_in_the_cursor() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[?1004hready'; stty raw -echo; exec cat -v",
        ],
    );
    app.wait("ready");
    let config = Config::default();
    let picture = |focused: bool, screen: &str| {
        let shot = app.folder.join(format!("focus-{focused}.png"));
        app.ok(&Request::Png {
            path: shot.to_str().unwrap().into(),
        });
        let replayed = replay_snapshot(
            screen.as_bytes(),
            120,
            36,
            config.scrollback.lines,
            &Palette::from_config(&config.colors),
            config.cursor,
        );
        let view = View {
            cursor_shown: true,
            focused,
        };
        let expected = renderer(&config).image(&replayed, view).unwrap();
        let expected_file = app.folder.join(format!("expected-{focused}.png"));
        write_png(&expected, &expected_file).unwrap();
        std::fs::read(&shot).unwrap() == std::fs::read(&expected_file).unwrap()
    };
    app.ok(&Request::Focus { focused: true });
    app.wait(r"^ready\^\[\[I$");
    assert!(picture(true, "ready^[[I"), "the cursor is not full");
    app.ok(&Request::Focus { focused: false });
    app.wait(r"^ready\^\[\[I\^\[\[O$");
    assert!(picture(false, "ready^[[I^[[O"), "the cursor is not hollow");
}

#[test]
fn a_blinking_cursor_blinks_and_an_idle_window_draws_nothing() {
    for (blink, fewest, most) in [(true, 2, 5), (false, 0, 0)] {
        let config = format!("[cursor]\nblink = {blink}\n");
        let app = App::start(Some(&config), &["/bin/sh", "-c", "printf ready; sleep 30"]);
        app.wait("ready");
        app.ok(&Request::Focus { focused: true });
        // The frame for the focus is drawn first.
        thread::sleep(Duration::from_millis(100));
        let first = number(&app.window()["frames"]);
        thread::sleep(Duration::from_secs(2));
        let frames = number(&app.window()["frames"]) - first;
        assert!(
            (fewest..=most).contains(&frames),
            "blink = {blink}: {frames} frames in 2 s"
        );
    }
}

#[test]
fn a_hidden_window_does_not_go_full_screen() {
    let app = App::start(None, &["/bin/sh", "-c", "printf ready; sleep 30"]);
    app.wait("ready");
    // Full screen would show the window.
    app.ok(&Request::Action {
        name: "toggle_full_screen".into(),
    });
    let after = app.window();
    assert_eq!(
        (&after["fullscreen"], &after["visible"]),
        (&false.into(), &false.into())
    );
}

/// The middle value, and the largest.
fn median_and_worst(mut times: Vec<f64>) -> (f64, f64) {
    times.sort_by(f64::total_cmp);
    let middle = times.len() / 2;
    let median = if times.len() % 2 == 0 {
        (times[middle - 1] + times[middle]) / 2.0
    } else {
        times[middle]
    };
    (median, times[times.len() - 1])
}

#[test]
#[ignore = "a measurement: cargo test --release --all-features --test app -- --ignored --nocapture in_time"]
fn the_first_frame_comes_in_time() {
    let mut times = Vec::new();
    for _ in 0..10 {
        let app = App::start_with(
            None,
            &[("TERMY_TRACE_STARTUP", "1")],
            &["/bin/sh", "-c", "sleep 30"],
        );
        let said = app.wait_for_stderr("] first frame");
        let line = said
            .lines()
            .find(|line| line.ends_with("] first frame"))
            .unwrap();
        let ms: f64 = line
            .trim_start_matches('[')
            .split(" ms]")
            .next()
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        times.push(ms);
    }
    perf::report("Startup from main", &times);
    let (median, worst) = median_and_worst(times);
    eprintln!("first frame after main: median {median:.1} ms, worst {worst:.1} ms, over 10 starts");
    assert!(median <= 150.0, "the first frame came after {median:.1} ms");
}

#[test]
#[ignore = "a measurement: cargo test --release --all-features --test app -- --ignored --nocapture in_time"]
fn a_key_is_on_screen_in_time() {
    let app = App::start_with(
        None,
        &[("TERMY_TRACE_KEYS", "1")],
        &["/bin/sh", "-c", "printf ready; exec cat"],
    );
    app.wait("ready");
    for key in 1..=200 {
        tap(&app, code::A, "a", "a", "");
        // Synchronize with the actual submission even on a busy runner.
        let start = Instant::now();
        while app
            .stderr()
            .lines()
            .filter(|line| line.starts_with("[key] "))
            .count()
            < key
        {
            assert!(start.elapsed() < PATIENCE, "no frame for key {key}");
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(15).saturating_sub(start.elapsed()));
    }
    let deadline = Instant::now() + PATIENCE;
    let lines = loop {
        let said = app.stderr();
        let lines: Vec<String> = said
            .lines()
            .filter(|line| line.starts_with("[key] "))
            .map(str::to_owned)
            .collect();
        if lines.len() >= 200 || Instant::now() >= deadline {
            break lines;
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(lines.len(), 200, "keys traced: {}", lines.len());
    // `[key] 1.234 ms, 0.012 ms waiting for a drawable`
    let number = |text: &str| text.trim().parse::<f64>().unwrap();
    let (mut totals, mut waits) = (Vec::new(), Vec::new());
    for line in &lines {
        let rest = line.trim_start_matches("[key] ");
        let (total, rest) = rest.split_once(" ms, ").unwrap();
        let (wait, _) = rest.split_once(" ms").unwrap();
        totals.push(number(total));
        waits.push(number(wait));
    }
    perf::report("Key to submission", &totals);
    let (median, worst) = median_and_worst(totals);
    let (wait_median, wait_worst) = median_and_worst(waits);
    eprintln!(
        "key to frame on screen: median {median:.2} ms, worst {worst:.2} ms; waiting for a \
         drawable: median {wait_median:.2} ms, worst {wait_worst:.2} ms; over 200 keys"
    );
    assert!(median <= 5.0, "a key took {median:.2} ms to be shown");
}

#[test]
#[ignore = "shows a window for a moment: cargo test --all-features --test app -- --ignored --nocapture the_window_shows"]
fn the_window_shows_what_is_drawn() {
    let app = App::start_as(
        "--inactive",
        None,
        &[],
        &[
            "/bin/sh",
            "-c",
            r#"printf "hello \033[41m red \033[0m"; sleep 30"#,
        ],
    );
    app.wait("hello");
    app.wait_for_window(|window| number(&window["frames"]) >= 1);
    // A moment for the window server to show the last frame.
    thread::sleep(Duration::from_millis(300));
    let (shot, drawn) = (app.folder.join("shot.png"), app.folder.join("drawn.png"));
    app.ok(&Request::Shot {
        path: shot.to_str().unwrap().into(),
    });
    app.ok(&Request::Png {
        path: drawn.to_str().unwrap().into(),
    });
    let (shot, drawn) = (read_png(&shot).unwrap(), read_png(&drawn).unwrap());
    // The window is its title bar and, under it, the frame.
    assert_eq!(
        shot.width, drawn.width,
        "the window is not as wide as the frame"
    );
    let title = shot.height - drawn.height;
    assert!((1..80).contains(&title), "a title bar of {title} pixels");
    let (width, height) = (drawn.width as usize, drawn.height as usize);
    let mut off = 0;
    for y in 0..height {
        for x in 0..width {
            let at = (y * width + x) * 4;
            let seen = ((y + title as usize) * width + x) * 4;
            let far = (0..3).any(|part| drawn.bgra[at + part].abs_diff(shot.bgra[seen + part]) > 8);
            off += usize::from(far);
        }
    }
    assert!(
        off * 1000 < width * height,
        "the window does not show the frame: {off} of {} pixels differ",
        width * height
    );
}

#[test]
fn new_tabs_join_the_window_and_new_windows_stand_alone() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.act("new_tab");
    let tabs = app.tabs();
    assert_eq!(windows(&tabs), [vec![1, 2, 3]], "{tabs}");
    let third = listed(&tabs).into_iter().find(|tab| tab.tab == 3).unwrap();
    assert!(third.current && third.selected, "{tabs}");
    app.wait(PROMPT);
    app.ok(&Request::Send {
        text: "echo tab-three\n".into(),
    });
    app.wait("tab-three");
    app.ok(&Request::Select { tab: 1 });
    assert_eq!(app.current(), 1);
    let text = app.ok(&Request::Text { history: true });
    assert!(!text.contains("tab-three"), "{text}");
    app.act("new_window");
    let tabs = app.tabs();
    assert_eq!(windows(&tabs), [vec![1, 2, 3], vec![4]], "{tabs}");
    assert_eq!(app.current(), 4);
}

#[test]
fn tabs_are_chosen_by_next_previous_and_number() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.act("new_tab");
    assert_eq!(app.current(), 3);
    for (action, current) in [
        ("previous_tab", 2),
        ("next_tab", 3),
        ("next_tab", 1),
        ("previous_tab", 3),
        ("go_to_tab_1", 1),
        ("go_to_tab_3", 3),
        ("go_to_tab_9", 3),
    ] {
        app.act(action);
        assert_eq!(app.current(), current, "after {action}");
        let tabs = app.tabs();
        let shown = listed(&tabs).into_iter().find(|tab| tab.selected).unwrap();
        assert_eq!(shown.tab, current, "{tabs}");
    }
}

#[test]
fn closing_tabs_in_any_order_leaves_the_shown_one_current() {
    // The first tab's program ends when the test says so.
    let mut app = App::start(
        Some(SHELL),
        &[
            "/bin/sh",
            "-c",
            "while [ ! -e trigger ]; do sleep 0.05; done",
        ],
    );
    app.act("new_tab");
    app.act("new_tab");
    app.act("new_window");
    assert_eq!(windows(&app.tabs()), [vec![1, 2, 3], vec![4]]);

    // The tab the user is in, in the middle.
    app.ok(&Request::Select { tab: 2 });
    app.act("close_tab");
    let tabs = app.tabs();
    assert_eq!(windows(&tabs), [vec![1, 3], vec![4]], "{tabs}");
    let current = app.current();
    let shown = listed(&tabs)
        .into_iter()
        .find(|tab| tab.window == listed(&tabs)[0].window && tab.selected)
        .unwrap();
    assert_eq!(current, shown.tab, "{tabs}");

    // A tab in the background whose program ends.
    app.ok(&Request::Select { tab: 3 });
    std::fs::write(app.folder.join("trigger"), "").unwrap();
    let deadline = Instant::now() + PATIENCE;
    while windows(&app.tabs()) != [vec![3], vec![4]] {
        assert!(Instant::now() < deadline, "{}", app.tabs());
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(app.current(), 3);

    // The last tab of a window.
    app.ok(&Request::Select { tab: 4 });
    app.act("close_tab");
    assert_eq!(windows(&app.tabs()), [vec![3]]);
    assert_eq!(app.current(), 3);

    // The last of all.
    let _ = app.ask(&Request::Action {
        name: "close_tab".into(),
    });
    let status = app.ended_within(PATIENCE).expect("the app ended");
    assert_eq!(status.code(), Some(0));
    assert!(!app.stderr().contains("termy:"), "{}", app.stderr());
}

#[test]
fn a_new_tab_starts_where_the_config_says() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    let home = app.folder.file_name().unwrap().to_str().unwrap().to_owned();
    app.act("new_tab");
    app.wait(PROMPT);
    app.ok(&Request::Send {
        text: "pwd\n".into(),
    });
    app.wait(&format!("{home}\\n"));

    let current = format!("{SHELL}new_tab_directory = \"current\"\n");
    let app = App::start(
        Some(&current),
        &["/bin/sh", "-c", "mkdir -p sub && cd sub && exec /bin/sh"],
    );
    let home = app.folder.file_name().unwrap().to_str().unwrap().to_owned();
    app.wait(PROMPT);
    app.act("new_tab");
    app.wait(PROMPT);
    app.ok(&Request::Send {
        text: "pwd\n".into(),
    });
    app.wait(&format!("{home}/sub\\n"));
}

#[test]
fn a_new_tabs_program_gets_nothing_of_the_app() {
    // Check the actual descriptors after listdir closes its directory.
    // A second child of this parallel test harness may inherit unrelated
    // temporary pipes, so it cannot serve as the expected descriptor set.
    let list = r#"/usr/bin/python3 -I -c 'import os; print(*sorted(int(x) for x in os.listdir("/dev/fd") if os.path.exists("/dev/fd/"+x)))'"#;
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.wait(PROMPT);
    app.ok(&Request::Send {
        text: format!("{list}; echo E''ND\n"),
    });
    let screen = app.wait("(?m)^([0-9]+ )*[0-9]+\nEND$");
    assert_eq!(
        screen
            .lines()
            .rev()
            .skip_while(|line| *line != "END")
            .nth(1),
        Some("0 1 2")
    );
}

#[test]
fn the_window_menu_is_there() {
    let app = App::start(None, &["/bin/sh", "-c", "sleep 30"]);
    let window = app.window();
    let menus: Vec<&str> = window["menus"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item.as_str().unwrap())
        .collect();
    assert!(menus.contains(&"Window: Minimize ⌘M"), "{menus:?}");
    assert!(menus.contains(&"Window: Rename Tab… ⌘⇧R"), "{menus:?}");
}

#[test]
fn a_window_is_never_smaller_than_twenty_by_five() {
    let app = App::start(None, &["/bin/sh", "-c", "sleep 30"]);
    app.ok(&Request::Resize { cols: 5, rows: 2 });
    let window = app.wait_for_window(|window| number(&window["cols"]) == 20);
    assert_eq!(number(&window["rows"]), 5);
}

#[test]
#[ignore = "shows a window for a moment: cargo test --all-features --test app -- --ignored --nocapture the_tabs_show"]
fn the_tabs_show_in_one_window() {
    let app = App::start_as("--inactive", Some(SHELL), &[], &["/bin/sh"]);
    app.wait(PROMPT);
    let bars = |app: &App| {
        let (shot, drawn) = (app.folder.join("shot.png"), app.folder.join("drawn.png"));
        thread::sleep(Duration::from_millis(400));
        app.ok(&Request::Shot {
            path: shot.to_str().unwrap().into(),
        });
        app.ok(&Request::Png {
            path: drawn.to_str().unwrap().into(),
        });
        let (shot, drawn) = (read_png(&shot).unwrap(), read_png(&drawn).unwrap());
        shot.height - drawn.height
    };
    let alone = bars(&app);
    app.act("new_tab");
    app.act("new_tab");
    app.wait(PROMPT);
    let tabbed = bars(&app);
    assert!(
        tabbed > alone + 10,
        "the bars over the frame: {alone} alone, {tabbed} with tabs"
    );
}

#[test]
#[ignore = "a measurement, in release: cargo test --release --all-features --test app -- --ignored --nocapture in_time"]
fn a_new_tab_is_drawn_in_time() {
    let app = App::start_with(Some(SHELL), &[("TERMY_TRACE_STARTUP", "1")], &["/bin/sh"]);
    app.wait(PROMPT);
    for _ in 0..10 {
        app.act("new_tab");
    }
    let said = app.wait_for_stderr("[new tab 11]");
    let mut times: Vec<f64> = said
        .lines()
        .filter(|line| line.starts_with("[new tab "))
        .map(|line| {
            let ms = line
                .split("] ")
                .nth(1)
                .unwrap()
                .split(" ms")
                .next()
                .unwrap();
            ms.trim().parse().unwrap()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    assert_eq!(times.len(), 10, "{said}");
    perf::report("New tab first frame", &times);
    let median = (times[4] + times[5]) / 2.0;
    eprintln!(
        "new tab to its first frame: median {median:.1} ms, worst {:.1} ms",
        times[9]
    );
    assert!(median < 50.0, "median {median:.1} ms");
}

/// Saves the app's config file, as an editor would in place.
fn save(app: &App, text: &str) {
    std::fs::write(&app.config, text).unwrap();
}

fn picture(app: &App, name: &str) -> termy::render::Image {
    let path = app.folder.join(name);
    app.ok(&Request::Png {
        path: path.to_str().unwrap().into(),
    });
    read_png(&path).unwrap()
}

#[test]
fn a_saved_config_applies_to_every_tab() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.wait(PROMPT);
    let before = app.window();
    save(
        &app,
        &format!("{SHELL}[colors]\nbackground = \"#203040\"\n[font]\nsize = 18.0\n"),
    );
    for tab in [2, 1] {
        app.ok(&Request::Select { tab });
        let window = app.wait_for_window(|window| window["background"] == "#203040");
        assert!(
            number(&window["cell_height"]) > number(&before["cell_height"]),
            "{window}"
        );
        let image = picture(&app, &format!("tab-{tab}.png"));
        assert_eq!(pixel(&image, 0, 0), [0x20, 0x30, 0x40]);
    }
}

#[test]
fn a_broken_config_shows_where_and_keeps_the_last_good_one() {
    let app = App::start(None, &["/bin/sh", "-c", "printf ready; sleep 30"]);
    app.wait("ready");
    let before = app.window();
    save(&app, "[colors]\nbackground = \"red\"\n");
    let window = app.wait_for_window(|window| window["message"].is_string());
    let message = window["message"].as_str().unwrap();
    assert!(
        message.contains("config.toml") && message.contains("line 2"),
        "{message}"
    );
    assert!(
        message.ends_with("(the config before it is in use)"),
        "{message}"
    );
    assert_eq!(number(&window["rows"]), number(&before["rows"]) - 1);
    assert_eq!(window["background"], before["background"]);
    // The row under the grid is the message's, on the theme's yellow.
    let image = picture(&app, "message.png");
    let scale = window["scale"].as_f64().unwrap();
    let (cell_width, cell_height) = (
        number(&window["cell_width"]),
        number(&window["cell_height"]),
    );
    let x = (12.0 * scale).round() as u64 + cell_width / 2;
    let y = (10.0 * scale).round() as u64 + number(&window["rows"]) * cell_height + cell_height / 2;
    assert_eq!(pixel(&image, x, y), [0xe0, 0xc0, 0x71]);
    save(&app, "[colors]\nbackground = \"#0f1112\"\n");
    let window = app.wait_for_window(|window| window["message"].is_null());
    assert_eq!(number(&window["rows"]), number(&before["rows"]));
}

#[test]
fn a_mistake_found_at_start_is_shown_until_fixed() {
    let config = "[keys.bindings]\n\"cmd+t\" = \"new_tab\"\n\"Command+T\" = \"new_tab\"\n";
    let app = App::start(Some(config), &["/bin/sh", "-c", "printf ready; sleep 30"]);
    app.wait("ready");
    let window = app.window();
    let message = window["message"].as_str().expect("a message");
    assert!(
        message.ends_with("(the default shortcuts are in use)"),
        "{message}"
    );
    save(&app, "[keys.bindings]\n\"cmd+t\" = \"new_tab\"\n");
    app.wait_for_window(|window| window["message"].is_null());
}

#[test]
fn a_missing_font_is_said_in_the_window() {
    let app = App::start(None, &["/bin/sh", "-c", "printf ready; sleep 30"]);
    app.wait("ready");
    save(&app, "[font]\nfamily = \"No Such Font\"\n");
    let window = app.wait_for_window(|window| window["message"].is_string());
    let message = window["message"].as_str().unwrap();
    assert!(message.contains("No Such Font"), "{message}");
    let image = picture(&app, "fallback.png");
    let background = [0x0f, 0x11, 0x12];
    let drawn = (0..image.height as u64)
        .flat_map(|y| (0..image.width as u64).map(move |x| (x, y)))
        .any(|(x, y)| pixel(&image, x, y) != background);
    assert!(drawn, "nothing was drawn");
}

#[test]
fn shortcuts_and_option_change_on_save() {
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    save(
        &app,
        "[colors]\nbackground = \"#203040\"\n[keys]\noption_as_alt = \"both\"\n\
         [keys.bindings]\n\"ctrl+shift+x\" = { send = \"hi\" }\n",
    );
    app.wait_for_window(|window| window["background"] == "#203040");
    tap(&app, code::X, "\u{18}", "X", "ctrl+shift");
    tap(&app, code::G, "©", "g", "alt");
    app.wait(r"^readyhi\^\[g$");
}

#[test]
fn new_tabs_take_the_saved_shell() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.wait(PROMPT);
    save(
        &app,
        "[colors]\nbackground = \"#203040\"\n[shell]\nprogram = \"/bin/sh\"\n\
         args = [\"-c\", \"echo saved-shell; exec sleep 30\"]\n",
    );
    app.wait_for_window(|window| window["background"] == "#203040");
    app.act("new_tab");
    app.wait("saved-shell");
    app.ok(&Request::Select { tab: 1 });
    let text = app.ok(&Request::Text { history: true });
    assert!(!text.contains("saved-shell"), "{text}");
}

#[test]
fn a_background_tab_that_rings_is_marked_until_chosen() {
    let app = App::start(
        Some(SHELL),
        &[
            "/bin/sh",
            "-c",
            r"printf ready; read line; printf '\a'; sleep 30",
        ],
    );
    app.wait("ready");
    // No tab of a hidden app has the keyboard until it is said to.
    app.ok(&Request::Send {
        text: "go\n".into(),
    });
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
    let (title, _, badge) = tab_of(&app, 1);
    assert!(title.starts_with("● "), "{title}");
    assert_eq!(badge, "1");
    app.ok(&Request::Focus { focused: true });
    let (title, marked, badge) = tab_of(&app, 1);
    assert!(!marked && !title.starts_with('●'), "{title}");
    assert!(badge.is_null(), "{badge}");
    // A tab that has the keyboard and rings is not marked.
    app.act("new_tab");
    app.ok(&Request::Focus { focused: true });
    app.wait(PROMPT);
    app.ok(&Request::Send {
        text: "printf '\\a'; echo rang\n".into(),
    });
    app.wait("(?m)^rang$");
    assert!(!tab_of(&app, 2).1);
}

#[test]
fn status_reports_mark_when_blocked_done_or_failed() {
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf ready; read a; printf '\033]7501;state=working\033\\working '; read b; printf '\033]7501;state=done\033\\'; sleep 30",
        ],
    );
    app.wait("ready");
    app.ok(&Request::Send { text: "a\n".into() });
    app.wait("working");
    assert!(!tab_of(&app, 1).1, "marked while working");
    app.ok(&Request::Send { text: "b\n".into() });
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
}

#[test]
fn next_attention_cycles_marked_tabs_and_skips_quiet_ones() {
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.act("new_tab");
    for tab in [1, 3] {
        app.ok(&Request::Select { tab });
        app.wait(PROMPT);
        app.ok(&Request::Send {
            text: "printf '\\a'\n".into(),
        });
        wait_for_tabs(&app, |a| tab_of(a, tab).1);
    }
    app.ok(&Request::Select { tab: 1 });
    app.act("next_attention");
    assert_eq!(app.current(), 3);
    app.ok(&Request::Focus { focused: true });
    app.act("next_attention");
    assert_eq!(app.current(), 1);
    app.ok(&Request::Focus { focused: true });
    app.act("next_attention");
    assert_eq!(app.current(), 1);
}

#[test]
fn noise_marks_once_and_the_badge_counts_tabs() {
    let ring = r#"i=0; while [ $i -lt 10000 ]; do printf '\a'; i=$((i+1)); done; echo rung"#;
    let app = App::start(Some(SHELL), &["/bin/sh"]);
    app.act("new_tab");
    app.act("new_tab");
    for tab in [1, 2, 3] {
        app.ok(&Request::Select { tab });
        app.wait(PROMPT);
        if tab == 3 {
            app.ok(&Request::Send {
                text: "printf '\\033]0;● mine\\007'\n".into(),
            });
        }
        app.ok(&Request::Send {
            text: format!("{ring}\n"),
        });
        // The window answers while the bells ring.
        let asked = Instant::now();
        app.window();
        assert!(
            asked.elapsed() < Duration::from_secs(1),
            "{:?}",
            asked.elapsed()
        );
    }
    for tab in [1, 2, 3] {
        app.ok(&Request::Select { tab });
        app.wait("(?m)^rung$");
    }
    wait_for_tabs(&app, |app| tab_of(app, 1).2 == "3");
    assert_eq!(tab_of(&app, 3).0, "● ● mine");
    for tab in [1, 2] {
        let (title, marked, _) = tab_of(&app, tab);
        assert!(
            marked && title.starts_with("● ") && !title[4..].starts_with('●'),
            "{title}"
        );
    }
    // A marked tab closed counts no more.
    app.ok(&Request::Select { tab: 2 });
    app.act("close_tab");
    wait_for_tabs(&app, |app| tab_of(app, 1).2 == "2");
    for tab in [1, 3] {
        app.ok(&Request::Select { tab });
        app.ok(&Request::Focus { focused: true });
    }
    wait_for_tabs(&app, |app| tab_of(app, 1).2.is_null());
}

#[test]
fn markers_follow_the_config() {
    let ring = ["/bin/sh", "-c", r"printf '\a'; printf ready; sleep 30"];
    let app = App::start(Some("[attention]\ntab_marker = false\n"), &ring);
    app.wait("ready");
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
    let (title, _, badge) = tab_of(&app, 1);
    assert_eq!((title.as_str(), badge), ("Home", Value::from("1")));
    let app = App::start(Some("[attention]\ndock_badge = false\n"), &ring);
    app.wait("ready");
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
    let (title, _, badge) = tab_of(&app, 1);
    assert!(
        title.starts_with("● ") && badge.is_null(),
        "{title} {badge}"
    );
}

/// The commands the app would have run to open links, one a line.
fn opened(app: &App) -> Vec<String> {
    app.ok(&Request::Opened)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Waits until the app says what it would have run to open links, and gives it.
fn wait_opened(app: &App) -> Vec<String> {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let opened = opened(app);
        if !opened.is_empty() {
            return opened;
        }
        assert!(Instant::now() < deadline, "nothing was opened");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A click with Cmd on a cell of the first row.
fn cmd_click(app: &App, col: usize) {
    for kind in ["press", "release"] {
        app.ok(&Request::Mouse {
            button: "left".into(),
            kind: kind.into(),
            col,
            row: 0,
            mods: "cmd".into(),
            side: String::new(),
        });
    }
}

#[test]
fn cmd_click_opens_what_is_under_the_pointer() {
    let config = "[files]\nopen_command = \"myedit --line {line} {path}\"\n";
    let app = App::start(
        Some(config),
        &[
            "/bin/sh",
            "-c",
            "touch Cargo.toml; printf 'https://example.com/a Cargo.toml:3'; sleep 30",
        ],
    );
    app.wait("Cargo");
    cmd_click(&app, 3);
    assert_eq!(wait_opened(&app), ["/usr/bin/open https://example.com/a"]);
    assert_eq!(app.window()["link"], "https://example.com/a");
    cmd_click(&app, 24);
    let folder = app.folder.canonicalize().unwrap();
    assert_eq!(
        wait_opened(&app),
        [format!("myedit --line 3 {}/Cargo.toml", folder.display())]
    );
    // Without Cmd a click is a click.
    app.ok(&mouse("left", "press", 0, 3, "left"));
    app.ok(&mouse("left", "release", 0, 3, "left"));
    thread::sleep(Duration::from_millis(200));
    assert!(opened(&app).is_empty());

    // A program that takes the mouse hears nothing of a click that opens a link.
    let app = App::start(
        None,
        &[
            "/bin/sh",
            "-c",
            r"printf '\033[?1002h\033[?1006hhttps://example.com/a'; stty raw -echo; exec cat > heard",
        ],
    );
    app.wait("example");
    cmd_click(&app, 3);
    assert_eq!(wait_opened(&app), ["/usr/bin/open https://example.com/a"]);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(std::fs::read(app.folder.join("heard")).unwrap(), b"");
}

#[test]
fn a_link_that_would_run_something_is_shown_in_the_finder() {
    // No zed, whatever this Mac has: files go to `open`.
    let app = App::start_with(
        None,
        &[("TERMY_ZED", "")],
        &[
            "/bin/sh",
            "-c",
            r#"touch run.command; mkdir -p x.app; ln -s x.app notes.md; printf "\033]8;;file://$PWD/run.command\033\\README\033]8;;\033\\ notes.md"; sleep 30"#,
        ],
    );
    app.wait("notes");
    let folder = app.folder.canonicalize().unwrap();
    cmd_click(&app, 2);
    let opened_now = wait_opened(&app);
    assert_eq!(
        opened_now,
        [format!(
            "/usr/bin/open -R {}",
            folder.join("run.command").display()
        )]
    );
    // A harmless name that leads to an app is shown in the Finder too, as the app.
    cmd_click(&app, 9);
    assert_eq!(
        wait_opened(&app),
        [format!(
            "/usr/bin/open -R {}",
            folder.join("x.app").display()
        )]
    );
}

/// A program that turns bracketed paste on and shows what it reads, as `cat -v`.
const PASTED: [&str; 3] = [
    "/bin/sh",
    "-c",
    r"printf '\033[?2004h'; stty raw -echo; printf ready; exec cat -v",
];

/// `text` as a regular expression that matches it and nothing else.
fn literally(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let special = "\\.^$|?*+()[]{}".contains(c);
            special.then_some('\\').into_iter().chain([c])
        })
        .collect()
}

#[test]
fn every_shape_of_the_clipboard_pastes_safely() {
    let app = App::start(None, &PASTED);
    app.wait("ready");
    let board = Pasteboard::named(&app.pasteboard);
    let paste = || {
        app.ok(&Request::Action {
            name: "paste".into(),
        })
    };
    // Nothing there: nothing pasted.
    paste();
    thread::sleep(Duration::from_millis(200));
    assert!(
        app.ok(&Request::Text { history: false })
            .starts_with("ready\n")
    );
    // Files, whatever their names hold.
    let files = ["/tmp/x y.png", "/tmp/it's", "/tmp/a\nb"].map(PathBuf::from);
    assert!(board.set_files(&files));
    paste();
    let mut seen = String::from(r"ready^[[200~/tmp/x\ y.png /tmp/it\'s $'/tmp/a\nb' ^[[201~");
    app.wait(&format!("^{}$", literally(&seen)));
    // A picture alone: an empty paste, for the program to read the clipboard.
    let png = app.folder.join("pixel.png");
    let image = termy::render::Image {
        width: 1,
        height: 1,
        bgra: vec![10, 20, 30, 255],
    };
    write_png(&image, &png).unwrap();
    assert!(board.set_png(&std::fs::read(&png).unwrap()));
    paste();
    seen.push_str("^[[200~^[[201~");
    app.wait(&format!("^{}$", literally(&seen)));
    // Text, as before.
    assert!(board.set_text("words"));
    paste();
    seen.push_str("^[[200~words^[[201~");
    app.wait(&format!("^{}$", literally(&seen)));

    // A picture alone, to a program without bracketed paste: nothing.
    let app = App::start(None, &SHOWN);
    app.wait("ready");
    let board = Pasteboard::named(&app.pasteboard);
    assert!(board.set_png(&std::fs::read(&png).unwrap()));
    app.ok(&Request::Action {
        name: "paste".into(),
    });
    thread::sleep(Duration::from_millis(200));
    assert!(
        app.ok(&Request::Text { history: false })
            .starts_with("ready\n")
    );
}

#[test]
fn dropped_files_are_pasted_once_together() {
    let app = App::start(None, &PASTED);
    app.wait("ready");
    app.ok(&Request::Drop {
        paths: vec!["/tmp/a.png".into(), "/tmp/b c.txt".into(), "/tmp/d".into()],
    });
    let seen = r"ready^[[200~/tmp/a.png /tmp/b\ c.txt /tmp/d ^[[201~";
    app.wait(&format!("^{}$", literally(seen)));
}

#[test]
fn prewarm_hands_over_one_ready_shell_and_replaces_it() {
    let app = App::start(
        Some("[shell]\nprewarm=false\n"),
        &["/bin/sh", "-c", "printf first; exec sleep 60"],
    );
    app.wait("first");
    let record = app.folder.join("shells");
    std::fs::write(
        app.folder.join(".zshrc"),
        "echo $$ >> $HOME/shells\nPROMPT=warm-$$\n",
    )
    .unwrap();
    let pids = || {
        std::fs::read_to_string(&record)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let warm = "[shell]\nprogram='/bin/zsh'\nargs=[]\nprewarm=true\n";
    save(&app, warm);
    for n in 1..=2 {
        let until = Instant::now() + Duration::from_secs(3);
        while pids().len() < n && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(pids().len(), n, "one spare at a time");
        let pid = pids()[n - 1].clone();
        app.act("new_tab");
        app.wait(&format!("warm-{pid}"));
        app.ok(&Request::Send {
            text: "echo ready-now\r".into(),
        });
        app.wait("^ready-now$");
    }
    let until = Instant::now() + Duration::from_secs(3);
    while pids().len() < 3 && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(pids().len(), 3, "the second adoption replenishes its spare");
    save(
        &app,
        "[colors]\nbackground='#112233'\n[shell]\nprogram='/bin/zsh'\nargs=[]\nprewarm=false\n",
    );
    app.wait_for_window(|w| w["background"] == "#112233");
    let before = pids().len();
    app.act("new_tab");
    app.wait("warm-");
    thread::sleep(Duration::from_millis(150));
    assert_eq!(pids().len(), before + 1, "disabled prewarm spawned a shell");
}

#[test]
fn a_configured_command_is_never_run_speculatively() {
    let app = App::start(
        Some(
            "[shell]\nprogram='/bin/sh'\nargs=['-c','touch \"$HOME/ran\"; echo custom; exec sleep 30']\n",
        ),
        &["/bin/sh", "-c", "printf first; exec sleep 30"],
    );
    app.wait("first");
    thread::sleep(Duration::from_millis(150));
    assert!(!app.folder.join("ran").exists());
    app.act("new_tab");
    app.wait("custom");
    assert!(app.folder.join("ran").exists());
}

mod perf;

#[test]
#[ignore = "measures when a prompt is actually present in a new tab"]
fn prompt_latency() {
    let mut medians = Vec::new();
    for warm in [false, true] {
        let app = App::start_with(
            Some("[shell]\nprewarm=false\n"),
            &[("TERMY_TRACE_STARTUP", "1")],
            &["/bin/sh", "-c", "echo first; exec sleep 60"],
        );
        app.wait("first");
        std::fs::write(
            app.folder.join(".zshrc"),
            "/bin/sleep 0.270\nPROMPT='PROMPT_READY> '\n",
        )
        .unwrap();
        save(
            &app,
            &format!(
                "[colors]\nbackground='#102030'\n[shell]\nprogram='/bin/zsh'\nargs=[]\nprewarm={warm}\n"
            ),
        );
        app.wait_for_window(|w| w["background"] == "#102030");
        let mut times = Vec::new();
        for _ in 0..6 {
            if warm {
                thread::sleep(Duration::from_millis(470));
            }
            let start = Instant::now();
            app.act("new_tab");
            while !app
                .ok(&Request::Text { history: false })
                .contains("PROMPT_READY")
            {
                assert!(start.elapsed() < PATIENCE);
                thread::sleep(Duration::from_millis(1));
            }
            times.push(start.elapsed().as_secs_f64() * 1000.);
        }
        let label = if warm {
            "Prewarmed prompt"
        } else {
            "Cold prompt"
        };
        medians.push(perf::report(label, &times));
    }
    assert!(
        medians[1] < medians[0] * 0.6,
        "warm and cold prompt timing {medians:?}"
    );
}

/// The first line identifies the specific key the child has processed. An
/// unrelated redraw from the stream must never acknowledge an input event.
fn streaming_keys(count: usize) -> Vec<f64> {
    let child = r#"
import os, select, tty, time
tty.setraw(0)
ack = tick = 0
end = time.monotonic() + 45
while time.monotonic() < end:
    tick += 1
    body = (b'\x1b[36m' + bytes([65 + tick % 26]) * 90 + b'\x1b[0m\r\n') * 18
    os.write(1, b'\x1b[?2026h\x1b[HACK %05d TICK %08d\r\n' % (ack, tick) + body + b'\x1b[?2026l')
    if select.select([0], [], [], 0.002)[0]:
        if os.read(0, 1) != b'a':
            raise ValueError('unexpected key')
        ack += 1
"#;
    let app = App::start_with(
        None,
        &[("TERMY_TRACE_KEYS", "1")],
        &["/usr/bin/python3", "-I", "-c", child],
    );
    app.wait("ACK 00000");
    let mut timings = Vec::with_capacity(count);
    let mut tick = 0;
    for key in 1..=count {
        let wanted = format!("ACK {key:05} TICK ");
        let start = Instant::now();
        tap(&app, code::A, "a", "a", "");
        loop {
            let window = app.window();
            let submitted = window["submitted_row"].as_str().unwrap_or_default();
            if let Some(rest) = submitted.strip_prefix(&wanted) {
                let next = rest.trim().parse::<usize>().unwrap();
                assert!(next > tick);
                tick = next;
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "no submitted frame for {wanted}, got {submitted:?}"
            );
            thread::sleep(Duration::from_micros(200));
        }
        timings.push(start.elapsed().as_secs_f64() * 1000.);
    }
    assert!(tick > count, "the stream made no progress between keys");
    timings
}

#[test]
fn streaming_output_preserves_each_key_and_its_echo() {
    streaming_keys(10);
}

#[test]
#[ignore = "100 distinct echoes while redrawing eighteen lines at a time"]
fn streaming_key_latency() {
    let times = streaming_keys(100);
    let median = perf::report("Streaming echo incl socket", &times);
    assert!(median < 25., "slow input under load: {median} ms");
    assert!(
        times.iter().filter(|&&t| t > 60.).count() <= 5,
        "streaming p95 exceeded 60 ms"
    );
    assert!(
        times.iter().filter(|&&t| t > 100.).count() <= 1,
        "repeated stalls over 100 ms"
    );
}

fn assistant_frames(turns: usize, check_pixels: bool) -> (Vec<f64>, Vec<f64>) {
    let app = App::start_with(
        None,
        &[("TERMY_TRACE_SCREEN", "1")],
        &[
            "/usr/bin/python3",
            "-I",
            "-c",
            include_str!("fixtures/agent.py"),
        ],
    );
    let submitted = |mark: &str| {
        let start = Instant::now();
        loop {
            let window = app.window();
            let text = window["submitted_screen"]
                .as_str()
                .expect("missing frame capture");
            if text.contains(mark) {
                return text.to_owned();
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "missing frame with {mark}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    };
    submitted("Offline assistant");
    // The child waits for acknowledgment at each step. Verify that the
    // progress, table and code rows actually gain and lose ink. Keep PNG
    // readback out of the separate latency run.
    let blank = check_pixels.then(|| picture(&app, "empty.png"));
    let window = app.window();
    let margin = (window["scale"].as_f64().unwrap()
        * f64::from(Config::default().window.padding[1]))
    .round() as usize;
    let height = number(&window["cell_height"]) as usize;
    let verify = |expected: [bool; 3]| {
        let Some(blank) = &blank else { return };
        let image = picture(&app, "response.png");
        assert_eq!((image.width, image.height), (blank.width, blank.height));
        let stride = image.width as usize * 4;
        let ink = [5, 8, 11].map(|row| {
            let top = (margin + (row - 1) * height) * stride;
            let range = top..top + height * stride;
            image.bgra[range.clone()] != blank.bgra[range]
        });
        assert_eq!(
            ink, expected,
            "unexpected pixels on response rows 5, 8 and 11"
        );
    };
    let mut first = Vec::new();
    let mut stream = Vec::new();
    for n in 1..=turns {
        let question = format!("render {n:02}");
        type_text(&app, &question);
        submitted(&question);
        for (index, mark) in ["Working", "Answer", "Complete"].iter().enumerate() {
            let start = Instant::now();
            if index == 0 {
                tap(&app, code::RETURN, "\r", "\r", "");
            } else {
                app.ok(&Request::Send { text: "+".into() });
            }
            let screen = submitted(&format!("{mark} {n:02}"));
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            verify([true, index >= 1, index == 2]);
            if index == 0 {
                first.push(elapsed);
            } else {
                stream.push(elapsed);
                assert!(screen.contains("日本語") && !screen.contains("Working"));
            }
            if index == 2 {
                assert!(screen.contains(&format!("let result = {};", n * n)));
            }
        }
        app.ok(&Request::Send { text: "+".into() });
        let fresh = submitted(&format!("Offline assistant {n:02}"));
        assert!(!fresh.contains("Complete") && !fresh.contains("日本語"));
        verify([false; 3]);
    }
    (first, stream)
}

#[test]
fn a_message_is_typed_once_and_each_response_reaches_a_frame() {
    assistant_frames(2, true);
}

#[test]
#[ignore = "time assistant input and synchronized updates through Metal submission"]
fn agent_frame_latency() {
    let (first, stream) = assistant_frames(12, false);
    assert!(perf::report("Assistant message to frame", &first) < 100.);
    assert!(perf::report("Assistant streamed frame", &stream) < 100.);
}

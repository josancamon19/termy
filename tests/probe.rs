#![cfg(feature = "control")]

//! The control protocol, its server and the `termy-probe` command line, each driving a
//! real program on a real pseudo-terminal.

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use termy::config::{Config, Rgb};
use termy::control::{
    EventLog, Listener, Request, Response, Server, answer_session, escape_bytes, request, unescape,
};
use termy::pty::{PtySize, SpawnOptions};
use termy::render::font::Fonts;
use termy::render::{Renderer, View, write_png};
use termy::session::palette::Palette;
use termy::session::{EventSink, Session, SessionEvent, SessionOptions, replay_snapshot};

fn socket_path() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "termy-probe-{}-{}.sock",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    std::env::temp_dir().join(name)
}

fn session(script: &str) -> (Session, Receiver<SessionEvent>) {
    let (sender, events) = mpsc::channel();
    (session_for(script, Arc::new(sender)), events)
}

/// Runs `script` in a session that reports to `sink`.
fn session_for(script: &str, sink: Arc<dyn EventSink>) -> Session {
    let options = SessionOptions {
        spawn: SpawnOptions {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            env: Vec::new(),
            unset: Vec::new(),
            size: PtySize {
                cols: 80,
                rows: 24,
                cell_width: 9,
                cell_height: 18,
            },
        },
        scrollback: 1000,
        palette: Palette::from_config(&Config::default().colors),
        cursor: Config::default().cursor,
        capture_raw: 1 << 20,
    };
    Session::spawn(options, sink).unwrap()
}

/// Runs `script` in a session with a server on a socket of its own.
fn serve(script: &str) -> (PathBuf, JoinHandle<()>) {
    let (session, events) = session(script);
    let sock = socket_path();
    let server = Server::bind(&sock, session, events, Config::default(), 1.0).unwrap();
    let handle = std::thread::spawn(move || server.run().unwrap());
    (sock, handle)
}

fn ok(resp: Response) -> String {
    assert!(resp.ok, "{resp:?}");
    resp.output
}

fn wait(sock: &Path, pattern: &str) -> String {
    ok(request(
        sock,
        &Request::Wait {
            pattern: pattern.into(),
            timeout_ms: 5000,
        },
    )
    .unwrap())
}

fn stop(sock: &Path, server: JoinHandle<()>) {
    ok(request(sock, &Request::Kill).unwrap());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !server.is_finished() {
        assert!(
            Instant::now() < deadline,
            "the server did not end when told to"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    server.join().unwrap();
}

fn flat(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn mouse(button: &str, kind: &str, col: usize, row: usize, mods: &str) -> Request {
    Request::Mouse {
        button: button.into(),
        kind: kind.into(),
        col,
        row,
        mods: mods.into(),
        side: String::new(),
    }
}

#[test]
fn send_wait_text_round_trip() {
    let (sock, server) = serve("cat");
    ok(request(
        &sock,
        &Request::Send {
            text: "hello\n".into(),
        },
    )
    .unwrap());
    ok(request(
        &sock,
        &Request::Wait {
            pattern: r"hello\nhello".into(),
            timeout_ms: 5000,
        },
    )
    .unwrap());
    assert!(
        ok(request(&sock, &Request::Text { history: false }).unwrap()).starts_with("hello\nhello")
    );
    assert!(ok(request(&sock, &Request::Raw { clear: true }).unwrap()).contains("hello\\r\\n"));
    assert_eq!(
        ok(request(&sock, &Request::Raw { clear: false }).unwrap()),
        ""
    );
    ok(request(&sock, &Request::Kill).unwrap());
    server.join().unwrap();
    assert!(!sock.exists());
}

#[test]
fn wait_timeout_reports_the_screen() {
    let (sock, server) = serve("printf SCREEN-CONTENT; sleep 5");
    let r = request(
        &sock,
        &Request::Wait {
            pattern: "never-there".into(),
            timeout_ms: 300,
        },
    )
    .unwrap();
    assert!(
        !r.ok && r.output.contains("timeout after 300 ms") && r.output.contains("SCREEN-CONTENT"),
        "{r:?}"
    );
    let bad = request(
        &sock,
        &Request::Wait {
            pattern: "(".into(),
            timeout_ms: 300,
        },
    )
    .unwrap();
    assert!(!bad.ok && bad.output.contains("pattern"));
    stop(&sock, server);
}

#[test]
fn wait_matches_lines_and_returns_the_screen() {
    let (sock, server) = serve("printf 'one\\r\\ntwo\\r\\nthree'; sleep 5");
    // `^` and `$` are the ends of a row, not of the screen.
    let screen = wait(&sock, "^two$");
    assert!(screen.starts_with("one\ntwo\nthree"), "{screen}");
    stop(&sock, server);
}

#[test]
fn wait_gives_up_once_the_program_has_exited() {
    let (sock, server) = serve("printf GONE; exit 3");
    let asked = Instant::now();
    let r = request(
        &sock,
        &Request::Wait {
            pattern: "never-there".into(),
            timeout_ms: 20_000,
        },
    )
    .unwrap();
    assert!(
        !r.ok && r.output.contains("exited") && r.output.contains("GONE"),
        "{r:?}"
    );
    assert!(asked.elapsed() < Duration::from_secs(5));
    // What the program left on the screen can still be waited for.
    wait(&sock, "GONE");
    stop(&sock, server);
}

#[test]
fn keys_follow_the_program_modes() {
    let (sock, server) = serve("stty raw -echo; printf '\\033[>1uREADY'; od -An -c");
    wait(&sock, "READY");
    ok(request(
        &sock,
        &Request::Key {
            chords: vec!["shift+enter".into(), "ctrl+c".into()],
        },
    )
    .unwrap());
    // 16 bytes make od print a full line: ESC[13;2u ESC[99;5u = 7 + 7 = 14, plus two more.
    ok(request(&sock, &Request::Send { text: "zz".into() }).unwrap());
    let text = wait(&sock, r"z\s+z");
    let flat = flat(&text);
    assert!(flat.contains("033[13;2u033[99;5uzz"), "{flat}");
    let err = request(
        &sock,
        &Request::Key {
            chords: vec!["bogus+x".into()],
        },
    )
    .unwrap();
    assert!(!err.ok && err.output.contains("bogus"));
    stop(&sock, server);
}

#[test]
fn keys_are_sent_all_or_not_at_all() {
    let (sock, server) = serve("stty raw -echo; printf READY; od -An -c");
    wait(&sock, "READY");
    // The second chord is no key; a key that sends nothing by itself is refused by name.
    for (chords, needle) in [(["a", "nonsense"], "nonsense"), (["b", "cmd+c"], "cmd+c")] {
        let chords = chords.iter().map(|chord| chord.to_string()).collect();
        let r = request(&sock, &Request::Key { chords }).unwrap();
        assert!(!r.ok && r.output.contains(needle), "{r:?}");
    }
    // What was sent is reported, as it would look in a recording.
    let sent = ok(request(
        &sock,
        &Request::Key {
            chords: vec!["up".into(), "x".into()],
        },
    )
    .unwrap());
    assert_eq!(sent, "\\x1b[Ax");
    ok(request(
        &sock,
        &Request::Send {
            text: "z".repeat(12),
        },
    )
    .unwrap());
    let text = wait(&sock, r"z\s+z");
    let flat = flat(&text);
    // Neither "a" nor "b" arrived.
    assert!(
        flat.contains(&format!("READY033[Ax{}", "z".repeat(12))),
        "{flat}"
    );
    stop(&sock, server);
}

#[test]
fn paste_resize_status_modes_events() {
    let (sock, server) = serve("printf '\\033[?2004h\\033]9;hey\\007READY'; cat");
    wait(&sock, "READY");
    ok(request(
        &sock,
        &Request::Paste {
            text: "pasted".into(),
        },
    )
    .unwrap());
    ok(request(&sock, &Request::Resize { cols: 50, rows: 10 }).unwrap());
    let status: serde_json::Value =
        serde_json::from_str(&ok(request(&sock, &Request::Status).unwrap())).unwrap();
    assert_eq!(
        (
            status["cols"].as_u64(),
            status["rows"].as_u64(),
            status["exited"].as_bool()
        ),
        (Some(50), Some(10), Some(false))
    );
    let modes: serde_json::Value =
        serde_json::from_str(&ok(request(&sock, &Request::Modes).unwrap())).unwrap();
    assert_eq!(modes["bracketed_paste"].as_bool(), Some(true));
    assert!(
        ok(request(&sock, &Request::Events { clear: true }).unwrap())
            .contains("Attention(Some(\"hey\"))")
    );
    assert!(ok(request(&sock, &Request::Raw { clear: false }).unwrap()).contains("pasted"));
    let no_mouse = request(&sock, &mouse("left", "press", 0, 0, "")).unwrap();
    assert!(!no_mouse.ok && no_mouse.output.contains("mouse reporting is off"));
    stop(&sock, server);
}

#[test]
fn resize_answers_with_the_new_size_while_output_floods() {
    // With output being parsed the session resizes a moment after it is asked to.
    let (sock, server) = serve("yes 0123456789");
    wait(&sock, "0123456789");
    for round in 0..40u16 {
        let (cols, rows) = (40 + round, 10 + round % 7);
        let answer = ok(request(&sock, &Request::Resize { cols, rows }).unwrap());
        assert_eq!(answer, format!("{cols}x{rows}"));
    }
    stop(&sock, server);
}

#[test]
fn status_and_modes_say_what_the_session_says() {
    let (sock, server) = serve("printf '\\033[?1h\\033[?1002h\\033[>5uab\\r\\ncd'; sleep 5");
    wait(&sock, "cd");
    let status: serde_json::Value =
        serde_json::from_str(&ok(request(&sock, &Request::Status).unwrap())).unwrap();
    assert!(status["pid"].as_u64().unwrap() > 1);
    assert_eq!(
        (
            status["cols"].as_u64(),
            status["rows"].as_u64(),
            status["cursor_row"].as_u64(),
            status["cursor_col"].as_u64()
        ),
        (Some(80), Some(24), Some(1), Some(2))
    );
    assert!(status["exit_code"].is_null());
    let modes: serde_json::Value =
        serde_json::from_str(&ok(request(&sock, &Request::Modes).unwrap())).unwrap();
    assert_eq!(
        (
            modes["alt_screen"].as_bool(),
            modes["show_cursor"].as_bool(),
            modes["focus_events"].as_bool(),
            modes["keys"]["app_cursor"].as_bool(),
            modes["keys"]["app_keypad"].as_bool(),
            modes["keys"]["kitty"].as_u64(),
        ),
        (
            Some(false),
            Some(true),
            Some(false),
            Some(true),
            Some(false),
            Some(5)
        )
    );
    assert_eq!(
        (
            modes["mouse"]["click"].as_bool(),
            modes["mouse"]["drag"].as_bool(),
            modes["mouse"]["motion"].as_bool(),
            modes["mouse"]["sgr"].as_bool(),
        ),
        (Some(true), Some(true), Some(false), Some(false))
    );
    stop(&sock, server);
}

#[test]
fn status_says_whether_the_program_hid_the_cursor() {
    let (sock, server) = serve("printf 'shown'; sleep 1; printf '\\033[?25lhidden'; sleep 5");
    let visible = |sock: &Path| {
        let status: serde_json::Value =
            serde_json::from_str(&ok(request(sock, &Request::Status).unwrap())).unwrap();
        status["cursor_visible"].as_bool()
    };
    wait(&sock, "shown");
    assert_eq!(visible(&sock), Some(true));
    wait(&sock, "hidden");
    assert_eq!(visible(&sock), Some(false));
    stop(&sock, server);
}

#[test]
fn status_after_exit_and_wait_idle() {
    let (sock, server) = serve("printf bye; exit 4");
    ok(request(
        &sock,
        &Request::WaitIdle {
            quiet_ms: 200,
            timeout_ms: 5000,
        },
    )
    .unwrap());
    let status: serde_json::Value =
        serde_json::from_str(&ok(request(&sock, &Request::Status).unwrap())).unwrap();
    assert_eq!(
        (status["exited"].as_bool(), status["exit_code"].as_i64()),
        (Some(true), Some(4))
    );
    assert!(ok(request(&sock, &Request::Text { history: false }).unwrap()).contains("bye"));
    stop(&sock, server);
}

#[test]
fn wait_idle_wants_quiet_since_it_was_asked() {
    let (sock, server) = serve("printf EARLY; sleep 5");
    wait(&sock, "EARLY");
    // The screen last changed a while ago; that does not count.
    std::thread::sleep(Duration::from_millis(300));
    let asked = Instant::now();
    let screen = ok(request(
        &sock,
        &Request::WaitIdle {
            quiet_ms: 200,
            timeout_ms: 5000,
        },
    )
    .unwrap());
    assert!(asked.elapsed() >= Duration::from_millis(200));
    assert!(screen.starts_with("EARLY"), "{screen}");
    stop(&sock, server);
}

#[test]
fn wait_idle_times_out_while_the_program_keeps_drawing() {
    let (sock, server) = serve("while :; do printf x; sleep 0.05; done");
    let r = request(
        &sock,
        &Request::WaitIdle {
            quiet_ms: 300,
            timeout_ms: 700,
        },
    )
    .unwrap();
    assert!(
        !r.ok && r.output.contains("timeout after 700 ms") && r.output.contains("xx"),
        "{r:?}"
    );
    stop(&sock, server);
}

#[test]
fn text_with_history_includes_what_scrolled_away() {
    let (sock, server) =
        serve("i=0; while [ $i -lt 40 ]; do echo line-$i; i=$((i+1)); done; printf END; sleep 5");
    wait(&sock, "END");
    let screen = ok(request(&sock, &Request::Text { history: false }).unwrap());
    let history = ok(request(&sock, &Request::Text { history: true }).unwrap());
    assert!(
        !screen.contains("line-0\n") && screen.contains("line-39"),
        "{screen}"
    );
    assert!(history.starts_with("line-0\nline-1\n") && history.ends_with("END"));
    stop(&sock, server);
}

#[test]
fn raw_keeps_growing_until_cleared() {
    let (sock, server) = serve("printf one; read x; printf two; sleep 5");
    wait(&sock, "one");
    assert_eq!(
        ok(request(&sock, &Request::Raw { clear: false }).unwrap()),
        "one"
    );
    ok(request(&sock, &Request::Send { text: "\n".into() }).unwrap());
    wait(&sock, "two");
    // The typed newline is echoed by the terminal as CR LF.
    let raw = ok(request(&sock, &Request::Raw { clear: true }).unwrap());
    assert_eq!(raw, "one\\r\\n\ntwo");
    assert_eq!(
        ok(request(&sock, &Request::Raw { clear: false }).unwrap()),
        ""
    );
    stop(&sock, server);
}

#[test]
fn send_hex_sends_bytes_that_are_not_text() {
    let (sock, server) = serve("stty raw -echo; printf READY; od -An -tx1");
    wait(&sock, "READY");
    ok(request(
        &sock,
        &Request::SendHex {
            hex: "ff 00 1b5B41\n0a".into(),
        },
    )
    .unwrap());
    ok(request(
        &sock,
        &Request::Send {
            text: "0123456789".into(),
        },
    )
    .unwrap());
    let text = wait(&sock, r"38\s+39");
    assert!(
        flat(&text).contains("ff001b5b410a30313233343536373839"),
        "{text}"
    );
    for bad in ["f", "zz", "0g", "1b5"] {
        let r = request(&sock, &Request::SendHex { hex: bad.into() }).unwrap();
        assert!(!r.ok && r.output.contains("hex"), "{bad}: {r:?}");
    }
    stop(&sock, server);
}

#[test]
fn mouse_and_focus_follow_the_program_modes() {
    let (sock, server) =
        serve("stty raw -echo; printf '\\033[?1000h\\033[?1006h\\033[?1004hREADY'; od -An -c");
    wait(&sock, "READY");
    // Columns and rows count from 0; the report counts from 1.
    let sent = ok(request(&sock, &mouse("left", "press", 4, 2, "")).unwrap());
    assert_eq!(sent, "\\x1b[<0;5;3M");
    let sent = ok(request(&sock, &Request::Focus { focused: true }).unwrap());
    assert_eq!(sent, "\\x1b[I");
    // 9 + 3 bytes so far; four more fill od's line.
    ok(request(
        &sock,
        &Request::Send {
            text: "zzzz".into(),
        },
    )
    .unwrap());
    let text = wait(&sock, r"z\s+z\s+z\s+z");
    assert!(flat(&text).contains("033[<0;5;3M033[Izzzz"), "{text}");

    let sent = ok(request(&sock, &mouse("wheel-up", "press", 0, 0, "shift+ctrl")).unwrap());
    assert_eq!(sent, "\\x1b[<84;1;1M");
    let sent = ok(request(&sock, &mouse("right", "release", 9, 0, "")).unwrap());
    assert_eq!(sent, "\\x1b[<2;10;1m");
    let sent = ok(request(&sock, &Request::Focus { focused: false }).unwrap());
    assert_eq!(sent, "\\x1b[O");

    for (request_, needle) in [
        (mouse("lefty", "press", 0, 0, ""), "lefty"),
        (mouse("left", "pressed", 0, 0, ""), "pressed"),
        (mouse("left", "press", 0, 0, "hyper"), "hyper"),
        // Only clicks were asked for.
        (mouse("none", "motion", 0, 0, ""), "did not ask"),
    ] {
        let r = request(&sock, &request_).unwrap();
        assert!(!r.ok && r.output.contains(needle), "{r:?}");
    }
    stop(&sock, server);
}

#[test]
fn focus_is_refused_while_the_program_does_not_want_it() {
    let (sock, server) = serve("sleep 5");
    let r = request(&sock, &Request::Focus { focused: true }).unwrap();
    assert!(
        !r.ok && r.output.contains("focus reporting is off"),
        "{r:?}"
    );
    stop(&sock, server);
}

#[test]
fn paste_follows_the_bracketed_paste_mode() {
    let (sock, server) = serve("stty raw -echo; printf READY; od -An -c");
    wait(&sock, "READY");
    // Not bracketed: line breaks become what Enter sends.
    let sent = ok(request(
        &sock,
        &Request::Paste {
            text: "a\nb".into(),
        },
    )
    .unwrap());
    assert_eq!(sent, "a\\rb");
    stop(&sock, server);

    let (sock, server) = serve("stty raw -echo; printf '\\033[?2004hREADY'; od -An -c");
    wait(&sock, "READY");
    let sent = ok(request(
        &sock,
        &Request::Paste {
            text: "a\nb".into(),
        },
    )
    .unwrap());
    assert_eq!(sent, "\\x1b[200~a\\n\nb\\x1b[201~");
    stop(&sock, server);
}

#[test]
fn events_are_listed_until_cleared() {
    let (sock, server) = serve("printf '\\033]2;title one\\007\\007READY'; sleep 5");
    wait(&sock, "READY");
    // The events follow the screen by a moment.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = String::new();
    while !events.contains("Bell") && Instant::now() < deadline {
        events = ok(request(&sock, &Request::Events { clear: false }).unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    // One line each, and nothing about redraws.
    assert_eq!(
        events.lines().collect::<Vec<_>>(),
        ["Title(Some(\"title one\"))", "Bell"]
    );
    assert_eq!(
        ok(request(&sock, &Request::Events { clear: true }).unwrap()),
        events
    );
    assert_eq!(
        ok(request(&sock, &Request::Events { clear: false }).unwrap()),
        ""
    );
    stop(&sock, server);
}

#[test]
fn only_the_most_recent_events_are_kept() {
    let (sock, server) = serve(
        "i=0; while [ $i -lt 1100 ]; do printf '\\033]2;t%d\\007' $i; i=$((i+1)); done; printf READY; sleep 5",
    );
    wait(&sock, "READY");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = String::new();
    while !events.ends_with("Title(Some(\"t1099\"))") && Instant::now() < deadline {
        events = ok(request(&sock, &Request::Events { clear: false }).unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    let lines: Vec<_> = events.lines().collect();
    assert_eq!(lines.len(), 1000);
    assert_eq!(
        (lines[0], lines[999]),
        ("Title(Some(\"t100\"))", "Title(Some(\"t1099\"))")
    );
    stop(&sock, server);
}

#[test]
fn the_exit_is_among_the_events() {
    let (sock, server) = serve("exit 9");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut events = String::new();
    while events.is_empty() && Instant::now() < deadline {
        events = ok(request(&sock, &Request::Events { clear: false }).unwrap());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(events, "Exited(9)");
    stop(&sock, server);
}

#[test]
fn input_after_the_program_exited_is_refused() {
    let (sock, server) = serve("exit 0");
    let r = request(
        &sock,
        &Request::Wait {
            pattern: "never-there".into(),
            timeout_ms: 5000,
        },
    )
    .unwrap();
    assert!(!r.ok && r.output.contains("exited"), "{r:?}");
    for input in [
        Request::Send { text: "x".into() },
        Request::SendHex { hex: "00".into() },
        Request::Key {
            chords: vec!["a".into()],
        },
        Request::Paste { text: "x".into() },
    ] {
        let r = request(&sock, &input).unwrap();
        assert!(!r.ok && r.output.contains("exited"), "{input:?}: {r:?}");
    }
    stop(&sock, server);
}

#[test]
fn a_malformed_request_is_answered_with_the_error() {
    let (sock, server) = serve("sleep 5");
    for line in [
        "not json\n",
        "{\"cmd\":\"no_such_command\"}\n",
        "{\"cmd\":\"send\"}\n",
        "{\"cmd\":\"resize\",\"cols\":-1,\"rows\":10}\n",
        "\n",
    ] {
        let mut stream = UnixStream::connect(&sock).unwrap();
        stream.write_all(line.as_bytes()).unwrap();
        let mut answer = String::new();
        BufReader::new(&stream).read_line(&mut answer).unwrap();
        let response: Response = serde_json::from_str(&answer).unwrap();
        assert!(
            !response.ok && response.output.contains("request"),
            "{line:?}: {response:?}"
        );
    }
    // The server is still there.
    ok(request(&sock, &Request::Status).unwrap());
    stop(&sock, server);
}

#[test]
fn requests_are_plain_json_lines() {
    let (sock, server) = serve("cat");
    // Written by hand, as a script in another language would: fields with a usual
    // value can be left out.
    let mut stream = UnixStream::connect(&sock).unwrap();
    stream
        .write_all(b"{\"cmd\":\"send\",\"text\":\"by hand\\n\"}\n")
        .unwrap();
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).unwrap();
    assert_eq!(answer, "{\"ok\":true,\"output\":\"\"}\n");
    wait(&sock, r"by hand\nby hand");
    for line in [
        "{\"cmd\":\"text\"}\n",
        "{\"cmd\":\"raw\"}\n",
        "{\"cmd\":\"events\"}\n",
    ] {
        let mut stream = UnixStream::connect(&sock).unwrap();
        stream.write_all(line.as_bytes()).unwrap();
        let mut answer = String::new();
        BufReader::new(&stream).read_line(&mut answer).unwrap();
        let response: Response = serde_json::from_str(&answer).unwrap();
        assert!(response.ok, "{line:?}: {response:?}");
    }
    assert_eq!(
        serde_json::to_string(&Request::WaitIdle {
            quiet_ms: 1,
            timeout_ms: 2
        })
        .unwrap(),
        "{\"cmd\":\"wait_idle\",\"quiet_ms\":1,\"timeout_ms\":2}"
    );
    assert_eq!(
        serde_json::to_string(&Request::Kill).unwrap(),
        "{\"cmd\":\"kill\"}"
    );
    assert_eq!(
        serde_json::to_string(&Request::Png {
            path: "/tmp/screen.png".into()
        })
        .unwrap(),
        "{\"cmd\":\"png\",\"path\":\"/tmp/screen.png\"}"
    );
    stop(&sock, server);
}

#[test]
fn a_client_that_says_nothing_does_not_hold_the_server_for_long() {
    let (sock, server) = serve("sleep 10");
    let silent = UnixStream::connect(&sock).unwrap();
    // Asked from a thread of its own, so that a server that is held up fails this
    // test instead of stalling it.
    let (answered, answer) = mpsc::channel();
    let asking = sock.clone();
    std::thread::spawn(move || {
        let _ = answered.send(request(&asking, &Request::Status));
    });
    let response = answer
        .recv_timeout(Duration::from_secs(4))
        .expect("the server is held up by a client that says nothing");
    ok(response.unwrap());
    drop(silent);
    stop(&sock, server);
}

#[test]
fn asking_nobody_is_an_error() {
    let sock = socket_path();
    let error = request(&sock, &Request::Status).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
}

#[test]
fn socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (sock, server) = serve("sleep 5");
    assert_eq!(
        std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    stop(&sock, server);
}

#[test]
fn a_socket_left_behind_is_replaced_but_a_live_one_is_not() {
    let sock = socket_path();
    // Left behind: bound once, and its listener gone.
    drop(UnixListener::bind(&sock).unwrap());
    assert!(sock.exists());
    let (first, first_events) = session("sleep 5");
    let server = Server::bind(&sock, first, first_events, Config::default(), 1.0).unwrap();
    let server = std::thread::spawn(move || server.run().unwrap());

    let (second, second_events) = session("sleep 5");
    let error = Server::bind(&sock, second, second_events, Config::default(), 1.0)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AddrInUse, "{error}");
    // The first is untouched by the attempt.
    ok(request(&sock, &Request::Status).unwrap());
    stop(&sock, server);
    assert!(!sock.exists());
}

#[test]
fn a_file_that_is_not_a_socket_is_left_alone() {
    let path = socket_path();
    std::fs::write(&path, "keep me").unwrap();
    let (session, events) = session("sleep 5");
    let error = Server::bind(&path, session, events, Config::default(), 1.0)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists, "{error}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep me");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_socket_path_too_long_for_the_system_is_an_error() {
    let path = std::env::temp_dir().join("x".repeat(120));
    let (session, events) = session("sleep 5");
    let error = Server::bind(&path, session, events, Config::default(), 1.0)
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert!(error.to_string().contains("too long"), "{error}");
    assert!(!path.exists());
}

#[test]
fn a_server_that_never_ran_leaves_no_socket() {
    let (session, events) = session("sleep 5");
    let sock = socket_path();
    let server = Server::bind(&sock, session, events, Config::default(), 1.0).unwrap();
    assert!(sock.exists());
    drop(server);
    assert!(!sock.exists());
}

#[test]
fn escape_bytes_is_readable() {
    assert_eq!(
        escape_bytes(b"a\x1b[1m\r\n\\\xff\t"),
        "a\\x1b[1m\\r\\n\n\\\\\\xff\\t"
    );
    assert_eq!(escape_bytes("ñ→".as_bytes()), "ñ→");
}

#[test]
fn escape_bytes_leaves_nothing_that_acts_on_a_terminal() {
    assert_eq!(escape_bytes(b"\x00\x07\x7f"), "\\x00\\x07\\x7f");
    // The C1 controls, although valid UTF-8, and bytes that are not UTF-8 at all.
    assert_eq!(escape_bytes("\u{9b}31m".as_bytes()), "\\xc2\\x9b31m");
    assert_eq!(escape_bytes(b"\xc3\x28"), "\\xc3(");
    // A character cut short at the end of what was captured.
    assert_eq!(escape_bytes(b"ok\xe2\x82"), "ok\\xe2\\x82");
    assert_eq!(escape_bytes(b""), "");
}

#[test]
fn unescape_reads_what_send_takes() {
    assert_eq!(unescape(r"echo hi\n").unwrap(), b"echo hi\n");
    assert_eq!(
        unescape(r"\e[A\x1b[B\t\r\\").unwrap(),
        b"\x1b[A\x1b[B\t\r\\"
    );
    assert_eq!(unescape(r"\xff\x00\xAb").unwrap(), [0xff, 0x00, 0xab]);
    // Text is taken as it is, real line breaks included.
    assert_eq!(unescape("ñ→\nreal").unwrap(), "ñ→\nreal".as_bytes());
    assert_eq!(unescape("").unwrap(), b"");
    for bad in [r"\q", r"\x1", r"\xzz", r"\x", "trailing\\"] {
        assert!(unescape(bad).is_err(), "{bad}");
    }
    assert!(unescape(r"a\qb").unwrap_err().contains(r"\q"));
}

/// A `termy-probe start` process, ended with the test if the test does not end it.
struct Probe {
    child: Child,
    sock: PathBuf,
}

impl Probe {
    fn start(options: &[&str], program: &[&str]) -> Probe {
        let sock = socket_path();
        let mut child = Command::new(env!("CARGO_BIN_EXE_termy-probe"))
            .env("TERMY_TEST_GONE_1", "still here")
            .arg("start")
            .arg("--socket")
            .arg(&sock)
            .args(options)
            .arg("--")
            .args(program)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        Probe { child, sock }
    }

    fn run(&self, args: &[&str]) -> Output {
        cli(args, Some(&self.sock))
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock);
    }
}

/// Runs the command line with `TERMY_PROBE_SOCKET` set to `sock`, or unset.
fn cli(args: &[&str], sock: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_termy-probe"));
    command.args(args).env_remove("TERMY_PROBE_SOCKET");
    if let Some(sock) = sock {
        command.env("TERMY_PROBE_SOCKET", sock);
    }
    command.output().unwrap()
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn the_command_line_drives_a_session() {
    let mut probe = Probe::start(
        &[
            "--cols",
            "60",
            "--rows",
            "10",
            "--env",
            "GREETING=hello there",
        ],
        &["/bin/sh", "-c", "echo \"$GREETING $TERM_PROGRAM\"; cat"],
    );
    let waited = probe.run(&["wait", "hello there termy"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));

    assert_eq!(probe.run(&["send", r"typed\n"]).status.code(), Some(0));
    let waited = probe.run(&["wait", "^typed$", "--timeout", "5000"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));
    let text = probe.run(&["text"]);
    assert!(
        out(&text).starts_with("hello there termy\ntyped\ntyped\n"),
        "{}",
        out(&text)
    );
    let status: serde_json::Value = serde_json::from_str(&out(&probe.run(&["status"]))).unwrap();
    assert_eq!(
        (status["cols"].as_u64(), status["rows"].as_u64()),
        (Some(60), Some(10))
    );

    let resized = probe.run(&["resize", "70", "12"]);
    assert_eq!(resized.status.code(), Some(0), "{}", err(&resized));
    let status: serde_json::Value = serde_json::from_str(&out(&probe.run(&["status"]))).unwrap();
    assert_eq!(
        (status["cols"].as_u64(), status["rows"].as_u64()),
        (Some(70), Some(12))
    );

    // A request the probe refuses: status 1, the reason on standard error.
    let refused = probe.run(&["wait", "never-there", "--timeout", "200"]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        err(&refused).contains("timeout after 200 ms"),
        "{}",
        err(&refused)
    );
    assert_eq!(out(&refused), "");
    assert_eq!(probe.run(&["focus", "in"]).status.code(), Some(1));

    let killed = probe.run(&["kill"]);
    assert_eq!(killed.status.code(), Some(0), "{}", err(&killed));
    assert!(probe.child.wait().unwrap().success());
    assert!(!probe.sock.exists());

    // Nobody is listening any more.
    let nobody = probe.run(&["status"]);
    assert_eq!(nobody.status.code(), Some(2));
    assert!(!err(&nobody).is_empty());
}

#[test]
fn the_command_line_sends_keys_text_and_bytes() {
    let probe = Probe::start(
        &[],
        &["/bin/sh", "-c", "stty raw -echo; printf READY; od -An -c"],
    );
    assert_eq!(probe.run(&["wait", "READY"]).status.code(), Some(0));
    // An argument that looks like an option goes after "--".
    assert_eq!(probe.run(&["send", "--", "--x"]).status.code(), Some(0));
    assert_eq!(probe.run(&["send", r"\e[Z\x00"]).status.code(), Some(0));
    // Bytes that are not text still get through.
    assert_eq!(probe.run(&["send", r"\xff"]).status.code(), Some(0));
    let keys = probe.run(&["key", "up", "ctrl+c"]);
    assert_eq!(out(&keys), "\\x1b[A\\x03\n", "{}", err(&keys));
    assert_eq!(probe.run(&["send-hex", "41 42"]).status.code(), Some(0));
    assert_eq!(probe.run(&["paste", "p\nq"]).status.code(), Some(0));
    // 3 + 4 + 1 + 4 + 2 + 3 = 17 bytes so far; od prints the first 16.
    let waited = probe.run(&["wait", r"A\s+B"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));
    assert!(
        flat(&out(&waited)).contains("READY--x033[Z\\0377033[A003ABp"),
        "{}",
        out(&waited)
    );
    assert_eq!(probe.run(&["kill"]).status.code(), Some(0));
}

#[test]
fn the_command_line_reads_modes_events_and_raw_output() {
    let probe = Probe::start(
        &["--scrollback", "5", "--unset", "TERMY_TEST_GONE*"],
        &[
            "/bin/sh",
            "-c",
            "printf '\\033[?1000h\\033[?1006h\\033]9;look\\007'; i=0; while [ $i -lt 30 ]; do echo $i; i=$((i+1)); done; printf \"[${TERMY_TEST_GONE_1-unset}]READY\"; od -An -c",
        ],
    );
    assert_eq!(probe.run(&["wait", "READY"]).status.code(), Some(0));
    let modes: serde_json::Value = serde_json::from_str(&out(&probe.run(&["modes"]))).unwrap();
    assert_eq!(modes["mouse"]["click"].as_bool(), Some(true));
    let clicked = probe.run(&["mouse", "left", "press", "1", "2", "shift"]);
    assert_eq!(out(&clicked), "\\x1b[<4;2;3M\n", "{}", err(&clicked));
    let clicked = probe.run(&["mouse", "left", "release", "1", "2"]);
    assert_eq!(out(&clicked), "\\x1b[<0;2;3m\n", "{}", err(&clicked));

    assert!(out(&probe.run(&["events"])).contains("Attention(Some(\"look\"))"));
    assert!(out(&probe.run(&["events", "--clear"])).contains("Attention(Some(\"look\"))"));
    assert_eq!(out(&probe.run(&["events"])), "");

    // Five lines of scrollback above a 24-line screen that ends in the READY line.
    let history = out(&probe.run(&["text", "--history"]));
    assert!(history.starts_with("2\n3\n"), "{history}");
    assert!(history.contains("[unset]READY"), "{history}");

    let raw = out(&probe.run(&["raw", "--clear"]));
    assert!(
        raw.starts_with("\\x1b[?1000h\\x1b[?1006h\\x1b]9;look\\x070\\r\\n\n1\\r\\n\n"),
        "{raw}"
    );
    assert_eq!(out(&probe.run(&["raw"])), "");

    let idle = probe.run(&["wait-idle", "--quiet", "100", "--timeout", "3000"]);
    assert_eq!(idle.status.code(), Some(0), "{}", err(&idle));
    assert_eq!(probe.run(&["kill"]).status.code(), Some(0));
}

#[test]
fn the_command_line_logs_what_the_program_was_answered() {
    let log = std::env::temp_dir().join(format!("termy-probe-log-{}", std::process::id()));
    let _ = std::fs::remove_file(&log);
    // A query the terminal answers (what are you?), then one the engine does not know.
    let probe = Probe::start(
        &["--log", log.to_str().unwrap()],
        &[
            "/bin/sh",
            "-c",
            "stty raw -echo; printf '\\033[c\\033]7777;nothing\\007READY'; sleep 5",
        ],
    );
    assert_eq!(probe.run(&["wait", "READY"]).status.code(), Some(0));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut logged = String::new();
    while !(logged.contains("[?6c") && logged.contains("unhandled")) && Instant::now() < deadline {
        logged = std::fs::read_to_string(&log).unwrap_or_default();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(logged.contains("answered \"\\u{1b}[?6c\""), "{logged}");
    assert!(logged.contains("[unhandled osc_dispatch]"), "{logged}");
    assert_eq!(probe.run(&["kill"]).status.code(), Some(0));
    drop(probe);
    std::fs::remove_file(&log).unwrap();
}

#[test]
fn the_command_line_ends_a_session_that_outlives_its_lifetime() {
    let mut probe = Probe::start(&["--lifetime", "1"], &["/bin/sh", "-c", "sleep 30"]);
    let started = Instant::now();
    assert_eq!(probe.run(&["status"]).status.code(), Some(0));
    let ended = loop {
        if let Some(status) = probe.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the probe outlived its lifetime"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(ended.success());
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert!(!probe.sock.exists());
}

#[test]
fn the_command_line_explains_misuse() {
    // No socket named anywhere.
    let lost = cli(&["status"], None);
    assert_eq!(lost.status.code(), Some(2));
    assert!(err(&lost).contains("TERMY_PROBE_SOCKET"), "{}", err(&lost));

    let sock = socket_path();
    for args in [
        &["frobnicate"][..],
        &[],
        &["send"],
        &["send", "a", "b"],
        &["send", r"bad\q"],
        &["resize", "wide", "10"],
        &["resize", "10"],
        &["wait"],
        &["wait", "x", "--timeout", "soon"],
        &["wait", "x", "--timeout"],
        &["focus", "sideways"],
        &["mouse", "left", "press", "one", "2"],
        &["key"],
        &["text", "--sideways"],
        &["start", "--cols", "80"],
        &["start", "--cols", "eighty", "--", "/bin/sh"],
        &["start", "--env", "NOVALUE", "--", "/bin/sh"],
        &["start", "--lifetime", "forever", "--", "/bin/sh"],
    ] {
        let misused = cli(args, Some(&sock));
        assert_eq!(misused.status.code(), Some(2), "{args:?}");
        assert!(
            err(&misused).contains("termy-probe"),
            "{args:?}: {}",
            err(&misused)
        );
        assert_eq!(out(&misused), "", "{args:?}");
    }
    assert!(!sock.exists());

    let help = cli(&["--help"], None);
    assert_eq!(help.status.code(), Some(0));
    assert!(out(&help).contains("termy-probe start"), "{}", out(&help));

    // A program that cannot be started.
    let failed = cli(&["start", "--", "/nonexistent/program"], Some(&sock));
    assert_eq!(failed.status.code(), Some(2));
    assert!(
        err(&failed).contains("/nonexistent/program"),
        "{}",
        err(&failed)
    );
    assert!(!sock.exists());
}

#[test]
fn the_command_line_starts_where_it_is_told() {
    let dir = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("termy-probe-cwd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let probe = Probe::start(
        &["--cols", "300", "--cwd", dir.to_str().unwrap()],
        &["/bin/sh", "-c", "pwd; sleep 5"],
    );
    let waited = probe.run(&["wait", "termy-probe-cwd-"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));
    assert!(
        out(&waited).starts_with(dir.to_str().unwrap()),
        "{}",
        out(&waited)
    );
    assert_eq!(probe.run(&["kill"]).status.code(), Some(0));
    drop(probe);
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn requests_from_several_threads_are_all_answered() {
    let (sock, server) = serve("cat");
    let answers = Arc::new(Mutex::new(Vec::new()));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (sock, answers) = (sock.clone(), Arc::clone(&answers));
            std::thread::spawn(move || {
                for _ in 0..10 {
                    let response = request(&sock, &Request::Status).unwrap();
                    answers.lock().unwrap().push(response.ok);
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(answers.lock().unwrap().iter().filter(|ok| **ok).count(), 80);
    stop(&sock, server);
}

/// An empty folder of one test's own, gone again when the test is over, however it
/// ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let name = format!("termy-test-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The width and height a PNG file says it has.
fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG file");
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (number(16), number(20))
}

#[test]
fn the_command_line_saves_a_picture_of_the_screen() {
    let dir = Scratch::new("probe-png");
    let probe = Probe::start(
        &["--cols", "40", "--rows", "10"],
        &["/bin/sh", "-c", "printf 'hello'; sleep 5"],
    );
    let waited = probe.run(&["wait", "hello"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));

    let shot = dir.join("shot.png");
    let saved = probe.run(&["png", shot.to_str().unwrap()]);
    assert_eq!(saved.status.code(), Some(0), "{}", err(&saved));
    // 40 by 10 cells of the default font, and the default padding around them.
    let config = Config::default();
    let (mut renderer, _) = Renderer::new(&config, 1.0).unwrap();
    let (width, height) = renderer.size_for(40, 10);
    let metrics = renderer.metrics();
    assert_eq!(
        (width, height),
        (40 * metrics.cell_width + 24, 10 * metrics.cell_height + 20)
    );
    assert_eq!(out(&saved), format!("{width}x{height}\n"));
    let bytes = std::fs::read(&shot).unwrap();
    assert_eq!(png_size(&bytes), (width, height));
    // It is the picture the renderer draws of that screen.
    let palette = Palette::from_config(&config.colors);
    let screen = replay_snapshot(b"hello", 40, 10, 0, &palette, config.cursor);
    let expected = dir.join("expected.png");
    let image = renderer.image(&screen, View::default()).unwrap();
    assert_ne!(
        image.pixel(14, 18),
        image.pixel(0, 0),
        "a picture with something on it"
    );
    write_png(&image, &expected).unwrap();
    assert!(
        bytes == std::fs::read(&expected).unwrap(),
        "not the renderer's picture"
    );

    // A path that is not absolute is the client's to complete.
    let relative = Command::new(env!("CARGO_BIN_EXE_termy-probe"))
        .args(["png", "relative.png"])
        .env("TERMY_PROBE_SOCKET", &probe.sock)
        .current_dir(&*dir)
        .output()
        .unwrap();
    assert_eq!(relative.status.code(), Some(0), "{}", err(&relative));
    assert!(std::fs::read(dir.join("relative.png")).unwrap() == bytes);
    let refused = request(
        &probe.sock,
        &Request::Png {
            path: "relative.png".into(),
        },
    )
    .unwrap();
    assert_eq!(
        (refused.ok, refused.output.as_str()),
        (false, "the path must be absolute")
    );

    let nowhere = probe.run(&["png", "/nonexistent-dir-for-termy/x.png"]);
    assert_eq!(nowhere.status.code(), Some(1));
    assert!(
        err(&nowhere).contains("/nonexistent-dir-for-termy/x.png"),
        "{}",
        err(&nowhere)
    );
    assert_eq!(out(&nowhere), "");
    for misuse in [&["png"][..], &["png", "a.png", "b.png"]] {
        let output = probe.run(misuse);
        assert_eq!(output.status.code(), Some(2), "{misuse:?}");
        assert!(err(&output).contains("png takes"), "{}", err(&output));
    }
    // The probe goes on as before.
    assert_eq!(probe.run(&["text"]).status.code(), Some(0));
    let help = out(&cli(&["--help"], None));
    for said in ["termy-probe png FILE", "[--config FILE]", "[--scale N]"] {
        assert!(help.contains(said), "{said}: {help}");
    }
}

#[test]
fn a_config_file_and_a_scale_change_the_picture_and_the_cell_size_programs_see() {
    let dir = Scratch::new("probe-config");
    let file = dir.join("config.toml");
    let text = "[font]\nfamily = \"Menlo\"\nstyle = \"Regular\"\nsize = 20.0\n\n\
                [colors]\nbackground = \"#ffffff\"\n\n[cursor]\nstyle = \"beam\"\n";
    std::fs::write(&file, text).unwrap();
    let config = termy::config::parse(text).unwrap();
    let metrics = Fonts::load(&config.font, 2.0).0.metrics();
    assert!(
        metrics.cell_width > 20 && metrics.cell_height > 40,
        "{metrics:?}"
    );

    // The program asks for the size of a cell and shows the answer.
    let answer = format!("[6;{};{}t", metrics.cell_height, metrics.cell_width);
    let script = format!(
        "stty raw -echo; printf '\\033[16t'; head -c {} | od -An -c | tr -d ' \\n'; \
         printf ' done'; sleep 5",
        answer.len() + 1
    );
    let probe = Probe::start(
        &[
            "--config",
            file.to_str().unwrap(),
            "--scale",
            "2",
            "--cols",
            "30",
            "--rows",
            "5",
        ],
        &["/bin/sh", "-c", &script],
    );
    let waited = probe.run(&["wait", " done"]);
    assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));
    assert!(
        out(&waited).contains(&format!("033{answer} done")),
        "{}",
        out(&waited)
    );
    let status: serde_json::Value = serde_json::from_str(&out(&probe.run(&["status"]))).unwrap();
    assert_eq!(
        (
            status["cell_width"].as_u64(),
            status["cell_height"].as_u64()
        ),
        (
            Some(metrics.cell_width.into()),
            Some(metrics.cell_height.into())
        )
    );

    let shot = dir.join("shot.png");
    let saved = probe.run(&["png", shot.to_str().unwrap()]);
    assert_eq!(saved.status.code(), Some(0), "{}", err(&saved));
    let (mut renderer, warning) = Renderer::new(&config, 2.0).unwrap();
    assert_eq!(warning, None);
    let (width, height) = renderer.size_for(30, 5);
    assert_eq!(out(&saved), format!("{width}x{height}\n"));
    let bytes = std::fs::read(&shot).unwrap();
    assert_eq!(png_size(&bytes), (width, height));
    // It is the picture the renderer draws, with this config, of what the program
    // wrote: on white, with a beam for a cursor.
    let raw = out(&probe.run(&["raw"])).replace('\n', "");
    let palette = Palette::from_config(&config.colors);
    let lines = config.scrollback.lines;
    let screen = replay_snapshot(
        &unescape(&raw).unwrap(),
        30,
        5,
        lines,
        &palette,
        config.cursor,
    );
    let image = renderer.image(&screen, View::default()).unwrap();
    assert_eq!(image.pixel(0, 0), Rgb::new(255, 255, 255));
    let expected = dir.join("expected.png");
    write_png(&image, &expected).unwrap();
    assert!(
        bytes == std::fs::read(&expected).unwrap(),
        "not the renderer's picture"
    );
    drop(probe);

    // A config that cannot be used, or a scale that is none, starts nothing.
    let sock = socket_path();
    let ran = dir.join("ran");
    let start = |options: &[&str]| {
        // With a lifetime: a probe that starts all the same is a failure, not a test
        // that never ends.
        let mut args = vec!["start", "--socket", sock.to_str().unwrap()];
        args.extend_from_slice(&["--lifetime", "2"]);
        args.extend_from_slice(options);
        args.extend_from_slice(&["--", "/usr/bin/touch", ran.to_str().unwrap()]);
        cli(&args, None)
    };
    let missing = dir.join("missing.toml");
    let output = start(&["--config", missing.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        err(&output).contains(missing.to_str().unwrap()),
        "{}",
        err(&output)
    );
    let broken = dir.join("broken.toml");
    std::fs::write(&broken, "[font]\nsize = \"large\"\n").unwrap();
    let output = start(&["--config", broken.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2));
    let said = err(&output);
    assert!(
        said.contains(broken.to_str().unwrap()) && said.contains("line 2, column 8"),
        "{said}"
    );
    for scale in ["0", "-1", "nan", "inf", "0.4", "4.5", "two"] {
        let output = start(&["--scale", scale]);
        assert_eq!(output.status.code(), Some(2), "--scale {scale}");
        assert!(err(&output).contains("--scale"), "{}", err(&output));
    }
    assert!(!ran.exists(), "no program was started");
    assert!(!sock.exists());
    // The smallest and the largest scale there is.
    for (scale, pixels) in [("0.5", 0.5), ("4", 4.0)] {
        let probe = Probe::start(&["--scale", scale], &["/bin/sh", "-c", "sleep 5"]);
        let status: serde_json::Value =
            serde_json::from_str(&out(&probe.run(&["status"]))).unwrap();
        let metrics = Fonts::load(&Config::default().font, pixels).0.metrics();
        assert_eq!(
            (
                status["cell_width"].as_u64(),
                status["cell_height"].as_u64()
            ),
            (
                Some(metrics.cell_width.into()),
                Some(metrics.cell_height.into())
            ),
            "--scale {scale}"
        );
    }
}

#[test]
fn a_config_file_says_how_much_scrolls_back_unless_the_command_line_does() {
    let dir = Scratch::new("probe-scrollback");
    let file = dir.join("config.toml");
    std::fs::write(&file, "[scrollback]\nlines = 2\n").unwrap();
    let count = "for i in 1 2 3 4 5 6 7 8 9; do echo line$i; done; printf end; sleep 5";
    let history = |options: &[&str]| {
        let mut all = vec!["--config", file.to_str().unwrap(), "--rows", "3"];
        all.extend_from_slice(options);
        let probe = Probe::start(&all, &["/bin/sh", "-c", count]);
        let waited = probe.run(&["wait", "end"]);
        assert_eq!(waited.status.code(), Some(0), "{}", err(&waited));
        out(&probe.run(&["text", "--history"]))
    };
    // Three rows, and the two lines above them.
    assert_eq!(history(&[]), "line6\nline7\nline8\nline9\nend\n");
    assert_eq!(history(&["--scrollback", "0"]), "line8\nline9\nend\n");
}

#[test]
fn a_font_that_is_not_installed_is_said_and_the_probe_goes_on_with_another() {
    let dir = Scratch::new("probe-font");
    let file = dir.join("config.toml");
    let text = "[font]\nfamily = \"No Such Font For Termy\"\nfallback = []\n";
    std::fs::write(&file, text).unwrap();
    let config = termy::config::parse(text).unwrap();
    let (fonts, warning) = Fonts::load(&config.font, 1.0);
    let warning = warning.expect("the font is not installed");
    assert!(warning.contains("No Such Font For Termy"), "{warning}");

    let sock = socket_path();
    let mut child = Command::new(env!("CARGO_BIN_EXE_termy-probe"))
        .args(["start", "--lifetime", "20", "--socket"])
        .arg(&sock)
        .arg("--config")
        .arg(&file)
        .args(["--", "/bin/sh", "-c", "printf here; sleep 5"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    stdout.read_line(&mut ready).unwrap();
    assert_eq!(ready, "ready\n");
    // The cells are those of the font that stands in.
    let status: serde_json::Value =
        serde_json::from_str(&out(&cli(&["status"], Some(&sock)))).unwrap();
    let metrics = fonts.metrics();
    assert_eq!(
        (
            status["cell_width"].as_u64(),
            status["cell_height"].as_u64()
        ),
        (
            Some(metrics.cell_width.into()),
            Some(metrics.cell_height.into())
        )
    );
    let shot = dir.join("shot.png");
    let saved = cli(&["png", shot.to_str().unwrap()], Some(&sock));
    assert_eq!(saved.status.code(), Some(0), "{}", err(&saved));
    let (renderer, _) = Renderer::new(&config, 1.0).unwrap();
    let (width, height) = renderer.size_for(80, 24);
    assert_eq!(out(&saved), format!("{width}x{height}\n"));
    assert_eq!(cli(&["kill"], Some(&sock)).status.code(), Some(0));
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    // Said once, when the probe started.
    assert_eq!(err(&output), format!("termy-probe: {warning}\n"));
}

/// The requests only the app answers, each with its name on the wire.
fn the_apps_requests() -> [(Request, &'static str); 10] {
    [
        (Request::Window, "window"),
        (
            Request::NsKey {
                code: 0,
                chars: "a".into(),
                plain: "a".into(),
                mods: String::new(),
                up: false,
                repeat: false,
            },
            "ns_key",
        ),
        (
            Request::Action {
                name: "copy".into(),
            },
            "action",
        ),
        (
            Request::Clipboard {
                set: Some("x".into()),
            },
            "clipboard",
        ),
        (
            Request::Wheel {
                lines: 1,
                col: 0,
                row: 0,
                mods: String::new(),
            },
            "wheel",
        ),
        (
            Request::Shot {
                path: "/nowhere/shot.png".into(),
            },
            "shot",
        ),
        (Request::Tabs, "tabs"),
        (Request::Select { tab: 2 }, "select"),
        (Request::Opened, "opened"),
        (
            Request::Drop {
                paths: vec!["/a b".into()],
            },
            "drop",
        ),
    ]
}

#[test]
fn the_probe_leaves_the_apps_requests_to_the_app() {
    let (sock, server) = serve("sleep 5");
    for (asked, name) in the_apps_requests() {
        let response = request(&sock, &asked).unwrap();
        assert_eq!(
            response,
            Response {
                ok: false,
                output: format!("only the app answers \"{name}\""),
            },
            "{asked:?}"
        );
    }
    // It goes on serving.
    ok(request(&sock, &Request::Status).unwrap());
    stop(&sock, server);
}

#[test]
fn a_mouse_request_names_a_side_of_the_cell_or_none() {
    let (sock, server) = serve("printf '\\033[?1000h\\033[?1006hready'; sleep 5");
    wait(&sock, "ready");
    let on = |side: &str| Request::Mouse {
        button: "left".into(),
        kind: "press".into(),
        col: 1,
        row: 0,
        mods: String::new(),
        side: side.into(),
    };
    for side in ["", "left", "right"] {
        ok(request(&sock, &on(side)).unwrap());
    }
    let refused = request(&sock, &on("middle")).unwrap();
    assert!(
        !refused.ok && refused.output.contains("\"middle\""),
        "{refused:?}"
    );
    stop(&sock, server);
}

#[test]
fn what_concerns_only_the_session_is_answered_without_a_server() {
    let log = Arc::new(EventLog::default());
    let sink: Arc<dyn EventSink> = log.clone();
    let session = session_for("printf '\\033]2;named\\007ready\\n'; exec cat", sink);
    let mut raw = Vec::new();
    let mut answer = |asked: Request| answer_session(&session, &log, &mut raw, &asked);

    let screen = answer(Request::Wait {
        pattern: "^ready$".into(),
        timeout_ms: 5000,
    })
    .unwrap()
    .unwrap();
    assert!(screen.starts_with("ready\n"), "{screen}");
    let typed = Request::Send {
        text: "typed\r".into(),
    };
    assert_eq!(answer(typed), Some(Ok(String::new())));
    // What the terminal echoes comes at once, what cat writes back a moment later.
    answer(Request::Wait {
        pattern: "^typed\ntyped$".into(),
        timeout_ms: 5000,
    })
    .unwrap()
    .unwrap();
    let hex = Request::SendHex {
        hex: "68 65 78 0d".into(),
    };
    assert_eq!(answer(hex), Some(Ok(String::new())));
    answer(Request::Wait {
        pattern: "^hex\nhex$".into(),
        timeout_ms: 5000,
    })
    .unwrap()
    .unwrap();
    let text = answer(Request::Text { history: false }).unwrap().unwrap();
    assert!(
        text.starts_with("ready\ntyped\ntyped\nhex\nhex\n"),
        "{text}"
    );
    let history = answer(Request::Text { history: true }).unwrap().unwrap();
    assert!(history.starts_with("ready\ntyped"), "{history}");
    let output = answer(Request::Raw { clear: true }).unwrap().unwrap();
    assert!(output.starts_with(r"\x1b]2;named\x07ready\r\n"), "{output}");
    assert_eq!(
        answer(Request::Raw { clear: false }),
        Some(Ok(String::new()))
    );
    let modes = answer(Request::Modes).unwrap().unwrap();
    let modes: serde_json::Value = serde_json::from_str(&modes).unwrap();
    assert_eq!(modes["alt_screen"], false);
    let events = answer(Request::Events { clear: true }).unwrap().unwrap();
    assert!(events.contains("Title(Some(\"named\"))"), "{events}");
    assert_eq!(
        answer(Request::Events { clear: false }),
        Some(Ok(String::new()))
    );
    let status = answer(Request::Status).unwrap().unwrap();
    let status: serde_json::Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["pid"], serde_json::json!(session.pid()));
    let quiet = Request::WaitIdle {
        quiet_ms: 100,
        timeout_ms: 5000,
    };
    assert!(matches!(answer(quiet), Some(Ok(_))));

    // What a window, or the probe, answers itself.
    let others = [
        Request::Key {
            chords: vec!["a".into()],
        },
        Request::Paste { text: "x".into() },
        mouse("left", "press", 0, 0, ""),
        Request::Focus { focused: true },
        Request::Resize { cols: 10, rows: 10 },
        Request::Png {
            path: "/nowhere/screen.png".into(),
        },
        Request::Kill,
    ];
    let apps = the_apps_requests().map(|(asked, _)| asked);
    for asked in others.into_iter().chain(apps) {
        assert_eq!(answer(asked.clone()), None, "{asked:?}");
    }
    // None of them reached the program, which would have echoed it.
    let quiet = Request::WaitIdle {
        quiet_ms: 200,
        timeout_ms: 5000,
    };
    assert!(matches!(answer(quiet), Some(Ok(_))));
    assert_eq!(
        answer(Request::Raw { clear: false }),
        Some(Ok(String::new()))
    );
}

fn never(asked: &Request) -> Result<String, String> {
    panic!("nothing was to be answered, and {asked:?} was")
}

#[test]
fn a_listener_answers_a_client_and_gives_the_request_back() {
    let sock = socket_path();
    let listener = Listener::bind(&sock).unwrap();
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&sock).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600, "the socket is its owner's alone");

    let asking = sock.clone();
    let client = std::thread::spawn(move || request(&asking, &Request::Window));
    let mut seen = None;
    let given = listener
        .serve(|asked| {
            seen = Some(asked.clone());
            Ok("an answer".into())
        })
        .unwrap();
    assert_eq!(
        (given, seen),
        (Some(Request::Window), Some(Request::Window))
    );
    let response = client.join().unwrap().unwrap();
    assert_eq!(
        response,
        Response {
            ok: true,
            output: "an answer".into()
        }
    );

    // A refusal reaches the client as one, and the request still comes back.
    let asking = sock.clone();
    let copy = Request::Action {
        name: "copy".into(),
    };
    let asked = copy.clone();
    let client = std::thread::spawn(move || request(&asking, &asked));
    let given = listener.serve(|_| Err("not yet".into())).unwrap();
    assert_eq!(given, Some(copy));
    let response = client.join().unwrap().unwrap();
    assert_eq!(
        response,
        Response {
            ok: false,
            output: "not yet".into()
        }
    );

    drop(listener);
    assert!(!sock.exists(), "the socket file goes with the listener");
}

#[test]
fn a_listener_gives_nothing_back_for_what_is_no_request() {
    let sock = socket_path();
    let listener = Listener::bind(&sock).unwrap();
    // Somebody who connects and leaves: nothing to answer.
    drop(UnixStream::connect(&sock).unwrap());
    assert_eq!(listener.serve(never).unwrap(), None);
    // Something that is no request: answered with the error.
    let mut garbage = UnixStream::connect(&sock).unwrap();
    garbage.write_all(b"not json\n").unwrap();
    assert_eq!(listener.serve(never).unwrap(), None);
    let mut answer = String::new();
    BufReader::new(&garbage).read_line(&mut answer).unwrap();
    let response: Response = serde_json::from_str(&answer).unwrap();
    assert!(
        !response.ok && response.output.contains("invalid request"),
        "{response:?}"
    );
    // A second listener on the same socket is refused while this one is there.
    assert!(Listener::bind(&sock).is_err());
    assert!(sock.exists());
}

#[test]
fn the_command_line_sends_the_apps_requests() {
    let sock = socket_path();
    let listener = Arc::new(Listener::bind(&sock).unwrap());
    let ns_key = |code: u16, chars: &str, plain: &str, mods: &str, up, repeat| Request::NsKey {
        code,
        chars: chars.into(),
        plain: plain.into(),
        mods: mods.into(),
        up,
        repeat,
    };
    let mouse = |kind: &str, mods: &str, side: &str| Request::Mouse {
        button: "left".into(),
        kind: kind.into(),
        col: 3,
        row: 1,
        mods: mods.into(),
        side: side.into(),
    };
    let wheel = |lines, col, row, mods: &str| Request::Wheel {
        lines,
        col,
        row,
        mods: mods.into(),
    };
    for (args, expected) in [
        (vec!["window"], Request::Window),
        (
            vec![
                "ns-key",
                "36",
                r"\r",
                r"\r",
                "--mods",
                "shift+cmd",
                "--up",
                "--repeat",
            ],
            ns_key(36, "\r", "\r", "shift+cmd", true, true),
        ),
        (
            vec!["ns-key", "0", "a", "a"],
            ns_key(0, "a", "a", "", false, false),
        ),
        // Held down: the key comes again, and has not gone up.
        (
            vec!["ns-key", "0", "a", "a", "--repeat"],
            ns_key(0, "a", "a", "", false, true),
        ),
        (
            vec!["ns-key", "0", "a", "a", "--up"],
            ns_key(0, "a", "a", "", true, false),
        ),
        // A dead key: no characters yet.
        (
            vec!["ns-key", "50", "", "`", "--mods", "alt"],
            ns_key(50, "", "`", "alt", false, false),
        ),
        (
            vec!["ns-key", "53", r"\e", r"\e"],
            ns_key(53, "\u{1b}", "\u{1b}", "", false, false),
        ),
        (
            vec!["action", "copy"],
            Request::Action {
                name: "copy".into(),
            },
        ),
        (vec!["clipboard"], Request::Clipboard { set: None }),
        (
            vec!["clipboard", "--set", "two\nlines"],
            Request::Clipboard {
                set: Some("two\nlines".into()),
            },
        ),
        (
            vec!["clipboard", "--set", ""],
            Request::Clipboard {
                set: Some(String::new()),
            },
        ),
        (vec!["wheel", "-3", "4", "5"], wheel(-3, 4, 5, "")),
        (
            vec!["wheel", "2", "0", "0", "--mods", "alt"],
            wheel(2, 0, 0, "alt"),
        ),
        (
            vec!["mouse", "left", "press", "3", "1", "--side", "right"],
            mouse("press", "", "right"),
        ),
        (
            vec![
                "mouse", "left", "motion", "3", "1", "shift", "--side", "left",
            ],
            mouse("motion", "shift", "left"),
        ),
        (
            vec!["mouse", "left", "release", "3", "1"],
            mouse("release", "", ""),
        ),
        (
            vec!["shot", "/tmp/termy-shot.png"],
            Request::Shot {
                path: "/tmp/termy-shot.png".into(),
            },
        ),
        (vec!["tabs"], Request::Tabs),
        (vec!["opened"], Request::Opened),
        (
            vec!["drop", "/a.png", "/b c.txt"],
            Request::Drop {
                paths: vec!["/a.png".into(), "/b c.txt".into()],
            },
        ),
        (vec!["select", "2"], Request::Select { tab: 2 }),
    ] {
        let serving = Arc::clone(&listener);
        let app = std::thread::spawn(move || serving.serve(|_| Ok("done".into())).unwrap());
        let output = cli(&args, Some(&sock));
        assert_eq!(output.status.code(), Some(0), "{args:?}: {}", err(&output));
        assert_eq!(out(&output), "done\n", "{args:?}");
        assert_eq!(app.join().unwrap(), Some(expected), "{args:?}");
    }
    // A refusal is the command's failure.
    let serving = Arc::clone(&listener);
    let app = std::thread::spawn(move || serving.serve(|_| Err("not yet".into())).unwrap());
    let refused = cli(&["action", "copy"], Some(&sock));
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(err(&refused), "not yet\n");
    app.join().unwrap();
}

#[test]
fn the_apps_commands_are_explained_when_misused() {
    let sock = socket_path();
    for args in [
        &["window", "now"][..],
        &["ns-key"],
        &["ns-key", "36", "a"],
        &["ns-key", "x", "a", "a"],
        &["ns-key", "65536", "a", "a"],
        &["ns-key", "36", r"\q", "a"],
        &["ns-key", "36", "a", r"\xff"],
        &["ns-key", "36", "a", "a", "--mods"],
        &["action"],
        &["action", "copy", "paste"],
        &["clipboard", "text"],
        &["clipboard", "--set"],
        &["wheel", "1", "2"],
        &["wheel", "many", "0", "0"],
        &["wheel", "1", "0", "0", "shift"],
        &["mouse", "left", "press", "1", "1", "--side"],
        &["mouse", "left", "press", "1", "1", "--side", "middle"],
        &["shot"],
        &["shot", "a.png", "b.png"],
        &["tabs", "more"],
        &["opened", "more"],
        &["drop"],
        &["select"],
        &["select", "two"],
    ] {
        let misused = cli(args, Some(&sock));
        assert_eq!(misused.status.code(), Some(2), "{args:?}");
        let said = err(&misused);
        assert!(
            said.contains("termy-probe") && !said.contains("cannot reach"),
            "{args:?}: {said}"
        );
        assert_eq!(out(&misused), "", "{args:?}");
    }
    let help = out(&cli(&["--help"], None));
    for named in [
        "termy-probe window",
        "termy-probe ns-key",
        "termy-probe action",
        "termy-probe clipboard",
        "termy-probe wheel",
        "termy-probe shot",
        "termy-probe tabs",
        "termy-probe opened",
        "termy-probe drop",
        "termy-probe select",
        "--side",
    ] {
        assert!(help.contains(named), "{named}: {help}");
    }
}

#[test]
fn tabs_and_select_go_over_the_wire() {
    for (asked, json) in [
        (Request::Tabs, r#"{"cmd":"tabs"}"#),
        (Request::Select { tab: 2 }, r#"{"cmd":"select","tab":2}"#),
    ] {
        let written = serde_json::to_value(&asked).unwrap();
        assert_eq!(
            written,
            serde_json::from_str::<serde_json::Value>(json).unwrap()
        );
        let read: Request = serde_json::from_str(json).unwrap();
        assert_eq!(read, asked);
    }
    assert!(serde_json::from_str::<Request>(r#"{"cmd":"select"}"#).is_err());
}

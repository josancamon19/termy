//! Real programs on real pseudo-terminals, driven through `Session`.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use termy::config::{Config, CursorConfig, CursorStyle, Rgb};
use termy::input::keys::KittyFlags;
use termy::pty::{PtySize, SpawnOptions};
use termy::session::palette::Palette;
use termy::session::{
    BlockedOn, CellFlags, EventSink, ProgramState, ProgramStatus, Scroll as ViewScroll,
    SelectionKind, Session, SessionEvent, SessionOptions, Side as CellSide, Snapshot, ViewPoint,
};

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        cols,
        rows,
        cell_width: 9,
        cell_height: 18,
    }
}

fn options(program: &str, args: &[&str]) -> SessionOptions {
    SessionOptions {
        spawn: SpawnOptions {
            program: program.into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: None,
            env: Vec::new(),
            unset: Vec::new(),
            size: size(80, 24),
        },
        scrollback: 1000,
        palette: Palette::from_config(&Config::default().colors),
        cursor: Config::default().cursor,
        capture_raw: 1 << 20,
    }
}

/// Runs `/bin/sh -c script` at 80x24.
fn start(script: &str) -> (Session, Receiver<SessionEvent>) {
    let (events, received) = mpsc::channel();
    let session = Session::spawn(options("/bin/sh", &["-c", script]), Arc::new(events)).unwrap();
    (session, received)
}

/// Waits until the screen contains `needle` and returns the screen.
fn wait_text(session: &Session, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = session.screen_text();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "never saw {needle:?} on the screen:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits for an event that `wanted` accepts; others are dropped.
fn wait_event(
    received: &Receiver<SessionEvent>,
    wanted: impl Fn(&SessionEvent) -> bool,
) -> SessionEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match received.recv_timeout(left) {
            Ok(event) if wanted(&event) => return event,
            Ok(_) => {}
            Err(error) => panic!("the event never came: {error}"),
        }
    }
}

/// Whether no process has this id any more: it has exited and has been collected.
fn is_gone(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == -1 }
}

fn gone_within(pid: u32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while !is_gone(pid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// The screen without any whitespace: what `od -c | tr -d ' \n'` printed, unwrapped.
fn flat(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn echo_round_trip() {
    let (s, _rx) = start("cat");
    s.write(&b"hello\n"[..]);
    let text = wait_text(&s, "hello\nhello");
    assert!(text.starts_with("hello\nhello"), "{text}");
}

#[test]
fn output_is_complete_before_exit_event() {
    for _ in 0..20 {
        let (s, rx) = start("printf 'done-marker'; exit 3");
        assert_eq!(
            wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))),
            SessionEvent::Exited(3)
        );
        assert!(s.screen_text().contains("done-marker"));
        assert_eq!(s.exit_code(), Some(3));
    }
}

#[test]
fn a_lot_of_output_is_complete_before_exit_event() {
    // Far more than the kernel holds for a terminal, so the program is still writing
    // when it is first read, and exits right behind its last byte.
    let (s, rx) = start(
        "i=0; while [ $i -lt 3000 ]; do echo line-$i-padding-padding-padding; i=$((i+1)); done; printf LAST-MARKER; exit 4",
    );
    assert_eq!(
        wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))),
        SessionEvent::Exited(4)
    );
    let raw = String::from_utf8_lossy(&s.take_raw()).into_owned();
    assert!(raw.starts_with("line-0-padding") && raw.ends_with("LAST-MARKER"));
    assert_eq!(raw.matches("\r\n").count(), 3000);
    assert!(s.screen_text().contains("LAST-MARKER"));
}

#[test]
fn exit_by_signal_is_reported_as_a_shell_would() {
    let (s, rx) = start("kill -TERM $$");
    assert_eq!(
        wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))),
        SessionEvent::Exited(128 + libc::SIGTERM)
    );
    assert_eq!(s.exit_code(), Some(128 + libc::SIGTERM));
}

#[test]
fn exit_is_reported_while_a_background_job_keeps_the_terminal_open() {
    // The job ignores the hang-up it is sent and holds the terminal for four seconds.
    let started = Instant::now();
    let (s, rx) = start("(trap '' HUP; sleep 4) & printf started; exit 5");
    assert_eq!(
        wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))),
        SessionEvent::Exited(5)
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(s.screen_text().contains("started"));
}

#[test]
fn a_program_that_closes_its_terminal_has_not_exited() {
    let (s, rx) = start("exec >/dev/null 2>&1 </dev/null; sleep 0.6; exit 7");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.exit_code(), None);
    assert!(!rx.try_iter().any(|e| matches!(e, SessionEvent::Exited(_))));
    assert_eq!(
        wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))),
        SessionEvent::Exited(7)
    );
}

#[test]
fn exit_is_not_reported_while_the_program_runs() {
    let (s, rx) = start("printf up; sleep 2");
    wait_text(&s, "up");
    assert_eq!(s.exit_code(), None);
    assert!(!rx.try_iter().any(|e| matches!(e, SessionEvent::Exited(_))));
}

#[test]
fn resize_reaches_child_and_engine() {
    let (s, _rx) = start("while read x; do stty size; done");
    s.resize(size(100, 30));
    s.write(&b"\n"[..]);
    wait_text(&s, "30 100");
    assert_eq!((s.size().cols, s.size().rows), (100, 30));
    assert_eq!(s.screen_text().split('\n').count(), 30);
}

#[test]
fn tiny_resize_is_clamped() {
    let (s, _rx) = start("while read x; do stty size; done");
    s.resize(size(0, 0));
    assert_eq!((s.size().cols, s.size().rows), (2, 1));
    s.resize(size(80, 24));
    s.write(&b"\n"[..]);
    wait_text(&s, "24 80");
}

#[test]
fn huge_resize_is_clamped() {
    let (s, _rx) = start("while read x; do stty size; done");
    s.resize(size(u16::MAX, u16::MAX));
    let clamped = s.size();
    assert!(
        clamped.cols < 10_000 && clamped.rows < 10_000,
        "{clamped:?}"
    );
    s.write(&b"\n"[..]);
    wait_text(&s, &format!("{} {}", clamped.rows, clamped.cols));
}

#[test]
fn a_tiny_size_at_start_is_clamped() {
    let mut tiny = options("/bin/sh", &["-c", "stty size; sleep 2"]);
    tiny.spawn.size = size(0, 0);
    let (events, _received) = mpsc::channel();
    let s = Session::spawn(tiny, Arc::new(events)).unwrap();
    assert_eq!((s.size().cols, s.size().rows), (2, 1));
    // "1 2" does not fit in two columns; the engine wraps it, the program saw it whole.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let raw = String::from_utf8_lossy(&s.take_raw()).into_owned();
        if raw.contains("1 2") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the program never printed its size"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn queries_are_answered_in_arrival_order() {
    // OSC 11 (background colour), then DA1, then kitty keyboard query, then cursor position.
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033]11;?\\033\\\\\\033[c\\033[?u\\033[6n'; head -c 41 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    let text = wait_text(&s, "R");
    let flat = flat(&text);
    let (osc, da, kitty, cpr) = (
        flat.find("]11;rgb:0f0f/1111/1212").unwrap(),
        flat.find("[?6c").unwrap(),
        flat.find("[?0u").unwrap(),
        flat.find("[1;1R").unwrap(),
    );
    assert!(osc < da && da < kitty && kitty < cpr, "{flat}");
}

/// The answer to "which terminal is this?".
fn version_reply() -> String {
    format!("\x1bP>|termy {}\x1b\\", env!("CARGO_PKG_VERSION"))
}

#[test]
fn the_terminal_says_which_it_is_when_asked() {
    let reply = version_reply();
    let (s, _rx) = start(&format!(
        "stty raw -echo; printf '\\033[>0q'; head -c {} | od -An -c | tr -d ' \\n'; echo; sleep 5",
        reply.len()
    ));
    let text = wait_text(&s, "033\\");
    assert_eq!(
        flat(&text),
        format!("033P>|termy{}033\\", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn a_program_is_told_that_its_status_reports_are_kept() {
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033]7501;?\\033\\\\'; head -c 10 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    let text = wait_text(&s, "033\\");
    assert_eq!(flat(&text), "033]7501;?033\\");
}

#[test]
fn answers_of_all_kinds_come_in_the_order_of_the_questions() {
    // What Claude Code asks at startup: which terminal, keyboard protocol, status
    // reports, and last what every terminal answers. An answer after that last one
    // would be taken for "not supported".
    let total = version_reply().len() + 5 + 10 + 5;
    let (s, _rx) = start(&format!(
        "stty raw -echo; printf '\\033[>0q\\033[?u\\033]7501;?\\007\\033[c'; head -c {total} | od -An -c | tr -d ' \\n'; echo; sleep 5"
    ));
    let text = wait_text(&s, "[?6c");
    let flat = flat(&text);
    let at = |part: &str| {
        flat.find(part)
            .unwrap_or_else(|| panic!("no {part} in {flat}"))
    };
    let (version, keyboard, status, device) =
        (at("P>|termy"), at("[?0u"), at("]7501;?"), at("[?6c"));
    assert!(
        version < keyboard && keyboard < status && status < device,
        "{flat}"
    );
}

#[test]
fn answers_keep_their_order_when_the_device_question_comes_first() {
    let total = 5 + 10 + version_reply().len() + 6;
    let (s, _rx) = start(&format!(
        "stty raw -echo; printf '\\033[c\\033]7501;?\\033\\\\\\033[>q\\033[6n'; head -c {total} | od -An -c | tr -d ' \\n'; echo; sleep 5"
    ));
    let text = wait_text(&s, "R");
    let flat = flat(&text);
    let at = |part: &str| {
        flat.find(part)
            .unwrap_or_else(|| panic!("no {part} in {flat}"))
    };
    let (device, status, version, cursor) =
        (at("[?6c"), at("]7501;?"), at("P>|termy"), at("[1;1R"));
    assert!(
        device < status && status < version && version < cursor,
        "{flat}"
    );
}

#[test]
fn a_question_split_between_two_writes_is_answered_in_its_place() {
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033[?u\\033]75'; sleep 0.2; printf '01;?\\007\\033[c'; head -c 20 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    let text = wait_text(&s, "[?6c");
    assert_eq!(flat(&text), "033[?0u033]7501;?033\\033[?6c");
}

/// Waits for the next report of what the programs are doing.
fn next_status(received: &Receiver<SessionEvent>) -> Option<ProgramStatus> {
    match wait_event(received, |event| matches!(event, SessionEvent::Status(_))) {
        SessionEvent::Status(status) => status,
        _ => unreachable!(),
    }
}

/// Waits until the programs are reported to be in the state `wanted`.
fn wait_status(received: &Receiver<SessionEvent>, wanted: Option<ProgramState>) {
    wait_event(received, |event| {
        matches!(event, SessionEvent::Status(status)
            if status.as_ref().map(|status| status.state) == wanted)
    });
}

/// Runs `/bin/zsh -f`, a shell with job control, and waits for its prompt.
fn start_shell() -> (Session, Receiver<SessionEvent>) {
    let (events, received) = mpsc::channel();
    let mut options = options("/bin/zsh", &["-f"]);
    options.spawn.env = vec![("PS1".into(), "ready> ".into())];
    let session = Session::spawn(options, Arc::new(events)).unwrap();
    wait_text(&session, "ready>");
    (session, received)
}

#[test]
fn a_program_reports_what_it_is_doing() {
    let (s, rx) = start(
        "printf '\\033]7501;state=working:app=agent:progress=40\\033\\\\'; read x; printf '\\033]7501;state=blocked:kind=permission:msg=T0s/\\007'; read x; printf '\\033]7501;state=clear\\033\\\\'; sleep 5",
    );
    assert_eq!(
        next_status(&rx),
        Some(ProgramStatus {
            state: ProgramState::Working,
            progress: Some(40),
            app: Some("agent".into()),
            title: None,
            message: None,
        })
    );
    s.write(&b"\n"[..]);
    assert_eq!(
        next_status(&rx),
        Some(ProgramStatus {
            state: ProgramState::Blocked(Some(BlockedOn::Permission)),
            progress: None,
            app: None,
            title: None,
            message: Some("OK?".into()),
        })
    );
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx), None);
}

#[test]
fn the_most_urgent_report_is_the_one_passed_on() {
    let (s, rx) = start(
        "printf '\\033]7501;state=working\\007'; read x; printf '\\033]7501;state=done:id=task\\007'; read x; printf '\\033]7501;state=working:progress=9\\007\\033]1;fence\\007'; read x; printf '\\033]7501;state=clear:id=task\\007'; sleep 5",
    );
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Working);
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Done);
    s.write(&b"\n"[..]);
    // Work going on elsewhere does not take the place of something finished: nothing
    // is reported for it.
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            SessionEvent::Status(status) => panic!("reported {status:?}"),
            SessionEvent::TabTitle(title) if title == "fence" => break,
            _ => {}
        }
    }
    s.write(&b"\n"[..]);
    assert_eq!(
        next_status(&rx).map(|status| (status.state, status.progress)),
        Some((ProgramState::Working, Some(9)))
    );
}

#[test]
fn a_full_reset_forgets_what_programs_reported() {
    let (s, rx) = start(
        "printf '\\033]7501;state=done\\007\\033]7501;state=error:id=a\\007'; read x; printf '\\033c'; sleep 5",
    );
    wait_status(&rx, Some(ProgramState::Error));
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx), None);
}

#[test]
fn a_new_shell_prompt_ends_what_was_under_way_but_not_what_was_finished() {
    let (s, rx) = start(
        "printf '\\033]7501;state=error:id=a\\007\\033]7501;state=blocked\\007'; read x; printf '\\033]133;A\\007'; read x; printf '\\033]7501;state=working\\007'; read x; printf '\\033]133;A;aid=1\\033\\\\'; read x; printf '\\033]7501;state=clear:id=a\\007'; sleep 5",
    );
    wait_status(&rx, Some(ProgramState::Blocked(None)));
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Error);
    // A program that is working while something failed earlier: the failure stays
    // the status, so the prompt that ends the work changes nothing to report. Taking
    // the failure away after it shows that the work was forgotten.
    s.write(&b"\n\n\n"[..]);
    assert_eq!(next_status(&rx), None);
}

#[test]
fn what_a_program_was_doing_is_forgotten_when_the_shell_takes_the_terminal_back() {
    // A shell with job control puts each command in the foreground of the terminal
    // and takes it back when the command ends, however it ends.
    let (s, rx) = start_shell();
    s.write(
        &b"/bin/sh -c 'printf \"\\033]7501;state=done:id=task\\007\\033]7501;state=blocked\\007\"; read x'\n"[..],
    );
    wait_status(&rx, Some(ProgramState::Blocked(None)));
    // The command ends without clearing anything.
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Done);
}

#[test]
fn reports_last_while_their_program_stays_in_the_foreground() {
    let (s, rx) = start_shell();
    s.write(
        &b"/bin/sh -c 'printf \"\\033]7501;state=working\\007\"; read x; echo more output; printf \"\\033]1;fence\\007\"; read x'\n"[..],
    );
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Working);
    s.write(&b"\n"[..]);
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            SessionEvent::Status(status) => panic!("reported {status:?}"),
            SessionEvent::TabTitle(title) if title == "fence" => break,
            _ => {}
        }
    }
    s.write(&b"\n"[..]);
    assert_eq!(next_status(&rx), None);
}

#[test]
fn what_a_program_was_doing_is_forgotten_before_its_exit_is_reported() {
    let (s, rx) = start("printf '\\033]7501;state=working\\007'; read x; exit 4");
    assert_eq!(next_status(&rx).unwrap().state, ProgramState::Working);
    s.write(&b"\n"[..]);
    let mut seen = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            SessionEvent::Wake => {}
            SessionEvent::Exited(code) => {
                seen.push(SessionEvent::Exited(code));
                break;
            }
            event => seen.push(event),
        }
    }
    assert_eq!(
        seen,
        vec![SessionEvent::Status(None), SessionEvent::Exited(4)]
    );
}

#[test]
fn what_a_program_finished_is_still_known_when_it_has_exited() {
    let (_s, rx) = start("printf '\\033]7501;state=done\\007'; exit 0");
    let mut seen = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            SessionEvent::Wake => {}
            SessionEvent::Exited(code) => {
                seen.push(SessionEvent::Exited(code));
                break;
            }
            event => seen.push(event),
        }
    }
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(
        matches!(&seen[0], SessionEvent::Status(Some(status)) if status.state == ProgramState::Done),
        "{seen:?}"
    );
}

#[test]
fn set_palette_changes_colour_replies() {
    let (s, _rx) = start(
        "stty raw -echo; read -r x; printf '\\033]10;?\\007'; head -c 24 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    let mut colors = Config::default().colors;
    colors.foreground = Rgb::new(0x12, 0x34, 0x56);
    s.set_palette(Palette::from_config(&colors));
    s.write(&b"\n"[..]);
    wait_text(&s, "]10;rgb:1212/3434/5656");
}

#[test]
fn a_colour_the_program_set_is_the_one_reported() {
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033]11;#102030\\007\\033]11;?\\007'; head -c 24 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    wait_text(&s, "]11;rgb:1010/2020/3030");
}

#[test]
fn pixel_size_reply_uses_the_current_size() {
    let (s, _rx) = start(
        "stty raw -echo; read -r x; printf '\\033[14t'; head -c 13 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    s.resize(PtySize {
        cols: 100,
        rows: 30,
        cell_width: 10,
        cell_height: 20,
    });
    s.write(&b"\n"[..]);
    // Height then width, in pixels: 30 rows of 20, 100 columns of 10.
    wait_text(&s, "[4;600;1000t");
}

#[test]
fn the_size_of_a_cell_is_reported_as_it_is_now() {
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033[16t'; head -c 9 | od -An -c | tr -d ' \\n'; echo; read -r x; printf '\\033[14t\\033[16t\\033[c'; head -c 28 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    // Height then width, in pixels.
    wait_text(&s, "033[6;18;9t");
    s.resize(PtySize {
        cols: 100,
        rows: 30,
        cell_width: 10,
        cell_height: 20,
    });
    s.write(&b"\n"[..]);
    // Between the answers to the questions before and after it.
    wait_text(&s, "033[4;600;1000t033[6;20;10t033[?6c");
}

#[test]
fn a_program_cannot_read_the_clipboard() {
    // A clipboard query followed by a device query: only the second is answered.
    let (s, _rx) = start(
        "stty raw -echo; printf '\\033]52;c;?\\007\\033[c'; head -c 5 | od -An -c | tr -d ' \\n'; echo; sleep 5",
    );
    let text = flat(&wait_text(&s, "[?6c"));
    assert!(!text.contains("]52"), "{text}");
}

#[test]
fn synchronized_update_is_released_by_timeout() {
    let (s, _rx) = start("printf '\\033[?2026hSYNCED'; sleep 3");
    let t = Instant::now();
    wait_text(&s, "SYNCED");
    let waited = t.elapsed();
    assert!(
        waited >= Duration::from_millis(100) && waited < Duration::from_millis(1500),
        "{waited:?}"
    );
}

#[test]
fn synchronized_update_times_out_even_while_output_keeps_coming() {
    // The program never ends its update and never pauses for long either.
    let (s, _rx) = start(
        "printf '\\033[?2026hSYNCED'; i=0; while [ $i -lt 400 ]; do printf .; sleep 0.01; i=$((i+1)); done",
    );
    let t = Instant::now();
    wait_text(&s, "SYNCED");
    assert!(
        t.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn a_finished_synchronized_update_shows_at_once() {
    let (s, rx) = start("printf '\\033[?2026hONE\\033[?2026l'; sleep 3");
    let t = Instant::now();
    wait_event(&rx, |e| *e == SessionEvent::Wake);
    assert!(s.screen_text().contains("ONE"));
    assert!(
        t.elapsed() < Duration::from_millis(1500),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn events_from_engine_and_tap() {
    let (_s, rx) = start(
        "printf '\\033]2;my title\\007\\033]1;my tab\\007\\007\\033]9;finished\\007\\033]7;file://h/tmp/x\\007\\033]52;c;aGk=\\007'; sleep 1",
    );
    let mut seen = Vec::new();
    while seen.len() < 6 {
        let e = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if e != SessionEvent::Wake {
            seen.push(e);
        }
    }
    for want in [
        SessionEvent::Title(Some("my title".into())),
        SessionEvent::TabTitle("my tab".into()),
        SessionEvent::Bell,
        SessionEvent::Attention(Some("finished".into())),
        SessionEvent::WorkingDirectory("/tmp/x".into()),
        SessionEvent::ClipboardStore("hi".into()),
    ] {
        assert!(seen.contains(&want), "missing {want:?} in {seen:?}");
    }
}

#[test]
fn titles_are_cleaned_and_an_empty_one_means_none() {
    let (_s, rx) =
        start("printf '\\033]2;one\\302\\233two\\007'; sleep 0.3; printf '\\033]2;\\007'; sleep 1");
    let is_title = |e: &SessionEvent| matches!(e, SessionEvent::Title(_));
    assert_eq!(
        wait_event(&rx, is_title),
        SessionEvent::Title(Some("onetwo".into()))
    );
    assert_eq!(wait_event(&rx, is_title), SessionEvent::Title(None));
}

#[test]
fn either_clipboard_selection_is_the_clipboard() {
    // The Mac has one clipboard; programs that address the "primary" one mean it.
    let (_s, rx) = start("printf '\\033]52;p;aGk=\\007'; sleep 1");
    assert_eq!(
        wait_event(&rx, |e| matches!(e, SessionEvent::ClipboardStore(_))),
        SessionEvent::ClipboardStore("hi".into())
    );
}

#[test]
fn a_change_of_cursor_blinking_is_reported() {
    // "Blinking block", where the cursor starts out steady.
    let (_s, rx) = start("printf '\\033[1 q'; sleep 1");
    wait_event(&rx, |e| *e == SessionEvent::CursorBlinkingChange);
}

#[test]
fn a_burst_of_bells_is_a_few_events() {
    let (s, rx) = start("head -c 30000 /dev/zero | tr '\\0' '\\007'; printf DONE; sleep 1");
    wait_text(&s, "DONE");
    let bells = rx.try_iter().filter(|e| *e == SessionEvent::Bell).count();
    assert!(
        (1..1000).contains(&bells),
        "{bells} bell events for 30000 bells"
    );
}

#[test]
fn output_wakes_the_listener() {
    let (s, rx) = start("printf hello; sleep 2");
    wait_event(&rx, |e| *e == SessionEvent::Wake);
    wait_text(&s, "hello");
}

#[test]
fn modes_follow_the_program() {
    let (s, _rx) = start(
        "printf '\\033[?1049h\\033[?2004h\\033[?1004h\\033[?1h\\033[?1000h\\033[?1006h\\033[>1u\\033[?25lREADY'; sleep 5",
    );
    wait_text(&s, "READY");
    let m = s.modes();
    assert!(
        m.alt_screen && m.bracketed_paste && m.focus_events && m.keys.app_cursor && !m.show_cursor
    );
    assert!(m.mouse.click && m.mouse.sgr && !m.mouse.motion);
    assert_eq!(m.keys.kitty, KittyFlags::DISAMBIGUATE);
    assert!(!s.cursor().visible);
}

#[test]
fn cursor_follows_the_program() {
    let (s, _rx) = start("printf 'ab\\r\\ncde'; sleep 5");
    wait_text(&s, "cde");
    let cursor = s.cursor();
    assert_eq!((cursor.row, cursor.col, cursor.visible), (1, 3, true));
}

#[test]
fn binary_output_does_not_break_session() {
    let (s, _rx) =
        start("head -c 200000 /dev/urandom; printf '\\033c\\033[0mALIVE-MARKER\\n'; sleep 2");
    wait_text(&s, "ALIVE-MARKER");
}

#[test]
fn raw_capture_and_history() {
    let (s, _rx) =
        start("i=0; while [ $i -lt 100 ]; do echo line-$i; i=$((i+1)); done; printf END; sleep 2");
    wait_text(&s, "END");
    let history = s.history_text();
    assert!(
        history.starts_with("line-0\nline-1\n") && history.contains("line-99"),
        "{history}"
    );
    let raw = String::from_utf8_lossy(&s.take_raw()).into_owned();
    assert!(raw.contains("line-0\r\n") && raw.ends_with("END"));
    assert!(s.take_raw().is_empty());
}

#[test]
fn nothing_is_captured_unless_asked() {
    let mut quiet = options("/bin/sh", &["-c", "printf hello; sleep 2"]);
    quiet.capture_raw = 0;
    let (events, _received) = mpsc::channel();
    let s = Session::spawn(quiet, Arc::new(events)).unwrap();
    wait_text(&s, "hello");
    assert!(s.take_raw().is_empty());
}

#[test]
fn hanging_up_ends_the_program_without_waiting() {
    let (session, received) = start("echo ready; exec sleep 30");
    wait_text(&session, "ready");
    let pid = session.pid();
    let asked = Instant::now();
    session.hang_up();
    assert!(
        asked.elapsed() < Duration::from_millis(50),
        "{:?}",
        asked.elapsed()
    );
    // sleep dies of the hang-up, as a shell would report it: 128 and the signal.
    let ended = wait_event(&received, |event| matches!(event, SessionEvent::Exited(_)));
    assert_eq!(ended, SessionEvent::Exited(128 + libc::SIGHUP));
    // A program that has exited is not signalled again: its number may be another's.
    session.hang_up();
    drop(session);
    assert!(gone_within(pid, Duration::from_secs(2)));
}

#[test]
fn drop_hangs_up_the_child_quickly() {
    let (s, _rx) = start("sleep 60");
    let pid = s.pid();
    let t = Instant::now();
    drop(s);
    assert!(t.elapsed() < Duration::from_millis(500));
    std::thread::sleep(Duration::from_millis(300));
    assert!(is_gone(pid)); // gone (and reaped)
}

#[test]
fn drop_ends_a_program_that_is_flooding_the_terminal() {
    let (s, _rx) = start("yes");
    wait_text(&s, "y");
    let pid = s.pid();
    let t = Instant::now();
    drop(s);
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    assert!(gone_within(pid, Duration::from_secs(2)));
}

#[test]
fn a_window_title_is_cut_to_its_limit() {
    let cases = [
        (
            "printf '\\033]2;%s\\007AFTER' \"$(head -c 3000 /dev/zero | tr '\\0' A)\"",
            "A".repeat(1024),
        ),
        // A character that begins within the limit stays whole.
        (
            "printf '\\033]0;%s\u{4e2d}\u{4e2d}\u{4e2d}\\033\\\\AFTER' \"$(head -c 1023 /dev/zero | tr '\\0' A)\"",
            "A".repeat(1023) + "\u{4e2d}",
        ),
    ];
    for (script, expected) in cases {
        let (s, rx) = start(&format!("{script}; sleep 1"));
        // The screen goes on as usual after the title.
        assert!(wait_text(&s, "AFTER").starts_with("AFTER"));
        let titles: Vec<String> = rx
            .try_iter()
            .filter_map(|event| match event {
                SessionEvent::Title(title) => title,
                _ => None,
            })
            .collect();
        assert_eq!(titles, vec![expected]);
    }
}

#[test]
fn drop_ends_a_program_whose_job_still_holds_the_terminal() {
    // The shell dies of the hang-up with output unread and its terminal open elsewhere.
    let (s, _rx) = start("(trap '' HUP; sleep 4) & yes");
    wait_text(&s, "y");
    let pid = s.pid();
    drop(s);
    assert!(gone_within(pid, Duration::from_secs(2)));
}

#[test]
fn drop_ends_a_program_that_was_not_taking_its_input() {
    // Typed-ahead lines nobody reads fill the terminal's input, so the writer is stuck
    // in the middle of them and keeps the terminal open. The shell then dies of the
    // hang-up with output unread and a job holding its terminal: it can only finish
    // exiting if that output is still being read.
    let (s, _rx) = start("(trap '' HUP; sleep 8) & printf READY; sleep 1; yes");
    wait_text(&s, "READY");
    s.write(b"typed ahead\n".repeat(20_000));
    wait_text(&s, "y\ny");
    let pid = s.pid();
    drop(s);
    assert!(gone_within(pid, Duration::from_secs(3)));
}

#[test]
fn drop_reads_what_a_program_writes_on_its_way_out() {
    // The program answers the hang-up with far more output than a terminal holds, and
    // typed-ahead lines keep the writer, and so the terminal, from being let go.
    let (s, _rx) = start(
        "trap 'head -c 200000 /dev/zero | tr \"\\0\" x; exit 0' HUP; printf READY; while :; do sleep 0.05; done",
    );
    wait_text(&s, "READY");
    s.write(b"typed ahead\n".repeat(20_000));
    let pid = s.pid();
    drop(s);
    assert!(gone_within(pid, Duration::from_secs(3)));
}

#[test]
fn nothing_more_is_reported_once_a_dropped_program_is_gone() {
    // The last one has closed its terminal by the time it is dropped: it neither writes
    // nor reads, and only the hang-up reaches it.
    let closes_its_terminal = "exec >/dev/null 2>&1 </dev/null; sleep 60";
    for program in ["sleep 60", "yes", closes_its_terminal] {
        let (s, rx) = start(program);
        if program == "yes" {
            wait_event(&rx, |e| *e == SessionEvent::Wake);
        }
        if program == closes_its_terminal {
            std::thread::sleep(Duration::from_millis(300));
        }
        let pid = s.pid();
        drop(s);
        assert!(gone_within(pid, Duration::from_secs(3)), "{program}");
        // What was under way while it was dropped has arrived by now.
        std::thread::sleep(Duration::from_millis(50));
        let _ = rx.try_iter().count();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rx.try_iter().next(), None, "{program}");
    }
}

#[test]
fn drop_takes_the_terminal_from_a_program_that_ignores_the_hangup() {
    let (s, _rx) = start("trap '' HUP; printf READY; cat");
    wait_text(&s, "READY");
    let pid = s.pid();
    let t = Instant::now();
    drop(s);
    // Dropping never waits long, even for a program that will not go...
    assert!(
        t.elapsed() < Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    // ...but its terminal is gone soon, and reading from it ends the program.
    assert!(gone_within(pid, Duration::from_secs(5)));
}

#[test]
fn drop_after_exit_returns_at_once() {
    let (s, rx) = start("exit 0");
    wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_)));
    let t = Instant::now();
    drop(s);
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn write_after_exit_is_harmless() {
    let (s, rx) = start("exit 0");
    wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_)));
    s.write(vec![b'x'; 100_000]);
    s.resize(size(90, 20));
    assert_eq!(s.exit_code(), Some(0));
}

#[test]
fn input_reaches_a_program_that_was_not_reading_yet() {
    // 60 KB typed ahead while the program sleeps; raw mode, so nothing is line-edited.
    let (s, _rx) = start("stty raw -echo; printf READY; sleep 0.5; head -c 60000 | wc -c; sleep 2");
    wait_text(&s, "READY");
    s.write(vec![b'x'; 60_000]);
    wait_text(&s, "60000");
}

#[test]
fn a_program_that_cannot_start_is_an_error() {
    let (events, _received) = mpsc::channel();
    let missing = options("/nonexistent/termy-no-such-program", &[]);
    let error = Session::spawn(missing, Arc::new(events))
        .err()
        .expect("it cannot start");
    assert!(error.to_string().contains("cannot start"), "{error}");
}

#[test]
fn sessions_run_side_by_side() {
    let sessions: Vec<_> = (0..6)
        .map(|n| start(&format!("printf 'session-{n}'; read x; exit {n}")))
        .collect();
    for (n, (s, _rx)) in sessions.iter().enumerate() {
        wait_text(s, &format!("session-{n}"));
    }
    for (n, (s, rx)) in sessions.iter().enumerate() {
        s.write(&b"\n"[..]);
        assert_eq!(
            wait_event(rx, |e| matches!(e, SessionEvent::Exited(_))),
            SessionEvent::Exited(n as i32)
        );
    }
}

/// What a row of a snapshot reads, without the blanks at its end.
fn row_text(snapshot: &Snapshot, row: usize) -> String {
    let text: String = (0..snapshot.cols)
        .map(|col| snapshot.cell(row, col).c)
        .collect();
    text.trim_end().to_owned()
}

#[test]
fn the_snapshot_shows_what_the_program_printed() {
    let (s, _rx) = start("printf '\\033[31mred'; sleep 5");
    wait_text(&s, "red");
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!(
        (snapshot.cols, snapshot.rows, snapshot.cells.len()),
        (80, 24, 80 * 24)
    );
    assert_eq!(row_text(&snapshot, 0), "red");
    let red = Config::default().colors.red;
    assert!((0..3).all(|col| snapshot.cell(0, col).fg == red));
    assert_eq!(
        snapshot.cursor.map(|cursor| (cursor.row, cursor.col)),
        Some((0, 3))
    );
    // Taken again into a snapshot that already holds something, it is the same.
    let mut again = snapshot.clone();
    s.snapshot(&mut again);
    assert_eq!(again, snapshot);
}

#[test]
fn scrolled_back_the_snapshot_shows_history_and_the_cursor_where_its_line_went() {
    // Thirty lines into ten rows, then the cursor back to the top left corner.
    let script = "i=1; while [ $i -le 30 ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; \
                  printf 'END\\033[H'; sleep 5";
    let (events, _received) = mpsc::channel();
    let mut opts = options("/bin/sh", &["-c", script]);
    opts.spawn.size = size(20, 10);
    let s = Session::spawn(opts, Arc::new(events)).unwrap();
    wait_text(&s, "END");
    let deadline = Instant::now() + Duration::from_secs(5);
    while s.cursor().row != 0 {
        assert!(Instant::now() < deadline, "the cursor never went home");
        std::thread::sleep(Duration::from_millis(10));
    }

    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!(row_text(&snapshot, 0), "line 22");
    assert_eq!(row_text(&snapshot, 9), "END");
    assert_eq!(
        snapshot.cursor.map(|cursor| (cursor.row, cursor.col)),
        Some((0, 0))
    );

    s.term().lock().scroll_display(Scroll::Delta(5));
    s.snapshot(&mut snapshot);
    assert_eq!(row_text(&snapshot, 0), "line 17");
    assert_eq!(row_text(&snapshot, 5), "line 22");
    assert_eq!(
        snapshot.cursor.map(|cursor| (cursor.row, cursor.col)),
        Some((5, 0))
    );

    s.term().lock().scroll_display(Scroll::Delta(5));
    s.snapshot(&mut snapshot);
    assert_eq!(row_text(&snapshot, 0), "line 12");
    assert_eq!(snapshot.cursor, None, "its line is below the screen now");
}

#[test]
fn selected_cells_are_marked() {
    let (s, _rx) = start("printf 'abcdefgh\\r\\nsecond'; sleep 5");
    wait_text(&s, "second");
    {
        let mut engine = s.term().lock();
        let from = Point::new(Line(0), Column(2));
        let mut selection = Selection::new(SelectionType::Simple, from, Side::Left);
        selection.update(Point::new(Line(0), Column(5)), Side::Right);
        engine.selection = Some(selection);
    }
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    let selected = |row: usize| -> Vec<usize> {
        (0..80)
            .filter(|&col| snapshot.cell(row, col).flags.contains(CellFlags::SELECTED))
            .collect()
    };
    assert_eq!(selected(0), [2, 3, 4, 5]);
    assert_eq!(selected(1), [] as [usize; 0]);
}

#[test]
fn the_default_cursor_of_a_session_is_the_configured_one() {
    let (events, _received) = mpsc::channel();
    let mut opts = options(
        "/bin/sh",
        &["-c", "printf 'A'; sleep 1; printf '\\033[2 qB'; sleep 5"],
    );
    opts.cursor = CursorConfig {
        style: CursorStyle::Beam,
        blink: true,
    };
    let s = Session::spawn(opts, Arc::new(events)).unwrap();
    let mut snapshot = Snapshot::default();
    let mut look = |text: &str| {
        wait_text(&s, text);
        s.snapshot(&mut snapshot);
        snapshot
            .cursor
            .map(|cursor| (cursor.style, cursor.blinking))
    };
    assert_eq!(look("A"), Some((CursorStyle::Beam, true)));
    assert_eq!(look("AB"), Some((CursorStyle::Block, false)));
}

/// Runs `/bin/sh -c script` at `cols` x `rows`.
fn start_sized(script: &str, cols: u16, rows: u16) -> (Session, Receiver<SessionEvent>) {
    let (events, received) = mpsc::channel();
    let mut options = options("/bin/sh", &["-c", script]);
    options.spawn.size = size(cols, rows);
    let session = Session::spawn(options, Arc::new(events)).unwrap();
    (session, received)
}

/// Drops the events that have arrived so far.
fn forget(received: &Receiver<SessionEvent>) {
    while received.try_recv().is_ok() {}
}

fn at(row: usize, col: usize) -> ViewPoint {
    ViewPoint { row, col }
}

/// The columns of `row` that are marked as selected.
fn selected_in(snapshot: &Snapshot, row: usize) -> Vec<usize> {
    (0..snapshot.cols)
        .filter(|&col| snapshot.cell(row, col).flags.contains(CellFlags::SELECTED))
        .collect()
}

fn any_selected(snapshot: &Snapshot) -> bool {
    (0..snapshot.rows).any(|row| !selected_in(snapshot, row).is_empty())
}

/// Runs `act` and fails if it took long enough to have waited for something.
fn at_once<T>(what: &str, act: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = act();
    let took = started.elapsed();
    assert!(took < Duration::from_millis(50), "{what} took {took:?}");
    result
}

/// Waits until `done` says so; fails with `what` after five seconds.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The text of the next `Copied` event.
fn next_copied(received: &Receiver<SessionEvent>) -> String {
    match wait_event(received, |event| matches!(event, SessionEvent::Copied(_))) {
        SessionEvent::Copied(text) => text,
        other => unreachable!("{other:?}"),
    }
}

const SIXTY_LINES: &str = "i=0; while [ $i -lt 60 ]; do echo line-$i; i=$((i+1)); done";

#[test]
fn a_snapshot_is_taken_without_waiting() {
    let (s, _rx) = start("printf '\\033[31mred\\033[0m plain'; sleep 5");
    wait_text(&s, "plain");
    let (mut waited, mut tried) = (Snapshot::default(), Snapshot::default());
    s.snapshot(&mut waited);
    assert!(at_once("try_snapshot", || s.try_snapshot(&mut tried)));
    assert_eq!(tried, waited);
    assert_eq!(row_text(&tried, 0), "red plain");
    assert_eq!(tried.scrolled_back, 0);
}

#[test]
fn reconfiguring_changes_history_and_cursor() {
    let (s, _rx) = start("i=0; while [ $i -lt 200 ]; do echo line-$i; i=$((i+1)); done; sleep 30");
    wait_text(&s, "line-199");
    let beam = CursorConfig {
        style: CursorStyle::Beam,
        blink: false,
    };
    s.reconfigure(50, beam);
    let kept = s.history_text().matches("line-").count();
    assert!(kept <= 50 + 24, "{kept} lines kept");
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!(
        snapshot.cursor.map(|cursor| cursor.style),
        Some(CursorStyle::Beam)
    );
}

#[test]
fn reconfiguring_while_busy_waits_its_turn() {
    let (s, _rx) = start("printf ready; sleep 30");
    wait_text(&s, "ready");
    let beam = CursorConfig {
        style: CursorStyle::Beam,
        blink: false,
    };
    let busy = s.term().lock();
    at_once("reconfigure", || s.reconfigure(50, beam));
    drop(busy);
    let mut snapshot = Snapshot::default();
    until("the cursor is a beam", || {
        s.snapshot(&mut snapshot);
        snapshot.cursor.map(|cursor| cursor.style) == Some(CursorStyle::Beam)
    });
}

#[test]
fn the_size_is_answered_while_the_reader_reflows() {
    // 10,000 lines of history, each too long for half the width: a reflow of some
    // milliseconds.
    let mut wide = options(
        "/bin/sh",
        &[
            "-c",
            "yes \"$(printf '%0150d' 0)\" | head -n 10000; echo done; sleep 30",
        ],
    );
    wide.spawn.size = size(160, 40);
    wide.scrollback = 10_000;
    let (events, rx) = mpsc::channel();
    let s = Arc::new(Session::spawn(wide, Arc::new(events)).unwrap());
    until("the output is in", || s.screen_text().contains("done"));
    forget(&rx);
    // Each round: a resize waits for the engine, which the reader then reflows.
    // The size is asked for all the while, from another thread.
    let mut ratios = Vec::new();
    for round in 0..4 {
        let cols = if round % 2 == 0 { 80 } else { 160 };
        let busy = s.term().lock();
        s.resize(size(cols, 40));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asking = {
            let (s, stop) = (Arc::clone(&s), Arc::clone(&stop));
            std::thread::spawn(move || {
                let mut worst = Duration::ZERO;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let asked = Instant::now();
                    let _ = s.size();
                    worst = worst.max(asked.elapsed());
                }
                worst
            })
        };
        std::thread::sleep(Duration::from_millis(10));
        let released = Instant::now();
        drop(busy);
        // Watched closely: the time the reflow took is what the waits compare with.
        while s.size().cols != cols {
            assert!(released.elapsed() < Duration::from_secs(5), "never resized");
            std::thread::sleep(Duration::from_micros(100));
        }
        let reflowed = released.elapsed();
        std::thread::sleep(Duration::from_millis(10));
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let worst = asking.join().unwrap();
        ratios.push(worst.as_secs_f64() / reflowed.as_secs_f64());
    }
    // Waiting for the reflow, `size` would take about as long as it. A thread put
    // aside for a moment can be slow once; not in every round.
    let least = ratios.iter().copied().fold(f64::MAX, f64::min);
    assert!(least < 0.5, "size waited for the reflow: {ratios:?}");
}

#[test]
fn nothing_waits_while_the_engine_is_busy() {
    let (s, rx) = start(&format!("{SIXTY_LINES}; printf 'one two three'; sleep 5"));
    wait_text(&s, "one two three");
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    let before = snapshot.clone();

    let busy = s.term().lock();
    forget(&rx);
    assert!(!at_once("try_snapshot", || s.try_snapshot(&mut snapshot)));
    assert_eq!(
        snapshot, before,
        "a snapshot that was not taken is left as it was"
    );
    at_once("modes", || s.modes());
    at_once("scroll", || s.scroll(ViewScroll::Lines(3)));
    at_once("select", || {
        s.select(SelectionKind::Cells, at(0, 0), CellSide::Left)
    });
    at_once("select_to", || s.select_to(at(0, 6), CellSide::Right));
    at_once("copy_selection", || s.copy_selection());
    at_once("clear_selection", || s.clear_selection());
    at_once("scroll", || s.scroll(ViewScroll::Bottom));
    at_once("clear", || s.clear());
    // Nothing of it can have happened yet.
    let deadline = Instant::now() + Duration::from_millis(100);
    while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        assert!(!matches!(event, SessionEvent::Copied(_)), "{event:?}");
    }
    drop(busy);

    // In the order given: the view went back three lines before the first row was
    // selected and copied, and the history went last. The program printed nothing.
    assert_eq!(next_copied(&rx), "line-34");
    until("the history is gone", || {
        s.history_text() == s.screen_text()
    });
    assert!(s.screen_text().starts_with("one two three\n"));
    s.snapshot(&mut snapshot);
    assert!(!any_selected(&snapshot));
    assert_eq!(snapshot.scrolled_back, 0);
}

#[test]
fn a_snapshot_asked_for_while_busy_comes_after_the_batch() {
    let (s, rx) = start("cat");
    s.write(&b"first\n"[..]);
    wait_text(&s, "first\nfirst");
    let mut snapshot = Snapshot::default();

    // The reader finds the engine taken when the echo of this arrives.
    let busy = s.term().lock();
    forget(&rx);
    s.write(&b"second\n"[..]);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!s.try_snapshot(&mut snapshot), "the engine is busy");
    drop(busy);

    // Its batch done, the reader leaves a snapshot and says so; that one can be had
    // while the engine is busy.
    until("a snapshot with the new output", || {
        let _ = rx.recv_timeout(Duration::from_millis(200));
        let busy = s.term().lock();
        let taken = s.try_snapshot(&mut snapshot);
        drop(busy);
        taken && row_text(&snapshot, 3) == "second"
    });
    assert_eq!(row_text(&snapshot, 0), "first");
    assert_eq!(row_text(&snapshot, 2), "second");
}

#[test]
fn a_snapshot_left_behind_is_not_taken_for_a_newer_one() {
    let (s, rx) = start("cat");
    s.write(&b"one\n"[..]);
    wait_text(&s, "one\none");
    let mut snapshot = Snapshot::default();
    // Ask while busy, so that the reader leaves a snapshot of this screen.
    let busy = s.term().lock();
    forget(&rx);
    assert!(!s.try_snapshot(&mut snapshot));
    drop(busy);
    wait_event(&rx, |event| *event == SessionEvent::Wake);

    // A fresher one is taken from the free engine once there is more on the screen.
    s.write(&b"two\n"[..]);
    wait_text(&s, "two\ntwo");
    assert!(s.try_snapshot(&mut snapshot));
    assert_eq!(row_text(&snapshot, 3), "two");

    // What the reader left before that is older, and is not given out any more.
    let busy = s.term().lock();
    assert!(!s.try_snapshot(&mut snapshot));
    drop(busy);
    assert_eq!(row_text(&snapshot, 3), "two");
}

#[test]
fn modes_are_those_of_the_last_batch() {
    let (quiet, _rx) = start("sleep 5");
    let modes = quiet.modes();
    assert!(modes.show_cursor && !modes.bracketed_paste && !modes.alt_screen);

    let (s, _rx) = start("printf '\\033[?2004h\\033[?1004h'; printf ready; sleep 5");
    wait_text(&s, "ready");
    let busy = s.term().lock();
    let modes = at_once("modes", || s.modes());
    drop(busy);
    assert!(modes.bracketed_paste && modes.focus_events && modes.show_cursor);
    assert!(!modes.alt_screen);
}

#[test]
fn modes_follow_a_synchronized_update_that_ran_out_of_time() {
    // The mode is set inside an update that the program never ends.
    let (s, _rx) = start("printf '\\033[?2026h\\033[?2004hheld'; sleep 5");
    wait_text(&s, "held");
    assert!(s.modes().bracketed_paste);
}

#[test]
fn changes_made_after_the_program_exited_still_happen() {
    let (s, rx) = start(&format!("{SIXTY_LINES}; printf 'the end'"));
    wait_event(&rx, |event| matches!(event, SessionEvent::Exited(_)));
    let mut snapshot = Snapshot::default();

    s.scroll(ViewScroll::Lines(5));
    assert!(s.try_snapshot(&mut snapshot));
    assert_eq!(snapshot.scrolled_back, 5);
    assert_eq!(row_text(&snapshot, 0), "line-32");

    s.select(SelectionKind::Cells, at(0, 0), CellSide::Left);
    s.select_to(at(0, 3), CellSide::Right);
    s.copy_selection();
    assert_eq!(next_copied(&rx), "line");

    s.resize(size(60, 20));
    assert_eq!(s.size(), size(60, 20));
    assert!(s.try_snapshot(&mut snapshot));
    assert_eq!((snapshot.cols, snapshot.rows), (60, 20));
}

#[test]
fn scrolling_moves_the_view_and_output_does_not_move_it_back() {
    let (s, _rx) = start_sized(
        "i=0; while [ $i -lt 100 ]; do echo line-$i; i=$((i+1)); done; printf END; read x; echo more-1; echo more-2; printf DONE; sleep 5",
        80,
        10,
    );
    wait_text(&s, "END");
    let mut snapshot = Snapshot::default();
    let mut look = || {
        s.snapshot(&mut snapshot);
        (
            snapshot.scrolled_back,
            row_text(&snapshot, 0),
            row_text(&snapshot, 9),
        )
    };
    assert_eq!(look(), (0, "line-91".into(), "END".into()));

    s.scroll(ViewScroll::PageUp);
    assert_eq!(look(), (10, "line-81".into(), "line-90".into()));

    // More output scrolls the screen; the view stays on its text.
    s.write(&b"\n"[..]);
    until("the rest of the output", || {
        s.history_text().contains("DONE")
    });
    assert_eq!(look(), (13, "line-81".into(), "line-90".into()));

    s.scroll(ViewScroll::Bottom);
    let (back, _, last) = look();
    assert_eq!((back, last.as_str()), (0, "DONE"));

    s.scroll(ViewScroll::Lines(1000));
    let (top, first, _) = look();
    assert_eq!((top, first.as_str()), (94, "line-0"));
    s.scroll(ViewScroll::Lines(i32::MAX));
    assert_eq!(look().0, top, "it stops at the top");
    s.scroll(ViewScroll::Lines(-3));
    assert_eq!(look(), (top - 3, "line-3".into(), "line-12".into()));
    s.scroll(ViewScroll::PageDown);
    assert_eq!(look().0, top - 13);
    s.scroll(ViewScroll::Top);
    assert_eq!(look().0, top);
    s.scroll(ViewScroll::Lines(i32::MIN));
    assert_eq!(look().0, 0, "and at the bottom");
    s.scroll(ViewScroll::PageDown);
    assert_eq!(look().0, 0);
}

#[test]
fn cells_words_and_lines_are_selected() {
    let (s, rx) = start("printf 'one two-three  four\\r\\nsecond line'; sleep 5");
    wait_text(&s, "second line");
    let mut snapshot = Snapshot::default();
    let copied = || {
        s.copy_selection();
        next_copied(&rx)
    };

    s.select(SelectionKind::Cells, at(0, 2), CellSide::Left);
    s.select_to(at(0, 5), CellSide::Right);
    assert_eq!(copied(), "e tw");
    s.snapshot(&mut snapshot);
    assert_eq!(selected_in(&snapshot, 0), [2, 3, 4, 5]);
    assert_eq!(selected_in(&snapshot, 1), [] as [usize; 0]);

    // The half of the cell decides whether the cell is in.
    s.select(SelectionKind::Cells, at(0, 2), CellSide::Right);
    s.select_to(at(0, 5), CellSide::Left);
    assert_eq!(copied(), " t");

    // Backwards, and over a line end.
    s.select(SelectionKind::Cells, at(1, 5), CellSide::Right);
    s.select_to(at(0, 15), CellSide::Left);
    assert_eq!(copied(), "four\nsecond");

    s.select(SelectionKind::Words, at(0, 5), CellSide::Left);
    assert_eq!(copied(), "two-three");
    s.snapshot(&mut snapshot);
    assert_eq!(selected_in(&snapshot, 0), (4..13).collect::<Vec<_>>());
    // By words from there on.
    s.select_to(at(0, 16), CellSide::Left);
    assert_eq!(copied(), "two-three  four");

    s.select(SelectionKind::Lines, at(0, 5), CellSide::Left);
    assert_eq!(copied(), "one two-three  four");
    s.snapshot(&mut snapshot);
    assert_eq!(selected_in(&snapshot, 0).len(), 80);
    assert_eq!(selected_in(&snapshot, 1), [] as [usize; 0]);
    s.select_to(at(1, 0), CellSide::Left);
    assert_eq!(copied(), "one two-three  four\nsecond line");

    s.clear_selection();
    s.snapshot(&mut snapshot);
    assert!(!any_selected(&snapshot));
}

#[test]
fn a_line_that_wraps_is_copied_as_one() {
    let (s, rx) = start_sized("printf 'abcdefghijklmnopqrstuvwxyz'; sleep 5", 10, 5);
    wait_text(&s, "uvwxyz");
    s.select(SelectionKind::Lines, at(1, 3), CellSide::Left);
    s.copy_selection();
    assert_eq!(next_copied(&rx), "abcdefghijklmnopqrstuvwxyz");
}

#[test]
fn a_selection_follows_its_text_when_output_scrolls() {
    let (s, _rx) = start_sized(
        "printf '\\n\\n\\ntop word here'; read x; echo a; echo b; echo c; printf MARK; sleep 5",
        80,
        6,
    );
    wait_text(&s, "top word here");
    let mut snapshot = Snapshot::default();
    s.select(SelectionKind::Words, at(3, 5), CellSide::Left);
    s.snapshot(&mut snapshot);
    assert_eq!(selected_in(&snapshot, 3), [4, 5, 6, 7]);

    s.write(&b"\n"[..]);
    wait_text(&s, "MARK");
    s.snapshot(&mut snapshot);
    assert_eq!(row_text(&snapshot, 1), "top word here");
    assert_eq!(selected_in(&snapshot, 1), [4, 5, 6, 7]);
    assert_eq!(selected_in(&snapshot, 3), [] as [usize; 0]);
}

#[test]
fn a_click_without_a_drag_selects_nothing() {
    let (s, rx) = start("printf 'some text'; sleep 5");
    wait_text(&s, "some text");
    s.select(SelectionKind::Cells, at(0, 2), CellSide::Left);
    s.copy_selection();
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert!(!any_selected(&snapshot));

    // The next thing copied is the next thing reported: the click reported nothing.
    forget(&rx);
    s.select(SelectionKind::Words, at(0, 0), CellSide::Left);
    s.copy_selection();
    let reported: Vec<SessionEvent> = rx.try_iter().collect();
    assert_eq!(reported, [SessionEvent::Copied("some".into())]);

    // Without a selection there is no end to move.
    s.clear_selection();
    s.select_to(at(0, 6), CellSide::Right);
    s.copy_selection();
    s.snapshot(&mut snapshot);
    assert!(!any_selected(&snapshot));
    assert_eq!(rx.try_iter().count(), 0);
}

#[test]
fn selecting_outside_the_screen_is_clamped() {
    let (s, rx) = start("printf 'abc'; sleep 5");
    wait_text(&s, "abc");
    s.select(SelectionKind::Cells, at(0, 1), CellSide::Left);
    s.select_to(at(999, 999), CellSide::Right);
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!(selected_in(&snapshot, 0), (1..80).collect::<Vec<_>>());
    assert_eq!(selected_in(&snapshot, 23).len(), 80);
    s.copy_selection();
    assert_eq!(next_copied(&rx).trim_end_matches('\n'), "bc");

    for kind in [
        SelectionKind::Cells,
        SelectionKind::Words,
        SelectionKind::Lines,
    ] {
        s.select(kind, at(usize::MAX, usize::MAX), CellSide::Right);
        s.select_to(at(usize::MAX, 0), CellSide::Left);
        s.snapshot(&mut snapshot);
        assert!(!selected_in(&snapshot, 23).is_empty(), "{kind:?}");
        // Both ends beyond the last column: the engine counts on from a column.
        s.select(kind, at(0, usize::MAX), CellSide::Right);
        s.select_to(at(0, usize::MAX), CellSide::Left);
        s.snapshot(&mut snapshot);
        assert!(selected_in(&snapshot, 0).contains(&79), "{kind:?}");
    }
}

#[test]
fn clear_keeps_the_line_of_the_cursor() {
    let (s, _rx) = start(&format!(
        "{SIXTY_LINES}; printf 'prompt$ '; read x; printf 'got-%s' \"$x\"; sleep 5"
    ));
    wait_text(&s, "prompt$");
    assert!(!s.take_raw().is_empty());
    s.select(SelectionKind::Lines, at(3, 0), CellSide::Left);
    s.scroll(ViewScroll::Lines(7));

    s.clear();
    assert_eq!(s.history_text(), s.screen_text(), "no scrollback is left");
    assert_eq!(s.screen_text().trim_end(), "prompt$");
    let cursor = s.cursor();
    assert_eq!((cursor.row, cursor.col), (0, 8));
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!(snapshot.scrolled_back, 0);
    assert!(!any_selected(&snapshot));
    assert_eq!(row_text(&snapshot, 0), "prompt$");

    // The program was told nothing, and goes on where its cursor is.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(s.take_raw(), b"");
    s.write(&b"word\n"[..]);
    let screen = wait_text(&s, "got-word");
    assert!(screen.starts_with("prompt$ word\ngot-word"), "{screen}");
}

#[test]
fn clear_keeps_a_line_that_wraps_whole() {
    let (s, _rx) = start_sized(
        "echo one; echo two; printf 'abcdefghijklmnopqrstuvwxyz'; sleep 5",
        10,
        5,
    );
    wait_text(&s, "uvwxyz");
    s.clear();
    assert_eq!(s.history_text(), "abcdefghij\nklmnopqrst\nuvwxyz\n\n");
    let cursor = s.cursor();
    assert_eq!((cursor.row, cursor.col), (2, 6));
}

#[test]
fn clear_on_the_first_line_only_drops_the_scrollback() {
    let (s, _rx) = start_sized(
        "i=0; while [ $i -lt 9 ]; do echo line-$i; i=$((i+1)); done; printf '\\033[Htop'; sleep 5",
        20,
        4,
    );
    wait_text(&s, "top");
    let before = s.screen_text();
    assert!(s.history_text().len() > before.len());
    s.clear();
    assert_eq!(s.screen_text(), before);
    assert_eq!(s.history_text(), before);
}

#[test]
fn clear_leaves_a_full_screen_program_alone() {
    let (s, _rx) = start(&format!(
        "{SIXTY_LINES}; printf '\\033[?1049h\\033[Hfull screen\\r\\nprogram'; read x; printf '\\033[?1049l'; printf back; sleep 5"
    ));
    wait_text(&s, "program");
    let before = s.screen_text();
    s.clear();
    assert_eq!(s.screen_text(), before);
    s.write(&b"\n"[..]);
    wait_text(&s, "back");
    assert!(
        s.history_text().contains("line-0\n"),
        "its scrollback is as it was"
    );
}

#[test]
fn a_resize_while_busy_reaches_the_program() {
    let (s, _rx) = start("trap 'stty size' WINCH; printf ready; while :; do sleep 0.05; done");
    wait_text(&s, "ready");
    let busy = s.term().lock();
    at_once("resize", || s.resize(size(70, 30)));
    at_once("resize", || s.resize(size(60, 20)));
    assert_eq!(s.size(), size(80, 24), "not before the engine is free");
    drop(busy);
    wait_text(&s, "20 60");
    assert_eq!(s.size(), size(60, 20));
    assert!(
        !s.screen_text().contains("30 70"),
        "only the last of the sizes asked for meanwhile"
    );
    let mut snapshot = Snapshot::default();
    s.snapshot(&mut snapshot);
    assert_eq!((snapshot.cols, snapshot.rows), (60, 20));

    // And again: the reader can be asked more than once.
    let busy = s.term().lock();
    s.resize(size(50, 15));
    drop(busy);
    wait_text(&s, "15 50");
}

#[test]
fn a_change_waits_its_turn_behind_what_is_queued() {
    let (s, rx) = start("printf 'first second'; sleep 5");
    wait_text(&s, "first second");
    // The reader is kept from the engine by its place in the line for it, so that
    // the engine can be free while a change still waits in the queue.
    let line = s.term().lease();
    let busy = s.term().lock_unfair();
    s.select(SelectionKind::Words, at(0, 0), CellSide::Left);
    drop(busy);
    // The engine is free now. These two must not overtake the selection they are for.
    s.select_to(at(0, 8), CellSide::Left);
    s.copy_selection();
    assert!(!s.settle(Duration::from_millis(50)));
    drop(line);
    assert_eq!(next_copied(&rx), "first second");
}

#[test]
fn after_the_end_a_change_waits_for_the_engine_itself() {
    let (s, rx) = start(&format!("{SIXTY_LINES}; printf 'the end'"));
    wait_event(&rx, |event| matches!(event, SessionEvent::Exited(_)));
    // Nobody is left to take a change from the queue.
    let busy = s.term().lock();
    std::thread::scope(|scope| {
        let change = scope.spawn(|| {
            s.scroll(ViewScroll::Lines(5));
            s.resize(size(60, 20));
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!change.is_finished());
        drop(busy);
    });
    let mut snapshot = Snapshot::default();
    assert!(s.try_snapshot(&mut snapshot));
    assert_eq!((snapshot.cols, snapshot.rows), (60, 20));
    assert!(snapshot.scrolled_back > 0);
}

#[test]
fn settling_waits_for_what_was_asked() {
    let (s, _rx) = start("sleep 5");
    let busy = s.term().lock();
    s.resize(size(50, 12));
    s.scroll(ViewScroll::Top);
    assert!(!s.settle(Duration::from_millis(50)), "the engine is taken");
    drop(busy);
    assert!(s.settle(Duration::from_secs(5)));
    assert_eq!(s.size(), size(50, 12));
    // With nothing asked there is nothing to wait for.
    assert!(at_once("settle", || s.settle(Duration::ZERO)));
}

/// A sink that fails on a bell, as a defect in whatever takes the events would.
struct FailsOnBell(mpsc::Sender<SessionEvent>);

impl EventSink for FailsOnBell {
    fn send(&self, event: SessionEvent) {
        assert!(event != SessionEvent::Bell, "this sink cannot take a bell");
        let _ = self.0.send(event);
    }
}

#[test]
fn a_reader_that_fails_ends_its_session() {
    let (events, rx) = mpsc::channel();
    let script = "printf 'before'; read x; printf '\\007after'; sleep 30";
    let s = Session::spawn(
        options("/bin/sh", &["-c", script]),
        Arc::new(FailsOnBell(events)),
    )
    .unwrap();
    wait_text(&s, "before");
    let pid = s.pid();
    let busy = s.term().lock();
    s.scroll(ViewScroll::Lines(1));
    s.write(&b"\n"[..]);
    drop(busy);
    // The program is hung up on, and the session says at once that it is over.
    assert_eq!(
        wait_event(&rx, |event| matches!(event, SessionEvent::Exited(_))),
        SessionEvent::Exited(-1)
    );
    assert!(gone_within(pid, Duration::from_secs(3)));
    // What is asked of the session afterwards still happens, without waiting.
    let mut snapshot = Snapshot::default();
    assert!(at_once("try_snapshot", || s.try_snapshot(&mut snapshot)));
    at_once("scroll", || s.scroll(ViewScroll::Lines(1)));
    at_once("resize", || s.resize(size(40, 10)));
    assert_eq!(s.size(), size(40, 10));
    assert!(s.settle(Duration::from_secs(1)));
    // Also when it finds the engine taken: nobody would take it from the queue.
    let busy = s.term().lock();
    std::thread::scope(|scope| {
        scope.spawn(|| s.resize(size(30, 8)));
        std::thread::sleep(Duration::from_millis(50));
        drop(busy);
    });
    assert_eq!(s.size(), size(30, 8));
}

#[test]
fn a_window_reflows_on_the_reader_and_delivers_only_the_latest_size() {
    let (s, rx) = start(&format!(
        "{SIXTY_LINES}; printf ready; while read line; do stty size; done"
    ));
    wait_text(&s, "ready");
    let lease = s.term().lease();
    forget(&rx);
    s.resize_window(size(25, 12));
    s.resize_window(size(57, 21));
    assert_eq!(s.size(), size(80, 24));
    drop(lease);
    wait_event(&rx, |event| matches!(event, SessionEvent::Wake));
    assert!(s.settle(Duration::from_secs(5)));
    assert_eq!(s.size(), size(57, 21));
    s.write(&b"\n"[..]);
    wait_text(&s, "21 57");
    assert!(s.history_text().contains("line-0\nline-1"));
}

mod perf;

/// Each line is exactly 64 bytes on the wire, including the CR and LF.
/// Include spawn, parsing, scrollback and observing the final marker.
#[test]
#[ignore = "measure real PTY output in a release build"]
fn bulk_pty_latency() {
    let mut times = Vec::new();
    for _ in 0..7 {
        let script = r#"yes "$(printf %062d 0)" | head -n 131072; printf PTY_DONE; exec sleep 60"#;
        let mut opts = options("/bin/sh", &["-c", script]);
        opts.capture_raw = 0;
        opts.scrollback = 10_000;
        let (tx, _rx) = mpsc::channel();
        let start = Instant::now();
        let s = Session::spawn(opts, Arc::new(tx)).unwrap();
        wait_text(&s, "PTY_DONE");
        times.push(start.elapsed().as_secs_f64() * 1000.);
        let line = "0".repeat(62);
        assert!(s.history_text().lines().filter(|&row| row == line).count() >= 10_000);
    }
    let median = perf::report("8 MiB through PTY", &times);
    assert!(median < 1000., "less than 8 MiB/s");
}

#[test]
#[ignore = "release timing for responsive window resizes with a long transcript"]
fn resize_latency() {
    for lines in [10_000, 100_000] {
        let (mut calling, mut settling) = (Vec::new(), Vec::new());
        for _ in 0..5 {
            let script = format!(
                "yes \"$(printf %0150d 0)\" | head -n {lines}; printf ready; exec sleep 60"
            );
            let mut opts = options("/bin/sh", &["-c", &script]);
            opts.spawn.size = size(160, 40);
            opts.scrollback = lines;
            opts.capture_raw = 0;
            let (tx, _rx) = mpsc::channel();
            let s = Session::spawn(opts, Arc::new(tx)).unwrap();
            wait_text(&s, "ready");
            let start = Instant::now();
            s.resize_window(size(80, 40));
            let elapsed = start.elapsed();
            assert!(s.settle(Duration::from_secs(10)));
            let total = start.elapsed();
            assert_eq!(s.size(), size(80, 40));
            assert!(s.screen_text().contains("ready"));
            calling.push(elapsed.as_secs_f64() * 1000.);
            settling.push(total.as_secs_f64() * 1000.);
        }
        let latency = perf::report(&format!("Resize {lines} caller"), &calling);
        let total = perf::report(&format!("Resize {lines} settled"), &settling);
        assert!(
            latency < 4. && calling.iter().all(|&ms| ms < 16.),
            "slow UI resize"
        );
        assert!(total < 1500., "reflow took {total} ms");
    }
}

#[test]
fn find_wraps_through_scrollback_and_handles_literals_and_wide_cells() {
    use termy::session::Find;
    let (s, _) = start(
        "echo 'older A.[界'; echo 'aX[界'; echo 'newer a.[界'; yes plain | head -60; echo done; exec sleep 30",
    );
    wait_text(&s, "done");
    let lease = s.term().lease();
    s.find("noise", Find::Latest);
    s.find("a.[界", Find::Latest);
    drop(lease);
    let selection = || {
        assert!(s.settle(Duration::from_secs(3)));
        s.term().lock().selection_to_string()
    };
    assert_eq!(selection().as_deref(), Some("a.[界"));
    let mut view = Snapshot::default();
    s.snapshot(&mut view);
    assert!(view.scrolled_back > 0);
    assert!(view.cells.chunks(view.cols).any(|row| {
        row.iter()
            .map(|c| c.c)
            .collect::<String>()
            .contains("newer")
    }));
    for (direction, expected) in [
        (Find::Older, "A.[界"),
        (Find::Older, "a.[界"),
        (Find::Newer, "A.[界"),
    ] {
        s.find("a.[界", direction);
        assert_eq!(selection().as_deref(), Some(expected));
    }
    s.find("no match", Find::Latest);
    assert!(selection().is_none());
}

#[test]
fn damage_hints_cover_changes_and_full_frames_survive_resize_and_scrolling() {
    let (s, _) = start("echo ready; stty raw -echo; exec cat");
    wait_text(&s, "ready");
    let (mut screen, mut rows) = (Snapshot::default(), Vec::new());
    let refresh = |screen: &mut Snapshot, rows: &mut Vec<bool>| {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !s.try_snapshot_window(screen, rows) {
            assert!(Instant::now() < deadline);
        }
        let mut full = Snapshot::default();
        s.snapshot(&mut full);
        assert_eq!(*screen, full);
    };
    refresh(&mut screen, &mut rows);
    assert!(rows.is_empty());
    s.write(&b"\x1b[10;4Hupdate"[..]);
    wait_text(&s, "update");
    refresh(&mut screen, &mut rows);
    assert!(rows[9]);
    assert!(rows.iter().filter(|&&r| r).count() <= 3);
    s.resize_window(size(100, 40));
    assert!(s.settle(Duration::from_secs(3)));
    refresh(&mut screen, &mut rows);
    assert!(rows.is_empty());
    s.write(vec![b'\n'; 80]);
    s.write(&b"bottom"[..]);
    wait_text(&s, "bottom");
    s.scroll(ViewScroll::Top);
    assert!(s.settle(Duration::from_secs(3)));
    refresh(&mut screen, &mut rows);
    assert!(rows.is_empty() && screen.scrolled_back > 0);
}

/// Exchange input with an actual child, including progress, a table and a
/// code block. Synchronize on content so no update can be silently skipped.
fn agent_conversation() -> (Vec<f64>, Vec<f64>) {
    let (tx, rx) = mpsc::channel();
    let script = include_str!("fixtures/agent.py");
    let s = Session::spawn(
        options("/usr/bin/python3", &["-I", "-c", script]),
        Arc::new(tx),
    )
    .unwrap();
    let wait = |mark: &str| {
        let start = Instant::now();
        loop {
            let text = s.screen_text();
            if text.contains(mark) {
                return text;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5) && s.exit_code().is_none(),
                "missing {mark}, got {text}"
            );
            let _ = rx.recv_timeout(Duration::from_millis(10));
        }
    };
    wait("Offline assistant");
    let mut first = Vec::new();
    let mut stream = Vec::new();
    for n in 1..=12 {
        let question = format!("render {n:02}");
        s.write(question.as_bytes().to_vec());
        let text = wait(&question);
        assert_eq!(text.matches(&question).count(), 1);
        for (index, mark) in ["Working", "Answer", "Complete"].iter().enumerate() {
            let start = Instant::now();
            s.write(if index == 0 { &b"\r"[..] } else { &b"+"[..] });
            let screen = wait(&format!("{mark} {n:02}"));
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            if index == 0 {
                first.push(elapsed);
            } else {
                stream.push(elapsed);
                assert!(screen.contains("日本語") && !screen.contains("Working"));
            }
            if index == 2 {
                assert!(screen.contains(&format!("let result = {};", n * n)));
                let mut snapshot = Snapshot::default();
                s.snapshot(&mut snapshot);
                assert!(snapshot.cell(4, 0).flags.contains(CellFlags::BOLD));
                assert_eq!(snapshot.cell(10, 0).fg, Config::default().colors.cyan);
            }
        }
        s.write(&b"+"[..]);
        let fresh = wait(&format!("Offline assistant {n:02}"));
        assert!(!fresh.contains("Complete") && !fresh.contains("日本語"));
    }
    s.write(&b"!"[..]);
    wait("Restored");
    assert!(!s.modes().alt_screen);
    (first, stream)
}

#[test]
fn every_assistant_update_is_visible_and_the_shell_screen_returns() {
    agent_conversation();
}

#[test]
#[ignore = "time twelve offline assistant turns on a real PTY"]
fn agent_pty_latency() {
    let (first, stream) = agent_conversation();
    assert!(perf::report("Assistant PTY first update", &first) < 25.);
    assert!(perf::report("Assistant PTY streamed update", &stream) < 25.);
}

#[test]
fn retained_window_tracks_selection_clear_palette_and_other_consumers() {
    use termy::session::WindowSnapshot;
    let (s, _) = start("stty raw -echo; printf ready; exec cat");
    wait_text(&s, "ready");
    let refresh = |frame: &mut WindowSnapshot| {
        assert!(s.settle(Duration::from_secs(3)));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !s.update_window(frame) {
            assert!(Instant::now() < deadline);
        }
        let mut full = Snapshot::default();
        s.snapshot(&mut full);
        assert_eq!(frame.screen, full);
    };
    let (mut a, mut b) = (WindowSnapshot::default(), WindowSnapshot::default());
    refresh(&mut a);
    s.write(&b"\x1b[4;1Hline4\x1b[6;1Hline6"[..]);
    wait_text(&s, "line6");
    refresh(&mut b);
    refresh(&mut a);
    // A view reused by a different session must forget its original rows
    // even if both sessions happen to have the same dimensions.
    let (other, _) = start("stty raw -echo; printf other; exec cat");
    wait_text(&other, "other");
    assert!(other.settle(Duration::from_secs(3)));
    assert!(other.update_window(&mut a));
    assert_eq!(a.screen.cell(0, 0).c, 'o');
    refresh(&mut a);
    assert_eq!(a.screen.cell(0, 0).c, 'r');
    s.select(
        SelectionKind::Cells,
        ViewPoint { row: 0, col: 0 },
        CellSide::Left,
    );
    s.select_to(ViewPoint { row: 3, col: 5 }, CellSide::Right);
    refresh(&mut a);
    assert!(a.screen.cell(0, 0).flags.contains(CellFlags::SELECTED));
    s.clear_selection();
    refresh(&mut a);
    let mut colors = Config::default().colors;
    colors.foreground = Rgb::new(6, 7, 8);
    s.set_palette(Palette::from_config(&colors));
    refresh(&mut a);
    assert_eq!(a.screen.cell(0, 0).fg, colors.foreground);
    s.clear();
    refresh(&mut a);
    assert_eq!(a.screen.cell(0, 0).c, 'l');
}

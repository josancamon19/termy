#![cfg(feature = "automation")]

//! The spec's compatibility matrix (section 9.4): the real Claude Code and Codex in
//! the real app, started hidden, driven as a person would drive them. They use the
//! user's sign-in, the cheapest models and one-sentence prompts, and run only when
//! asked:
//!
//! ```text
//! TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture --test-threads 1
//! ```
//!
//! Each test says how many prompts it sends. Settings are given for the run only
//! (`claude --settings`, `codex -c`); no file of either agent is written by a test.

mod common;

use std::time::Duration;

use common::*;

/// The arrows' characters, as AppKit gives them.
const LEFT: &str = "\u{f702}";
const RIGHT: &str = "\u{f703}";
use serde_json::Value;
use termy::control::{Request, request};

/// The modes the agent left on, as the session has them.
fn modes(app: &App) -> Value {
    serde_json::from_str(&app.ok(&Request::Modes)).unwrap()
}

/// Whether a program asked for any mouse reports.
fn takes_the_mouse(modes: &Value) -> bool {
    ["click", "drag", "motion"]
        .iter()
        .any(|kind| modes["mouse"][kind] == true)
}

/// Ctrl+C, as the keyboard sends it.
fn ctrl_c(app: &App) {
    tap(app, code::C, "\u{3}", "c", "ctrl");
}

/// Leaves an agent with Ctrl+C, pressed again until it goes (an agent may go at the
/// first press, when one just before it armed it), and waits for the app to end.
fn leave_with_ctrl_c(mut app: App) {
    for _ in 0..4 {
        for up in [false, true] {
            // The app may be gone already, and its socket with it.
            let _ = request(
                &app.socket,
                &ns_key(code::C, "\u{3}", "c", "ctrl", up, false),
            );
        }
        if let Some(status) = app.ended_within(Duration::from_millis(1500)) {
            assert_eq!(status.code(), Some(0), "{}", app.stderr());
            return;
        }
    }
    panic!("the app did not end with the agent: {}", app.stderr());
}

/// No prompt sent.
#[test]
fn claude_starts_and_leaves_cleanly_in_both_renderers() {
    if !wanted("claude_starts_and_leaves_cleanly_in_both_renderers") {
        return;
    }
    for (renderer, full_screen) in [
        ("CLAUDE_CODE_NO_FLICKER", true),
        ("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", false),
    ] {
        let app = App::start_agent(&claude(&[], &[(renderer, "1")]), None);
        let screen = app.wait_until("the input box", false, claude_ready);
        assert_nothing_leaked(&screen);
        app.wait_for_status("Idle");
        let modes = modes(&app);
        assert_eq!(modes["alt_screen"], full_screen, "{renderer}: {modes}");
        assert_eq!(takes_the_mouse(&modes), full_screen, "{renderer}: {modes}");
        leave_with_ctrl_c(app);
    }
}

/// No prompt sent.
#[test]
fn codex_starts_and_leaves_cleanly_inline_and_full_screen() {
    if !wanted("codex_starts_and_leaves_cleanly_inline_and_full_screen") {
        return;
    }
    for (args, full_screen) in [(&[][..], true), (&["--no-alt-screen"][..], false)] {
        let app = App::start_agent(&codex(args), None);
        let screen = app.wait_until("the composer", false, codex_ready);
        assert_nothing_leaked(&screen);
        app.wait_for_status("Idle");
        assert_eq!(modes(&app)["alt_screen"], full_screen, "{args:?}");
        leave_with_ctrl_c(app);
    }
}

/// A line without the agent's marks and the spaces around them (Claude Code puts a
/// no-break space after its `❯`).
fn bare(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || "❯›│".contains(c))
}

/// A screen line that, without the agent's marks, starts with `text`.
fn has_line(screen: &str, text: &str) -> bool {
    screen.lines().any(|line| bare(line).starts_with(text))
}

/// Lines, words and the line's ends, typed as a person would; nothing is sent.
fn edit(app: &App) {
    type_text(app, "one");
    tap(app, code::RETURN, "\r", "\r", "shift");
    type_text(app, "two");
    app.wait_until("two lines", false, |s| {
        has_line(s, "one") && has_line(s, "two")
    });
    // Option+Backspace: the word before the cursor.
    tap(app, code::BACKSPACE, "\u{7f}", "\u{7f}", "alt");
    app.wait_until("two deleted", false, |s| !s.contains("two"));
    type_text(app, "three");
    // Cmd+Left and Cmd+Right: the line's start and end.
    tap(app, code::LEFT, LEFT, LEFT, "cmd");
    type_text(app, "X");
    tap(app, code::RIGHT, RIGHT, RIGHT, "cmd");
    type_text(app, "Y");
    app.wait_until("XthreeY", false, |s| s.contains("XthreeY"));
    // Option+Left: a word back.
    tap(app, code::LEFT, LEFT, LEFT, "alt");
    type_text(app, "Z");
    app.wait_until("ZXthreeY", false, |s| s.contains("ZXthreeY"));
    // Option+Right: a word on, which here is the line's end.
    tap(app, code::RIGHT, RIGHT, RIGHT, "alt");
    type_text(app, "W");
    app.wait_until("ZXthreeYW", false, |s| s.contains("ZXthreeYW"));
    // Ctrl+J: a line of its own.
    tap(app, code::J, "\n", "j", "ctrl");
    type_text(app, "four");
    let screen = app.wait_until("four on a line", false, |s| has_line(s, "four"));
    assert!(has_line(&screen, "one"), "{screen}");
    assert_nothing_leaked(&screen);
    ctrl_c(app);
}

/// No prompt sent.
#[test]
fn lines_and_editing_keys_work_in_both_agents() {
    if !wanted("lines_and_editing_keys_work_in_both_agents") {
        return;
    }
    let app = App::start_agent(&claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]), None);
    app.wait_until("the input box", false, claude_ready);
    app.wait_for_status("Idle");
    edit(&app);
    leave_with_ctrl_c(app);
    let app = App::start_agent(&codex(&[]), None);
    app.wait_until("the composer", false, codex_ready);
    app.wait_for_status("Idle");
    edit(&app);
    leave_with_ctrl_c(app);
}

/// How many lines of the screen start with `/` once the agent's marks are off.
fn slash_lines(screen: &str) -> usize {
    screen
        .lines()
        .filter(|line| bare(line).starts_with('/'))
        .count()
}

/// The command menu and the file menu, opened and left; nothing is sent.
fn menus(app: &App) {
    // Lines that start with `/` before the menu opens: a folder, or the commands an
    // agent suggests, once its screen has stopped changing.
    let still = app.wait_until_still(Duration::from_secs(1));
    let before = slash_lines(&still);
    type_text(app, "/");
    // What the menu lists first depends on the user's own commands and plugins.
    app.wait_until("the command menu", false, |s| slash_lines(s) >= before + 3);
    tap(app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
    // Closed: at most the `/` typed is left.
    app.wait_until(
        &format!("the command menu closed ({before} lines with / before it opened:\n{still})"),
        false,
        |s| slash_lines(s) <= before + 1,
    );
    ctrl_c(app);
    // The whole name: with only `@no`, Codex lists the user's plugins first.
    type_text(app, "@notes.md");
    app.wait_until("notes.md offered", false, |s| {
        s.lines()
            .any(|line| line.contains("notes.md") && !line.contains("@notes.md"))
    });
    tap(app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
    ctrl_c(app);
}

/// No prompt sent.
#[test]
fn menus_open_in_both_agents() {
    if !wanted("menus_open_in_both_agents") {
        return;
    }
    for agent in ["claude", "codex"] {
        std::fs::write(folder_of(agent).join("notes.md"), "notes\n").unwrap();
    }
    let app = App::start_agent(&claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]), None);
    app.wait_until("the input box", false, claude_ready);
    app.wait_for_status("Idle");
    menus(&app);
    leave_with_ctrl_c(app);
    let app = App::start_agent(&codex(&[]), None);
    app.wait_until("the composer", false, codex_ready);
    app.wait_for_status("Idle");
    menus(&app);
    leave_with_ctrl_c(app);
}

/// Types `abc` the moment the agent's input shows, before it may have switched its
/// keyboard protocol on, and `def` once it has: the input reads `abcdef`, once.
fn early_keys(app: &App, agent: &str) {
    let protocol = |app: &App| modes(app)["keys"]["kitty"] != 0;
    let on = protocol(app);
    type_text(app, "abc");
    eprintln!(
        "{agent}: the keyboard protocol was {} when abc was typed",
        if on { "on" } else { "off" }
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !protocol(app) {
        assert!(
            std::time::Instant::now() < deadline,
            "{agent}: no keyboard protocol"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    type_text(app, "def");
    let screen = app.wait_until("abcdef", false, |s| s.contains("abcdef"));
    assert_eq!(screen.matches("abc").count(), 1, "{agent}:\n{screen}");
    ctrl_c(app);
}

/// No prompt sent.
#[test]
fn keys_typed_at_once_arrive_once() {
    if !wanted("keys_typed_at_once_arrive_once") {
        return;
    }
    let app = App::start_agent(&claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]), None);
    app.wait_until("the input box", false, claude_ready);
    early_keys(&app, "claude");
    leave_with_ctrl_c(app);
    let app = App::start_agent(&codex(&[]), None);
    app.wait_until("the composer", false, codex_ready);
    early_keys(&app, "codex");
    leave_with_ctrl_c(app);
}

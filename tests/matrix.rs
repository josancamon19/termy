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
use serde_json::Value;
use termy::control::Request;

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

/// Leaves an agent with Ctrl+C twice, and waits for the app to end with it.
fn leave_with_ctrl_c(mut app: App) {
    ctrl_c(&app);
    std::thread::sleep(Duration::from_millis(500));
    ctrl_c(&app);
    let ended = app.ended_within(Duration::from_secs(20));
    assert_eq!(
        ended.map(|status| status.code()),
        Some(Some(0)),
        "the app did not end with the agent: {}",
        app.stderr()
    );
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

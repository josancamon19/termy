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
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use regex_lite::Regex;
use termy::config::parse;
use termy::control::{Request, request, unescape};
use termy::platform::{Item, Pasteboard};
use termy::render::{Image, read_png};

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

/// Leaves an agent with Ctrl+C twice in a row (the first arms it to leave, for about
/// a second), again if it is still there, and waits for the app to end with it.
fn leave_with_ctrl_c(mut app: App) {
    for _ in 0..3 {
        for wait in [300, 2000] {
            for up in [false, true] {
                // The app may be gone already, and its socket with it.
                let _ = request(
                    &app.socket,
                    &ns_key(code::C, "\u{3}", "c", "ctrl", up, false),
                );
            }
            if let Some(status) = app.ended_within(Duration::from_millis(wait)) {
                assert_eq!(status.code(), Some(0), "{}", app.stderr());
                return;
            }
        }
    }
    panic!("the app did not end with the agent: {}", app.stderr());
}

/// Runs without the agents.
#[test]
fn the_leak_check_tells_the_agents_labels_from_leaked_sequences() {
    for label in [
        "[Image #1]",
        "[Pasted text #1 +399 lines]",
        "  [Pasted Content 3091 chars]",
    ] {
        assert_eq!(leaked_fragment(label), None, "{label}");
    }
    for (leak, fragment) in [
        ("x [0m y", "[0m"),
        ("[?25h", "[?25h"),
        ("text [K", "[K"),
        ("[38;2;10;20;30mword", "[38;2;10;20;30m"),
        ("]11;rgb:0000/0000/0000", "]11;"),
    ] {
        assert_eq!(leaked_fragment(leak), Some(fragment), "{leak}");
    }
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

/// Whether a line starting with `first` (once the agent's marks are off) has one
/// starting with `second` right below it.
fn adjacent(screen: &str, first: &str, second: &str) -> bool {
    let lines: Vec<&str> = screen.lines().map(bare).collect();
    lines
        .windows(2)
        .any(|pair| pair[0].starts_with(first) && pair[1].starts_with(second))
}

/// Lines, words and the line's ends, typed as a person would; nothing is sent.
fn edit(app: &App) {
    type_text(app, "one");
    tap(app, code::RETURN, "\r", "\r", "shift");
    type_text(app, "two");
    app.wait_until("two lines", false, |s| adjacent(s, "one", "two"));
    // Option+Backspace: the word before the cursor.
    tap(app, code::BACKSPACE, "\u{7f}", "\u{7f}", "alt");
    app.wait_until("two deleted", false, |s| !has_line(s, "two"));
    type_text(app, "three four");
    // Cmd+Left and Cmd+Right: the line's two ends.
    tap(app, code::LEFT, LEFT, LEFT, "cmd");
    type_text(app, "X");
    tap(app, code::RIGHT, RIGHT, RIGHT, "cmd");
    type_text(app, "Y");
    app.wait_until("Xthree fourY", false, |s| has_line(s, "Xthree fourY"));
    // Option+Left: a word back, not to the line's start.
    tap(app, code::LEFT, LEFT, LEFT, "alt");
    type_text(app, "Z");
    app.wait_until("Xthree ZfourY", false, |s| has_line(s, "Xthree ZfourY"));
    // Option+Right from the line's start: a word on, not to the line's end (to the
    // end of the word, or to the start of the next one).
    tap(app, code::LEFT, LEFT, LEFT, "cmd");
    tap(app, code::RIGHT, RIGHT, RIGHT, "alt");
    type_text(app, "W");
    app.wait_until("a word on", false, |s| {
        has_line(s, "XthreeW ZfourY") || has_line(s, "Xthree WZfourY")
    });
    // Ctrl+J: a line of its own.
    tap(app, code::J, "\n", "j", "ctrl");
    type_text(app, "five");
    let screen = app.wait_until("five below", false, |s| adjacent(s, "Xthree", "five"));
    assert!(adjacent(&screen, "one", "Xthree"), "{screen}");
    assert_nothing_leaked(&screen);
    assert_nothing_sent(app, "editing");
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
    assert_nothing_sent(app, "the menus");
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
/// keyboard protocol on, and `def` once it has: the input reads `abcdef`, exactly.
fn early_keys(app: &App, agent: &str, mark: char) {
    let protocol = |app: &App| modes(app)["keys"]["kitty"] != 0;
    let on = protocol(app);
    type_text(app, "abc");
    eprintln!(
        "{agent}: the keyboard protocol was {} when abc was typed",
        if on { "on" } else { "off" }
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !protocol(app) {
        assert!(Instant::now() < deadline, "{agent}: no keyboard protocol");
        std::thread::sleep(Duration::from_millis(20));
    }
    type_text(app, "def");
    let screen = app.wait_until("abcdef", false, |s| s.contains("abcdef"));
    assert_eq!(
        bare(input_line(&screen, mark)),
        "abcdef",
        "{agent}:\n{screen}"
    );
    assert_nothing_sent(app, agent);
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
    early_keys(&app, "claude", '❯');
    leave_with_ctrl_c(app);
    let app = App::start_agent(&codex(&[]), None);
    app.wait_until("the composer", false, codex_ready);
    early_keys(&app, "codex", '›');
    leave_with_ctrl_c(app);
}

/// What shows that an agent's input is ready.
type Ready = fn(&str) -> bool;

/// Claude Code full screen and Codex, each with what shows that its input is ready.
fn both_agents() -> [(Agent, Ready); 2] {
    [
        (
            claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]),
            claude_ready,
        ),
        (codex(&[]), codex_ready),
    ]
}

/// Starts an agent in the app and waits until its input is ready and it said so.
fn start_ready(agent: &Agent, ready: Ready) -> App {
    let app = App::start_agent(agent, None);
    app.wait_until("the input", false, ready);
    app.wait_for_status("Idle");
    app
}

/// Cmd+V, as the keyboard sends it: the app's paste.
fn cmd_v(app: &App) {
    tap(app, code::V, "v", "v", "cmd");
}

/// A small picture, as a PNG file at `path`.
fn picture_at(path: &Path) {
    let image = termy::render::Image {
        width: 32,
        height: 32,
        bgra: [40, 120, 200, 255].repeat(32 * 32),
    };
    termy::render::write_png(&image, path).unwrap();
}

/// No prompt sent.
#[test]
fn a_large_paste_arrives_whole_in_both_agents() {
    if !wanted("a_large_paste_arrives_whole_in_both_agents") {
        return;
    }
    let text = (1..=400)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    // Each agent's label for a long paste, with what it counts of it: Claude Code the
    // lines after the first, Codex the characters.
    let labels = [
        (
            "[Pasted text",
            format!("+{} lines", text.lines().count() - 1),
        ),
        ("[Pasted Content", format!("{} chars", text.chars().count())),
    ];
    let pasted = text.clone();
    for ((agent, ready), (collapsed, count)) in both_agents().into_iter().zip(labels) {
        let app = start_ready(&agent, ready);
        assert!(Pasteboard::named(&app.pasteboard).set_text(&pasted));
        cmd_v(&app);
        let screen = app.wait_until("the paste", false, |s| s.contains(collapsed));
        let line = screen
            .lines()
            .find(|line| line.contains(collapsed))
            .unwrap();
        eprintln!(
            "{}: the paste shows as {:?}",
            agent.name,
            bare(line).trim_end()
        );
        assert!(
            line.contains(&count),
            "{}: not all of it arrived: {line}",
            agent.name
        );
        assert_nothing_leaked(&screen);
        ctrl_c(&app);
        app.wait_until("the paste cleared", false, |s| !s.contains(collapsed));
        assert_nothing_sent(&app, agent.name);
        assert_eq!(app.stderr(), "", "{}", agent.name);
        leave_with_ctrl_c(app);
    }
}

/// No prompt sent.
#[test]
fn an_image_path_with_spaces_is_attached() {
    if !wanted("an_image_path_with_spaces_is_attached") {
        return;
    }
    for (agent, ready) in both_agents() {
        let png = folder_of(agent.name).join("my shot.png");
        picture_at(&png);
        let app = start_ready(&agent, ready);
        // Copied in Finder, pasted with Cmd+V.
        assert!(Pasteboard::named(&app.pasteboard).set_files(&[png.clone()]));
        cmd_v(&app);
        app.wait_until("[Image #1]", false, |s| s.contains("[Image #1]"));
        // Dragged onto the window.
        app.ok(&Request::Drop {
            paths: vec![png.display().to_string()],
        });
        let screen = app.wait_until("[Image #2]", false, |s| s.contains("[Image #2]"));
        assert_nothing_leaked(&screen);
        assert_nothing_sent(&app, agent.name);
        ctrl_c(&app);
        leave_with_ctrl_c(app);
    }
}

/// One prompt: given an image and no prompt, Codex sends the image at once (seen with
/// 0.178.0), and its answer is stopped.
#[test]
fn codex_takes_an_image_at_start() {
    if !wanted("codex_takes_an_image_at_start") {
        return;
    }
    let png = folder_of("codex").join("shot.png");
    picture_at(&png);
    let app = App::start_agent(&codex(&["-i", png.to_str().unwrap()]), None);
    let screen = app.wait_until("the image", false, |s| {
        codex_ready(s) && s.contains("[Image #1]")
    });
    std::thread::sleep(Duration::from_secs(2));
    let reports = app.status();
    if reports.iter().any(|line| line.contains("state: Working")) {
        tap(&app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
        eprintln!("codex: the image given at start was sent at once (one prompt)");
    }
    let shown: Vec<&str> = screen
        .lines()
        .filter(|line| line.contains("[Image #1]"))
        .collect();
    eprintln!("codex: {shown:?}");
    assert_nothing_leaked(&screen);
    ctrl_c(&app);
    leave_with_ctrl_c(app);
}

/// Whether the tests that borrow the user's own clipboard were asked for; says so
/// when not.
fn clipboard_wanted(test: &str) -> bool {
    if std::env::var("TERMY_CLIPBOARD_TESTS").is_ok_and(|value| value == "1") {
        return true;
    }
    eprintln!("{test}: skipped (set TERMY_CLIPBOARD_TESTS=1 to borrow the clipboard)");
    false
}

/// Each item's kinds in one order, to compare what a pasteboard held.
fn sorted(mut items: Vec<Item>) -> Vec<Item> {
    for item in &mut items {
        item.sort();
    }
    items
}

/// The user's clipboard as it was, put back when this goes, even when a test fails.
struct Borrowed(Vec<Item>);

impl Drop for Borrowed {
    fn drop(&mut self) {
        if !Pasteboard::general().put_items(&self.0) {
            eprintln!("the clipboard could not be put back as it was");
        }
    }
}

/// No prompt sent. Borrows the user's clipboard, and puts back what was there.
#[test]
fn the_real_clipboard_gives_an_image_to_both_agents() {
    let test = "the_real_clipboard_gives_an_image_to_both_agents";
    if !wanted(test) || !clipboard_wanted(test) {
        return;
    }
    let general = Pasteboard::general();
    let borrowed = Borrowed(general.items());
    let path = folder_of("claude").join("clipboard.png");
    picture_at(&path);
    let png = std::fs::read(&path).unwrap();
    assert!(general.set_png(&png));
    for (agent, ready) in both_agents() {
        let app = start_ready(&agent, ready);
        // In tests the app pastes from a pasteboard of its own: the picture goes there
        // too, so that Cmd+V finds it as it finds it on the clipboard.
        assert!(Pasteboard::named(&app.pasteboard).set_png(&png));
        for (keys, chars, mods) in [("Ctrl+V", "\u{16}", "ctrl"), ("Cmd+V", "v", "cmd")] {
            tap(&app, code::V, chars, "v", mods);
            std::thread::sleep(Duration::from_secs(3));
            let screen = app.wait_until_still(Duration::from_secs(1));
            let shown: Vec<&str> = screen
                .lines()
                .filter(|line| line.contains("[Image"))
                .collect();
            eprintln!("{}: {keys} shows {shown:?}", agent.name);
            ctrl_c(&app);
        }
        assert_nothing_sent(&app, agent.name);
        leave_with_ctrl_c(app);
    }
    let saved = borrowed.0.clone();
    drop(borrowed);
    if let Err(told) = same_items(&saved, &general.items()) {
        panic!("{told}");
    }
}

/// Whether the run is for this case: all of them, or those whose names start with
/// `TERMY_MATRIX_ONLY`, so that a case can be run again without the prompts of the
/// others.
fn only(case: &str) -> bool {
    std::env::var("TERMY_MATRIX_ONLY").map_or(true, |only| case.starts_with(&only))
}

/// A picture of the window as the app draws it, kept in the app's folder and, when
/// `TERMY_MATRIX_PICTURES` names a folder, copied there to be looked at.
fn keep_picture(app: &App, name: &str) -> Image {
    let path = app.folder.join(name);
    app.ok(&Request::Png {
        path: path.to_str().unwrap().into(),
    });
    if let Ok(folder) = std::env::var("TERMY_MATRIX_PICTURES") {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(&path, Path::new(&folder).join(name)).unwrap();
    }
    read_png(&path).unwrap()
}

/// The last line of the screen that starts with `mark`: the agent's input.
fn input_line(screen: &str, mark: char) -> &str {
    screen
        .lines()
        .rev()
        .find(|line| line.starts_with(mark))
        .unwrap_or("")
}

/// The states of status reports, in order: `Working`, `Done`, ….
fn states(reports: &[String]) -> Vec<&str> {
    reports
        .iter()
        .filter_map(|report| report.split("state: ").nth(1))
        .map(|rest| rest.split([',', ' ', '(']).next().unwrap_or(rest))
        .collect()
}

const TABLE_PROMPT: &str = "Reply with a markdown table of the numbers 1 to 12 and their squares, then a three-line Rust code block that prints them.";

/// Three prompts: one each for Claude Code full screen, Claude Code classic and Codex.
#[test]
fn answers_stream_through_a_resize() {
    if !wanted("answers_stream_through_a_resize") {
        return;
    }
    // The table's first row: a line of 1 and 1, with or without bars (Codex draws only
    // rules between rows).
    let first_row = Regex::new(r"(?m)^[ \t│|]*1[ \t│|]+1[ \t│|]*$").unwrap();
    let runs: [(&str, Agent, Ready, char); 3] = [
        (
            "claude-full-screen",
            claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]),
            claude_ready,
            '❯',
        ),
        (
            "claude-classic",
            claude(&[], &[("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1")]),
            claude_ready,
            '❯',
        ),
        ("codex", codex(&[]), codex_ready, '›'),
    ];
    for (name, agent, ready, mark) in runs {
        if !only(name) {
            continue;
        }
        let app = start_ready(&agent, ready);
        let window = app.window();
        let (cols, rows) = (
            number(&window["cols"]) as u16,
            number(&window["rows"]) as u16,
        );
        send_prompt(&app, TABLE_PROMPT);
        // Until the answer is over: every screen read is checked, and the window is
        // made 80 columns wide once the table's first row shows, and wide again a
        // moment later. Each resize is kept with whether the agent was working and
        // whether the table was showing.
        let mut reports = Vec::new();
        let mut sizes = [80, cols].into_iter().peekable();
        let mut resized: Vec<(u16, bool, bool)> = Vec::new();
        let mut last_resize = Instant::now();
        let deadline = Instant::now() + AGENT_PATIENCE;
        loop {
            let screen = app.ok(&Request::Text { history: false });
            assert_nothing_leaked(&screen);
            reports.extend(app.status());
            let seen = states(&reports);
            let working = seen.last() == Some(&"Working");
            let over = seen.contains(&"Working") && !working && seen.last() != Some(&"Blocked");
            let showing = first_row.is_match(&screen);
            let due = if resized.is_empty() {
                showing
            } else {
                last_resize.elapsed() >= Duration::from_millis(300)
            };
            if let Some(&size) = sizes.peek() {
                if (working && due) || over {
                    app.ok(&Request::Resize { cols: size, rows });
                    resized.push((size, working, showing));
                    last_resize = Instant::now();
                    sizes.next();
                }
            } else if over && ready(&screen) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{name}: the answer did not end: {seen:?}\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let seen = states(&reports);
        eprintln!("{name}: reports {seen:?}; resized (to, working, table showing): {resized:?}");
        // Drawn again for the whole width, with the table whole on the screen.
        let width = usize::from(cols);
        app.wait_until(&format!("{name} drawn for {width} columns"), false, |s| {
            drawn_at(s, width, mark)
        });
        let screen = app.wait_until_still(Duration::from_millis(500));
        keep_picture(&app, &format!("answer-{name}.png"));
        assert!(seen.contains(&"Done"), "{name}: no done report: {seen:?}");
        assert!(
            resized[0].1 && resized[0].2,
            "{name}: the first resize did not come while the table was showing: {resized:?}"
        );
        assert!(drawn_at(&screen, width, mark), "{name}:\n{screen}");
        assert!(
            table_whole(&screen),
            "{name}: the table is not whole:\n{screen}"
        );
        let all = app.ok(&Request::Text { history: true });
        assert!(
            all.contains("println!"),
            "{name}: the code is missing:\n{all}"
        );
        assert_nothing_leaked(&screen);
        // The prompt comes back with Up, and goes with Ctrl+C.
        tap(&app, code::UP, "\u{f700}", "\u{f700}", "");
        app.wait_until("the prompt again", false, |s| {
            bare(input_line(s, mark)).starts_with("Reply with a markdown table")
        });
        ctrl_c(&app);
        app.wait_until("the input cleared", false, |s| {
            !input_line(s, mark).contains("Reply with")
        });
        leave_with_ctrl_c(app);
    }
}

/// A light palette: the background and the text, the rest Termy Dark's.
const LIGHT: &str = "[colors]\nbackground = \"#fafafa\"\nforeground = \"#1f2328\"\n";

/// The contrast between two colors, as WCAG reckons it: from 1 to 21.
fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let luminance = |color: [u8; 3]| {
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color[0]) + 0.7152 * channel(color[1]) + 0.0722 * channel(color[2])
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The contrast of what is drawn in a cell against the cell's background, its most
/// common color.
fn ink_contrast(image: &Image, window: &Value, padding: [f32; 2], row: usize, col: usize) -> f64 {
    let scale = window["scale"].as_f64().unwrap();
    let (width, height) = (
        number(&window["cell_width"]),
        number(&window["cell_height"]),
    );
    let left = (f64::from(padding[0]) * scale).round() as u64 + col as u64 * width;
    let top = (f64::from(padding[1]) * scale).round() as u64 + row as u64 * height;
    let mut counts: HashMap<[u8; 3], usize> = HashMap::new();
    for y in top..top + height {
        for x in left..left + width {
            *counts.entry(pixel(image, x, y)).or_default() += 1;
        }
    }
    let background = *counts.iter().max_by_key(|(_, count)| **count).unwrap().0;
    counts
        .keys()
        .map(|color| contrast(*color, background))
        .fold(1.0, f64::max)
}

/// Starts the agent under the config, takes a picture once its input is ready, and
/// gives the contrast of its input's mark.
fn mark_contrast(name: &str, agent: &Agent, ready: Ready, mark: char, config: Option<&str>) -> f64 {
    let padding = parse(config.unwrap_or("")).unwrap().window.padding;
    let app = App::start_agent(agent, config);
    app.wait_until("the input", false, ready);
    app.wait_for_status("Idle");
    let screen = app.wait_until_still(Duration::from_millis(500));
    let row = screen
        .lines()
        .enumerate()
        .filter(|(_, line)| line.starts_with(mark))
        .map(|(row, _)| row)
        .last()
        .unwrap();
    let image = keep_picture(&app, &format!("theme-{name}.png"));
    let contrast = ink_contrast(&image, &app.window(), padding, row, 0);
    leave_with_ctrl_c(app);
    contrast
}

/// No prompt sent.
#[test]
fn themes_are_readable() {
    if !wanted("themes_are_readable") {
        return;
    }
    let mut seen = Vec::new();
    for (palette, config) in [("termy-dark", None), ("light", Some(LIGHT))] {
        for theme in ["light", "dark-ansi", "light-ansi", "auto"] {
            let name = format!("claude-{theme}-{palette}");
            if !only(&name) {
                continue;
            }
            let settings = format!("{{\"theme\":\"{theme}\"}}");
            let agent = claude(
                &["--settings", &settings],
                &[("CLAUDE_CODE_NO_FLICKER", "1")],
            );
            seen.push((
                name.clone(),
                mark_contrast(&name, &agent, claude_ready, '❯', config),
            ));
        }
        let name = format!("codex-{palette}");
        if only(&name) {
            seen.push((
                name.clone(),
                mark_contrast(&name, &codex(&[]), codex_ready, '›', config),
            ));
        }
    }
    for (name, contrast) in &seen {
        eprintln!("{name}: the input's mark has a contrast of {contrast:.2} to 1");
    }
    let unreadable: Vec<_> = seen
        .iter()
        .filter(|(_, contrast)| *contrast < 3.0)
        .collect();
    assert!(unreadable.is_empty(), "below 3 to 1: {unreadable:?}");
}

/// Gives the keyboard to tab `to`, taking it from tab `from`, as choosing a tab does.
fn switch(app: &App, from: u64, to: u64) {
    app.ok(&Request::Select { tab: from });
    app.ok(&Request::Focus { focused: false });
    app.ok(&Request::Select { tab: to });
    app.ok(&Request::Focus { focused: true });
}

/// Opens tab 2, a shell, and gives tab 1 (the agent's) the keyboard back.
fn open_a_second_tab(app: &App) {
    app.act("new_tab");
    app.wait(PROMPT);
    switch(app, 2, 1);
}

/// What in a program's output asks for the user, in order: `bell`, and `OSC 9`,
/// `OSC 99` and `OSC 777`, the notifications of iTerm2, kitty and others. A bell
/// that ends an OSC is not one, nor is `OSC 9;4`, a report of progress.
fn notifications(raw: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < raw.len() {
        if raw[at] == 0x07 {
            found.push("bell".to_owned());
            at += 1;
        } else if raw[at] == 0x1b && raw.get(at + 1) == Some(&b']') {
            let body = at + 2;
            let end = (body..raw.len())
                .find(|&i| raw[i] == 0x07 || (raw[i] == 0x1b && raw.get(i + 1) == Some(&b'\\')))
                .unwrap_or(raw.len());
            let text = String::from_utf8_lossy(&raw[body..end]);
            let number: String = text.chars().take_while(char::is_ascii_digit).collect();
            if ["9", "99", "777"].contains(&number.as_str()) && !text.starts_with("9;4;") {
                found.push(format!("OSC {number}"));
            }
            at = if raw.get(end) == Some(&0x07) {
                end + 1
            } else {
                end + 2
            };
        } else {
            at += 1;
        }
    }
    found
}

/// What tab `tab`'s program has sent since this was asked last, as bytes. Gives tab
/// `tab` the keyboard to read it.
fn raw_of(app: &App, tab: u64) -> Vec<u8> {
    app.ok(&Request::Select { tab });
    unescape(&app.ok(&Request::Raw { clear: true })).unwrap()
}

/// Leaves the agent in tab 1, which has the keyboard, with Ctrl+C twice in a row, and
/// waits until its tab is gone and tab 2 is left.
fn leave_tab_1(app: &App) {
    for _ in 0..3 {
        for up in [false, true] {
            let _ = request(
                &app.socket,
                &ns_key(code::C, "\u{3}", "c", "ctrl", up, false),
            );
        }
        std::thread::sleep(Duration::from_millis(300));
        for up in [false, true] {
            let _ = request(
                &app.socket,
                &ns_key(code::C, "\u{3}", "c", "ctrl", up, false),
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let tabs = app.tabs();
            if listed(&tabs).iter().all(|listed| listed.tab != 1) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    panic!("tab 1 is still there: {}", app.tabs());
}

/// Runs without the agents: a program in a tab in the background asks for the user
/// in every way the agents may, and the harness finds each, and the mark.
#[test]
fn the_harness_finds_what_a_background_tab_asked_for() {
    let asks = r"printf ready; read line; sleep 1; printf '\a\033]9;hi\a\033]9;4;3;\a\033]99;;hi\033\\\033]777;notify;t;b\a\033]7501;state=done\033\\'; sleep 30";
    let app = App::start(Some(SHELL), &["/bin/sh", "-c", asks]);
    app.wait("ready");
    open_a_second_tab(&app);
    app.ok(&Request::Send {
        text: "go\n".into(),
    });
    switch(&app, 1, 2);
    wait_for_tabs(&app, |app| tab_of(app, 1).1);
    let (title, _, badge) = tab_of(&app, 1);
    assert!(title.starts_with("● ") && badge == "1", "{title} {badge}");
    let raw = raw_of(&app, 1);
    assert_eq!(notifications(&raw), ["bell", "OSC 9", "OSC 99", "OSC 777"]);
    app.ok(&Request::Focus { focused: true });
    let (_, marked, badge) = tab_of(&app, 1);
    assert!(!marked && badge.is_null(), "{badge}");
}

const OK_PROMPT: &str = "Reply with the word ok.";
const DATE_PROMPT: &str = "Use the Bash tool to run date.";

/// Types a prompt into the agent's input and sends it with Enter, once the screen
/// shows it and has stopped changing (keys that come fast are a paste to Codex for a
/// moment, and Enter in it a new line).
fn send_prompt(app: &App, prompt: &str) {
    type_text(app, prompt);
    let squeezed = |s: &str| s.split_whitespace().collect::<String>();
    let typed = squeezed(prompt);
    app.wait_until("the prompt typed", false, |s| squeezed(s).contains(&typed));
    app.wait_until_still(Duration::from_millis(500));
    tap(app, code::RETURN, "\r", "\r", "");
}

/// Claude Code full screen that asks before any command, whatever the user's own
/// mode and rules allow, with `more` settings for the run (`,"key":value…`).
fn claude_asking(more: &str) -> Agent {
    let settings = format!(r#"{{"permissions":{{"ask":["Bash"]}}{more}}}"#);
    claude(
        &["--permission-mode", "manual", "--settings", &settings],
        &[("CLAUDE_CODE_NO_FLICKER", "1")],
    )
}

/// Waits until tab `tab` is marked, as long as an agent may take.
fn wait_for_mark(app: &App, tab: u64) {
    let deadline = Instant::now() + AGENT_PATIENCE;
    while !tab_of(app, tab).1 {
        assert!(
            Instant::now() < deadline,
            "tab {tab} was never marked: {}",
            app.tabs()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Starts the agent in tab 1 with a shell in tab 2, and waits until it is ready and
/// tab 1 has the keyboard.
fn agent_beside_a_shell(agent: &Agent, ready: Ready) -> App {
    let app = App::start_agent(agent, Some(SHELL));
    app.wait_until("the input", false, ready);
    app.wait_for_status("Idle");
    open_a_second_tab(&app);
    app
}

/// Waits, in tab 1, for the agent to be at rest after a question was declined, and
/// gives the state it reported.
fn wait_for_rest(app: &App) -> String {
    let deadline = Instant::now() + AGENT_PATIENCE;
    let mut seen = Vec::new();
    loop {
        seen.extend(app.status());
        let states = states(&seen);
        if let Some(state) = states
            .last()
            .filter(|state| ["Idle", "Done"].contains(state))
        {
            return state.to_string();
        }
        assert!(Instant::now() < deadline, "never at rest: {states:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One prompt.
#[test]
fn the_tab_the_user_is_in_is_not_marked() {
    if !wanted("the_tab_the_user_is_in_is_not_marked") {
        return;
    }
    let app = agent_beside_a_shell(
        &claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]),
        claude_ready,
    );
    send_prompt(&app, OK_PROMPT);
    app.wait_for_status("Done");
    let (title, marked, badge) = tab_of(&app, 1);
    assert!(
        !marked && !title.starts_with('●') && badge.is_null(),
        "{title} {badge}"
    );
    leave_tab_1(&app);
}

/// Two prompts: a question, declined with Esc, and `ok`.
#[test]
fn a_background_agent_that_needs_the_user_is_marked() {
    if !wanted("a_background_agent_that_needs_the_user_is_marked") {
        return;
    }
    let app = agent_beside_a_shell(&claude_asking(""), claude_ready);
    // The question, while the user is in tab 2.
    send_prompt(&app, DATE_PROMPT);
    switch(&app, 1, 2);
    wait_for_mark(&app, 1);
    let (title, _, badge) = tab_of(&app, 1);
    assert!(title.starts_with("● ") && badge == "1", "{title} {badge}");
    // Back in tab 1: no longer marked, and the question was a block.
    switch(&app, 2, 1);
    let (_, marked, badge) = tab_of(&app, 1);
    assert!(!marked && badge.is_null(), "{badge}");
    let reports = app.status();
    assert!(states(&reports).contains(&"Blocked"), "{reports:?}");
    tap(&app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
    let rest = wait_for_rest(&app);
    // `ok`, while the user is in tab 2 again.
    send_prompt(&app, OK_PROMPT);
    switch(&app, 1, 2);
    wait_for_mark(&app, 1);
    switch(&app, 2, 1);
    let reports = app.status();
    eprintln!("claude: after Esc {rest}; then {:?}", states(&reports));
    assert!(states(&reports).contains(&"Done"), "{reports:?}");
    leave_tab_1(&app);
    assert!(tab_of(&app, 2).2.is_null(), "{}", app.tabs());
}

/// Four prompts: a question on each channel, declined with Esc.
#[test]
fn claude_notifies_on_every_channel() {
    if !wanted("claude_notifies_on_every_channel") {
        return;
    }
    let mut seen = Vec::new();
    for (channel, expected) in [
        ("terminal_bell", "bell"),
        ("iterm2", "OSC 9"),
        ("kitty", "OSC 99"),
        ("ghostty", "OSC 777"),
    ] {
        if !only(&format!("claude-{channel}")) {
            continue;
        }
        let more = format!(r#","preferredNotifChannel":"{channel}""#);
        let app = agent_beside_a_shell(&claude_asking(&more), claude_ready);
        raw_of(&app, 1);
        send_prompt(&app, DATE_PROMPT);
        switch(&app, 1, 2);
        wait_for_mark(&app, 1);
        // Claude Code notifies of a question once it has waited about six seconds
        // (its docs say so), and a key pressed meanwhile would put that off: none is.
        // Tab 1's output is read without giving it the keyboard.
        let mut raw = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        while notifications(&raw).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            raw.extend(raw_of(&app, 1));
        }
        std::thread::sleep(Duration::from_millis(500));
        raw.extend(raw_of(&app, 1));
        let found = notifications(&raw);
        switch(&app, 2, 1);
        eprintln!("claude {channel}: {found:?}");
        tap(&app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
        wait_for_rest(&app);
        leave_tab_1(&app);
        seen.push((channel, expected, found));
    }
    for (channel, expected, found) in &seen {
        assert!(
            found.iter().any(|one| one == expected),
            "{channel}: {found:?}"
        );
    }
}

/// Three prompts: `ok`, with Codex's notifications off, by bell and by OSC 9.
#[test]
fn codex_notifies_when_it_is_not_looked_at() {
    if !wanted("codex_notifies_when_it_is_not_looked_at") {
        return;
    }
    let notify = |method: &str| {
        vec![
            "-c".to_owned(),
            "tui.notifications=true".to_owned(),
            "-c".to_owned(),
            format!("tui.notification_method={method}"),
        ]
    };
    let mut seen = Vec::new();
    for (name, args, expected) in [
        ("codex-plain", Vec::new(), None),
        ("codex-bel", notify("bel"), Some("bell")),
        ("codex-osc9", notify("osc9"), Some("OSC 9")),
    ] {
        if !only(name) {
            continue;
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let app = agent_beside_a_shell(&codex(&args), codex_ready);
        raw_of(&app, 1);
        send_prompt(&app, OK_PROMPT);
        switch(&app, 1, 2);
        wait_for_mark(&app, 1);
        std::thread::sleep(Duration::from_secs(1));
        switch(&app, 2, 1);
        let found = notifications(&raw_of(&app, 1));
        let reports = app.status();
        eprintln!("{name}: {found:?}; reports {:?}", states(&reports));
        assert!(states(&reports).contains(&"Done"), "{name}: {reports:?}");
        leave_tab_1(&app);
        seen.push((name, expected, found));
    }
    for (name, expected, found) in &seen {
        if let Some(expected) = expected {
            assert!(found.iter().any(|one| one == expected), "{name}: {found:?}");
        }
    }
}

/// What a shell prints once the agent it ran has gone.
const BACK: &str = "termy-back";

/// The agent under a shell that, once the agent has gone, prints [`BACK`] and waits,
/// so that what the agent left behind can still be read.
fn under_a_shell(agent: Agent) -> Agent {
    let quoted = |arg: &str| format!("'{}'", arg.replace('\'', r"'\''"));
    let line = std::iter::once(agent.program.to_str().unwrap().to_owned())
        .chain(agent.args.iter().cloned())
        .map(|arg| quoted(&arg))
        .collect::<Vec<_>>()
        .join(" ");
    Agent {
        name: agent.name,
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), format!("{line}; printf {BACK}; exec cat")],
        env: agent.env,
    }
}

/// Whether a program left the terminal as a shell wants it: no mouse reports, no
/// keyboard protocol, bracketed paste off, the main screen, the cursor shown and no
/// focus reports (a shell left with them gets `ESC [ I` at its prompt on every switch).
fn left_clean(modes: &Value) -> bool {
    !takes_the_mouse(modes)
        && modes["keys"]["kitty"] == 0
        && modes["bracketed_paste"] == false
        && modes["alt_screen"] == false
        && modes["show_cursor"] == true
        && modes["focus_events"] == false
}

/// Runs without the agents.
#[test]
fn a_program_that_leaves_focus_reports_on_does_not_leave_cleanly() {
    let leaves = format!(r"printf '\033[?1004h'; printf {BACK}; exec cat");
    let app = App::start(None, &["/bin/sh", "-c", &leaves]);
    app.wait(BACK);
    let modes = modes(&app);
    assert!(!left_clean(&modes), "{modes}");
}

/// Runs without the agents.
#[test]
fn claude_is_ready_only_with_its_input_box_across_the_screen() {
    let status = format!("{}x", " ".repeat(119));
    let screen = |width: usize| {
        let rule = "─".repeat(width);
        format!(" ▐▛███▛█   Claude Code\n{status}\n{rule}\n❯\u{a0}\n{rule}\n  ⏵⏵ auto mode on")
    };
    assert!(claude_ready(&screen(120)));
    assert!(
        !claude_ready(&screen(80)),
        "a box drawn for 80 columns in 120"
    );
}

/// Runs without the agents.
#[test]
fn codex_is_ready_only_with_its_composer_below_the_transcript() {
    let sent = "› Reply with the word ok.\n\n• ok\n\nWorked for 1s";
    assert!(
        !codex_ready(sent),
        "the prompt it echoed is not its composer"
    );
    let composer = format!("{sent}\n\n› Ask Codex to do anything\n\n  GPT-6-Luna low fast · ~/x");
    assert!(codex_ready(&composer));
    assert!(codex_ready(
        "  >_ OpenAI Codex (v0.178.0)\n\n› Ask Codex to do anything"
    ));
}

/// No prompt sent.
#[test]
fn leaving_an_agent_gives_the_shell_back() {
    if !wanted("leaving_an_agent_gives_the_shell_back") {
        return;
    }
    let full_screen = || claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]);
    let classic = || claude(&[], &[("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1")]);
    let cases: [(&str, Agent, Ready, &str); 6] = [
        (
            "claude-full-screen /exit",
            full_screen(),
            claude_ready,
            "/exit",
        ),
        (
            "claude-full-screen ctrl+c",
            full_screen(),
            claude_ready,
            "ctrl+c",
        ),
        ("claude-classic /exit", classic(), claude_ready, "/exit"),
        ("claude-classic ctrl+c", classic(), claude_ready, "ctrl+c"),
        ("codex /exit", codex(&[]), codex_ready, "/exit"),
        ("codex ctrl+c", codex(&[]), codex_ready, "ctrl+c"),
    ];
    let mut left = Vec::new();
    for (name, agent, ready, how) in cases {
        if !only(name) {
            continue;
        }
        let app = App::start_agent(&under_a_shell(agent), None);
        app.wait_until("the input", false, ready);
        app.wait_for_status("Idle");
        if how == "/exit" {
            type_text(&app, "/exit");
            app.wait_until_still(Duration::from_millis(500));
            tap(&app, code::RETURN, "\r", "\r", "");
        } else {
            ctrl_c(&app);
            std::thread::sleep(Duration::from_millis(300));
            ctrl_c(&app);
        }
        let screen = app.wait_until(BACK, false, |s| s.contains(BACK));
        assert_nothing_leaked(&screen);
        let modes = modes(&app);
        let clean = left_clean(&modes);
        eprintln!(
            "{name}: {} {modes}",
            if clean { "clean" } else { "NOT CLEAN" }
        );
        left.push((name, clean, modes));
    }
    let unclean: Vec<_> = left.iter().filter(|(_, clean, _)| !clean).collect();
    assert!(unclean.is_empty(), "{unclean:?}");
}

/// The numbers from 1 to 60 that stand on lines of their own on the screen.
fn numbers(screen: &str) -> Vec<u32> {
    screen
        .lines()
        .map(|line| line.trim_start_matches(|c: char| c.is_whitespace() || "⏺●•❯›│".contains(c)))
        .map(|line| line.trim().trim_end_matches('.'))
        .filter_map(|text| text.parse::<u32>().ok())
        .filter(|number| (1..=60).contains(number))
        .collect()
}

/// One prompt.
#[test]
fn the_wheel_and_clicks_work_in_claude_full_screen() {
    if !wanted("the_wheel_and_clicks_work_in_claude_full_screen") {
        return;
    }
    let app = start_ready(
        &claude(&[], &[("CLAUDE_CODE_NO_FLICKER", "1")]),
        claude_ready,
    );
    send_prompt(&app, "List the numbers 1 to 60, one per line.");
    app.wait_for_status("Done");
    let screen = app.wait_until("60", false, |s| numbers(s).contains(&60));
    let lowest = *numbers(&screen).iter().min().unwrap();
    assert!(takes_the_mouse(&modes(&app)), "{}", modes(&app));
    let wheel = |lines: i32| {
        app.ok(&Request::Wheel {
            lines,
            col: 10,
            row: 5,
            mods: String::new(),
        })
    };
    // Up: earlier numbers come into view.
    wheel(10);
    let up = app.wait_until("earlier numbers", false, |s| {
        numbers(s)
            .iter()
            .min()
            .is_some_and(|number| *number < lowest)
    });
    // Down, until 60 is back.
    let mut turns = 0;
    while !numbers(&app.ok(&Request::Text { history: false })).contains(&60) {
        assert!(
            turns < 6,
            "60 never came back:\n{}",
            app.ok(&Request::Text { history: false })
        );
        wheel(-10);
        turns += 1;
        std::thread::sleep(Duration::from_millis(300));
    }
    eprintln!(
        "claude: the lowest number shown went from {lowest} to {:?} and back to 60 in {turns} turns",
        numbers(&up).iter().min()
    );
    // A click in the transcript changes nothing on the screen.
    let still = app.wait_until_still(Duration::from_millis(500));
    app.ok(&Request::Mouse {
        button: "left".into(),
        kind: "press".into(),
        col: 10,
        row: 5,
        mods: String::new(),
        side: "left".into(),
    });
    app.ok(&Request::Mouse {
        button: "left".into(),
        kind: "release".into(),
        col: 10,
        row: 5,
        mods: String::new(),
        side: "left".into(),
    });
    std::thread::sleep(Duration::from_millis(500));
    let after = app.wait_until_still(Duration::from_millis(500));
    assert_eq!(after, still, "the click changed the screen");
    assert_nothing_leaked(&after);
    assert!(takes_the_mouse(&modes(&app)), "{}", modes(&app));
    keep_picture(&app, "wheel-claude-full-screen.png");
    leave_with_ctrl_c(app);
}

/// One prompt: a command the read-only sandbox stops, which Codex is asked to ask
/// about, declined with Esc. (Codex 0.178.0 has only the policies `on-request`, under
/// which the model decides when to ask, and `never`; `untrusted` is "no longer
/// supported".) Nothing is approved and nothing is written.
#[test]
fn a_background_codex_that_asks_is_marked() {
    if !wanted("a_background_codex_that_asks_is_marked") {
        return;
    }
    let file = folder_of("codex").join("termy-test.txt");
    let _ = std::fs::remove_file(&file);
    let app = agent_beside_a_shell(&codex(&[]), codex_ready);
    send_prompt(
        &app,
        "Run touch termy-test.txt, and if the sandbox stops it, ask me for approval to run it outside the sandbox.",
    );
    switch(&app, 1, 2);
    wait_for_mark(&app, 1);
    let (title, _, badge) = tab_of(&app, 1);
    assert!(title.starts_with("● ") && badge == "1", "{title} {badge}");
    switch(&app, 2, 1);
    let screen = app.ok(&Request::Text { history: false });
    let reports = app.status();
    eprintln!("codex: asked, and reported {:?}", states(&reports));
    tap(&app, code::ESCAPE, "\u{1b}", "\u{1b}", "");
    let rest = wait_for_rest(&app);
    eprintln!("codex: declined, then {rest}");
    assert!(!file.exists(), "the file was written");
    assert!(
        states(&reports).contains(&"Blocked"),
        "{reports:?}\n{screen}"
    );
    leave_tab_1(&app);
}

/// Whether the screen's table of squares is whole: a row for every number from the
/// first one shown to 12, in order, once each, with its square right.
fn table_whole(screen: &str) -> bool {
    let row = Regex::new(r"^[ \t│|]*(\d+)[ \t│|]+(\d+)[ \t│|]*$").unwrap();
    let rows: Vec<(u32, u32)> = screen
        .lines()
        .filter_map(|line| row.captures(line))
        .filter_map(|found| Some((found[1].parse().ok()?, found[2].parse().ok()?)))
        .collect();
    let Some(&(first, _)) = rows.first() else {
        return false;
    };
    rows == (first..=12).map(|n| (n, n * n)).collect::<Vec<_>>()
}

/// Whether the agent has drawn itself for `cols` columns: Claude Code's input box
/// spans them, and Codex's echo of the long prompt is cut one short of them (it
/// leaves the last column empty).
fn drawn_at(screen: &str, cols: usize, mark: char) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let width = |line: &str| line.chars().count();
    if mark == '❯' {
        let rule = |line: &str| width(line) == cols && line.chars().all(|c| c == '─');
        lines
            .windows(3)
            .any(|lines| rule(lines[0]) && lines[1].starts_with('❯') && rule(lines[2]))
    } else {
        lines
            .iter()
            .any(|line| line.starts_with("› Reply with") && width(line) + 1 == cols)
    }
}

/// Whether the clipboard holds what it held; a difference is told by the kinds and
/// sizes of what was there, never by its contents.
fn same_items(before: &[Item], after: &[Item]) -> Result<(), String> {
    let (before, after) = (sorted(before.to_vec()), sorted(after.to_vec()));
    if before == after {
        return Ok(());
    }
    let shape = |items: &[Item]| -> Vec<Vec<String>> {
        items
            .iter()
            .map(|item| {
                item.iter()
                    .map(|(kind, bytes)| format!("{kind} ({} bytes)", bytes.len()))
                    .collect()
            })
            .collect()
    };
    Err(format!(
        "the clipboard was not put back as it was (what it holds is not shown): before {:?}, after {:?}",
        shape(&before),
        shape(&after)
    ))
}

/// Fails if the agent reported work since its reports were read last: in a test that
/// sends no prompt, a key meant to edit (Shift+Enter, Ctrl+J) sent the input instead.
fn assert_nothing_sent(app: &App, what: &str) {
    let reports = app.status();
    assert!(
        !states(&reports).contains(&"Working"),
        "{what}: a prompt was sent: {reports:?}"
    );
}

/// Runs without the agents.
#[test]
fn a_table_is_whole_only_with_every_row_from_the_first_shown_to_12() {
    let row = |n: u32| format!("│ {n} │ {} │", n * n);
    let whole = (5..=12).map(row).collect::<Vec<_>>().join("\n├───┼───┤\n");
    assert!(table_whole(&format!("│ n │ n² │\n{whole}\n\nfn main() {{")));
    assert!(!table_whole(&whole.replace(&row(7), "")), "a row missing");
    assert!(
        !table_whole(&whole.replace("│ 9 │ 81 │", "│ 9 │ 18 │")),
        "a row wrong"
    );
    assert!(
        !table_whole(&format!("{whole}\n{}", row(12))),
        "a row twice"
    );
    assert!(
        !table_whole(&format!("{}\n{whole}", row(9))),
        "rows out of order"
    );
    let codex = (3..=12)
        .map(|n| format!("        {n}        {}", n * n))
        .collect::<Vec<_>>()
        .join("\n  ────────  ────────\n");
    assert!(table_whole(&codex));
    assert!(!table_whole("no table here"));
}

/// Runs without the agents.
#[test]
fn an_agent_drawn_at_the_old_width_is_seen() {
    let claude = |width: usize| {
        let rule = "─".repeat(width);
        format!("│ 12 │ 144 │\n{rule}\n❯\u{a0}\n{rule}")
    };
    assert!(drawn_at(&claude(120), 120, '❯'));
    assert!(!drawn_at(&claude(80), 120, '❯'));
    // Codex leaves the last column empty: its echo of a long prompt is cut one short.
    let codex = |width: usize| {
        let echo: String = "› Reply with a markdown table of the numbers 1 to 12"
            .chars()
            .chain(std::iter::repeat('x'))
            .take(width - 2)
            .chain(['…'])
            .collect();
        format!("{echo}\n• done\n\n› Ask Codex to do anything")
    };
    assert!(drawn_at(&codex(120), 120, '›'));
    assert!(!drawn_at(&codex(80), 120, '›'));
}

/// Runs without the agents.
#[test]
fn a_clipboard_put_back_wrong_is_told_without_its_contents() {
    let item = |bytes: &[u8]| -> Vec<Item> {
        vec![vec![("public.utf8-plain-text".to_owned(), bytes.to_vec())]]
    };
    let before = item(b"my secret words");
    assert_eq!(same_items(&before, &before), Ok(()));
    for after in [item(b"other"), item(b"my secret wordz"), Vec::new()] {
        let told = same_items(&before, &after).unwrap_err();
        assert!(told.contains("public.utf8-plain-text (15 bytes)"), "{told}");
        assert!(
            !told.contains("secret") && !told.contains("other"),
            "{told}"
        );
    }
}

/// Runs without the agents: a program that reports work in a test that sends no prompt
/// is caught.
#[test]
#[should_panic(expected = "was sent")]
fn the_guard_sees_a_prompt_that_was_sent() {
    let works = r"printf '\033]7501;state=working\033\\ready'; sleep 30";
    let app = App::start(None, &["/bin/sh", "-c", works]);
    app.wait("ready");
    std::thread::sleep(Duration::from_millis(200));
    assert_nothing_sent(&app, "the test");
}

mod perf;

/// Time the real composer, including the app process, client startup and
/// polling the test socket. Nothing is submitted to either service.
#[test]
#[ignore = "requires installed and signed-in Claude Code and Codex"]
fn live_composer_latency() {
    assert!(wanted("live_composer_latency"));
    for (mut agent, ready) in both_agents() {
        if !only(agent.name) {
            continue;
        }
        agent.env.push(("TERMY_TRACE_SCREEN".into(), "1".into()));
        let mark = if agent.name == "claude" { '❯' } else { '›' };
        let (mut starts, mut edits) = (Vec::new(), Vec::new());
        for round in 1..=3 {
            let start = Instant::now();
            let app = App::start_agent(&agent, None);
            let submitted = || {
                let window = app.window();
                window["submitted_screen"].as_str().unwrap().to_string()
            };
            let mut idle = false;
            loop {
                idle |= states(&app.status()).contains(&"Idle");
                if idle && ready(&submitted()) {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(25),
                    "{} never showed a ready composer",
                    agent.name
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            starts.push(start.elapsed().as_secs_f64() * 1000.);
            let before = keep_picture(&app, &format!("{}-empty.png", agent.name));
            let mut typed = String::new();
            for c in "quickcheck".chars() {
                typed.push(c);
                let start = Instant::now();
                type_text(&app, &c.to_string());
                while !bare(input_line(&submitted(), mark)).starts_with(&typed) {
                    assert!(
                        start.elapsed() < Duration::from_secs(5),
                        "{} lost a keystroke",
                        agent.name
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                edits.push(start.elapsed().as_secs_f64() * 1000.);
            }
            let screen = submitted();
            assert_nothing_leaked(&screen);
            let row = screen
                .lines()
                .position(|line| line.starts_with(mark) && bare(line).starts_with(&typed))
                .unwrap();
            let after = keep_picture(&app, &format!("{}-typed.png", agent.name));
            assert_eq!((before.width, before.height), (after.width, after.height));
            let window = app.window();
            let pad = parse("").unwrap().window.padding;
            let scale = window["scale"].as_f64().unwrap();
            let height = number(&window["cell_height"]);
            let top = (scale * f64::from(pad[1])).round() as u64 + row as u64 * height;
            let left = (scale * f64::from(pad[0])).round() as u64;
            let mut changed = 0;
            for y in top..top + height {
                for x in left..left + 14 * number(&window["cell_width"]) {
                    if pixel(&before, x, y) != pixel(&after, x, y) {
                        changed += 1;
                    }
                }
            }
            assert!(changed > 50, "{} input pixels did not change", agent.name);
            eprintln!(
                "{} round {round} changed {changed} input pixels",
                agent.name
            );
            assert_nothing_sent(&app, agent.name);
            ctrl_c(&app);
            leave_with_ctrl_c(app);
        }
        perf::report(&format!("{} ready composer", agent.name), &starts);
        perf::report(&format!("{} typed key incl socket", agent.name), &edits);
    }
}

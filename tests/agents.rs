//! Claude Code and Codex, the real ones, each started in a session.
//!
//! These start the agents installed on this machine, signed in as whoever is signed in.
//! They send no prompt, so no model is used, but the agents keep their usual records of
//! having been started, and Claude Code asks once whether it may trust the (empty)
//! folder it is started in, which the test answers with yes. So they run only when
//! asked:
//!
//! ```text
//! TERMY_AGENT_TESTS=1 cargo test --all-features --test agents -- --nocapture
//! ```
//!
//! What they wait for is what the agents showed in December 2026 (Claude Code 2.1.352,
//! Codex 0.178.0); `docs/compat.md` has the details.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use termy::config::Config;
use termy::input::{KeyInput, encode_key, parse_chord};
use termy::pty::{PtySize, SpawnOptions};
use termy::session::palette::Palette;
use termy::session::{ProgramState, Session, SessionEvent, SessionOptions};

const COLS: u16 = 120;
const ROWS: u16 = 36;

/// Whether the tests with the real agents were asked for. Says so when they were not,
/// past the test harness, which would keep it to itself.
fn wanted(test: &str) -> bool {
    if std::env::var("TERMY_AGENT_TESTS").is_ok_and(|value| value == "1") {
        return true;
    }
    let note = format!("{test}: skipped (set TERMY_AGENT_TESTS=1 to start the real agent)\n");
    std::io::stderr().write_all(note.as_bytes()).unwrap();
    false
}

/// The folder an agent is started in: outside every project, with nothing in it, and
/// the same one each time, so that Claude Code asks about trusting it only once.
fn folder(agent: &str) -> PathBuf {
    let folder = std::env::temp_dir().join("termy-agent-tests").join(agent);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

struct Agent {
    session: Session,
    events: Receiver<SessionEvent>,
}

impl Agent {
    /// Starts `program` in its folder, without the marks that this test run carries
    /// when it is itself run by an agent.
    fn start(program: &str) -> Agent {
        let (events, received) = mpsc::channel();
        let options = SessionOptions {
            spawn: SpawnOptions {
                program: program.into(),
                args: Vec::new(),
                cwd: Some(folder(program)),
                env: Vec::new(),
                unset: ["CLAUDECODE", "CLAUDE_CODE_*", "CODEX_*"]
                    .map(String::from)
                    .to_vec(),
                size: PtySize {
                    cols: COLS,
                    rows: ROWS,
                    cell_width: 9,
                    cell_height: 18,
                },
            },
            scrollback: 1000,
            palette: Palette::from_config(&Config::default().colors),
            cursor: Config::default().cursor,
            capture_raw: 1 << 20,
        };
        let session = Session::spawn(options, Arc::new(events))
            .unwrap_or_else(|error| panic!("could not start {program}: {error}"));
        Agent {
            session,
            events: received,
        }
    }

    /// Waits until the screen is one that `shows` accepts, and returns it.
    fn wait(&self, what: &str, shows: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let screen = self.session.screen_text();
            if shows(&screen) {
                return screen;
            }
            if let Some(code) = self.session.exit_code() {
                panic!("the agent exited with {code} before showing {what}:\n{screen}");
            }
            assert!(Instant::now() < deadline, "never saw {what}:\n{screen}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until the screen has not changed for `quiet`, and returns it.
    fn wait_until_still(&self, quiet: Duration) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut screen = self.session.screen_text();
        let mut since = Instant::now();
        while since.elapsed() < quiet {
            assert!(
                Instant::now() < deadline,
                "the screen kept changing:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(20));
            let now = self.session.screen_text();
            if now != screen {
                screen = now;
                since = Instant::now();
            }
        }
        screen
    }

    /// Waits until the agent has asked for keys in the form that tells Shift+Enter
    /// from Enter, and for pasted text to be marked. It asks a moment after it has
    /// drawn its first screen.
    fn wait_until_keys_and_paste_are_set_up(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let modes = self.session.modes();
            if !modes.keys.kitty.is_empty() && modes.bracketed_paste {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the keyboard protocol and bracketed paste were not both asked for: {modes:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Presses a key, encoded the way the agent has asked for keys.
    fn press(&self, chord: &str) {
        let (mods, key) = parse_chord(chord).unwrap();
        let bytes = encode_key(&KeyInput::press(key, mods), self.session.modes().keys).unwrap();
        self.session.write(bytes);
    }

    /// Waits until the agent has told the terminal that it is idle: it asked whether
    /// the terminal keeps such reports, or sent one unasked, and the session passed it
    /// on.
    fn wait_until_it_reports_idle(&self, app: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(SessionEvent::Status(Some(status)))
                    if status.state == ProgramState::Idle && status.app.as_deref() == Some(app) =>
                {
                    return;
                }
                Ok(_) => {}
                Err(_) => panic!(
                    "{app} never reported that it is idle:\n{}",
                    self.session.screen_text()
                ),
            }
        }
    }

    /// Closes the session, as closing its tab would, and checks that the agent went
    /// with it.
    fn close(self) {
        let pid = self.session.pid();
        drop(self.session);
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid as i32, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "the agent (process {pid}) outlived its session"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Fails if the screen shows part of an escape sequence as text.
fn assert_nothing_leaked(screen: &str) {
    if let Some(fragment) = leaked_fragment(screen) {
        panic!("{fragment:?} on the screen looks like an escape sequence shown as text:\n{screen}");
    }
}

/// The start of text that looks like an escape sequence which lost its beginning and
/// was printed instead of obeyed: `[?25h`, `[0m`, `]11;rgb:…`.
///
/// That is `[`, not after a letter, digit or `_`, followed by an optional `?`, any
/// digits and semicolons, and a letter or `~`; or `]` followed by digits and `;`.
fn leaked_fragment(screen: &str) -> Option<&str> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut before = None;
    for (at, c) in screen.char_indices() {
        let length = match c {
            '[' if !before.is_some_and(is_word) => parameters_and_final(&screen[at + 1..]),
            ']' => number_and_semicolon(&screen[at + 1..]),
            _ => None,
        };
        if let Some(length) = length {
            return Some(&screen[at..at + 1 + length]);
        }
        before = Some(c);
    }
    None
}

/// How long the start of `text` is that reads `?` (or not), digits and semicolons (or
/// none), then a letter or `~`.
fn parameters_and_final(text: &str) -> Option<usize> {
    let parameters = text.strip_prefix('?').unwrap_or(text);
    let last = parameters.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
    last.starts_with(|c: char| c.is_ascii_alphabetic() || c == '~')
        .then(|| text.len() - last.len() + 1)
}

/// How long the start of `text` is that reads digits, then `;`.
fn number_and_semicolon(text: &str) -> Option<usize> {
    let last = text.trim_start_matches(|c: char| c.is_ascii_digit());
    (last.len() < text.len() && last.starts_with(';')).then(|| text.len() - last.len() + 1)
}

/// Whether the screen has Claude Code's input box: the line with its `❯` between two
/// rules that each span the whole width.
fn has_input_box(screen: &str) -> bool {
    let is_rule =
        |line: &str| line.chars().count() == usize::from(COLS) && line.chars().all(|c| c == '─');
    let lines: Vec<&str> = screen.lines().collect();
    lines
        .windows(3)
        .any(|lines| is_rule(lines[0]) && lines[1].starts_with('❯') && is_rule(lines[2]))
}

#[test]
fn claude_reaches_its_prompt_without_garbage() {
    if !wanted("claude_reaches_its_prompt_without_garbage") {
        return;
    }
    let agent = Agent::start("claude");
    let asks_for_trust = |screen: &str| screen.contains("Yes, I trust this folder");
    let screen = agent.wait(
        "the question about the folder, or the input box",
        |screen| asks_for_trust(screen) || has_input_box(screen),
    );
    if asks_for_trust(&screen) {
        // A moment after the question appears it is drawn anew, back on its first
        // choice, and keys pressed before that are lost (measured: 0.14 s). So wait,
        // as someone reading it would.
        let screen = agent.wait_until_still(Duration::from_secs(1));
        assert_nothing_leaked(&screen);
        assert!(screen.contains("❯ No, exit"), "{screen}");
        agent.press("down");
        agent.wait("\"Yes, I trust this folder\" chosen", |screen| {
            screen.contains("❯ Yes, I trust this folder")
        });
        agent.press("enter");
    }
    let screen = agent.wait("the input box", |screen| {
        screen.contains("Claude Code v") && has_input_box(screen)
    });
    assert_nothing_leaked(&screen);
    agent.wait_until_keys_and_paste_are_set_up();
    agent.wait_until_it_reports_idle("claude-code");
    agent.close();
}

#[test]
fn codex_reaches_its_composer_without_garbage() {
    if !wanted("codex_reaches_its_composer_without_garbage") {
        return;
    }
    let agent = Agent::start("codex");
    let screen = agent.wait("the composer", |screen| {
        screen.contains("OpenAI Codex") && screen.lines().any(|line| line.starts_with('›'))
    });
    assert_nothing_leaked(&screen);
    agent.wait_until_keys_and_paste_are_set_up();
    agent.wait_until_it_reports_idle("codex");
    // The composer's background is a shade of the terminal's, which Codex asks for.
    let output = agent.session.take_raw();
    assert!(
        output.windows(5).any(|bytes| bytes == b"48;2;"),
        "no background colour was set: was the question for the terminal's answered?"
    );
    agent.close();
}

#[test]
fn sequences_that_lost_their_beginning_are_recognized() {
    for (screen, fragment) in [
        ("[?25h", "[?25h"),
        ("[0m", "[0m"),
        ("ready [38;2;10;20;30mred", "[38;2;10;20;30m"),
        ("line one\n[2Jline two", "[2J"),
        ("x\n [H", "[H"),
        ("pasted: [200~text", "[200~"),
        ("[?u", "[?u"),
        ("é [6n", "[6n"),
        ("]11;rgb:0f0f/1111/1212", "]11;"),
        ("title ]0;claude", "]0;"),
        ("a]7501;state=idle", "]7501;"),
        ("see (]8;;https://example.com) [1;1R", "]8;"),
        ("see (link) [1;1R", "[1;1R"),
    ] {
        assert_eq!(leaked_fragment(screen), Some(fragment), "{screen:?}");
    }
}

#[test]
fn ordinary_text_with_brackets_is_not_taken_for_a_sequence() {
    for screen in [
        "",
        "plain text",
        "items[0] and items[12] and map[key]",
        "é[1m",
        "name_[x",
        "[",
        "[?",
        "[12;",
        "[12;34",
        "[ ] to do",
        "[1] first, [2] second",
        "[12:30] time",
        "]",
        "];",
        "] 11;",
        "a]b;",
        "──────\n❯ Try \"fix lint errors\"\n──────\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent",
        "› Ask Codex to do anything\n  ← for agents · ? for shortcuts  ⚠ 4 warnings · f2 to view",
    ] {
        assert_eq!(leaked_fragment(screen), None, "{screen:?}");
    }
}

#[test]
fn the_input_box_counts_only_with_whole_borders() {
    let rule = "─".repeat(usize::from(COLS));
    let prompt = "❯\u{a0}Try \"fix lint errors\"";
    assert!(has_input_box(&format!(
        "Claude Code v2\n\n{rule}\n{prompt}\n{rule}\n  status"
    )));
    assert!(has_input_box(&format!("{rule}\n❯\n{rule}")));
    let short = "─".repeat(usize::from(COLS) - 1);
    let broken = format!("{}[0m{}", "─".repeat(58), "─".repeat(59));
    assert_eq!(broken.chars().count(), usize::from(COLS));
    for screen in [
        format!("{short}\n{prompt}\n{short}"),
        format!("{rule}\n{prompt}\n{short}"),
        format!("{broken}\n{prompt}\n{rule}"),
        format!("{rule}\n{prompt}"),
        format!("{rule}\n  no prompt here\n{rule}"),
        format!("{rule}\n\n{prompt}\n{rule}"),
        format!("{rule}\n Accessing workspace:\n ❯ No, exit\n   Yes, I trust this folder"),
        String::new(),
    ] {
        assert!(!has_input_box(&screen), "{screen}");
    }
}

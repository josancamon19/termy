//! What the app's tests and the agent matrix share: the app started hidden with a
//! program, a folder, a config path and a pasteboard of its own, and driven over its
//! automation socket; and the keys, waits and screens they use.

#![allow(dead_code)]

use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use termy::control::{Request, Response, request};
use termy::platform::Pasteboard;

/// How long anything here waits for the app at most.
pub const PATIENCE: Duration = Duration::from_secs(10);

/// The app, started for one test. It is killed, and its folder and pasteboard
/// removed, when the test is over.
pub struct App {
    pub child: Child,
    pub socket: PathBuf,
    pub folder: PathBuf,
    /// Where `TERMY_CONFIG` points.
    pub config: PathBuf,
    pub pasteboard: String,
    pub stderr: Arc<Mutex<Vec<u8>>>,
}

impl App {
    /// Starts the app hidden, with `config` in its config file (none: no file), and
    /// `program` in its window. Returns once the app answers for its session, or
    /// has ended.
    pub fn start(config: Option<&str>, program: &[&str]) -> App {
        App::start_with(config, &[], program)
    }

    /// As [`App::start`], with more in the app's environment.
    pub fn start_with(config: Option<&str>, env: &[(&str, &str)], program: &[&str]) -> App {
        App::start_as("--hidden", config, env, program)
    }

    /// As [`App::start_with`], shown as `how` says: `--hidden`, or `--inactive` for a
    /// window on the screen that does not take the keyboard.
    pub fn start_as(
        how: &str,
        config: Option<&str>,
        env: &[(&str, &str)],
        program: &[&str],
    ) -> App {
        App::launch(how, config, env, program, None)
    }

    /// Starts the app hidden with a real agent as its program, in the folder the agent
    /// already trusts, with the real home folder (where its sign-in is) and without the
    /// variables that mark this test run as itself run by an agent.
    pub fn start_agent(agent: &Agent, config: Option<&str>) -> App {
        let program: Vec<&str> = std::iter::once(agent.program.to_str().unwrap())
            .chain(agent.args.iter().map(String::as_str))
            .collect();
        let env: Vec<(&str, &str)> = agent
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        App::launch(
            "--hidden",
            config,
            &env,
            &program,
            Some(folder_of(agent.name)),
        )
    }

    /// Starts the app as `how` says. Without `agent_folder`, everything it runs has the
    /// app's scratch folder for its home; with it, the real home and that folder.
    fn launch(
        how: &str,
        config: Option<&str>,
        env: &[(&str, &str)],
        program: &[&str],
        agent_folder: Option<PathBuf>,
    ) -> App {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{number}", std::process::id());
        let folder = std::env::temp_dir().join(format!("termy-test-app-{id}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let socket = folder.join("app.sock");
        let config_path = folder.join("config.toml");
        if let Some(text) = config {
            std::fs::write(&config_path, text).unwrap();
        }
        let pasteboard = format!("test-{id}");
        let mut command = Command::new(env!("CARGO_BIN_EXE_termy"));
        command
            .arg(how)
            .arg("--automation")
            .arg(&socket)
            .args(["--pasteboard", &pasteboard])
            .env("TERMY_CONFIG", &config_path)
            .env_remove("TERMY_TRACE_STARTUP")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        match &agent_folder {
            // Nothing a test runs starts in the user's home folder.
            None => {
                command.env("HOME", &folder);
            }
            Some(agent_folder) => {
                command.arg("--cwd").arg(agent_folder);
                for (name, _) in std::env::vars_os() {
                    let name = name.to_string_lossy();
                    if name == "CLAUDECODE"
                        || name.starts_with("CLAUDE_CODE_")
                        || name.starts_with("CODEX_")
                    {
                        command.env_remove(&*name);
                    }
                }
            }
        }
        for (name, value) in env {
            command.env(name, value);
        }
        command.arg("--").args(program);
        let mut child = command.spawn().unwrap();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let mut pipe = child.stderr.take().unwrap();
        let kept = Arc::clone(&stderr);
        thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(read @ 1..) = pipe.read(&mut buffer) {
                kept.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        });
        let mut app = App {
            child,
            socket,
            folder,
            config: config_path,
            pasteboard,
            stderr,
        };
        let deadline = Instant::now() + PATIENCE;
        loop {
            if app.child.try_wait().unwrap().is_some() {
                return app;
            }
            if request(&app.socket, &Request::Status).is_ok_and(|answer| answer.ok) {
                return app;
            }
            assert!(
                Instant::now() < deadline,
                "the app did not answer: {}",
                app.stderr()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn ask(&self, asked: &Request) -> Response {
        request(&self.socket, asked).unwrap()
    }

    pub fn ok(&self, asked: &Request) -> String {
        let answer = self.ask(asked);
        assert!(answer.ok, "{asked:?}: {answer:?}");
        answer.output
    }

    pub fn window(&self) -> Value {
        serde_json::from_str(&self.ok(&Request::Window)).unwrap()
    }

    pub fn tabs(&self) -> Value {
        serde_json::from_str(&self.ok(&Request::Tabs)).unwrap()
    }

    /// Does what a shortcut's action names, in the tab the user is in.
    pub fn act(&self, name: &str) {
        self.ok(&Request::Action { name: name.into() });
    }

    /// The tab the user is in.
    pub fn current(&self) -> u64 {
        let tabs = self.tabs();
        let current = listed(&tabs)
            .into_iter()
            .filter(|tab| tab.current)
            .collect::<Vec<_>>();
        assert_eq!(current.len(), 1, "{tabs}");
        current[0].tab
    }

    /// Waits until the screen matches `pattern`, and gives the screen.
    pub fn wait(&self, pattern: &str) -> String {
        self.ok(&Request::Wait {
            pattern: pattern.into(),
            timeout_ms: PATIENCE.as_millis() as u64,
        })
    }

    /// Waits until the window says `what` of itself.
    pub fn wait_for_window(&self, what: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let window = self.window();
            if what(&window) {
                return window;
            }
            assert!(Instant::now() < deadline, "never so: {window}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// How the app ended, if it ends within `limit`.
    pub fn ended_within(&mut self, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// What the app wrote to its standard error so far.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }

    /// Waits until the app's standard error holds `text`, and gives all of it.
    pub fn wait_for_stderr(&self, text: &str) -> String {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let said = self.stderr();
            if said.contains(text) {
                return said;
            }
            assert!(Instant::now() < deadline, "never said {text:?}: {said}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        Pasteboard::named(&self.pasteboard).release();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// A config whose shell, for the tabs a test opens, is `/bin/sh` and not the user's.
pub const SHELL: &str = "[shell]\nprogram = \"/bin/sh\"\nargs = []\n";

/// A shell's prompt at the end of a line: rows are read without their trailing
/// spaces.
pub const PROMPT: &str = "(?m)\\$$";

/// One tab as `tabs` lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    pub tab: u64,
    pub window: u64,
    pub selected: bool,
    pub current: bool,
}

pub fn listed(tabs: &Value) -> Vec<Listed> {
    tabs["tabs"]
        .as_array()
        .unwrap_or_else(|| panic!("no tabs: {tabs}"))
        .iter()
        .map(|tab| Listed {
            tab: number(&tab["tab"]),
            window: number(&tab["window"]),
            selected: tab["selected"].as_bool().unwrap(),
            current: tab["current"].as_bool().unwrap(),
        })
        .collect()
}

/// The tabs of each window, in the order the windows and their tab bars show them.
pub fn windows(tabs: &Value) -> Vec<Vec<u64>> {
    let mut windows: Vec<(u64, Vec<u64>)> = Vec::new();
    for tab in listed(tabs) {
        match windows.iter_mut().find(|(window, _)| *window == tab.window) {
            Some((_, tabs)) => tabs.push(tab.tab),
            None => windows.push((tab.window, vec![tab.tab])),
        }
    }
    windows.into_iter().map(|(_, tabs)| tabs).collect()
}

pub fn number(value: &Value) -> u64 {
    value
        .as_u64()
        .unwrap_or_else(|| panic!("not a number: {value}"))
}

/// A key event made as macOS makes one, given to the window: down, or up.
pub fn ns_key(code: u16, chars: &str, plain: &str, mods: &str, up: bool, repeat: bool) -> Request {
    Request::NsKey {
        code,
        chars: chars.into(),
        plain: plain.into(),
        mods: mods.into(),
        up,
        repeat,
    }
}

/// A key pressed and let go. `code` is the Mac's virtual key code.
pub fn tap(app: &App, code: u16, chars: &str, plain: &str, mods: &str) {
    for up in [false, true] {
        app.ok(&ns_key(code, chars, plain, mods, up, false));
    }
}

/// The Mac's virtual key codes the tests type with.
pub mod code {
    pub const A: u16 = 0;
    pub const S: u16 = 1;
    pub const G: u16 = 5;
    pub const Z: u16 = 6;
    pub const X: u16 = 7;
    pub const C: u16 = 8;
    pub const V: u16 = 9;
    pub const RETURN: u16 = 36;
    pub const L: u16 = 37;
    pub const BACKSPACE: u16 = 51;
    pub const LEFT: u16 = 123;
    pub const RIGHT: u16 = 124;
    pub const J: u16 = 38;
    pub const ESCAPE: u16 = 53;
    pub const DOWN: u16 = 125;
    pub const UP: u16 = 126;
}

pub const LEFT: &str = "\u{f702}";
pub const RIGHT: &str = "\u{f703}";

/// How long an agent is given to show what is waited for.
pub const AGENT_PATIENCE: Duration = Duration::from_secs(90);

impl App {
    /// Waits until the screen (or, with `history`, the screen and what scrolled away)
    /// is one that `shows` accepts, and gives it. Fails when the app ended.
    pub fn wait_until(&self, what: &str, history: bool, shows: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + AGENT_PATIENCE;
        loop {
            let answer = request(&self.socket, &Request::Text { history });
            let screen = match answer {
                Ok(answer) if answer.ok => answer.output,
                other => panic!("no screen while waiting for {what}: {other:?}"),
            };
            if shows(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "never saw {what}:\n{screen}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until the screen has not changed for `quiet`, and gives it.
    pub fn wait_until_still(&self, quiet: Duration) -> String {
        let deadline = Instant::now() + AGENT_PATIENCE;
        let mut last = self.ok(&Request::Text { history: false });
        let mut since = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(100));
            let screen = self.ok(&Request::Text { history: false });
            if screen != last {
                last = screen;
                since = Instant::now();
            } else if since.elapsed() >= quiet {
                return last;
            }
            assert!(
                Instant::now() < deadline,
                "the screen never stood still:\n{last}"
            );
        }
    }

    /// The status reports among the session's events since this was asked last,
    /// oldest first, each as the session wrote it (`Status(Some(ProgramStatus { state:
    /// Idle, … }))`).
    pub fn status(&self) -> Vec<String> {
        self.ok(&Request::Events { clear: true })
            .lines()
            .filter(|line| line.starts_with("Status("))
            .map(str::to_owned)
            .collect()
    }

    /// Waits until a status report in `state` (`Idle`, `Working`, `Done`, `Blocked`,
    /// `Error`) came, and gives every report seen meanwhile.
    pub fn wait_for_status(&self, state: &str) -> Vec<String> {
        let deadline = Instant::now() + AGENT_PATIENCE;
        let mut seen = Vec::new();
        loop {
            seen.extend(self.status());
            if seen
                .iter()
                .any(|line| line.contains(&format!("state: {state}")))
            {
                return seen;
            }
            assert!(Instant::now() < deadline, "no {state} report: {seen:?}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A real agent, as a matrix test starts it.
pub struct Agent {
    /// `claude` or `codex`: also the name of the folder it runs in.
    pub name: &'static str,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Claude Code with its smallest model, and `args` and `env` for the run.
pub fn claude(args: &[&str], env: &[(&str, &str)]) -> Agent {
    Agent {
        name: "claude",
        program: on_path("claude"),
        args: ["--model", "haiku"]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect(),
        env: env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
    }
}

/// Codex with its cheapest model, a sandbox that writes nothing and asks before
/// anything, and `args` for the run.
pub fn codex(args: &[&str]) -> Agent {
    let cheap = [
        "-m",
        "gpt-6-luna",
        "-c",
        "model_reasoning_effort=low",
        "-s",
        "read-only",
        "-a",
        "on-request",
    ];
    Agent {
        name: "codex",
        program: on_path("codex"),
        args: cheap
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect(),
        env: Vec::new(),
    }
}

/// Where a program is on this test's `PATH`.
fn on_path(program: &str) -> PathBuf {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|folder| folder.join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{program} is not on PATH"))
}

/// The folder an agent runs in: the one plan 1 made, which it already trusts.
pub fn folder_of(agent: &str) -> PathBuf {
    let folder = std::env::temp_dir().join("termy-agent-tests").join(agent);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Whether the tests with the real agents were asked for; says so when not.
pub fn wanted(test: &str) -> bool {
    use std::io::Write;
    if std::env::var("TERMY_AGENT_TESTS").is_ok_and(|value| value == "1") {
        return true;
    }
    let note = format!("{test}: skipped (set TERMY_AGENT_TESTS=1 to start the real agents)\n");
    std::io::stderr().write_all(note.as_bytes()).unwrap();
    false
}

/// Whether the screen has Claude Code's input box: a line starting with `❯` between
/// two rules of `─`, each as wide as the widest line on the screen (the whole width:
/// a box still drawn for a narrower window is not it).
pub fn claude_ready(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    let width = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    let is_rule =
        |line: &str| width > 0 && line.chars().count() == width && line.chars().all(|c| c == '─');
    lines
        .windows(3)
        .any(|lines| is_rule(lines[0]) && lines[1].starts_with('❯') && is_rule(lines[2]))
}

/// Whether the screen has Codex's composer: the last line starting with `›`, with no
/// line of the transcript (`•`) below it — a prompt it sent is echoed with a `›` too.
/// Codex's own pickers (an update, a model) have `›` lines as well: the tests wait for
/// its `Idle` report too, which it sends at the composer only.
pub fn codex_ready(screen: &str) -> bool {
    let lines: Vec<&str> = screen.lines().collect();
    lines
        .iter()
        .rposition(|line| line.starts_with('›'))
        .is_some_and(|at| !lines[at + 1..].iter().any(|line| line.starts_with('•')))
}

/// Fails if the screen shows part of an escape sequence as text. (Plan 1's check, from
/// `tests/agents.rs`, which runs without this harness's feature.)
pub fn assert_nothing_leaked(screen: &str) {
    if let Some(fragment) = leaked_fragment(screen) {
        panic!("{fragment:?} on the screen looks like an escape sequence shown as text:\n{screen}");
    }
}

/// The start of text that looks like an escape sequence which lost its beginning and
/// was printed instead of obeyed: `[?25h`, `[0m`, `]11;rgb:…`.
pub fn leaked_fragment(screen: &str) -> Option<&str> {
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

fn parameters_and_final(text: &str) -> Option<usize> {
    let parameters = text.strip_prefix('?').unwrap_or(text);
    let last = parameters.trim_start_matches(|c: char| c.is_ascii_digit() || c == ';');
    let mut after = last.chars();
    let end = after.next()?;
    if !(end.is_ascii_alphabetic() || end == '~') {
        return None;
    }
    // A bracket and a word, as in an agent's `[Image #1]`, is text: a sequence with
    // nothing before its final letter is not followed by another letter. (Plan 1's
    // copy in `tests/agents.rs` has no such labels to meet, and keeps the stricter
    // rule.)
    if last.len() == text.len() && after.next().is_some_and(char::is_alphabetic) {
        return None;
    }
    Some(text.len() - last.len() + 1)
}

fn number_and_semicolon(text: &str) -> Option<usize> {
    let last = text.trim_start_matches(|c: char| c.is_ascii_digit());
    (last.len() < text.len() && last.starts_with(';')).then(|| text.len() - last.len() + 1)
}

/// The Mac's virtual key code of each character a test types on a US keyboard, and
/// whether it takes Shift.
fn us_key(c: char) -> Option<(u16, bool)> {
    let letter_codes: &[(char, u16)] = &[
        ('a', 0),
        ('s', 1),
        ('d', 2),
        ('f', 3),
        ('h', 4),
        ('g', 5),
        ('z', 6),
        ('x', 7),
        ('c', 8),
        ('v', 9),
        ('b', 11),
        ('q', 12),
        ('w', 13),
        ('e', 14),
        ('r', 15),
        ('y', 16),
        ('t', 17),
        ('o', 31),
        ('u', 32),
        ('i', 34),
        ('p', 35),
        ('l', 37),
        ('j', 38),
        ('k', 40),
        ('n', 45),
        ('m', 46),
    ];
    let others: &[(char, u16, bool)] = &[
        ('1', 18, false),
        ('2', 19, false),
        ('3', 20, false),
        ('4', 21, false),
        ('6', 22, false),
        ('5', 23, false),
        ('9', 25, false),
        ('7', 26, false),
        ('8', 28, false),
        ('0', 29, false),
        ('-', 27, false),
        ('.', 47, false),
        ('/', 44, false),
        (' ', 49, false),
        ('@', 19, true),
        ('_', 27, true),
        (',', 43, false),
    ];
    if let Some((_, code)) = letter_codes
        .iter()
        .find(|(letter, _)| *letter == c.to_ascii_lowercase())
    {
        return Some((*code, c.is_ascii_uppercase()));
    }
    others
        .iter()
        .find(|(other, _, _)| *other == c)
        .map(|(_, code, shift)| (*code, *shift))
}

/// Types `text` key by key, as a US keyboard would.
pub fn type_text(app: &App, text: &str) {
    for c in text.chars() {
        let (code, shift) = us_key(c).unwrap_or_else(|| panic!("no key for {c:?}"));
        let typed = c.to_string();
        tap(app, code, &typed, &typed, if shift { "shift" } else { "" });
    }
}

/// The color of a pixel of a picture, as red, green and blue.
pub fn pixel(image: &termy::render::Image, x: u64, y: u64) -> [u8; 3] {
    let at = ((y * u64::from(image.width) + x) * 4) as usize;
    let bgra = &image.bgra[at..at + 4];
    [bgra[2], bgra[1], bgra[0]]
}

/// The tab with this number as `tabs` lists it, with its title and whether it is
/// marked, and the badge.
pub fn tab_of(app: &App, number: u64) -> (String, bool, Value) {
    let tabs = app.tabs();
    let tab = tabs["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tab| tab["tab"] == number)
        .unwrap_or_else(|| panic!("no tab {number}: {tabs}"))
        .clone();
    (
        tab["title"].as_str().unwrap().to_owned(),
        tab["marked"].as_bool().unwrap(),
        tabs["badge"].clone(),
    )
}

/// Waits until `what` holds of the tabs.
pub fn wait_for_tabs(app: &App, what: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !what(app) {
        assert!(Instant::now() < deadline, "never so: {}", app.tabs());
        thread::sleep(Duration::from_millis(20));
    }
}

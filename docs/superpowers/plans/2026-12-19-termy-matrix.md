# Termy Agent Matrix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Know that Claude Code and Codex work in Termy, in the configurations the spec names. Each row of the spec's compatibility matrix becomes a test that starts the real agent in the real app (hidden), drives it as a person would, and checks what it shows and sends; what fails is fixed, and `docs/compat.md` records it all.

**Architecture:** The matrix tests live in `tests/matrix.rs` and share the app harness of `tests/app.rs`, moved to `tests/common/mod.rs`. A matrix test starts the app hidden with the agent as its program, in the folder the agent already trusts, with its settings given for that run only (`claude --settings '<json>'`, `codex -c key=value`), and drives it through the automation socket: real key events (`ns-key`), pastes, drops, resizes, focus, tabs. Like plan 1's agent tests they are opt-in (`TERMY_AGENT_TESTS=1`); they use the cheapest models and one-sentence prompts, and each says how many prompts it sends.

**Tech Stack:** plans 1 to 4's; no new crate. Claude Code 2.1.353 and Codex 0.178.0 as installed.

**Spec:** `docs/superpowers/specs/2026-12-17-termy-design.md`, section 9.4 (the matrix) and 9.5, with sections 7 and 13. This is plan 5 of 6 (build-order step 5: "Compatibility matrix against real agents; fix what it finds"). `docs/compat.md` holds what plans 1 to 4 saw of both agents (start sequences, wait patterns, status reports, both renderers).

The matrix's "trust prompt" was seen and answered in plan 1 (`docs/compat.md`); the folders the agents run in here are the ones they already trust, so it does not come up again.

Known before this plan, from the agents' documentation and plan 1: Claude Code takes `--settings '<json>'` for one session and writes it to no file; its `theme` is one of `dark`, `light`, `dark-daltonized`, `light-daltonized`, `dark-ansi`, `light-ansi`; its `preferredNotifChannel` is one of `auto` (nothing at all in a terminal it does not recognize, which Termy is), `terminal_bell`, `iterm2`, `iterm2_with_bell`, `kitty`, `ghostty`, `notifications_disabled`; `CLAUDE_CODE_NO_FLICKER=1` chooses the full-screen renderer and `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` the classic one; its image paste is Ctrl+V on macOS (Cmd+V only in iTerm2). With default settings, Claude Code's status reports are the only sign Termy gets that it finished or needs the user. Codex rings the bell (or sends `OSC 9`) for notifications only while it believes the terminal does not have the keyboard, which it learns from focus reports; `--no-alt-screen` gives its inline viewport.

## Global Constraints

- Everything in plans 1 to 4's Global Constraints holds; this plan adds no code to the app beyond the fixes its tests call for, each with its test first.
- **Opt-in and cheap.** A matrix test runs only with `TERMY_AGENT_TESTS=1` and says "skipped" otherwise. It uses `claude --model haiku` and `codex -m gpt-6-luna -c model_reasoning_effort=low`, prompts of one sentence, and its doc comment states how many prompts it sends. The whole matrix sends at most 16.
- **The user's settings stay theirs.** Settings are given per run only (`--settings '<json>'`, `-c`); no file of either agent is written by a test. The agents run in `$TMPDIR/termy-agent-tests/<agent>`, which they already trust. Codex runs with `-s read-only -a on-request`.
- **Nothing is approved.** A test that makes Claude Code ask permission asks for a command that changes nothing (`date`) and declines it (Esc). No tool runs.
- **The user's clipboard is not touched.** The one test that needs the real clipboard (Ctrl+V of an image) is also gated by `TERMY_CLIPBOARD_TESTS=1`, which this plan never sets; it runs only after the user says yes.
- The agents get the real `HOME` (their sign-in lives there) and an environment without this session's own `CLAUDECODE`, `CLAUDE_CODE_*` and `CODEX_*` variables; the renderer variable a test asks for is set after those are removed.
- Nothing from the agents' screens that names the user's account (an email, an organization) goes into the repository; pictures stay in the scratch folder.

## Review Focus

1. A window resized while an agent streams an answer: its borders are redrawn whole, nothing of an escape sequence shows as text, and the input box or composer is intact afterwards (Task 4, `answers_stream_through_a_resize`).
2. Keys typed the moment the input box appears, before the agent has switched on its keyboard protocol: none is lost and none doubled (Task 2, `keys_typed_at_once_arrive_once`).
3. Attention from a real agent: one marker for a background tab that finished or needs approval, none for the tab the user is in, gone when the tab gets the keyboard, and no marker left after the agent exits (Task 5, `a_background_agent_that_needs_the_user_is_marked`).
4. Leaving an agent: the shell behind it gets its modes back (no mouse reporting, no keyboard protocol, the main screen, the cursor shown), whichever way the agent was left (Task 6, `leaving_an_agent_gives_the_shell_back`).
5. Large pastes and image paths with spaces: the paste arrives whole and the agent shows it collapsed, and an image's quoted path becomes an attachment (Task 3, `a_large_paste_arrives_whole_in_both_agents`, `an_image_path_with_spaces_is_attached`).

---

### Task 1: The matrix harness, and both agents started and left in the app

**Files:**
- Create: `tests/common/mod.rs` (the `App` harness of `tests/app.rs`, moved), `tests/matrix.rs`
- Modify: `tests/app.rs` (`mod common;` and its helpers removed), `Cargo.toml` (`[[test]] name = "matrix"`, `required-features = ["automation"]`)

**Interfaces:**
- Produces (in `tests/common/mod.rs`):

```rust
pub struct App { /* plan 3's fields */ }
impl App {
    pub fn start(config: Option<&str>, program: &[&str]) -> App;          // as before: scratch HOME
    pub fn start_with(config: Option<&str>, env: &[(&str, &str)], program: &[&str]) -> App;
    pub fn start_as(how: &str, config: Option<&str>, env: &[(&str, &str)], program: &[&str]) -> App;
    pub fn start_agent(agent: &Agent, config: Option<&str>) -> App;        // real HOME, agent's folder
    // plan 3 and 4's: ask, ok, window, tabs, act, current, wait, wait_for_window, ended_within, stderr, wait_for_stderr
    pub fn status(&self) -> Vec<String>;   // the status reports among `events`, oldest first, taken
}
pub struct Agent { pub name: &'static str, pub program: PathBuf, pub args: Vec<String>, pub env: Vec<(String, String)> }
pub fn claude(args: &[&str], env: &[(&str, &str)]) -> Agent;   // finds `claude` on PATH; adds --model haiku
pub fn codex(args: &[&str]) -> Agent;                           // adds -m gpt-6-luna -c model_reasoning_effort=low -s read-only -a on-request
pub fn wanted(test: &str) -> bool;                              // TERMY_AGENT_TESTS=1, else says "skipped"
pub fn claude_ready(screen: &str) -> bool;                      // plan 1's input box: rule, `❯`, rule
pub fn codex_ready(screen: &str) -> bool;                       // `OpenAI Codex` and a line starting `›`
pub fn assert_nothing_leaked(screen: &str);                     // plan 1's, moved here
```

Rules:
- `start_agent` starts the app `--hidden` with `--cwd $TMPDIR/termy-agent-tests/<name>`, the agent's program and arguments after `--`, the real `HOME`, `TERMY_CONFIG` in the app's scratch folder, and the environment of the test minus `CLAUDECODE`, `CLAUDE_CODE_*` and `CODEX_*`, then the agent's own variables.
- The app's `wait` request is used with a long patience (60 s) for an agent; the harness's other waits keep theirs.
- `tests/app.rs` keeps every test as it is; only the harness moves.

- [ ] **Step 1: Write the failing tests** (`tests/matrix.rs`, each opt-in; no prompt sent)

| Test | Asserts |
|---|---|
| `claude_starts_and_leaves_cleanly_in_both_renderers` | with `CLAUDE_CODE_NO_FLICKER=1`: `claude_ready`, `modes` has the alternate screen and mouse reporting, a status report `state=idle` came; with `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1`: ready, the main screen, no mouse; in both, Ctrl+C twice (real key events) ends the agent and the app ends with 0; no screen read on the way has a leaked fragment |
| `codex_starts_and_leaves_cleanly_inline_and_full_screen` | plain and with `--no-alt-screen`: `codex_ready`; the alternate screen only in the first; status `idle` came; Ctrl+C twice ends it and the app; nothing leaked |

- [ ] **Step 2: Run them to see them fail**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture`
Expected: FAIL to build: no `tests/common`, no `start_agent`.

- [ ] **Step 3: Move the harness and write `start_agent`, `claude`, `codex`, `status`.**

- [ ] **Step 4: Run them, and the app tests**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture && cargo test --all-features --test app`
Expected: PASS; without `TERMY_AGENT_TESTS=1` the matrix tests print "skipped" and pass.

- [ ] **Step 5: Commit**

```bash
git add tests Cargo.toml
git commit -m "Start and leave the real agents in the app, as tests"
```

---

### Task 2: Typing

**Files:**
- Modify: `tests/matrix.rs`; app code only for what the tests find

**Interfaces:**
- Consumes: Task 1's harness; plan 3's `ns-key` request (`NsKey`) and US key codes in `tests/app.rs` (move the `code` table to `tests/common` with the harness).

Rules:
- Keys are real key events through the app (winit, the key table, the shortcuts, the encoder), as a person's would be. Nothing is sent: each test clears the input (Ctrl+C) and leaves.
- Before the test types, it puts `notes.md` in the agent's folder (for the `@` menu).

- [ ] **Step 1: Write the failing tests** (no prompt sent)

| Test | Asserts, for Claude Code (full-screen) and for Codex |
|---|---|
| `lines_and_editing_keys_work_in_both_agents` | `one`, Shift+Enter, `two`: two lines in the input; Ctrl+J: a third; Option+Backspace deletes `two` as a word; Cmd+Left (Ctrl+A) and Cmd+Right (Ctrl+E) move to the line's ends (a letter typed lands there); Option+Left and Option+Right move by words |
| `menus_open_in_both_agents` | `/` shows the command menu (a line with `/help` or `/model`); Esc closes it; `@no` shows `notes.md` |
| `keys_typed_at_once_arrive_once` | `abc` typed the moment `claude_ready` (before the keyboard protocol is on) and `def` after: the input reads `abcdef`, once |

- [ ] **Step 2: Run them to see them fail**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture keys menus lines`
Expected: FAIL: the tests do not exist yet (red as written first); a test that then passes without a change to the app is recorded as such in the ledger, with what the agent showed.

- [ ] **Step 3: Fix what fails in the app**, each fix with a unit or app test of its own that fails first.

- [ ] **Step 4: Run them to see them pass**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture keys menus lines`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add tests src
git commit -m "Type in both agents as a person would"
```

---

### Task 3: Paste and images

**Files:**
- Modify: `tests/matrix.rs`; app code only for what the tests find

Rules:
- Pastes go through the app's `paste` action with the test's own pasteboard, never the user's.
- The real-clipboard test is gated twice (`TERMY_AGENT_TESTS=1` and `TERMY_CLIPBOARD_TESTS=1`); when it runs, it saves every item of the general pasteboard, puts a PNG there, presses Ctrl+V and Cmd+V in each agent, and puts the saved items back.

- [ ] **Step 1: Write the failing tests** (no prompt sent)

| Test | Asserts |
|---|---|
| `a_large_paste_arrives_whole_in_both_agents` | 400 numbered lines pasted: Claude Code shows a collapsed paste (`[Pasted text` and `+399 lines`, or the lines); Codex likewise (`[Pasted Content`); Ctrl+C clears it; the app's stderr is empty |
| `an_image_path_with_spaces_is_attached` | a PNG at `.../my shot.png` put on the test pasteboard as a file and pasted with Cmd+V, then dropped (`drop`): each agent shows `[Image #1]` and then `[Image #2]` |
| `codex_takes_an_image_at_start` | `codex -i shot.png`: its composer shows the image attached |
| `the_real_clipboard_gives_an_image_to_both_agents` (gated twice) | Ctrl+V and Cmd+V with only an image on the general pasteboard: what each agent shows, recorded; the pasteboard's items afterwards equal those before |

- [ ] **Step 2: Run them to see them fail** — as Task 2's Step 2.

- [ ] **Step 3: Fix what fails**, each fix with a test of its own that fails first.

- [ ] **Step 4: Run them to see them pass**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture paste image`
Expected: PASS (the gated test: "skipped").

- [ ] **Step 5: Commit**

```bash
git add tests src
git commit -m "Paste and attach images in both agents"
```

---

### Task 4: Answers streaming, a resize in the middle, and themes

**Files:**
- Modify: `tests/matrix.rs`; app code only for what the tests find

Rules:
- The prompt: `Reply with a markdown table of the numbers 1 to 12 and their squares, then a three-line Rust code block that prints them.` One prompt per agent and renderer: 3 prompts.
- While the status is `working`, the window is resized to 80 columns and back to 120 (`resize`), each after the answer has begun to show.
- Pictures of each finished answer and each theme go to the app's scratch folder and are copied to the plan's scratch record, for `docs/compat.md` and a look by eye.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `answers_stream_through_a_resize` (3 prompts) | Claude Code full-screen, Claude Code classic, Codex: the answer's table (`│ 12` or `\| 12`, and `144`) and the code block are on the screen (or in its history), status `done` came, `claude_ready`/`codex_ready` again, no leaked fragment in any screen read during the answer; then Up brings the prompt back into the input (the matrix's "history"), and Ctrl+C clears it |
| `themes_are_readable` (no prompt) | Claude Code with `--settings '{"theme":"light"}'`, `'{"theme":"dark-ansi"}'` and `'{"theme":"light-ansi"}'`, and Codex, each under Termy Dark and under a light palette (`background = "#fafafa"`, `foreground = "#1f2328"`): ready, a picture taken, and in each the pixels of the input box's `❯` (or `›`) differ from the background by a contrast of at least 3 to 1 |

- [ ] **Step 2–4** as Task 2's, with `-- --nocapture answers themes`.

- [ ] **Step 5: Commit**

```bash
git add tests src
git commit -m "Stream answers through a resize, and read every theme"
```

---

### Task 5: Attention from the real agents

**Files:**
- Modify: `tests/matrix.rs`; app code only for what the tests find

Rules:
- The agent runs in tab 1; tab 2 is a shell (`[shell] program = "/bin/sh"`) that has the keyboard (`select 2`, `focus true`), so tab 1 is in the background. `raw` shows what the agent sent.
- Prompts: `Reply with the word ok.`; for a permission question, `Use the Bash tool to run date.`, declined with Esc.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `a_background_agent_that_needs_the_user_is_marked` (Claude Code, 2 prompts) | the permission question: status `blocked`, tab 1 marked (`● `), badge `1`; Esc: `idle`; tab 1 given the keyboard: unmarked; then, in the background again, `ok`: status `done`, marked; Ctrl+C twice: status `clear`, the app's badge empty once tab 1 is gone |
| `claude_notifies_on_every_channel` (4 prompts) | with `preferredNotifChannel` `terminal_bell`, `iterm2`, `kitty`, `ghostty`: after `ok`, `raw` holds a bell, `OSC 9`, `OSC 99` or `OSC 777` (what each sent is recorded), and tab 1 is marked |
| `codex_notifies_when_it_is_not_looked_at` (3 prompts) | plain: status `done` marks tab 1; with `-c tui.notifications=true -c tui.notification_method=bel` and `=osc9`, tab 1 told it lost the keyboard: a bell or `OSC 9` in `raw`, marked |
| `the_tab_the_user_is_in_is_not_marked` (Claude Code, 1 prompt) | tab 1 has the keyboard while `ok` comes: no marker, no badge |

- [ ] **Step 2: Run them to see them fail.** If Codex refuses a `-c` key, its message names the right one: rule on it and go on.

- [ ] **Step 3–4** as Task 2's, with `-- --nocapture marked notif`.

- [ ] **Step 5: Commit**

```bash
git add tests src
git commit -m "Mark the tabs of agents that finish or wait, on every channel"
```

---

### Task 6: The mouse, and leaving

**Files:**
- Modify: `tests/matrix.rs`; app code only for what the tests find

Rules:
- The agent runs under a shell that, once the agent has gone, prints `back` and waits (`/bin/sh -c '<agent>; printf back; exec cat'`), so that what the agent left behind can be read with `modes`.
- One prompt fills Claude Code's transcript: `List the numbers 1 to 60, one per line.`

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `the_wheel_and_clicks_work_in_claude_full_screen` (1 prompt) | after the list: the wheel up (`wheel 10`) brings earlier numbers into view and down brings `60` back; a click in the transcript changes nothing the test did not ask for; `modes` still reports the mouse modes |
| `leaving_an_agent_gives_the_shell_back` (no prompt) | Claude Code (both renderers) left with `/exit` and with Ctrl+C twice, Codex with `/exit` and Ctrl+C: `back` shows, and `modes` has no mouse, no keyboard protocol flags, bracketed paste off, the main screen, the cursor shown |

- [ ] **Step 2–4** as Task 2's, with `-- --nocapture wheel leaving`.

- [ ] **Step 5: Commit**

```bash
git add tests src
git commit -m "Scroll and click in the agents, and leave them cleanly"
```

---

### Task 7: The matrix written down

**Files:**
- Modify: `docs/compat.md` (a section "The matrix"), `README` notes left to plan 6

- [ ] **Step 1: Run the whole matrix once more**

Run: `TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture --test-threads 1`
Expected: PASS (the gated clipboard test: "skipped"); the prompts sent are counted from the tests' own counts: at most 16.

- [ ] **Step 2: Write the section**: the spec's matrix as a table with a result in every cell (passed, what was seen, or "needs the user's clipboard"); what each notification channel sent; the pictures looked at and what they showed; the fixes made, each with its test; the versions; and the hands-on list's additions (the real clipboard, the sound of a bell, the Dock badge seen).

- [ ] **Step 3: Commit**

```bash
git add docs/compat.md
git commit -m "Write down the agent matrix"
```

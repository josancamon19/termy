# Termy Tabs, Live Config, Attention and Links Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Many terminals, and the rest of a terminal's daily life. Cmd+T opens a native macOS tab and Cmd+N a window; the config file applies live on save, and a mistake in it shows as one line at the bottom of every window; a tab the user is not in whose program rings, asks for attention or reports that it is blocked, done or failed gets a `●` in its title and counts on the Dock badge; Cmd+hover underlines web addresses, OSC 8 links and files that exist, and Cmd+click opens them; files dropped on the window, and files or an image on the clipboard, are pasted the way agent CLIs take them.

**Architecture:** Each tab stays a winit window with its own `Tab`, as plan 3 made them, and AppKit groups them. Automatic tabbing is turned off; the app adds each new tab to the group of the tab the user is in (`addTabbedWindow:ordered:`), selects tabs itself (`NSWindowTabGroup.selectedWindow`), and asks AppKit which tab it shows when one closes. The app keeps the tab the user is in (`current`): the window that got the keyboard last, else the tab the app chose last. A new tab starts its program on the main thread (1 to 2 ms) and draws with the renderers the first window made. A thread blocked on a kqueue watches the config file, reads and parses it after each save, and hands the result to the main thread; a parse or shortcut mistake keeps the config in use and becomes a message on the bottom row of every window, a row the grid gives up while it is there. Finding links is a pure library module over one line of cells; OSC 8 links come with the snapshot. Files and images on the pasteboard, the Dock badge, a process's folder, tab groups and the Window menu are `platform` functions.

**Tech Stack:** plans 1 to 3's, no new crate. Features added: `objc2-app-kit` `NSApplication`, `NSDockTile`, `NSMenu`, `NSMenuItem`, `NSWindowTabGroup`; `objc2-foundation` `NSArray`, `NSData`, `NSURL`. libc's `kqueue`, `kevent` and `proc_pidinfo` (libc is already a dependency).

**Spec:** `docs/superpowers/specs/2026-12-17-termy-design.md`, sections 5, 6, 7 ("Keys" for the tab shortcuts, "Mouse" for links, "Paste and drag-and-drop", "Tabs, windows, attention"), 8, 9 and 10. This is plan 4 of 6 (build-order step 4: "Tabs and windows, config live reload, attention, links, drag-and-drop, image paste"). The spare shell (`shell.prewarm`) is plan 6's; the compatibility matrix with the real agents, including which image paste each takes from the real clipboard, is plan 5's. `docs/compat.md` records what the real programs send.

Measured before this plan was written (throwaway programs on this machine): AppKit groups windows that were never shown (`addTabbedWindow:ordered:` gives `tabbedWindows` of 2, both still invisible), so tests that show nothing still meet real tab groups; with `NSWindow.allowsAutomaticWindowTabbing = NO` a window shown later stays on its own, and adding it explicitly still works; setting `tabGroup.selectedWindow` selects at once, while `selectNextTab:` does nothing in an app that is not active; closing the selected tab selects its neighbor. An app may take pictures of its own windows without the permission to record the screen (plan 3's `shot`).

## Global Constraints

- Everything in plans 1 to 3's Global Constraints still holds: macOS only; **Rust 1.86**, no let-chains; no new crate; engine types only in `session`'s API; fmt, clippy with `-D warnings` and `cargo test --all-features` pass at the end of every task; one local commit per task, ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; never push; every `unsafe` block carries a `// SAFETY:` line; the main thread never waits for an engine, a program or a thread; what a program writes is untrusted input at any size and rate; tests show nothing (`--hidden`) and take nothing (their own pasteboard, `TERMY_CONFIG` in a scratch folder, their own program); no dialogs, no network, and the app never reacts to which program runs; winit types stay in the binary's `app` module.
- **No test runs the user's shell.** New tabs run the config's shell, not the `--` program: a test that opens a tab gives its config `[shell] program = "/bin/sh"` and `args = []`, and sets `HOME` to its scratch folder.
- **Tests never open anything.** An `automation` build started with `--automation` records the command it would run to open a link and runs nothing (`opened` on the socket).
- The config watcher watches only the file the app read (`TERMY_CONFIG` in tests) and never writes it.
- The Dock badge of an app started `--hidden` or `--inactive` (an accessory app, which has no Dock icon) is set and read back, never seen.

## Review Focus

Failure modes the spec implies but does not spell out. Each has a test in the task that owns the code.

1. Tabs closed in any order: the tab the user is in, one in the background, the last tab of a window, one whose program exits while it is selected; news for a tab that is gone. Afterwards the tab the user is in is the one AppKit shows, and nothing points at a closed tab (Task 5, `closing_tabs_in_any_order_leaves_the_shown_one_current`).
2. A config saved every way an editor saves: written in place, written to a temporary file and renamed over it (vim, Zed), many writes in a burst, the file gone for a moment, saved unchanged, bytes that are not UTF-8. Each save that changes the text is applied once, a file that is gone is waited for, nothing is missed (Task 4, `every_way_of_saving_is_seen`).
3. Links that lie: OSC 8 links whose text is not their address, schemes that run things (`javascript:`, a `file:` address of an app or a `.command`), addresses in parentheses, quotes or Markdown, with punctuation after them. Only http, https, mailto and ftp addresses go to the system; a file that `open` would run is shown in the Finder instead (Task 1, `what_open_would_run_is_revealed`; Task 8, `a_link_that_would_run_something_is_shown_in_the_finder`).
4. The clipboard's shapes: files whose names hold spaces, quotes or a line end; many files; files and their names as text together (Finder puts both); an image with and without bracketed paste; nothing at all. No paste ends a bracketed paste early or runs as keys (Task 9, `every_shape_of_the_clipboard_pastes_safely`).
5. Attention noise: a bell storm, status reports flapping between working and done, a title that already starts with `●`, a marked tab closed. The badge is always the number of marked tabs, and the main thread stays live (Task 7, `noise_marks_once_and_the_badge_counts_tabs`).

---

### Task 1: Links: finding addresses and files in a line, and the command that opens a file

**Files:**
- Create: `src/links.rs`
- Modify: `src/lib.rs` (`pub mod links;`)
- Test: unit tests in `src/links.rs`

**Interfaces:**
- Consumes: nothing new.
- Produces:

```rust
pub enum Target {
    Url(String),                                                    // as written, trimmed
    File { path: String, line: Option<u32>, column: Option<u32> },  // as written: absolute, `~/...` or relative
}
pub struct Found { pub start: usize, pub end: usize, pub target: Target }  // cells [start, end)
pub fn find(line: &[char], col: usize) -> Option<Found>;
pub fn openable(url: &str) -> bool;                // http, https, mailto, ftp; any case
pub fn file_url_path(url: &str) -> Option<String>; // file://[host]/path, percent-decoded
pub fn launches(path: &Path) -> bool;              // something `open` would run
pub fn file_command(open_command: &str, zed: Option<&Path>, path: &Path,
                    line: Option<u32>, column: Option<u32>) -> Vec<OsString>;  // the program first
pub fn find_zed(path_var: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf>;
```

Rules:
- `line` holds one char per cell, `'\0'` for a cell without a character of its own (the second half of a wide one). Words are separated by whitespace, `'\0'` and `" ' ` < > | { }`. Only the word under `col` is looked at, and only its first 2048 cells.
- **An address** runs from a scheme (`[a-zA-Z][a-zA-Z0-9+.-]*://`, or `mailto:`) to the end of its word. Trailing `. , ; : ! ?` are not part of it, nor a closing `)` or `]` with no opening one before it in the address. `find` finds any scheme, so that it and OSC 8 agree on what an address is; `openable` decides what may go to the system.
- **A file** is the word, without the brackets, parentheses and quotes around it and the trailing `. , ; ! ?`, when it starts with `/`, `~/`, `./` or `../`, or holds a `/`, or ends in `.` followed by 1 to 10 letters or digits of which one is a letter (`Cargo.toml`; not `v1.2`). A trailing `:` is dropped, then `:N` or `:N:M` at the end are the line and the column. Whether it exists is the app's to check.
- `launches(path)`: a folder whose name ends in `.app`; a regular file with an execute bit; a name ending (any case) in `.app`, `.command`, `.tool`, `.terminal`, `.jar`, `.pkg`, `.mpkg`, `.workflow`, `.action`, `.scpt`, `.applescript`, `.webloc`, `.inetloc` or `.fileloc`.
- `file_command`: an `open_command` that is not blank gives its whitespace-separated words with `{path}`, `{line}` and `{column}` replaced (a line or column not known is `1`), and the path as the last word when no word holds `{path}`. Blank: `zed PATH[:LINE[:COLUMN]]` (the parts known) when `zed` is given, else `/usr/bin/open PATH`, and `/usr/bin/open -R PATH` (show it in the Finder) when `launches(path)`: nothing a program prints can make a Cmd+click run something.
- `find_zed`: the first existing regular file with an execute bit among `zed` in each folder of `path_var`, `HOME/.local/bin/zed`, `/opt/homebrew/bin/zed`, `/usr/local/bin/zed` and `/Applications/Zed.app/Contents/MacOS/cli`.

- [ ] **Step 1: Write the failing tests** (unit, `src/links.rs`)

| Test | Asserts |
|---|---|
| `addresses_are_found_under_the_pointer` | in `see https://example.com/a?b=1#c, then`, at any cell of the address: `Url("https://example.com/a?b=1#c")` with `start`/`end` its cells; at `see`, at the comma and at `then`: `None` |
| `addresses_lose_what_closes_around_them` | `(https://x.test/a_(b))` gives `https://x.test/a_(b)`; `[docs](https://x.test/d).` gives `https://x.test/d`; `"https://x.test/q"`, `<https://x.test/>` and `https://x.test/a.` give the address without the quotes, brackets and period |
| `any_scheme_is_found_and_few_are_opened` | `x-man-page://ls` is a `Url`; `openable` is true for `HTTPS://a`, `mailto:a@b.c`, `ftp://f`, false for `x-man-page://ls`, `file:///etc`, `javascript:alert(1)`; `javascript:alert(1)` in text is no `Url` |
| `files_are_words_that_look_like_paths` | `/usr/bin/env`, `~/notes.md`, `./a`, `../b/c.rs` are files; `src/app/tab.rs:487:9:` is `File { path: "src/app/tab.rs", line: Some(487), column: Some(9) }`; `(Cargo.toml:12)` has line 12; `v1.2`, `hello`, `12:30` are `None` |
| `wide_characters_keep_their_cells` | `['日','\0','本','\0',' ','h','t',…]` with `https://x.test`: `start == 5`; the pointer on a `'\0'` cell finds nothing |
| `file_addresses_are_paths` | `file:///Users/a%20b/c.txt` gives `/Users/a b/c.txt`; `file://localhost/tmp/x` gives `/tmp/x`; `https://x`, `file:///bad%zz` give `None` |
| `what_open_would_run_is_revealed` | in a temp folder: `x.app/`, `run.command`, `script.sh` (mode 0o755) launch, `notes.md` does not; `file_command("", None, run.command, None, None)` is `["/usr/bin/open", "-R", path]`; for `notes.md` it is `["/usr/bin/open", path]` |
| `the_open_command_is_built_from_the_config` | `"myedit --goto {path}:{line}:{column}"` with line 3 and no column gives `["myedit", "--goto", "/a/b.rs:3:1"]`; `"subl"` gives `["subl", "/a/b.rs"]`; blank with zed `/z/zed`, line 3, column 9 gives `["/z/zed", "/a/b.rs:3:9"]`; with no line `["/z/zed", "/a/b.rs"]` |
| `zed_is_found_where_it_is_installed` | a temp folder on `path_var` holding an executable `zed` is found first; one holding a `zed` without an execute bit is passed over (the result is not it) |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --lib links::`
Expected: FAIL to build: no module `links`.

- [ ] **Step 3: Implement `src/links.rs`** as the Interfaces say. Plain string work over `&[char]`; no regex.

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test --lib links::`
Expected: PASS, 9 tests.

- [ ] **Step 5: Commit**

```bash
git add src/links.rs src/lib.rs
git commit -m "Find addresses and files in a line, and build the command that opens a file"
```

---

### Task 2: Session: links and wrapped lines in snapshots; options for a running session

**Files:**
- Modify: `src/session/snapshot.rs`, `src/session/mod.rs`, `src/session/ops.rs`
- Test: unit tests in `src/session/snapshot.rs`; `tests/session.rs`

**Interfaces:**
- Consumes: the engine's `Cell::hyperlink()` and line-wrap flag; `Term::set_options`.
- Produces:

```rust
pub struct Cell { /* plan 2's fields, and: */ pub link: u32 }  // 0: none; else 1 + index in Snapshot::links
pub struct Snapshot { /* as before, and: */ pub links: Vec<String>, pub wrapped: Vec<bool> }
impl Snapshot {
    pub fn link(&self, cell: &Cell) -> Option<&str>;      // the cell's address
    pub fn line(&self, row: usize) -> (usize, Vec<char>);  // see below
}
impl Session {
    pub fn reconfigure(&self, scrollback: usize, cursor: CursorConfig);
}
```

Rules:
- Cells of one OSC 8 link share an index. Links are told apart by their `id` when the program gave one, else by their address; `links[i]` is the address. A snapshot holds at most 4096 links (the cells of further ones have none), and an address over 2048 bytes is no link.
- `wrapped[r]` is true when row `r`'s text goes on in row `r + 1` (the engine's wrap mark on the row's last cell); `wrapped.len() == rows`.
- `line(row)` gives the first row of the wrapped line that holds `row`, and the characters of its cells row after row (`'\0'` for the second half of a wide character, `' '` for an empty cell), at most 16 rows before `row` and 16 after.
- `reconfigure` sets the engine's options (`Term::set_options`): the lines of history kept, and the cursor of a program that chooses none. It is a queued change like `resize` (it never waits), and one still queued is replaced by the next.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `osc8_links_come_with_their_cells` (unit, `replay_snapshot`) | for `\e]8;;https://a.test/\e\\one\e]8;;\e\\ two \e]8;id=x;https://b.test/\e\\th\e]8;;\e\\ \e]8;id=x;https://b.test/\e\\ree\e]8;;\e\\`: the cells of `one` have the address `https://a.test/`, `two` none, `th` and `ree` one index between them |
| `links_without_an_id_are_one_link_per_address` (unit) | two spans of one address without an id share an index; two addresses have two |
| `a_flood_of_links_is_bounded` (unit) | 5000 different links: `links.len() == 4096` and later cells have `link == 0`; an address of 3000 bytes is no link |
| `wrapped_rows_make_one_line` (unit) | 26 letters on 10 columns: `wrapped == [true, true, false, …]`; `line(1).0 == 0` and its characters start with the 26 letters |
| `wide_characters_take_two_cells_in_a_line` (unit) | `日本`: `line(0).1` starts `['日', '\0', '本', '\0', ' ']` |
| `reconfiguring_changes_history_and_cursor` (`tests/session.rs`) | 200 lines printed with 1000 kept, then `reconfigure(50, beam)`: `history_text` holds at most 50 lines above the screen; a snapshot's cursor is a beam for a program that set none |
| `reconfiguring_while_busy_waits_its_turn` (`tests/session.rs`) | with the engine held by the test, `reconfigure` returns within 50 ms; once released, it has taken effect |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --lib session::snapshot && cargo test --test session reconfiguring`
Expected: FAIL to build: no field `link`, no method `reconfigure`.

- [ ] **Step 3: Implement** the fields in `fill` (one linear pass; the link table is a small `Vec` of (id, address) searched linearly per new link), `line`, and `reconfigure` as an `ops` change next to the resize. Every place that builds a `Cell` by hand gets `link: 0`.

- [ ] **Step 4: Run them to see them pass**, then the whole suite.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/session tests/session.rs src/render tests
git commit -m "Carry links and wrapped lines in snapshots; reconfigure a running session"
```

---

### Task 3: Platform: clipboard files and images, the Dock badge, a process's folder, tab groups, the Window menu

**Files:**
- Modify: `src/platform/pasteboard.rs`, `src/platform/mod.rs`, `Cargo.toml` (the features above)
- Create: `src/platform/tabs.rs`, `src/platform/menu.rs`
- Test: unit tests in `src/platform/pasteboard.rs` and `src/platform/mod.rs`; the badge, the menu and tab groups need the main thread and are tested through the app (Tasks 5 and 7)

**Interfaces:**
- Produces:

```rust
pub enum Clip { Files(Vec<PathBuf>), Text(String), Image, Empty }
impl Pasteboard {
    pub fn contents(&self) -> Clip;
    pub fn set_files(&self, paths: &[PathBuf]) -> bool;  // for tests and automation
    pub fn set_png(&self, png: &[u8]) -> bool;
}
pub fn set_badge(count: usize);           // main thread only; elsewhere nothing
pub fn badge() -> Option<String>;
pub fn process_directory(pid: u32) -> Option<PathBuf>;
pub fn install_window_menu();             // main thread; once
pub fn menu_titles() -> Vec<String>;      // "Window: Minimize ⌘M", for tests
// platform::tabs, main thread
pub unsafe fn window_of(view: NonNull<c_void>) -> Option<Retained<NSWindow>>;
pub fn tabs_of(window: &NSWindow) -> Vec<Retained<NSWindow>>;  // as the tab bar orders them; the window alone when it has none
pub fn add_tab(window: &NSWindow, new: &NSWindow);             // `new` becomes the last tab of `window`'s group
pub fn select_tab(window: &NSWindow);
pub fn selected_tab(window: &NSWindow) -> Retained<NSWindow>;  // the window itself when it has no tabs
```

Rules:
- `contents` gives files (file URLs, read with `NSPasteboardURLReadingFileURLsOnlyKey`) when there are any, even with text beside them (Finder puts the names there as text); else text; else `Image` when PNG or TIFF data is there; else `Empty`. `set_files` and `set_png` clear the pasteboard and write file URLs or PNG data.
- `set_badge(n)` sets the Dock tile's label to `n` in decimal, and removes it at 0.
- `process_directory` uses `proc_pidinfo(pid, PROC_PIDVNODEPATHINFO)`; `None` for a process that is gone or not the user's.
- The Window menu holds "Minimize" ⌘M (`performMiniaturize:`), "Zoom" (`performZoom:`), a separator and "Bring All to Front" (`arrangeInFront:`), and is the application's windows menu (`setWindowsMenu:`), so AppKit lists the windows there. No Edit menu: Cmd+C and Cmd+V stay the app's own shortcuts.
- `add_tab(window, new)` is `addTabbedWindow:ordered:` with `NSWindowAbove` on the last window of `window`'s group; `select_tab` sets the group's `selectedWindow`.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `files_on_the_pasteboard_win_over_their_names` (unit, a named pasteboard released at the end) | `set_files([a b.txt, c])` then `contents()` is `Files` in that order; with a string written next to the URLs, still `Files`; `set_text` gives `Text`; `set_png` (bytes of a PNG from `write_png`) gives `Image`; cleared, `Empty` |
| `a_process_folder_is_read` (unit) | `/bin/sleep 5` started in a temp folder: `process_directory(pid)` is that folder (canonical); once it was killed and reaped, `None` |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --lib platform::`
Expected: FAIL to build: no `Clip`, no `process_directory`.

- [ ] **Step 3: Implement** as the Interfaces say.

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test --lib platform::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml src/platform
git commit -m "Read files and images from the pasteboard; badge, process folder, tab groups, Window menu"
```

---

### Task 4: Config: watching the file

**Files:**
- Create: `src/config/watch.rs`
- Modify: `src/config/mod.rs` (`pub mod watch; pub use watch::Watcher;`)
- Test: `tests/watch.rs`

**Interfaces:**
- Produces:

```rust
pub struct Watcher { /* the thread's stop pipe */ }
impl Watcher {
    pub fn start(path: &Path, changed: impl Fn(Result<Config, ConfigError>) + Send + 'static)
        -> io::Result<Watcher>;
}
impl Drop for Watcher { /* tells the thread to stop; does not wait for it */ }
```

Rules:
- One thread waits in `kevent` on the folder (`EVFILT_VNODE`, `NOTE_WRITE`: a name added, removed or renamed), on the file (`NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB | NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE`) and on a pipe `Drop` writes to. No timer runs while nothing changes.
- After an event it waits until 30 ms pass without another, then reads the file. Text other than the text read last is parsed (`config::parse`) and given to `changed`, once. `start` reads the text as it is then and reports only what changes after.
- A file that is gone is waited for (an editor's save may remove it for a moment), and opened again when the folder says a name changed. A file that cannot be read for another reason is an `Err` ("cannot read ..."), and bytes that are not UTF-8 are an `Err` ("... is not UTF-8").
- `start` fails when the folder does not exist.

- [ ] **Step 1: Write the failing tests** (`tests/watch.rs`, each in a temp folder; a report is waited for up to 2 s, and "nothing" means nothing within 300 ms)

| Test | Asserts |
|---|---|
| `a_change_is_reported_once` | `[font]\nsize = 15.0` written in place: one `Ok` with size 15, then nothing |
| `every_way_of_saving_is_seen` | written to `.config.toml.swp` and renamed over the file: reported; removed, then written again 100 ms later: one report, the new text; 20 writes in a burst: the last text is reported, in at most 3 reports; the same text saved again: nothing; text appended: reported |
| `a_broken_config_is_an_error_with_its_place` | `[font]\nsiz = 1`: an `Err` whose `line` is 2 |
| `bytes_that_are_not_text_are_an_error` | `\xff\xfe`: an `Err` naming UTF-8 |
| `a_missing_folder_cannot_be_watched` | `start` on `/nonexistent/x/config.toml` is an `Err` |
| `dropping_the_watcher_stops_it` | after the drop, a write is not reported |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --test watch`
Expected: FAIL to build: no `Watcher`.

- [ ] **Step 3: Implement `src/config/watch.rs`** as the Interfaces say.

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test --test watch`
Expected: PASS, 6 tests.

- [ ] **Step 5: Commit**

```bash
git add src/config tests/watch.rs
git commit -m "Watch the config file without polling"
```

---

### Task 5: App: tabs and windows

**Files:**
- Create: `src/app/tabs.rs` (plan 3's `Tabs` map, moved out of `src/app/mod.rs` and extended)
- Modify: `src/app/mod.rs`, `src/app/tab.rs`, `src/app/automation.rs`, `src/app/trace.rs`, `src/control.rs`, `src/bin/termy-probe.rs`
- Test: unit tests in `src/app/tabs.rs`; `tests/app.rs`; `tests/probe.rs`

**Interfaces:**
- Consumes: Task 3's `platform::tabs`, `install_window_menu`, `menu_titles`, `process_directory`; Task 1's `file_url_path`.
- Produces:

```rust
// src/app/tabs.rs
impl<K: Copy + Eq + Hash, T> Tabs<K, T> {
    pub fn insert(&mut self, key: K, tab: T) -> u64;  // numbers 1, 2, 3… in the order tabs are made, never reused
    pub fn remove(&mut self, key: &K) -> Option<T>;   // removing the current one leaves none current
    pub fn find(&self, number: u64) -> Option<K>;
    pub fn number(&self, key: &K) -> Option<u64>;
    pub fn current(&self) -> Option<K>;
    pub fn set_current(&mut self, key: K);            // a key not open is ignored
    pub fn current_mut(&mut self) -> Option<&mut T>;
    // and get, get_mut, values, values_mut, keys, len, is_empty
}
// src/app/tab.rs
pub fn working_directory(&self) -> Option<PathBuf>;  // the shell's OSC 7 if it said one, else its process's folder
// src/control.rs
Request::Tabs                 // {"tabs": [{"tab", "window", "title", "selected", "focused", "current", "marked"}], "badge": null}
Request::Select { tab: u64 }  // that tab becomes the one the user is in, selected in its window
// termy-probe: `tabs`, `select TAB`
```

Rules:
- At start: automatic tabbing off (`set_allows_automatic_window_tabbing(false)`) and the Window menu installed. Every window has the tabbing identifier `termy` (`with_tabbing_identifier`), a minimum inner size of `size_for(20, 5)` of its renderer (the plan 3 review's M-7), resize steps of one cell, the theme's background, and `with_active(false)` when hidden or inactive.
- `new_tab` (Cmd+T): a window the size of the current one, added as the last tab of the current tab's window, selected, and made key when the app shows windows. `new_window` (Cmd+N): a window of the config's columns and rows, at the config's font size, on its own, 22 points right of and below the current window. Both run the config's shell (`SessionOptions::for_window` with no program) in the folder `shell.new_tab_directory` names: `home` is `$HOME`, `current` the current tab's `working_directory()` and else `$HOME`. The `--` program and `--cwd` are the first tab's only, and so is the starter thread.
- A new tab's program starts on the main thread. Its mailbox wakes the app with the tab's number; with the automation socket it also reports to an event log of its own and keeps its output for `raw`. New tabs draw with the renderers the first window made (kept by the app), start at the config's font size, and have their first frame drawn before they are shown. With `TERMY_TRACE_STARTUP=1` the app prints `[new tab N] X.X ms to its first frame`, from the action to that frame.
- `next_tab` and `previous_tab` step through `tabs_of(current)` and wrap around; `go_to_tab_N` selects the N-th tab if there is one. Each sets `current`, calls `select_tab`, and makes the window key when the app shows windows.
- `current` is the window that got the keyboard last (`Focused(true)`), else the tab the app chose last (made, selected, or `select` on the socket). When the current tab closes, it becomes the tab AppKit then shows in that window (`selected_tab` of a tab left in the group, found by its `NSWindow`), else the most recently made tab of another window.
- Keys act on the window they came to; socket requests act on `current`. `close_tab` closes the tab it came from; the app ends when the last tab closes, as before.
- `Tab::working_directory`: the last `WorkingDirectory` news (through `file_url_path`, or as is when it is a path), else `process_directory(session.pid())`.
- `Reply::Session` carries the tab's number and its event log; the socket's thread keeps `raw` output by tab number. `window` answers for the current tab and gains `"tab"` (its number) and `"menus"` (`menu_titles()`).

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `tabs_are_numbered_and_one_is_current` (unit, `tabs.rs`) | `insert` gives 1, 2; no current until set; `set_current(b)`; `remove(b)` leaves none current and `find(2)` is `None`; the next `insert` gives 3 |
| `new_tabs_join_the_window_and_new_windows_stand_alone` (`tests/app.rs`) | `action new_tab` twice: `tabs` lists 3 tabs in one window, tab 3 current and selected; `send "echo tab-three\n"` shows in tab 3 and not in tab 1 after `select 1`; `action new_window`: tab 4 in a second window, current |
| `tabs_are_chosen_by_next_previous_and_number` | with 3 tabs, tab 3 current: `previous_tab` gives 2, `next_tab` twice gives 1 (wrapped), `go_to_tab_3` gives 3, `go_to_tab_9` changes nothing |
| `closing_tabs_in_any_order_leaves_the_shown_one_current` | 3 tabs in one window and one in another: `select 2` then `close_tab`: the current tab is the one `tabs` shows selected there, and the window holds 1 and 3; tab 1's program exits (`exit`) while 3 is current: 3 stays current; closing the other window's only tab makes a tab of the first window current; closing the rest ends the app with 0; mail for the closed tabs is dropped (no error on stderr) |
| `a_new_tab_starts_where_the_config_says` | `home`: a new tab's `pwd` prints `HOME` (the scratch folder); `current`, with the first tab's shell `cd`'d into `sub`: a new tab's `pwd` prints `HOME/sub` |
| `a_new_tabs_program_gets_nothing_of_the_app` | with the socket connected, a new tab running `ls /dev/fd` lists 0, 1, 2 and the one `ls` reads |
| `the_window_menu_is_there` | `window`'s `menus` holds `"Window: Minimize ⌘M"` |
| `a_window_is_never_smaller_than_twenty_by_five` | `resize 5 2` leaves the grid at 20 by 5 |
| `tabs_and_select_go_over_the_wire` (`tests/probe.rs`) | `Request::Tabs` and `Select { tab: 2 }` round-trip as JSON; `termy-probe tabs` and `termy-probe select 2` make them; `select` without a number is refused |
| `the_tabs_show_in_one_window` (`#[ignore]`: shows a window with `--inactive`; run by hand) | the `shot` of a window with one tab is shorter than that of the same window with three, by the tab bar |
| `a_new_tab_is_drawn_in_time` (`#[ignore]`, release: a measurement) | over 10 new tabs, the median `[new tab N]` time is under 50 ms (spec §10) |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --all-features --bin termy tabs:: && cargo test --all-features --test app tabs && cargo test --all-features --test probe tabs_and_select`
Expected: FAIL to build: no `Request::Tabs`, no `src/app/tabs.rs`.

- [ ] **Step 3: Implement** as the Interfaces say: `App::open_tab(event_loop, Place::{Tab, Window})`, `App::select(id)`, `App::step(by)`, `App::go_to(index)`; `perform` takes the window a key came to; `close` asks AppKit which tab it shows.

- [ ] **Step 4: Run them to see them pass**, then the whole suite; run the ignored window test once by hand and look at its picture.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/app src/control.rs src/bin/termy-probe.rs tests/app.rs tests/probe.rs
git commit -m "Open native tabs and windows, and keep the tab the user is in"
```

---

### Task 6: App: live config and the message bar

**Files:**
- Modify: `src/app/mod.rs`, `src/app/tab.rs`, `src/app/renderers.rs`, `src/render/mod.rs`
- Test: unit tests in `src/app/tab.rs`; `tests/app.rs`

**Interfaces:**
- Consumes: Task 4's `Watcher`, Task 2's `Session::reconfigure`, `Session::set_palette` (plan 1).
- Produces:

```rust
pub enum UserEvent { /* as before, and: */ Config(Result<Config, ConfigError>) }
impl Renderer { pub fn set_colors(&mut self, colors: &Colors); }
impl Renderers { pub fn set_colors(&self, colors: &Colors); }
impl Tab {
    pub fn set_message(&mut self, message: Option<&str>);
    pub fn reconfigure(&mut self, config: Rc<Config>, renderers: Rc<Renderers>,
                       bindings: Rc<Bindings>, font_changed: bool);
}
// `window` answers gain "message": the bar's text or null
```

Rules:
- The app starts a `Watcher` on its config file once the first window is open; what it reports comes to the main thread as `UserEvent::Config`.
- **A config that parses and whose shortcuts are valid** is applied to every tab: colors (`Renderers::set_colors`, every session's palette, every window's background); the font or the padding (new `Renderers` from it; every tab goes back to the config's font size; the grid fits the window again; resize steps follow the cell); the history kept and the cursor (`Session::reconfigure`); shortcuts and Option (new `Bindings`; `set_option_as_alt` on every window); copying on select, attention and the open command (read where they are used). `window.columns`, `window.rows` and `shell.*` are for windows and tabs made afterwards.
- **A config that does not parse, or whose shortcuts clash,** changes nothing, and every window shows `NAME: ERROR (the config before it is in use)`, NAME being the file's name, until a save that applies. At start, a config that does not parse gives `NAME: ERROR (the defaults are in use)`, shortcuts that clash give `NAME: ERROR (the default shortcuts are in use)` and the rest of the config is used, and a font the renderer could not find gives its warning as it is. Each message also goes to stderr, as before.
- **The message bar** is the last row of the window. While there is a message the grid fits one row fewer (at least 1), so it hides nothing the program drew. Its text is the message without control characters, after a space, cut to the columns with `…` as the last cell when cut; it is drawn in the theme's background color on the theme's yellow.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `the_message_takes_the_bottom_row` (unit, `tab.rs`) | `set_message(Some("bad\u{1b}line"))`: the session's grid has one row fewer; the shown snapshot has one row more, whose text is ` badline` in the theme's background on its yellow; a message wider than the grid ends in `…`; `set_message(None)` gives the row back |
| `a_saved_config_applies_to_every_tab` (`tests/app.rs`) | two tabs; the config saved with `background = "#203040"` and `size = 18.0`: within 3 s both tabs' `window` answers have the background `#203040` and a taller `cell_height`, and a `png`'s corner pixel is (0x20, 0x30, 0x40) |
| `a_broken_config_shows_where_and_keeps_the_last_good_one` | saved with `[colors]\nbackground = "red"`: `message` names `config.toml` and line 2, `rows` is one fewer, the background is unchanged and the picture's bottom row is yellow; saved fixed: `message` is null and `rows` is back |
| `a_mistake_found_at_start_is_shown_until_fixed` | started with two spellings of one shortcut: `message` ends in `(the default shortcuts are in use)` at once; saved fixed: null |
| `a_missing_font_is_said_in_the_window` | saved with `family = "No Such Font"`: `message` names it, and text is still drawn |
| `shortcuts_and_option_change_on_save` | saved with `"cmd+k" = "none"`: `key cmd+k` no longer clears the screen; with `option_as_alt = "both"`: `ns-key` Option+f gives `ESC f` |
| `new_tabs_take_the_saved_shell` | saved with `program = "/bin/sh"`, `args = ["-c", "echo saved-shell; exec sleep 30"]`: a new tab shows `saved-shell`, and the tab already open is untouched |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --all-features --bin termy the_message && cargo test --all-features --test app config`
Expected: FAIL to build: no `set_message`, no `UserEvent::Config`.

- [ ] **Step 3: Implement** as the Interfaces say. `read_config` gives the message with the config; `App::reload(result)` and `App::apply(config)` do the rest.

- [ ] **Step 4: Run them to see them pass**, then the whole suite.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/app src/render/mod.rs tests/app.rs
git commit -m "Apply the config on save; show its mistakes on the bottom row"
```

---

### Task 7: App: the attention marker and the Dock badge

**Files:**
- Modify: `src/app/tab.rs`, `src/app/mod.rs`, `src/app/automation.rs`
- Test: unit tests in `src/app/tab.rs`; `tests/app.rs`

**Interfaces:**
- Consumes: Task 3's `set_badge`, `badge`; plan 1's `Mail` (`bell`, `attention`, `status`).
- Produces:

```rust
pub struct Changes { /* as before, and: */ pub attention: bool }
impl Tab {
    pub fn set_marked(&mut self, marked: bool) -> Option<String>;  // the window's new title when it changes
    pub fn marked(&self) -> bool;
}
// `tabs` answers fill "marked" and "badge"
```

Rules:
- `Changes.attention` is true when the news holds a bell, an attention request (OSC 9, 777, 99), or a status whose state is blocked, done or failed. Idle and working are not.
- The app marks a tab whose news asks for attention when that tab does not have the keyboard (`!focused()`), if `attention.tab_marker` or `attention.dock_badge` is on. A tab is unmarked when it gets the keyboard (`Focused(true)`, or `focus` on the socket).
- A marked tab's title is `● ` and the title it would have, when `tab_marker` is on. A program's own `●` stays part of its title.
- The badge is the number of marked tabs when `dock_badge` is on (none at 0). It is set when that number changes, and closing a marked tab counts too.
- `clean_title` also drops U+2028, U+2029, U+200B to U+200F, U+2060 to U+2064 and U+FEFF.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `attention_is_asked_for_by_bells_and_some_states` (unit) | a bell, `OSC 9`, and status records `state=done`, `state=blocked`, `state=error` give `attention`; `state=working` and `state=idle` do not |
| `a_marked_tab_wears_the_marker` (unit) | `set_marked(true)` gives `Some("● termy")`, again gives `None`; with `tab_marker = false` the title stays `termy` |
| `titles_lose_invisible_characters` (unit) | `clean_title` of `a\u{2028}b\u{200b}c\u{feff}` is `abc` |
| `a_background_tab_that_rings_is_marked_until_chosen` (`tests/app.rs`) | tab 1's program rings after a line is sent while it does not have the keyboard: `tabs` shows it marked, its title starting `● `, and `badge` `"1"`; `focus true` on it: unmarked, `badge` null; a tab that has the keyboard and rings is not marked |
| `status_reports_mark_when_blocked_done_or_failed` | `\e]7501;state=working\e\\` marks nothing; `state=done` marks |
| `noise_marks_once_and_the_badge_counts_tabs` | three tabs each ringing 10,000 bells, one of them titled `● mine`: `badge` `"3"`, titles marked once (`● ● mine` for that one), and `window` answers within 1 s throughout; closing a marked tab: `"2"`; the rest given the keyboard: null |
| `markers_follow_the_config` | `tab_marker = false`: no `●`, `badge` `"1"`; `dock_badge = false`: `●`, no badge |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --all-features --bin termy attention && cargo test --all-features --test app marked`
Expected: FAIL to build: no `Changes.attention`.

- [ ] **Step 3: Implement** as the Interfaces say.

- [ ] **Step 4: Run them to see them pass**, then the whole suite.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/app tests/app.rs
git commit -m "Mark the tabs that want the user, and count them on the Dock"
```

---

### Task 8: App: links under the pointer

**Files:**
- Modify: `src/app/tab.rs`, `src/app/mod.rs`, `src/app/automation.rs`, `src/control.rs`, `src/bin/termy-probe.rs`
- Test: unit tests in `src/app/tab.rs`; `tests/app.rs`

**Interfaces:**
- Consumes: Task 1 (`find`, `openable`, `file_url_path`, `file_command`, `find_zed`), Task 2 (`Snapshot::link`, `Snapshot::line`), Task 5 (`working_directory`).
- Produces:

```rust
pub enum Opening { Url(String), File { path: PathBuf, line: Option<u32>, column: Option<u32> } }
pub enum Pointer { Text, Arrow, Hand }
impl Tab {
    pub fn hover(&mut self, cmd: bool);                // the link under the pointer, while Cmd is held
    pub fn link_at_pointer(&self) -> Option<Opening>;
}
Request::Opened   // the commands the app would have run to open links since the last time; forgets them
// `window` answers gain "link": the hovered link's address or path, or null; termy-probe `opened`
```

Rules:
- While Cmd is held (a pointer move with Cmd, or Cmd pressed or let go with the pointer still), the link under the pointer is found: the OSC 8 link of its cell, else what `find` finds in `snapshot.line(row)`. An OSC 8 or found address goes to the system when `openable`, a `file:` one is a file, any other is no link. A found file is a link only if it exists: `~/` is the home folder and a relative path is taken from `working_directory()`. The hover is found again only when the pointer's cell or Cmd changes.
- The hovered link's cells are drawn underlined (all cells of an OSC 8 link; the found word's cells across wrapped rows), and the pointer is a hand.
- A left press with Cmd over a link opens it and does nothing else: no selection, no report to a program that takes the mouse. Elsewhere a press with Cmd is a press.
- Opening: an address with `/usr/bin/open ADDRESS`; a file with `file_command(files.open_command, zed, path, line, column)`, `zed` being `find_zed` of the app's `PATH` and `HOME`, looked up once. The child is collected off the main thread. A build with the automation socket records the command (its words joined by spaces) and runs nothing.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `cmd_hover_underlines_an_address_and_nothing_else` (unit) | with `see https://example.com/a.` shown: the pointer over `example` with Cmd underlines the cells of `https://example.com/a` and no other, and the pointer is `Hand`; moved without Cmd, nothing is underlined and the pointer is `Text` |
| `an_osc8_link_opens_its_address_not_its_text` (unit) | `\e]8;;https://x.test/\e\\https://y.test\e]8;;\e\\`: `link_at_pointer` is `Url("https://x.test/")` |
| `a_file_is_a_link_only_where_it_exists` (unit) | a program that `cd`s into a temp folder holding `Cargo.toml` and prints `Cargo.toml:3 missing.rs:3`: over the first, `File { path: TEMP/Cargo.toml, line: Some(3), .. }`; over the second, `None` |
| `schemes_that_are_not_for_opening_are_no_links` (unit) | `x-test://a` printed, and an OSC 8 link to `javascript:alert(1)`: `None`, nothing underlined |
| `cmd_click_opens_what_is_under_the_pointer` (`tests/app.rs`, `files.open_command = "myedit --line {line} {path}"`) | `mouse left press COL ROW --mods cmd` over the address: `opened` is `/usr/bin/open https://example.com/a`; over `Cargo.toml:3`: `myedit --line 3 TEMP/Cargo.toml`; a press without Cmd opens nothing; in a program that takes the mouse, a Cmd+press over the address opens it and the program hears nothing |
| `a_link_that_would_run_something_is_shown_in_the_finder` (`tests/app.rs`, blank `open_command`, a `PATH` without `zed`) | an OSC 8 link to `file://TEMP/run.command`: `opened` is `/usr/bin/open -R TEMP/run.command` |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --all-features --bin termy link && cargo test --all-features --test app opens`
Expected: FAIL to build: no `hover`, no `Request::Opened`.

- [ ] **Step 3: Implement** as the Interfaces say. The app calls `hover` on `ModifiersChanged` for the window under the pointer and on every pointer move.

- [ ] **Step 4: Run them to see them pass**, then the whole suite.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/app src/control.rs src/bin/termy-probe.rs tests/app.rs
git commit -m "Underline links under Cmd, and open them with Cmd+click"
```

---

### Task 9: App: pasting files and images, and dropped files

**Files:**
- Modify: `src/input/paste.rs`, `src/app/tab.rs`, `src/app/mod.rs`, `src/app/automation.rs`, `src/control.rs`, `src/bin/termy-probe.rs`
- Test: unit tests in `src/input/paste.rs`; `tests/app.rs`

**Interfaces:**
- Consumes: Task 3's `Pasteboard::contents`, `set_files`, `set_png`.
- Produces:

```rust
pub fn quote_path(path: &str) -> String;  // changed for control characters, see below
impl Tab {
    pub fn paste_paths(&mut self, paths: &[PathBuf]);  // quoted, joined by spaces, a space after the last
    pub fn paste_empty(&mut self);                     // ESC[200~ESC[201~ under bracketed paste; else nothing
}
Request::Drop { paths: Vec<String> }  // files dropped on the current tab; termy-probe `drop PATH...`
```

Rules:
- Cmd+V pastes by what `contents()` gives: files with `paste_paths`, text as before, an image alone with `paste_empty` (agent CLIs then read the clipboard themselves), nothing for `Empty`. Ctrl+V still goes to the program untouched.
- Dropped files (`WindowEvent::DroppedFile`, one event per file) are kept per window and pasted together with `paste_paths` once, before the next frame. A file dragged over the window shows nothing.
- `quote_path` of a path holding a control character gives ANSI-C quoting (`$'…'` with `\n`, `\t`, `\\`, `\'` and `\xHH`), so that no raw control byte is pasted: a line end in a file's name can never run a command, with or without bracketed paste. Other paths are quoted as before.

- [ ] **Step 1: Write the failing tests**

| Test | Asserts |
|---|---|
| `paths_with_control_characters_are_spelled_out` (unit) | `quote_path("/tmp/a\nb")` is `$'/tmp/a\nb'` (a backslash and an `n`); `quote_path("/x\u{1b}y'z")` is `$'/x\x1by\'z'`; `quote_path("/tmp/x y.png")` is `/tmp/x\ y.png` as before |
| `every_shape_of_the_clipboard_pastes_safely` (`tests/app.rs`; a program with bracketed paste on that records what it reads) | files `/tmp/x y.png`, `/tmp/it's` and `/tmp/a` + line end + `b`, with their names written as text too: it reads `ESC[200~/tmp/x\ y.png /tmp/it\'s $'/tmp/a\nb' ESC[201~`; an image alone: `ESC[200~ESC[201~`; an image alone with bracketed paste off: nothing; an empty pasteboard: nothing; text alone: the text, as before |
| `dropped_files_are_pasted_once_together` | `drop /tmp/a.png "/tmp/b c.txt" /tmp/d`: one bracketed paste, `/tmp/a.png /tmp/b\ c.txt /tmp/d ` |

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --lib paste && cargo test --all-features --test app pastes`
Expected: FAIL: `quote_path` gives single quotes; no `Request::Drop`.

- [ ] **Step 3: Implement** as the Interfaces say.

- [ ] **Step 4: Run them to see them pass**, then the whole suite.

Run: `cargo test --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/input/paste.rs src/app src/control.rs src/bin/termy-probe.rs tests/app.rs
git commit -m "Paste files and images from the clipboard, and dropped files"
```

---

### Task 10: The real shell and agents, pictures, times and notes

**Files:**
- Modify: `docs/compat.md` (a section "Tabs, live config, attention, links, paste and drop"); fixes the checks call for, each with its test
- Test: what the checks find

No step here touches the user's config, history, clipboard or keyboard: the app runs `--hidden` with plan 3's scratch `ZDOTDIR` wrapper and `TERMY_CONFIG` in the scratch folder; the agents run with `--model haiku` (Claude Code) and `-m gpt-6-luna -c model_reasoning_effort=low` (Codex) in the test folder they already trust, and nothing is sent to them.

- [ ] **Step 1: Tabs with the user's zsh.** Three tabs with `key cmd+t`; `cmd+2`, `cmd+shift+[` and `ctrl+tab`; the middle one closed; `tabs` after each; each tab's prompt in a `png`. Expected: each tab a prompt of its own, the shown tab current.
- [ ] **Step 2: The config live.** Save the scratch config with another background, then a broken line, then fixed; a `png` after each. Expected: the new color everywhere; the message bar, then none.
- [ ] **Step 3: Links.** `echo https://example.com/docs`, `ls`, `grep -n fn src/links.rs | head -3` in the repository; a `png` with Cmd over the address; Cmd+clicks on the address and on a `src/links.rs:N` line. Expected: the underline in the picture; `opened` holds `/usr/bin/open https://example.com/docs` and the `zed` command (or `open`) for the file.
- [ ] **Step 4: Attention.** In tab 2, `sleep 2; printf '\a'`, `printf '\e]9;done\e\\'` and a `state=done` record, with tab 1 given the keyboard (`focus true`). Expected: tab 2 marked, its title starting `● `, `badge` `"1"`.
- [ ] **Step 5: Dropped files into the agents.** A PNG written with `write_png` into the scratch folder is dropped into Claude Code and into Codex (`drop PATH`), and each screen is taken. Expected: what each agent makes of a dropped image path, recorded (plan 5 acts on it); the program sees one bracketed paste.
- [ ] **Step 6: Times.** `cargo test --release --all-features --test app -- --ignored --nocapture in_time`, three runs. Expected: a new tab's first frame median under 50 ms.
- [ ] **Step 7: Notes.** `docs/compat.md`: what was checked, the times, what was seen and left, and the hands-on list: tabs dragged, torn off and merged; the Dock badge seen; Cmd+click opening Zed for real; an image on the real clipboard pasted with Cmd+V and Ctrl+V into both agents.
- [ ] **Step 8: Commit**

```bash
git add docs/compat.md
git commit -m "Check tabs, live config, attention, links and drops against real programs"
```

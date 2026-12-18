# Termy Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The windowless core of Termy: config, PTY, terminal session, input encoders, and the `termy-probe` tool that drives real programs (zsh, Claude Code, Codex) and reads the screen back as text.

**Architecture:** One Rust package: a library (`termy`) plus a dev binary (`termy-probe`). A `Session` owns a PTY child and an `alacritty_terminal::Term`; a reader thread parses output and answers terminal queries in arrival order; pure `input` functions turn keys, mouse and paste into bytes. Nothing in this plan opens a window or touches the GPU.

**Tech Stack:** Rust 1.86 (edition 2024), `alacritty_terminal` 0.26, `libc`, `serde` + `toml`, `memchr`, `bitflags`, `log`; `serde_json` + `regex-lite` behind the `control` feature.

**Spec:** `docs/superpowers/specs/2026-12-17-termy-design.md` (sections 5-9). This is plan 1 of 6, matching build-order step 1 in section 11. Later plans: renderer; app; tabs/config reload/attention; agent compatibility matrix; speed pass and bundle.

## Global Constraints

- macOS only. Must build with **Rust 1.86**: no let-chains, nothing stabilized later. Run `cargo build` to catch it.
- Dependency versions: `alacritty_terminal = "0.26"`. No new dependencies beyond the Tech Stack line without a note in the commit message saying why.
- Engine types (`alacritty_terminal::*`) appear in the public API of the `session` module only.
- Child environment: `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=termy`, `TERM_PROGRAM_VERSION=<crate version>`.
- Config path: `$TERMY_CONFIG`, else `$XDG_CONFIG_HOME/termy/config.toml`, else `~/.config/termy/config.toml`.
- The library makes no network connections and shows no dialogs.
- Tests never read or write the real user config (`~/.config/termy`, `~/.claude*`, `~/.codex`). Use temp dirs.
- Tests that start `claude` or `codex` run only when `TERMY_AGENT_TESTS=1`.
- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings` and `cargo test --all-features` pass at the end of every task.
- One local commit per task, message ending with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`. Never push.

## Review Focus

Failure modes the spec implies but does not spell out. Each has a test in the task that owns the code.

1. A child prints and exits immediately: every byte must be on the screen before `Exited` is delivered (Task 6, `output_is_complete_before_exit_event`).
2. Escape sequences split across reads, down to one byte at a time: the OSC tap must see them (Task 5, `split_across_reads_byte_by_byte`).
3. Pasted text containing the bracketed-paste terminator must not escape the paste (Task 3, `paste_cannot_break_out_of_brackets`).
4. Resize to zero or one cell must clamp, not panic or kill the child (Task 6, `tiny_resize_is_clamped`).
5. Binary garbage on the PTY, and writes after the child died, must not hang or panic (Task 6, `binary_output_does_not_break_session`; Task 4, `writer_survives_child_exit`).

---

## File Structure

| File | Responsibility |
|---|---|
| `Cargo.toml` | package, features, profiles |
| `src/lib.rs` | module declarations only |
| `src/config/mod.rs`, `src/config/default.toml` | config schema, defaults, parsing, errors, default file text |
| `src/input/mod.rs` | `Mods`; re-exports |
| `src/input/chord.rs` | `"cmd+shift+]"` -> `(Mods, Key)` |
| `src/input/keys.rs` | key types; legacy and kitty encoding |
| `src/input/paste.rs` | paste encoding, path quoting |
| `src/input/mouse.rs` | mouse report encoding |
| `src/pty.rs` | child environment, spawn, resize, writer thread |
| `src/session/osc_tap.rs` | extracts OSC 1/7/9/99/777 from the byte stream |
| `src/session/palette.rs` | 269-entry color table from config |
| `src/session/mod.rs` | `Session`: engine, reader thread, events, text snapshots, replay |
| `src/control.rs` (feature `control`) | probe protocol, server, client |
| `src/bin/termy-probe.rs` | CLI over `control` |
| `tests/session.rs`, `tests/probe.rs`, `tests/agents.rs` | integration tests |
| `docs/compat.md` | what Claude Code and Codex send at startup and how Termy answers |

---

### Task 1: Skeleton and config

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/config/mod.rs`, `src/config/default.toml`
- Test: inline `#[cfg(test)]` in `src/config/mod.rs`

**Interfaces:**
- Produces:
  - `pub struct Rgb { pub r: u8, pub g: u8, pub b: u8 }` with `Rgb::new(r, g, b)`, `Copy + Eq + Debug`, deserialized from `"#rrggbb"` only.
  - `pub struct Config { pub font: FontConfig, pub window: WindowConfig, pub colors: Colors, pub cursor: CursorConfig, pub scrollback: ScrollbackConfig, pub shell: ShellConfig, pub mouse: MouseConfig, pub keys: KeysConfig, pub attention: AttentionConfig, pub files: FilesConfig }`, all `Debug + Clone + PartialEq + Deserialize`, `#[serde(default, deny_unknown_fields)]` at every level.
  - Field names and defaults exactly as in spec section 8. Types: `font.size: f32`, `font.line_height: f32`, `font.fallback: Vec<String>`, `font.thicken: bool`, `window.padding: [f32; 2]`, `window.columns: u16`, `window.rows: u16`, `colors.*: Rgb` (22 fields), `cursor.style: CursorStyle { Block, Beam, Underline }`, `cursor.blink: bool`, `scrollback.lines: usize`, `shell.program: String`, `shell.args: Vec<String>`, `shell.new_tab_directory: NewTabDirectory { Home, Current }`, `shell.prewarm: bool`, `mouse.copy_on_select: bool`, `keys.option_as_alt: OptionAsAlt { None, Left, Right, Both }`, `keys.bindings: BTreeMap<String, Binding>`, `attention.tab_marker: bool`, `attention.dock_badge: bool`, `files.open_command: String`. Enums use lowercase names in TOML.
  - `pub enum Binding { Action(String), Send { send: String } }` (`#[serde(untagged)]`).
  - `pub struct ConfigError { pub message: String, pub line: Option<usize>, pub column: Option<usize> }` implementing `Display` as `line 3, column 1: <message>` and `std::error::Error`.
  - `pub fn parse(text: &str) -> Result<Config, ConfigError>`; `pub fn load(path: &Path) -> Result<Config, ConfigError>` (missing file is `Ok(Config::default())`); `pub fn default_path() -> PathBuf`; `pub fn default_path_from(termy_config: Option<&str>, xdg_config_home: Option<&str>, home: &str) -> PathBuf`; `pub const DEFAULT_CONFIG_TOML: &str = include_str!("default.toml")`.

- [ ] **Step 1: Create `Cargo.toml`**

```toml
[package]
name = "termy"
version = "0.1.0"
edition = "2024"
rust-version = "1.86"
publish = false

[features]
default = []
control = ["dep:serde_json", "dep:regex-lite"]

[dependencies]
alacritty_terminal = "0.26"
bitflags = "2"
libc = "0.2"
log = "0.4"
memchr = "2"
serde = { version = "1", features = ["derive"] }
toml = "0.8"
serde_json = { version = "1", optional = true }
regex-lite = { version = "0.1", optional = true }

[[bin]]
name = "termy-probe"
path = "src/bin/termy-probe.rs"
required-features = ["control"]

[profile.dev]
opt-level = 1

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
strip = true
```

`src/lib.rs` declares `pub mod config;` (later tasks add their modules).

- [ ] **Step 2: Write the failing tests** in `src/config/mod.rs`

```rust
#[test] fn empty_file_gives_defaults() { assert_eq!(parse("").unwrap(), Config::default()); }
#[test] fn default_file_matches_defaults() { assert_eq!(parse(DEFAULT_CONFIG_TOML).unwrap(), Config::default()); }
#[test] fn defaults_match_spec() {
    let c = Config::default();
    assert_eq!((c.font.family.as_str(), c.font.style.as_str(), c.font.size), ("Fira Code", "Light", 14.0));
    assert_eq!(c.font.fallback, vec!["FiraCode Nerd Font".to_string()]);
    assert_eq!((c.font.line_height, c.font.thicken), (1.0, false));
    assert_eq!((c.window.padding, c.window.columns, c.window.rows), ([12.0, 10.0], 120, 36));
    assert_eq!(c.colors.background, Rgb::new(0x0f, 0x11, 0x12));
    assert_eq!(c.colors.foreground, Rgb::new(0xd6, 0xd9, 0xde));
    assert_eq!(c.colors.selection, Rgb::new(0x29, 0x36, 0x47));
    assert_eq!(c.colors.red, Rgb::new(0xef, 0x89, 0x87));
    assert_eq!(c.colors.bright_black, Rgb::new(0x78, 0x7d, 0x84));
    assert_eq!(c.colors.bright_white, Rgb::new(0xf2, 0xf3, 0xf6));
    assert_eq!((c.cursor.style, c.cursor.blink), (CursorStyle::Block, false));
    assert_eq!(c.scrollback.lines, 10_000);
    assert_eq!((c.shell.program.as_str(), c.shell.args.clone()), ("", vec!["-l".to_string()]));
    assert_eq!((c.shell.new_tab_directory, c.shell.prewarm), (NewTabDirectory::Home, true));
    assert!(c.mouse.copy_on_select && c.attention.tab_marker && c.attention.dock_badge);
    assert_eq!(c.keys.option_as_alt, OptionAsAlt::None);
    assert!(c.keys.bindings.is_empty() && c.files.open_command.is_empty());
}
#[test] fn partial_file_overrides_only_what_it_names() {
    let c = parse("[font]\nsize = 16.5\n").unwrap();
    assert_eq!((c.font.size, c.font.family.as_str()), (16.5, "Fira Code"));
}
#[test] fn unknown_key_reports_line_and_name() {
    let e = parse("[font]\nfamily = \"Menlo\"\nsiez = 12\n").unwrap_err();
    assert_eq!(e.line, Some(3));
    assert!(e.message.contains("siez"), "{e}");
}
#[test] fn bad_color_is_rejected_with_format_hint() {
    let e = parse("[colors]\nbackground = \"blue\"\n").unwrap_err();
    assert_eq!(e.line, Some(2));
    assert!(e.message.contains("#rrggbb"), "{e}");
}
#[test] fn bindings_accept_action_or_send() {
    let c = parse("[keys.bindings]\n\"cmd+t\" = \"new_tab\"\n\"ctrl+shift+x\" = { send = \"\\u001b[A\" }\n").unwrap();
    assert_eq!(c.keys.bindings["cmd+t"], Binding::Action("new_tab".into()));
    assert_eq!(c.keys.bindings["ctrl+shift+x"], Binding::Send { send: "\u{1b}[A".into() });
}
#[test] fn out_of_range_values_are_rejected() {
    for bad in ["[font]\nsize = 0\n", "[font]\nsize = 500\n", "[font]\nline_height = 9\n",
                "[window]\ncolumns = 1\n", "[window]\npadding = [-1, 0]\n", "[scrollback]\nlines = 10000000\n"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}
#[test] fn load_missing_file_gives_defaults() {
    assert_eq!(load(&std::env::temp_dir().join("termy-no-such-config.toml")).unwrap(), Config::default());
}
#[test] fn utf8_bom_is_tolerated() { assert_eq!(parse("\u{feff}[font]\nsize = 15\n").unwrap().font.size, 15.0); }
#[test] fn config_path_precedence() {
    assert_eq!(default_path_from(Some("/x/c.toml"), Some("/xdg"), "/h"), PathBuf::from("/x/c.toml"));
    assert_eq!(default_path_from(None, Some("/xdg"), "/h"), PathBuf::from("/xdg/termy/config.toml"));
    assert_eq!(default_path_from(None, None, "/h"), PathBuf::from("/h/.config/termy/config.toml"));
    assert_eq!(default_path_from(Some(""), Some(""), "/h"), PathBuf::from("/h/.config/termy/config.toml"));
}
```

- [ ] **Step 3: Run** `cargo test config` — Expected: does not compile (types missing).

- [ ] **Step 4: Implement** the types, `Default` impls, `parse`, `load`, paths, and `src/config/default.toml`.

Valid ranges, checked after deserializing, each failure a `ConfigError` naming the key: `font.size` 4..=200; `font.line_height` 0.5..=3; `window.columns` 2..=1000; `window.rows` 1..=500; `window.padding` each 0..=200; `scrollback.lines` 0..=1_000_000. Line and column come from the `toml` error span (1-based). `default.toml` is the spec's section 8 example with a one-line comment above each table; every value present and equal to the default.

- [ ] **Step 5: Run** `cargo test config` — Expected: 11 passed. Then `cargo fmt --check && cargo clippy --all-targets --all-features -- -D warnings`.

- [ ] **Step 6: Commit** `git add -A && git commit -m "Add project skeleton and config module"`

---

### Task 2: Key chords and key encoding

**Files:**
- Create: `src/input/mod.rs`, `src/input/chord.rs`, `src/input/keys.rs`
- Modify: `src/lib.rs` (add `pub mod input;`)
- Test: inline in both files

Reference for behavior not pinned by the tests below: Alacritty `alacritty/src/input/keyboard.rs` at tag `v0.16.0` (Apache-2.0) and the kitty keyboard protocol spec (`https://sw.kovidgoyal.net/kitty/keyboard-protocol/`). Fetch both into the scratchpad before implementing; where they disagree with a test here, stop and report.

**Interfaces:**
- Produces (`src/input/mod.rs`):
  - `bitflags! pub struct Mods: u8 { SHIFT = 1; ALT = 2; CTRL = 4; SUPER = 8; }`
- Produces (`src/input/keys.rs`):
  - `pub enum Key { Char(char), Enter, Tab, Backspace, Escape, Up, Down, Left, Right, Home, End, PageUp, PageDown, Insert, Delete, F(u8), Keypad(Keypad), Modifier(ModKey), CapsLock }` — `Char` holds the unshifted character (`'a'`, `'1'`, `' '`).
  - `pub enum Keypad { Digit(u8), Decimal, Divide, Multiply, Subtract, Add, Enter, Equal }`
  - `pub enum ModKey { ShiftLeft, ShiftRight, ControlLeft, ControlRight, AltLeft, AltRight, SuperLeft, SuperRight }`
  - `pub enum KeyAction { Press, Repeat, Release }`
  - `pub struct KeyInput { pub key: Key, pub mods: Mods, pub action: KeyAction, pub text: Option<String>, pub shifted: Option<char>, pub base: Option<char> }`
  - `impl KeyInput { pub fn press(key: Key, mods: Mods) -> KeyInput }` — fills `text` and `shifted` for `Char` keys as a US keyboard would (`shift+a` -> `"A"`, `shift+1` -> `"!"`); `text` is `None` when CTRL, ALT or SUPER is held or the key is not a `Char`.
  - `bitflags! pub struct KittyFlags: u8 { DISAMBIGUATE = 1; REPORT_EVENTS = 2; REPORT_ALTERNATES = 4; REPORT_ALL = 8; REPORT_TEXT = 16; }`
  - `pub struct KeyMode { pub app_cursor: bool, pub app_keypad: bool, pub kitty: KittyFlags }` (`Copy + Default`)
  - `pub fn encode_key(input: &KeyInput, mode: KeyMode) -> Option<Vec<u8>>` — `None` means nothing is sent.
- Produces (`src/input/chord.rs`):
  - `pub fn parse_chord(spec: &str) -> Result<(Mods, Key), String>`

- [ ] **Step 1: Write the failing chord tests**

```rust
#[test] fn parses_modifiers_and_keys() {
    use Key::*;
    let cases: &[(&str, Mods, Key)] = &[
        ("cmd+t", Mods::SUPER, Char('t')), ("Cmd+T", Mods::SUPER, Char('t')),
        ("command+t", Mods::SUPER, Char('t')), ("super+t", Mods::SUPER, Char('t')),
        ("ctrl+shift+c", Mods::CTRL | Mods::SHIFT, Char('c')), ("control+c", Mods::CTRL, Char('c')),
        ("alt+left", Mods::ALT, Left), ("option+left", Mods::ALT, Left), ("opt+left", Mods::ALT, Left),
        ("shift+enter", Mods::SHIFT, Enter), ("cmd+shift+]", Mods::SUPER | Mods::SHIFT, Char(']')),
        ("cmd+plus", Mods::SUPER, Char('+')), ("cmd+=", Mods::SUPER, Char('=')), ("cmd+minus", Mods::SUPER, Char('-')),
        ("cmd+1", Mods::SUPER, Char('1')), ("space", Mods::empty(), Char(' ')), ("f5", Mods::empty(), F(5)),
        ("esc", Mods::empty(), Escape), ("escape", Mods::empty(), Escape), ("tab", Mods::empty(), Tab),
        ("backspace", Mods::empty(), Backspace), ("delete", Mods::empty(), Delete),
        ("pageup", Mods::empty(), PageUp), ("pagedown", Mods::empty(), PageDown),
        ("home", Mods::empty(), Home), ("end", Mods::empty(), End), ("up", Mods::empty(), Up), ("a", Mods::empty(), Char('a')),
    ];
    for (spec, mods, key) in cases { assert_eq!(parse_chord(spec), Ok((*mods, *key)), "{spec}"); }
}
#[test] fn rejects_bad_chords() {
    assert!(parse_chord("").is_err());
    assert!(parse_chord("cmd+").is_err());
    assert!(parse_chord("hyper+x").unwrap_err().contains("hyper"));
    assert!(parse_chord("cmd+enterr").unwrap_err().contains("enterr"));
    assert!(parse_chord("f99").is_err());
}
```

- [ ] **Step 2: Write the failing encoder tests**

```rust
fn legacy() -> KeyMode { KeyMode::default() }
fn kitty(bits: u8) -> KeyMode { KeyMode { kitty: KittyFlags::from_bits_truncate(bits), ..KeyMode::default() } }
fn enc(chord: &str, mode: KeyMode) -> Option<Vec<u8>> {
    let (mods, key) = parse_chord(chord).unwrap();
    encode_key(&KeyInput::press(key, mods), mode)
}
fn b(s: &str) -> Option<Vec<u8>> { Some(s.as_bytes().to_vec()) }

#[test] fn legacy_text_and_control() {
    assert_eq!(enc("a", legacy()), b("a"));
    assert_eq!(enc("shift+a", legacy()), b("A"));
    assert_eq!(enc("shift+1", legacy()), b("!"));
    assert_eq!(enc("ctrl+c", legacy()), b("\x03"));
    assert_eq!(enc("ctrl+space", legacy()), b("\x00"));
    assert_eq!(enc("ctrl+[", legacy()), b("\x1b"));
    assert_eq!(enc("alt+b", legacy()), b("\x1bb"));
    assert_eq!(enc("ctrl+alt+c", legacy()), b("\x1b\x03"));
    assert_eq!(enc("cmd+a", legacy()), None);
}
#[test] fn legacy_editing_keys() {
    assert_eq!(enc("enter", legacy()), b("\r"));
    assert_eq!(enc("shift+enter", legacy()), b("\n"));      // spec: newline for agent CLIs
    assert_eq!(enc("alt+enter", legacy()), b("\x1b\r"));
    assert_eq!(enc("tab", legacy()), b("\t"));
    assert_eq!(enc("shift+tab", legacy()), b("\x1b[Z"));
    assert_eq!(enc("backspace", legacy()), b("\x7f"));
    assert_eq!(enc("alt+backspace", legacy()), b("\x1b\x7f"));
    assert_eq!(enc("ctrl+backspace", legacy()), b("\x08"));
    assert_eq!(enc("esc", legacy()), b("\x1b"));
}
#[test] fn legacy_navigation_and_function_keys() {
    let app = KeyMode { app_cursor: true, ..KeyMode::default() };
    assert_eq!(enc("up", legacy()), b("\x1b[A"));
    assert_eq!(enc("up", app), b("\x1bOA"));
    assert_eq!(enc("shift+up", legacy()), b("\x1b[1;2A"));
    assert_eq!(enc("shift+up", app), b("\x1b[1;2A"));
    assert_eq!(enc("alt+right", legacy()), b("\x1b[1;3C"));
    assert_eq!(enc("ctrl+left", legacy()), b("\x1b[1;5D"));
    assert_eq!(enc("ctrl+shift+up", legacy()), b("\x1b[1;6A"));
    assert_eq!(enc("home", legacy()), b("\x1b[H"));
    assert_eq!(enc("home", app), b("\x1bOH"));
    assert_eq!(enc("end", legacy()), b("\x1b[F"));
    assert_eq!(enc("pageup", legacy()), b("\x1b[5~"));
    assert_eq!(enc("pagedown", legacy()), b("\x1b[6~"));
    assert_eq!(enc("delete", legacy()), b("\x1b[3~"));
    assert_eq!(enc("shift+delete", legacy()), b("\x1b[3;2~"));
    assert_eq!(enc("f1", legacy()), b("\x1bOP"));
    assert_eq!(enc("f4", legacy()), b("\x1bOS"));
    assert_eq!(enc("f5", legacy()), b("\x1b[15~"));
    assert_eq!(enc("f12", legacy()), b("\x1b[24~"));
    assert_eq!(enc("shift+f1", legacy()), b("\x1b[1;2P"));
    assert_eq!(enc("ctrl+f5", legacy()), b("\x1b[15;5~"));
}
#[test] fn legacy_ignores_releases_and_bare_modifiers() {
    let mut k = KeyInput::press(Key::Char('a'), Mods::empty());
    k.action = KeyAction::Release;
    assert_eq!(encode_key(&k, legacy()), None);
    assert_eq!(encode_key(&KeyInput::press(Key::Modifier(ModKey::ShiftLeft), Mods::SHIFT), legacy()), None);
}
#[test] fn composed_text_is_sent_as_is() {
    let k = KeyInput { key: Key::Char('3'), mods: Mods::empty(), action: KeyAction::Press, text: Some("#".into()), shifted: None, base: None };
    assert_eq!(encode_key(&k, legacy()), b("#"));
    let k = KeyInput { key: Key::Char('e'), mods: Mods::empty(), action: KeyAction::Press, text: Some("é".into()), shifted: None, base: None };
    assert_eq!(encode_key(&k, kitty(1)), b("é"));
}
#[test] fn kitty_disambiguate() {
    assert_eq!(enc("a", kitty(1)), b("a"));
    assert_eq!(enc("shift+a", kitty(1)), b("A"));
    assert_eq!(enc("enter", kitty(1)), b("\r"));
    assert_eq!(enc("tab", kitty(1)), b("\t"));
    assert_eq!(enc("backspace", kitty(1)), b("\x7f"));
    assert_eq!(enc("shift+enter", kitty(1)), b("\x1b[13;2u"));
    assert_eq!(enc("ctrl+enter", kitty(1)), b("\x1b[13;5u"));
    assert_eq!(enc("alt+enter", kitty(1)), b("\x1b[13;3u"));
    assert_eq!(enc("shift+tab", kitty(1)), b("\x1b[9;2u"));
    assert_eq!(enc("esc", kitty(1)), b("\x1b[27u"));
    assert_eq!(enc("ctrl+c", kitty(1)), b("\x1b[99;5u"));
    assert_eq!(enc("alt+b", kitty(1)), b("\x1b[98;3u"));
    assert_eq!(enc("ctrl+shift+c", kitty(1)), b("\x1b[99;6u"));
    assert_eq!(enc("cmd+a", kitty(1)), b("\x1b[97;9u"));
    assert_eq!(enc("up", kitty(1)), b("\x1b[A"));
    assert_eq!(enc("shift+up", kitty(1)), b("\x1b[1;2A"));
    assert_eq!(enc("delete", kitty(1)), b("\x1b[3~"));
}
#[test] fn kitty_event_types_and_report_all() {
    let mut rel = KeyInput::press(Key::Char('a'), Mods::empty());
    rel.action = KeyAction::Release;
    assert_eq!(encode_key(&rel, kitty(1)), None);
    assert_eq!(encode_key(&rel, kitty(1 | 2)), b("\x1b[97;1:3u"));
    let mut rep = KeyInput::press(Key::Up, Mods::empty());
    rep.action = KeyAction::Repeat;
    assert_eq!(encode_key(&rep, kitty(1 | 2)), b("\x1b[1;1:2A"));
    let mut enter_rel = KeyInput::press(Key::Enter, Mods::empty());
    enter_rel.action = KeyAction::Release;
    assert_eq!(encode_key(&enter_rel, kitty(1 | 2)), None);
    assert_eq!(enc("a", kitty(1 | 8)), b("\x1b[97u"));
    assert_eq!(enc("enter", kitty(1 | 8)), b("\x1b[13u"));
    assert_eq!(enc("a", kitty(1 | 8 | 16)), b("\x1b[97;;97u"));
    assert_eq!(enc("shift+a", kitty(1 | 4 | 8)), b("\x1b[97:65;2u"));
}
```

- [ ] **Step 3: Run** `cargo test input` — Expected: does not compile.

- [ ] **Step 4: Implement** `Mods`, the key types, `parse_chord`, `KeyInput::press`, `encode_key`.

Chord grammar: `+`-separated, case-insensitive; modifiers `cmd|command|super`, `ctrl|control`, `alt|option|opt`, `shift`; the last element is the key: a single character, or `enter|return`, `tab`, `backspace`, `esc|escape`, `space`, `up|down|left|right`, `home`, `end`, `pageup`, `pagedown`, `insert`, `delete`, `plus`, `minus`, `f1`..`f35`. Legacy control mapping: `ctrl` + `a`..`z` -> 0x01..0x1a; `space`, `@`, `2` -> 0x00; `[`, `3` -> 0x1b; `\`, `4` -> 0x1c; `]`, `5` -> 0x1d; `^`, `6` -> 0x1e; `_`, `7`, `/`, `-` -> 0x1f; `8`, `?` -> 0x7f. Modifier parameter is `1 + mods.bits()`.

- [ ] **Step 5: Run** `cargo test input` — Expected: all pass. Add any further cases the references show (keypad, F13+, alternates) as tests, then fmt and clippy.

- [ ] **Step 6: Commit** `git commit -am "Add key chords and legacy/kitty key encoding"` (after `git add -A`)

---

### Task 3: Paste and mouse encoding

**Files:**
- Create: `src/input/paste.rs`, `src/input/mouse.rs`
- Modify: `src/input/mod.rs` (declare both)
- Test: inline

**Interfaces:**
- Consumes: `Mods` (Task 2).
- Produces:
  - `pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8>`
  - `pub fn quote_path(path: &str) -> String`; `pub fn join_paths<S: AsRef<str>>(paths: &[S]) -> String`
  - `pub enum MouseButton { Left, Middle, Right, WheelUp, WheelDown, WheelLeft, WheelRight, None }`
  - `pub enum MouseKind { Press, Release, Motion }`
  - `pub struct MouseInput { pub button: MouseButton, pub kind: MouseKind, pub mods: Mods, pub col: usize, pub row: usize }` (0-based cell)
  - `pub struct MouseMode { pub click: bool, pub drag: bool, pub motion: bool, pub sgr: bool, pub utf8: bool }` (`Copy + Default + Eq`), `impl MouseMode { pub fn any(&self) -> bool }`
  - `pub fn encode_mouse(input: &MouseInput, mode: MouseMode) -> Option<Vec<u8>>`

- [ ] **Step 1: Write the failing tests**

```rust
// paste.rs
#[test] fn bracketed_paste_wraps_text() { assert_eq!(encode_paste("a\nb", true), b"\x1b[200~a\nb\x1b[201~"); }
#[test] fn plain_paste_turns_newlines_into_returns() { assert_eq!(encode_paste("a\r\nb\nc", false), b"a\rb\rc"); }
#[test] fn paste_cannot_break_out_of_brackets() {
    assert_eq!(encode_paste("x\x1b[201~rm -rf /\x03", true), b"\x1b[200~x[201~rm -rf /\x1b[201~");
}
#[test] fn empty_paste() {
    assert_eq!(encode_paste("", true), b"\x1b[200~\x1b[201~");   // "image on clipboard" signal
    assert_eq!(encode_paste("", false), b"");
}
#[test] fn paths_are_backslash_quoted() {
    assert_eq!(quote_path("/a/b.png"), "/a/b.png");
    assert_eq!(quote_path("/Users/me/My File (1).png"), "/Users/me/My\\ File\\ \\(1\\).png");
    assert_eq!(quote_path("/a/it's & co.png"), "/a/it\\'s\\ \\&\\ co.png");
    assert_eq!(quote_path("/a/ñandú.png"), "/a/ñandú.png");
    assert_eq!(quote_path("/a/b\nc"), "'/a/b\nc'");
    assert_eq!(join_paths(&["/a b", "/c"]), "/a\\ b /c");
}
// mouse.rs
fn m(button: MouseButton, kind: MouseKind, col: usize, row: usize) -> MouseInput { MouseInput { button, kind, mods: Mods::empty(), col, row } }
const SGR: MouseMode = MouseMode { click: true, drag: false, motion: false, sgr: true, utf8: false };
#[test] fn sgr_buttons_and_wheel() {
    use MouseButton::*; use MouseKind::*;
    assert_eq!(encode_mouse(&m(Left, Press, 0, 0), SGR).unwrap(), b"\x1b[<0;1;1M");
    assert_eq!(encode_mouse(&m(Left, Release, 0, 0), SGR).unwrap(), b"\x1b[<0;1;1m");
    assert_eq!(encode_mouse(&m(Middle, Press, 2, 1), SGR).unwrap(), b"\x1b[<1;3;2M");
    assert_eq!(encode_mouse(&m(Right, Press, 2, 1), SGR).unwrap(), b"\x1b[<2;3;2M");
    assert_eq!(encode_mouse(&m(WheelUp, Press, 9, 4), SGR).unwrap(), b"\x1b[<64;10;5M");
    assert_eq!(encode_mouse(&m(WheelDown, Press, 9, 4), SGR).unwrap(), b"\x1b[<65;10;5M");
}
#[test] fn sgr_modifiers() {
    let mut i = m(MouseButton::Left, MouseKind::Press, 0, 0);
    i.mods = Mods::SHIFT; assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<4;1;1M");
    i.mods = Mods::ALT;   assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<8;1;1M");
    i.mods = Mods::CTRL;  assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<16;1;1M");
}
#[test] fn motion_needs_the_right_mode() {
    use MouseButton::*; use MouseKind::*;
    assert_eq!(encode_mouse(&m(Left, Motion, 2, 1), SGR), None);
    let drag = MouseMode { drag: true, ..SGR };
    assert_eq!(encode_mouse(&m(Left, Motion, 2, 1), drag).unwrap(), b"\x1b[<32;3;2M");
    assert_eq!(encode_mouse(&m(None, Motion, 2, 1), drag), Option::None);
    let all = MouseMode { motion: true, ..SGR };
    assert_eq!(encode_mouse(&m(None, Motion, 2, 1), all).unwrap(), b"\x1b[<35;3;2M");
}
#[test] fn nothing_is_sent_when_reporting_is_off() {
    assert_eq!(encode_mouse(&m(MouseButton::Left, MouseKind::Press, 0, 0), MouseMode::default()), None);
    assert!(!MouseMode::default().any() && SGR.any());
}
#[test] fn legacy_encoding_and_its_limit() {
    let x10 = MouseMode { sgr: false, ..SGR };
    assert_eq!(encode_mouse(&m(MouseButton::Left, MouseKind::Press, 0, 0), x10).unwrap(), b"\x1b[M\x20\x21\x21");
    assert_eq!(encode_mouse(&m(MouseButton::Left, MouseKind::Release, 0, 0), x10).unwrap(), b"\x1b[M\x23\x21\x21");
    assert_eq!(encode_mouse(&m(MouseButton::Left, MouseKind::Press, 300, 0), x10), None);
}
```

- [ ] **Step 2: Run** `cargo test input::paste input::mouse` — Expected: does not compile.

- [ ] **Step 3: Implement.** Bracketed paste removes every ESC (0x1b) and ETX (0x03) from the text. `quote_path` backslash-escapes every ASCII character outside `[A-Za-z0-9_@%+=:,./-]`, leaves non-ASCII alone, and switches to single quotes (with `'\''` for quotes) when the path contains an ASCII control character. With `utf8` set, legacy coordinates above 95 are UTF-8 encoded up to 2015.

- [ ] **Step 4: Run** `cargo test input` — Expected: all pass; fmt; clippy.

- [ ] **Step 5: Commit** `"Add paste and mouse encoding"`

---

### Task 4: PTY

**Files:**
- Create: `src/pty.rs`
- Modify: `src/lib.rs`
- Test: inline (uses `/bin/sh`)

**Interfaces:**
- Produces:
  - `pub struct PtySize { pub cols: u16, pub rows: u16, pub cell_width: u16, pub cell_height: u16 }` (`Copy + Eq + Debug`)
  - `pub struct SpawnOptions { pub program: String, pub args: Vec<String>, pub cwd: Option<PathBuf>, pub env: Vec<(String, String)>, pub unset: Vec<String>, pub size: PtySize }` — `unset` names are removed from the inherited environment; a trailing `*` matches a prefix.
  - `pub fn child_env(parent: impl IntoIterator<Item = (String, String)>, locale: Option<&str>, unset: &[String], extra: &[(String, String)]) -> Vec<(String, String)>`
  - `pub fn login_shell() -> String` — `$SHELL`, else the passwd entry, else `/bin/zsh`.
  - `pub fn system_locale() -> Option<String>` — e.g. `"en_US"`, from CoreFoundation (`CFLocaleCopyCurrent` + `CFLocaleGetIdentifier`, declared as raw FFI with `#[link(name = "CoreFoundation", kind = "framework")]`; no new crate, no subprocess). Strip any `@...` suffix; `None` on failure.
  - `pub struct Pty { pub master: Arc<OwnedFd>, pub child: std::process::Child }`
  - `impl Pty { pub fn spawn(opts: &SpawnOptions) -> io::Result<Pty> }`
  - `pub fn resize(master: BorrowedFd<'_>, size: PtySize) -> io::Result<()>`
  - `pub fn hangup(pid: u32)` — SIGHUP to the child's process group.
  - `pub fn exit_code(status: std::process::ExitStatus) -> i32` — code, or `128 + signal`.
  - `#[derive(Clone)] pub struct PtyWriter`, `impl PtyWriter { pub fn new(master: Arc<OwnedFd>) -> PtyWriter; pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) }` — queues to a writer thread; never blocks the caller; empty input ignored; write errors after the child is gone are swallowed.

- [ ] **Step 1: Write the failing tests**

```rust
fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> { pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
fn get<'a>(out: &'a [(String, String)], k: &str) -> Option<&'a str> { out.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()) }

#[test] fn child_env_sets_identity_and_locale() {
    let out = child_env(env(&[("HOME", "/h"), ("TERM", "dumb")]), Some("es_ES"), &[], &[]);
    assert_eq!(get(&out, "TERM"), Some("xterm-256color"));
    assert_eq!(get(&out, "COLORTERM"), Some("truecolor"));
    assert_eq!(get(&out, "TERM_PROGRAM"), Some("termy"));
    assert_eq!(get(&out, "TERM_PROGRAM_VERSION"), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(get(&out, "HOME"), Some("/h"));
    assert_eq!(get(&out, "LANG"), Some("es_ES.UTF-8"));
}
#[test] fn child_env_removes_other_terminals() {
    let leaked = ["ITERM_SESSION_ID", "ITERM_PROFILE", "TERM_SESSION_ID", "LC_TERMINAL", "LC_TERMINAL_VERSION", "KITTY_WINDOW_ID",
                  "GHOSTTY_RESOURCES_DIR", "WEZTERM_PANE", "ALACRITTY_WINDOW_ID", "VTE_VERSION", "TMUX", "TMUX_PANE", "COLORFGBG"];
    let mut parent = env(&[("PATH", "/bin")]);
    parent.extend(leaked.iter().map(|k| (k.to_string(), "x".to_string())));
    let out = child_env(parent, None, &[], &[]);
    for k in leaked { assert_eq!(get(&out, k), None, "{k} leaked"); }
    assert_eq!(get(&out, "PATH"), Some("/bin"));
}
#[test] fn child_env_locale_rules() {
    assert_eq!(get(&child_env(env(&[]), None, &[], &[]), "LANG"), Some("en_US.UTF-8"));
    assert_eq!(get(&child_env(env(&[("LANG", "ca_ES.UTF-8")]), Some("en_US"), &[], &[]), "LANG"), Some("ca_ES.UTF-8"));
    assert_eq!(get(&child_env(env(&[("LC_ALL", "C")]), Some("en_US"), &[], &[]), "LANG"), None);
    assert_eq!(get(&child_env(env(&[("LC_CTYPE", "UTF-8")]), Some("en_US"), &[], &[]), "LANG"), None);
}
#[test] fn child_env_unset_and_extra() {
    let parent = env(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_X", "1"), ("KEEP", "1")]);
    let out = child_env(parent, None, &["CLAUDECODE".into(), "CLAUDE_CODE_*".into()], &env(&[("TERM", "foo"), ("NEW", "v")]));
    assert_eq!((get(&out, "CLAUDECODE"), get(&out, "CLAUDE_CODE_X"), get(&out, "KEEP")), (None, None, Some("1")));
    assert_eq!((get(&out, "TERM"), get(&out, "NEW")), (Some("foo"), Some("v")));
}
// Helpers for the tests below: sh(script) spawns /bin/sh -c script at 80x24;
// read_all(&pty, secs) polls the master and returns everything until EOF or the deadline.
#[test] fn spawn_gives_the_child_a_tty_with_size_and_env() {
    let mut pty = sh("stty size; printf '%s|%s|' \"$TERM\" \"$TERM_PROGRAM\"; tty");
    let out = read_all(&pty, 5);
    assert!(out.contains("24 80"), "{out}");
    assert!(out.contains("xterm-256color|termy|/dev/ttys"), "{out}");
    assert_eq!(exit_code(pty.child.wait().unwrap()), 0);
}
#[test] fn spawn_honours_cwd() {
    let dir = std::env::temp_dir().canonicalize().unwrap();
    let pty = Pty::spawn(&SpawnOptions { cwd: Some(dir.clone()), ..sh_opts("pwd -P") }).unwrap();
    assert!(read_all(&pty, 5).contains(dir.to_str().unwrap()));
}
#[test] fn resize_changes_tty_size() {
    let pty = sh("read x; stty size");
    resize(pty.master.as_fd(), PtySize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 }).unwrap();
    PtyWriter::new(pty.master.clone()).write(&b"\n"[..]);
    assert!(read_all(&pty, 5).contains("30 100"));
}
#[test] fn exit_codes() {
    let mut a = sh("exit 7");
    assert_eq!(exit_code(a.child.wait().unwrap()), 7);
    let mut b = sh("kill -TERM $$");
    assert_eq!(exit_code(b.child.wait().unwrap()), 128 + 15);
}
#[test] fn hangup_ends_the_child() {
    let mut pty = sh("sleep 30");
    hangup(pty.child.id());
    assert_eq!(exit_code(pty.child.wait().unwrap()), 128 + 1);
}
#[test] fn large_write_does_not_block_caller() {
    let pty = sh("sleep 0.5; cat > /dev/null");
    let w = PtyWriter::new(pty.master.clone());
    let t = std::time::Instant::now();
    w.write(vec![b'x'; 1 << 20]);
    assert!(t.elapsed() < std::time::Duration::from_millis(50));
}
#[test] fn writer_survives_child_exit() {
    let mut pty = sh("exit 0");
    pty.child.wait().unwrap();
    let w = PtyWriter::new(pty.master.clone());
    w.write(vec![b'x'; 1 << 16]);
    w.write(&b"more"[..]);
    std::thread::sleep(std::time::Duration::from_millis(100));   // must not panic or abort the process
}
#[test] fn spawn_reports_missing_program() {
    let err = Pty::spawn(&SpawnOptions { program: "/no/such/program".into(), ..sh_opts("") }).unwrap_err();
    assert!(err.to_string().contains("/no/such/program"), "{err}");
}
```

- [ ] **Step 2: Run** `cargo test pty` — Expected: does not compile.

- [ ] **Step 3: Implement.**

`child_env` order: start from `parent`; drop names in `unset` and the terminal-identity set (exact: `TERM_SESSION_ID`, `LC_TERMINAL`, `LC_TERMINAL_VERSION`, `VTE_VERSION`, `COLORFGBG`, `TERM_PROGRAM`, `TERM_PROGRAM_VERSION`; prefixes: `ITERM_`, `KITTY_`, `GHOSTTY_`, `WEZTERM_`, `ALACRITTY_`, `TMUX`, `ZELLIJ`); set the four identity variables; add `LANG=<locale or en_US>.UTF-8` only when none of `LANG`, `LC_ALL`, `LC_CTYPE` is present; apply `extra` last.

`Pty::spawn`: `libc::openpty` with the window size; `FD_CLOEXEC` on both ends; set `IUTF8` on the terminal attributes; `std::process::Command` with `env_clear()` + `child_env(std::env::vars(), system_locale(), ..)`, the three stdio handles duplicated from the slave, `current_dir` when `cwd` exists; `pre_exec` does `setsid()`, `ioctl(0, TIOCSCTTY, 0)`, and resets `SIGCHLD`, `SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGTERM`, `SIGALRM` to default (only async-signal-safe calls). The master stays in blocking mode. Spawn errors include the program path.

`PtyWriter`: an `mpsc` channel to a thread named `termy-writer` that `write_all`s to a duplicate of the master and exits when the channel closes or a write fails (after a failure it keeps draining the channel without writing, so senders never see an error).

- [ ] **Step 4: Run** `cargo test pty` — Expected: all pass, three runs in a row (`for i in 1 2 3; do cargo test pty || break; done`); fmt; clippy.

- [ ] **Step 5: Commit** `"Add PTY spawning, environment and writer"`

---

### Task 5: OSC tap

**Files:**
- Create: `src/session/osc_tap.rs`, `src/session/mod.rs` (only `pub mod osc_tap;` for now)
- Modify: `src/lib.rs`
- Test: inline

**Interfaces:**
- Produces:
  - `pub enum TapEvent { Attention(Option<String>), TabTitle(String), WorkingDirectory(String) }` (`Debug + Clone + PartialEq`)
  - `#[derive(Default)] pub struct OscTap`, `impl OscTap { pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<TapEvent>); pub fn buffered(&self) -> usize }`

- [ ] **Step 1: Write the failing tests**

```rust
fn feed_all(chunks: &[&[u8]]) -> Vec<TapEvent> {
    let (mut tap, mut out) = (OscTap::default(), Vec::new());
    for c in chunks { tap.feed(c, &mut out); }
    out
}
fn attn(s: &str) -> TapEvent { TapEvent::Attention(Some(s.to_string())) }

#[test] fn osc9_message() { assert_eq!(feed_all(&[b"\x1b]9;Build done\x07"]), vec![attn("Build done")]); }
#[test] fn osc9_conemu_subcommands_are_not_attention() {
    assert!(feed_all(&[b"\x1b]9;4;1;50\x07", b"\x1b]9;4;0\x1b\\", b"\x1b]9;9;/tmp\x07", b"\x1b]9;4\x07"]).is_empty());
    assert_eq!(feed_all(&[b"\x1b]9;3 tasks done\x07"]), vec![attn("3 tasks done")]);
}
#[test] fn osc777_notify() {
    assert_eq!(feed_all(&[b"\x1b]777;notify;Claude Code;Needs input\x1b\\"]), vec![attn("Claude Code: Needs input")]);
    assert_eq!(feed_all(&[b"\x1b]777;notify;Only title\x07"]), vec![attn("Only title")]);
    assert!(feed_all(&[b"\x1b]777;precmd\x07"]).is_empty());
}
#[test] fn osc99_kitty() {
    assert_eq!(feed_all(&[b"\x1b]99;;Hello\x1b\\"]), vec![attn("Hello")]);
    assert_eq!(feed_all(&[b"\x1b]99;i=1:d=1:p=body;Body\x1b\\"]), vec![attn("Body")]);
    assert!(feed_all(&[b"\x1b]99;i=1:d=0;Title part\x1b\\"]).is_empty());
    assert!(feed_all(&[b"\x1b]99;i=1:p=close;\x1b\\"]).is_empty());
    assert_eq!(feed_all(&[b"\x1b]99;i=1:e=1;SGVsbG8=\x1b\\"]), vec![TapEvent::Attention(None)]);
}
#[test] fn tab_title_and_working_directory() {
    assert_eq!(feed_all(&[b"\x1b]1;~/code\x07"]), vec![TapEvent::TabTitle("~/code".into())]);
    assert_eq!(feed_all(&[b"\x1b]7;file://host.local/Users/me/My%20Project\x07"]),
               vec![TapEvent::WorkingDirectory("/Users/me/My Project".into())]);
    assert!(feed_all(&[b"\x1b]7;notaurl\x07"]).is_empty());
}
#[test] fn split_across_reads_byte_by_byte() {
    let stream = b"abc\x1b]9;one\x07def\x1b]1;tab\x1b\\\x1b]777;notify;t;b\x1b\\";
    let chunks: Vec<&[u8]> = stream.chunks(1).collect();
    assert_eq!(feed_all(&chunks), vec![attn("one"), TapEvent::TabTitle("tab".into()), attn("t: b")]);
}
#[test] fn other_sequences_are_ignored() {
    assert!(feed_all(&[b"\x1b]0;title\x07\x1b[31mred\x1b[0m\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\x1b]52;c;aGk=\x07\x1bPq\x1b\\"]).is_empty());
}
#[test] fn oversized_payload_is_dropped_and_tap_recovers() {
    let mut tap = OscTap::default();
    let mut out = Vec::new();
    tap.feed(b"\x1b]9;", &mut out);
    tap.feed(&vec![b'a'; 100_000], &mut out);
    assert!(tap.buffered() <= 4096);
    tap.feed(b"\x07\x1b]9;ok\x07", &mut out);
    assert_eq!(out, vec![attn("ok")]);
}
#[test] fn sequences_end_where_the_engine_ends_them() {
    // vte dispatches an OSC at BEL, at CAN/SUB, and at any ESC (not only ESC \).
    assert_eq!(feed_all(&[b"\x1b]9;abc\x18\x1b]9;ok\x07"]), vec![attn("abc"), attn("ok")]);
    assert_eq!(feed_all(&[b"\x1b]9;abc\x1b[0m\x1b]9;ok\x07"]), vec![attn("abc"), attn("ok")]);
    assert_eq!(feed_all(&[b"\x1b]9;a\x01b\x07"]), vec![attn("ab")]);
}
#[test] fn invalid_utf8_is_replaced_not_fatal() {
    assert_eq!(feed_all(&[b"\x1b]9;a\xffb\x07"]), vec![attn("a\u{fffd}b")]);
}
#[test] fn megabyte_of_plain_text_is_cheap() {
    let t = std::time::Instant::now();
    assert!(feed_all(&[&vec![b'x'; 1 << 20]]).is_empty());
    assert!(t.elapsed() < std::time::Duration::from_millis(50));
}
```

- [ ] **Step 2: Run** `cargo test osc_tap` — Expected: does not compile.

- [ ] **Step 3: Implement** a three-state scanner (ground, after-ESC, in-OSC). Ground uses `memchr` for ESC. In-OSC ends, and dispatches, at BEL, at CAN (0x18) / SUB (0x1a), and at any ESC (which then starts the after-ESC state), exactly as `vte::Parser::advance_osc_string` does; other C0 bytes inside the payload are skipped. Payload cap 4096 bytes; past it the sequence is discarded up to its terminator. OSC 9 payloads matching `^\d{1,2}(;|$)` with the number in 1..=12 are ConEmu subcommands and ignored. OSC 99: ignore when metadata has `d=0` or a `p=` other than `title`/`body`; message is `None` when `e=1`.

- [ ] **Step 4: Run** `cargo test osc_tap` — Expected: all pass; fmt; clippy.

- [ ] **Step 5: Commit** `"Add OSC tap for attention, tab title and cwd sequences"`

---

### Task 6: Session

**Files:**
- Create: `src/session/palette.rs`
- Modify: `src/session/mod.rs`
- Test: inline in `palette.rs`; `tests/session.rs`; inline `replay` tests in `mod.rs`

**Interfaces:**
- Consumes: `config::{Colors, Rgb}`; `input::keys::{KeyMode, KittyFlags}`; `input::mouse::MouseMode`; `pty::{Pty, PtySize, PtyWriter, SpawnOptions, resize, hangup, exit_code}`; `session::osc_tap::{OscTap, TapEvent}`.
- Produces (`palette.rs`):
  - `pub struct Palette` (`Clone + PartialEq + Debug`), `impl Palette { pub fn from_config(colors: &Colors) -> Palette; pub fn get(&self, index: usize) -> Rgb }`
  - `pub const FOREGROUND: usize = 256; BACKGROUND = 257; CURSOR = 258; DIM_BLACK = 259; BRIGHT_FOREGROUND = 267; DIM_FOREGROUND = 268; COUNT = 269`
- Produces (`mod.rs`):
  - `pub enum SessionEvent { Wake, Title(Option<String>), TabTitle(String), WorkingDirectory(String), Bell, Attention(Option<String>), ClipboardStore(String), CursorBlinkingChange, Exited(i32) }` (`Debug + Clone + PartialEq`)
  - `pub trait EventSink: Send + Sync + 'static { fn send(&self, event: SessionEvent); }`, implemented for `std::sync::mpsc::Sender<SessionEvent>`.
  - `pub struct SessionOptions { pub spawn: SpawnOptions, pub scrollback: usize, pub palette: Palette, pub capture_raw: usize }` — `capture_raw` is the number of most recent output bytes kept (0 = none).
  - `pub struct Modes { pub alt_screen: bool, pub bracketed_paste: bool, pub focus_events: bool, pub alternate_scroll: bool, pub show_cursor: bool, pub keys: KeyMode, pub mouse: MouseMode }` (`Debug + Clone + Copy + PartialEq + Default`)
  - `pub struct Cursor { pub row: usize, pub col: usize, pub visible: bool }`
  - `pub type SharedTerm = Arc<alacritty_terminal::sync::FairMutex<alacritty_terminal::Term<Listener>>>`; `pub struct Listener` (opaque).
  - `impl Session`:
    - `pub fn spawn(opts: SessionOptions, sink: Arc<dyn EventSink>) -> io::Result<Session>`
    - `pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>)`
    - `pub fn resize(&self, size: PtySize)` — clamps to at least 2 columns and 1 row; no-op when unchanged.
    - `pub fn size(&self) -> PtySize`, `pub fn modes(&self) -> Modes`, `pub fn cursor(&self) -> Cursor`
    - `pub fn screen_text(&self) -> String` — visible rows joined by `\n`, trailing spaces of each row trimmed, wide-character spacer cells skipped, trailing empty rows kept.
    - `pub fn history_text(&self) -> String` — scrollback followed by the screen, same rules.
    - `pub fn set_palette(&self, palette: Palette)`
    - `pub fn take_raw(&self) -> Vec<u8>` — drains the capture buffer.
    - `pub fn pid(&self) -> u32`, `pub fn exit_code(&self) -> Option<i32>`
    - `pub fn term(&self) -> &SharedTerm`
    - `Drop`: stop the reader, SIGHUP the child's process group, never block for more than 200 ms.
  - `pub fn replay(bytes: &[u8], cols: u16, rows: u16, scrollback: usize) -> String` — feeds bytes through a fresh engine (no PTY) and returns `history_text`.

- [ ] **Step 1: Write the failing palette tests**

```rust
#[test] fn palette_layout() {
    let c = crate::config::Config::default().colors;
    let p = Palette::from_config(&c);
    assert_eq!((p.get(0), p.get(1), p.get(15)), (c.black, c.red, c.bright_white));
    assert_eq!(p.get(16), Rgb::new(0, 0, 0));
    assert_eq!(p.get(21), Rgb::new(0, 0, 0xff));
    assert_eq!(p.get(196), Rgb::new(0xff, 0, 0));
    assert_eq!(p.get(231), Rgb::new(0xff, 0xff, 0xff));
    assert_eq!(p.get(67), Rgb::new(0x5f, 0x87, 0xaf));
    assert_eq!((p.get(232), p.get(255)), (Rgb::new(8, 8, 8), Rgb::new(0xee, 0xee, 0xee)));
    assert_eq!((p.get(FOREGROUND), p.get(BACKGROUND), p.get(CURSOR)), (c.foreground, c.background, c.cursor));
    assert_eq!(p.get(BRIGHT_FOREGROUND), c.bright_white);
    assert_eq!(p.get(9999), c.foreground);
}
#[test] fn dim_colors_blend_two_thirds_toward_the_color() {
    let c = crate::config::Config::default().colors;
    let p = Palette::from_config(&c);
    let mix = |a: u8, b: u8| ((a as f32) * 0.66 + (b as f32) * 0.34).round() as u8;
    assert_eq!(p.get(DIM_BLACK + 1), Rgb::new(mix(c.red.r, c.background.r), mix(c.red.g, c.background.g), mix(c.red.b, c.background.b)));
    assert_eq!(p.get(DIM_FOREGROUND).r, mix(c.foreground.r, c.background.r));
}
```

- [ ] **Step 2: Write the failing replay tests** (`mod.rs`)

```rust
#[test] fn replay_plain_and_wrapped_text() {
    assert_eq!(replay(b"hi\r\nthere", 10, 3, 0), "hi\nthere\n");
    assert_eq!(replay(b"abcdefgh", 4, 2, 0), "abcd\nefgh");
}
#[test] fn replay_scrollback_and_wide_chars() {
    assert_eq!(replay(b"1\r\n2\r\n3\r\n4", 5, 2, 100), "1\n2\n3\n4");
    assert_eq!(replay("a\u{4e2d}b".as_bytes(), 10, 1, 0), "a\u{4e2d}b");
    assert_eq!(replay("e\u{301}x".as_bytes(), 10, 1, 0), "e\u{301}x");
}
#[test] fn replay_alt_screen_is_what_is_visible() {
    assert_eq!(replay(b"main\x1b[?1049h\x1b[Halt", 10, 1, 0), "alt");
}
```

- [ ] **Step 3: Write the failing session tests** (`tests/session.rs`)

Helpers in the file: `start(script: &str) -> (Session, Receiver<SessionEvent>)` runs `/bin/sh -c script` at 80x24 with the default palette, 1000 lines of scrollback and `capture_raw: 1 << 20`; `wait_text(&Session, needle: &str) -> String` polls `screen_text()` every 10 ms for up to 5 s and panics with the screen on timeout; `wait_event(&Receiver, pred) -> SessionEvent` likewise.

```rust
#[test] fn echo_round_trip() {
    let (s, _rx) = start("cat");
    s.write(&b"hello\n"[..]);
    let text = wait_text(&s, "hello\nhello");
    assert!(text.starts_with("hello\nhello"), "{text}");
}
#[test] fn output_is_complete_before_exit_event() {
    for _ in 0..20 {
        let (s, rx) = start("printf 'done-marker'; exit 3");
        assert_eq!(wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_))), SessionEvent::Exited(3));
        assert!(s.screen_text().contains("done-marker"));
        assert_eq!(s.exit_code(), Some(3));
    }
}
#[test] fn resize_reaches_child_and_engine() {
    let (s, _rx) = start("while read x; do stty size; done");
    s.resize(PtySize { cols: 100, rows: 30, cell_width: 9, cell_height: 18 });
    s.write(&b"\n"[..]);
    wait_text(&s, "30 100");
    assert_eq!((s.size().cols, s.size().rows), (100, 30));
    assert_eq!(s.screen_text().split('\n').count(), 30);
}
#[test] fn tiny_resize_is_clamped() {
    let (s, _rx) = start("while read x; do stty size; done");
    s.resize(PtySize { cols: 0, rows: 0, cell_width: 9, cell_height: 18 });
    assert_eq!((s.size().cols, s.size().rows), (2, 1));
    s.resize(PtySize { cols: 80, rows: 24, cell_width: 9, cell_height: 18 });
    s.write(&b"\n"[..]);
    wait_text(&s, "24 80");
}
#[test] fn queries_are_answered_in_arrival_order() {
    // OSC 11 (background colour), then DA1, then kitty keyboard query, then cursor position.
    let (s, _rx) = start("stty raw -echo; printf '\\033]11;?\\033\\\\\\033[c\\033[?u\\033[6n'; head -c 41 | od -An -c | tr -d ' \\n'; echo; sleep 5");
    let text = wait_text(&s, "R");
    let flat: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let (osc, da, kitty, cpr) = (flat.find("]11;rgb:0f0f/1111/1212").unwrap(), flat.find("[?6c").unwrap(),
                                 flat.find("[?0u").unwrap(), flat.find("[1;1R").unwrap());
    assert!(osc < da && da < kitty && kitty < cpr, "{flat}");
}
#[test] fn set_palette_changes_colour_replies() {
    let (s, _rx) = start("stty raw -echo; read -r x; printf '\\033]10;?\\007'; head -c 24 | od -An -c | tr -d ' \\n'; echo; sleep 5");
    let mut colors = termy::config::Config::default().colors;
    colors.foreground = termy::config::Rgb::new(0x12, 0x34, 0x56);
    s.set_palette(Palette::from_config(&colors));
    s.write(&b"\n"[..]);
    wait_text(&s, "]10;rgb:1212/3434/5656");
}
#[test] fn synchronized_update_is_released_by_timeout() {
    let (s, _rx) = start("printf '\\033[?2026hSYNCED'; sleep 3");
    let t = std::time::Instant::now();
    wait_text(&s, "SYNCED");
    let waited = t.elapsed();
    assert!(waited >= Duration::from_millis(100) && waited < Duration::from_millis(1500), "{waited:?}");
}
#[test] fn events_from_engine_and_tap() {
    let (_s, rx) = start("printf '\\033]2;my title\\007\\033]1;my tab\\007\\007\\033]9;finished\\007\\033]7;file://h/tmp/x\\007\\033]52;c;aGk=\\007'; sleep 1");
    let mut seen = Vec::new();
    while seen.len() < 6 { let e = rx.recv_timeout(Duration::from_secs(5)).unwrap(); if e != SessionEvent::Wake { seen.push(e); } }
    for want in [SessionEvent::Title(Some("my title".into())), SessionEvent::TabTitle("my tab".into()), SessionEvent::Bell,
                 SessionEvent::Attention(Some("finished".into())), SessionEvent::WorkingDirectory("/tmp/x".into()),
                 SessionEvent::ClipboardStore("hi".into())] {
        assert!(seen.contains(&want), "missing {want:?} in {seen:?}");
    }
}
#[test] fn modes_follow_the_program() {
    let (s, _rx) = start("printf '\\033[?1049h\\033[?2004h\\033[?1004h\\033[?1h\\033[?1000h\\033[?1006h\\033[>1u\\033[?25lREADY'; sleep 5");
    wait_text(&s, "READY");
    let m = s.modes();
    assert!(m.alt_screen && m.bracketed_paste && m.focus_events && m.keys.app_cursor && !m.show_cursor);
    assert!(m.mouse.click && m.mouse.sgr && !m.mouse.motion);
    assert_eq!(m.keys.kitty, KittyFlags::DISAMBIGUATE);
    assert!(!s.cursor().visible);
}
#[test] fn binary_output_does_not_break_session() {
    let (s, _rx) = start("head -c 200000 /dev/urandom; printf '\\033c\\033[0mALIVE-MARKER\\n'; sleep 2");
    wait_text(&s, "ALIVE-MARKER");
}
#[test] fn raw_capture_and_history() {
    let (s, _rx) = start("i=0; while [ $i -lt 100 ]; do echo line-$i; i=$((i+1)); done; printf END; sleep 2");
    wait_text(&s, "END");
    let history = s.history_text();
    assert!(history.starts_with("line-0\nline-1\n") && history.contains("line-99"), "{history}");
    let raw = String::from_utf8_lossy(&s.take_raw()).into_owned();
    assert!(raw.contains("line-0\r\n") && raw.ends_with("END"));
    assert!(s.take_raw().is_empty());
}
#[test] fn drop_hangs_up_the_child_quickly() {
    let (s, _rx) = start("sleep 60");
    let pid = s.pid();
    let t = std::time::Instant::now();
    drop(s);
    assert!(t.elapsed() < Duration::from_millis(500));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(unsafe { libc::kill(pid as i32, 0) }, -1);   // gone (and reaped)
}
#[test] fn write_after_exit_is_harmless() {
    let (s, rx) = start("exit 0");
    wait_event(&rx, |e| matches!(e, SessionEvent::Exited(_)));
    s.write(vec![b'x'; 100_000]);
    s.resize(PtySize { cols: 90, rows: 20, cell_width: 9, cell_height: 18 });
    assert_eq!(s.exit_code(), Some(0));
}
```

- [ ] **Step 4: Run** `cargo test --test session` and `cargo test session::` — Expected: does not compile.

- [ ] **Step 5: Implement** `Palette`, then `Session`.

Engine config: `scrolling_history = opts.scrollback`, `kitty_keyboard = true`, `osc52 = Osc52::OnlyCopy`, rest default. `Listener` implements `alacritty_terminal::event::EventListener`: `PtyWrite`, `ColorRequest` and `TextAreaSizeRequest` are pushed, in order, onto a reply queue; `Title`, `ResetTitle`, `Bell`, `ClipboardStore`, `CursorBlinkingChange` go to the sink; everything else is dropped.

Reader thread (`termy-reader`), modelled on `alacritty_terminal::event_loop::EventLoop::pty_read`:

```
loop:
  timeout = remaining time of a pending synchronized update, else infinite
  poll(master, wake_pipe, timeout)
  wake_pipe readable            -> stop
  timeout expired               -> lock; parser.stop_sync(term); flush replies; unlock; send Wake
  master readable or hung up    ->
      lease = term.lease()
      repeat while poll(master, 0) says readable and fewer than 1 MiB handled this pass:
          n = read(master, 64 KiB buffer)      // 0 or EIO: mark EOF, break
          tap.feed(chunk) ; append to raw capture
          guard = term.lock_unfair() ; parser.advance(guard, chunk)
          flush replies while still holding guard:
              bytes        -> writer.write
              colour query -> guard.colors()[i], else palette.get(i); format; writer.write
              size query   -> format with current PtySize; writer.write
      forward tap events to the sink
      send Wake unless every byte handled is still held by a synchronized update
      on EOF: reap the child (wait), store the exit code, send Exited(code), stop
```

Ordering is the point of the single reply queue: programs send a colour query followed by a device-attributes query and conclude "unsupported" if the answers arrive out of order.

`resize` updates the engine first (under the fair lock), then the PTY. `Modes` is derived from `TermMode`. `Drop` writes to the wake pipe, calls `hangup`, and joins the reader with a 200 ms cap (detach if it is slower).

- [ ] **Step 6: Run** `cargo test --all-features` — Expected: all pass; run `cargo test --test session` five times in a row to check for flakiness; fmt; clippy.

- [ ] **Step 7: Commit** `"Add Session: engine, reader thread, ordered query replies"`

---

### Task 7: Control protocol and `termy-probe`

**Files:**
- Create: `src/control.rs`, `src/bin/termy-probe.rs`, `tests/probe.rs`
- Modify: `src/lib.rs` (`#[cfg(feature = "control")] pub mod control;`)

**Interfaces:**
- Consumes: `Session`, `SessionEvent`, `SessionOptions`, `Modes`; `input::{chord::parse_chord, keys::{KeyInput, encode_key}, paste::encode_paste, mouse::*}`.
- Produces (`control.rs`):
  - `#[serde(tag = "cmd", rename_all = "snake_case")] pub enum Request { Send { text: String }, SendHex { hex: String }, Key { chords: Vec<String> }, Paste { text: String }, Mouse { button: String, kind: String, col: usize, row: usize, mods: String }, Focus { focused: bool }, Resize { cols: u16, rows: u16 }, Wait { pattern: String, timeout_ms: u64 }, WaitIdle { quiet_ms: u64, timeout_ms: u64 }, Text { history: bool }, Raw { clear: bool }, Modes, Events { clear: bool }, Status, Kill }`
  - `pub struct Response { pub ok: bool, pub output: String }`
  - `pub struct Server`, `impl Server { pub fn bind(socket: &Path, session: Session, events: Receiver<SessionEvent>) -> io::Result<Server>; pub fn run(self) -> io::Result<()> }` — one JSON request line and one JSON response line per connection; socket file mode 0600; `run` returns after `Kill`.
  - `pub fn request(socket: &Path, req: &Request) -> io::Result<Response>`
  - `pub fn escape_bytes(bytes: &[u8]) -> String` — printable ASCII and valid UTF-8 kept; `\x1b`, `\r`, `\n`, `\t`, `\\`, other bytes as `\xNN`; a real newline is added after each `\n`.
- Produces (CLI): `termy-probe start --socket PATH [--cols N] [--rows N] [--cwd DIR] [--env K=V]... [--unset NAME]... [--scrollback N] -- PROGRAM [ARGS...]` (prints `ready` once listening, stays in the foreground) and `termy-probe <send|send-hex|key|paste|mouse|focus|resize|wait|wait-idle|text|raw|modes|events|status|kill> [--socket PATH] ARGS`. `--socket` defaults to `$TERMY_PROBE_SOCKET`. Exit status 0 when `ok`, 1 when not, 2 for usage or connection errors. `send` interprets `\n`, `\r`, `\t`, `\e`, `\xNN`, `\\` escapes in its argument.

Behavior per request: `Key` encodes each chord with the session's current `modes().keys` (a chord that encodes to nothing is an error naming it). `Paste` uses the current bracketed-paste mode. `Mouse` uses the current mouse mode and fails with "mouse reporting is off" when it is. `Focus` writes `ESC [ I` / `ESC [ O` only when focus events are on, else fails saying so. `Wait` checks `screen_text()` every 25 ms against the regex (multi-line mode); on timeout `ok` is false and `output` is `timeout after N ms` followed by the screen. `WaitIdle` succeeds once no `Wake` arrived for `quiet_ms`. `Text` returns the screen or history. `Raw` returns `escape_bytes` of the capture since the last clear. `Modes` and `Status` return one JSON object (`Status`: `pid`, `cols`, `rows`, `exited`, `exit_code`, `cursor_row`, `cursor_col`). `Events` returns one line per non-`Wake` event in `Debug` form.

- [ ] **Step 1: Write the failing tests** (`tests/probe.rs`, `#![cfg(feature = "control")]`)

Helper: `serve(script) -> (PathBuf, JoinHandle<()>)` spawns a `/bin/sh -c script` session (80x24, `capture_raw: 1 << 20`), binds a server on a unique socket path under `std::env::temp_dir()`, and runs it on a thread. `ok(resp)` asserts `resp.ok` and returns the output.

```rust
#[test] fn send_wait_text_round_trip() {
    let (sock, server) = serve("cat");
    ok(request(&sock, &Request::Send { text: "hello\n".into() }).unwrap());
    ok(request(&sock, &Request::Wait { pattern: r"hello\nhello".into(), timeout_ms: 5000 }).unwrap());
    assert!(ok(request(&sock, &Request::Text { history: false }).unwrap()).starts_with("hello\nhello"));
    assert!(ok(request(&sock, &Request::Raw { clear: true }).unwrap()).contains("hello\\r\\n"));
    assert_eq!(ok(request(&sock, &Request::Raw { clear: false }).unwrap()), "");
    ok(request(&sock, &Request::Kill).unwrap());
    server.join().unwrap();
    assert!(!sock.exists());
}
#[test] fn wait_timeout_reports_the_screen() {
    let (sock, server) = serve("printf SCREEN-CONTENT; sleep 5");
    let r = request(&sock, &Request::Wait { pattern: "never-there".into(), timeout_ms: 300 }).unwrap();
    assert!(!r.ok && r.output.contains("timeout after 300 ms") && r.output.contains("SCREEN-CONTENT"), "{r:?}");
    let bad = request(&sock, &Request::Wait { pattern: "(".into(), timeout_ms: 300 }).unwrap();
    assert!(!bad.ok && bad.output.contains("pattern"));
    ok(request(&sock, &Request::Kill).unwrap()); server.join().unwrap();
}
#[test] fn keys_follow_the_program_modes() {
    let (sock, server) = serve("stty raw -echo; printf '\\033[>1uREADY'; od -An -c");
    ok(request(&sock, &Request::Wait { pattern: "READY".into(), timeout_ms: 5000 }).unwrap());
    ok(request(&sock, &Request::Key { chords: vec!["shift+enter".into(), "ctrl+c".into()] }).unwrap());
    // 16 bytes make od print a full line: ESC[13;2u ESC[99;5u = 7 + 7 = 14, plus two more.
    ok(request(&sock, &Request::Send { text: "zz".into() }).unwrap());
    let text = ok(request(&sock, &Request::Wait { pattern: r"z\s+z".into(), timeout_ms: 5000 }).unwrap());
    let flat: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(flat.contains("033[13;2u033[99;5uzz"), "{flat}");
    let err = request(&sock, &Request::Key { chords: vec!["bogus+x".into()] }).unwrap();
    assert!(!err.ok && err.output.contains("bogus"));
    ok(request(&sock, &Request::Kill).unwrap()); server.join().unwrap();
}
#[test] fn paste_resize_status_modes_events() {
    let (sock, server) = serve("printf '\\033[?2004h\\033]9;hey\\007READY'; cat");
    ok(request(&sock, &Request::Wait { pattern: "READY".into(), timeout_ms: 5000 }).unwrap());
    ok(request(&sock, &Request::Paste { text: "pasted".into() }).unwrap());
    ok(request(&sock, &Request::Resize { cols: 50, rows: 10 }).unwrap());
    let status: serde_json::Value = serde_json::from_str(&ok(request(&sock, &Request::Status).unwrap())).unwrap();
    assert_eq!((status["cols"].as_u64(), status["rows"].as_u64(), status["exited"].as_bool()), (Some(50), Some(10), Some(false)));
    let modes: serde_json::Value = serde_json::from_str(&ok(request(&sock, &Request::Modes).unwrap())).unwrap();
    assert_eq!(modes["bracketed_paste"].as_bool(), Some(true));
    assert!(ok(request(&sock, &Request::Events { clear: true }).unwrap()).contains("Attention(Some(\"hey\"))"));
    assert!(ok(request(&sock, &Request::Raw { clear: false }).unwrap()).contains("pasted"));
    let no_mouse = request(&sock, &Request::Mouse { button: "left".into(), kind: "press".into(), col: 0, row: 0, mods: "".into() }).unwrap();
    assert!(!no_mouse.ok && no_mouse.output.contains("mouse reporting is off"));
    ok(request(&sock, &Request::Kill).unwrap()); server.join().unwrap();
}
#[test] fn status_after_exit_and_wait_idle() {
    let (sock, server) = serve("printf bye; exit 4");
    ok(request(&sock, &Request::WaitIdle { quiet_ms: 200, timeout_ms: 5000 }).unwrap());
    let status: serde_json::Value = serde_json::from_str(&ok(request(&sock, &Request::Status).unwrap())).unwrap();
    assert_eq!((status["exited"].as_bool(), status["exit_code"].as_i64()), (Some(true), Some(4)));
    assert!(ok(request(&sock, &Request::Text { history: false }).unwrap()).contains("bye"));
    ok(request(&sock, &Request::Kill).unwrap()); server.join().unwrap();
}
#[test] fn escape_bytes_is_readable() {
    assert_eq!(escape_bytes(b"a\x1b[1m\r\n\\\xff\t"), "a\\x1b[1m\\r\\n\n\\\\\\xff\\t");
    assert_eq!(escape_bytes("ñ→".as_bytes()), "ñ→");
}
#[test] fn socket_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let (sock, server) = serve("sleep 5");
    assert_eq!(std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
    ok(request(&sock, &Request::Kill).unwrap()); server.join().unwrap();
}
```

- [ ] **Step 2: Run** `cargo test --features control --test probe` — Expected: does not compile.

- [ ] **Step 3: Implement** `control.rs` and the CLI. The server accepts connections one at a time on the calling thread; a second thread drains the event receiver into a shared log and a "last wake" timestamp. A malformed request line gets `ok: false` with the parse error. The socket file is removed on exit.

- [ ] **Step 4: Run** `cargo test --all-features` — Expected: all pass. Then by hand:

```bash
S=/tmp/termy-probe-demo.sock
cargo run -q --features control --bin termy-probe -- start --socket $S -- /bin/zsh -f &
sleep 1; export TERMY_PROBE_SOCKET=$S
cargo run -q --features control --bin termy-probe -- send 'echo $TERM_PROGRAM\n'
cargo run -q --features control --bin termy-probe -- wait '^termy$'
cargo run -q --features control --bin termy-probe -- text
cargo run -q --features control --bin termy-probe -- kill
```

Expected: `wait` exits 0 and `text` shows the command and `termy` on its own line.

- [ ] **Step 5: Commit** `"Add control protocol and termy-probe"`

---

### Task 8: Real shells and agents through the probe

**Files:**
- Create: `tests/agents.rs`, `docs/compat.md`
- Modify: whatever the findings require in `src/session/` or `src/input/` (each fix with its own test)

**Interfaces:**
- Consumes: `termy-probe`, `Session`.
- Produces: `docs/compat.md`; two opt-in smoke tests.

This task is exploratory by nature: the agents' exact startup behavior is unknown until observed. Work in a fresh directory under the scratchpad, never in a real project. Launch both with `--unset CLAUDECODE --unset 'CLAUDE_CODE_*' --unset 'CODEX_*'` so the nested session does not inherit this one's markers.

- [ ] **Step 1: The user's own shell.** `termy-probe start -- /bin/zsh -l` at 120x36. `wait` for the prompt (`\$ $`), then check: `echo $TERM $COLORTERM $TERM_PROGRAM $LANG` prints `xterm-256color truecolor termy <locale>.UTF-8`; `ls` output has no stray escape text; typing `ech` shows the autosuggestion; `key up` recalls history; `key ctrl+r` opens fzf history and `key esc` closes it; `raw` contains no sequence the engine logged as unhandled apart from OSC 1/7. Record the time from start to prompt.

- [ ] **Step 2: Claude Code startup.** `termy-probe start --cwd <scratch dir> -- claude`. Capture `raw` after the first screen settles (`wait-idle`). In `docs/compat.md` list every query it sends (anything expecting a reply: `CSI c`, `CSI > c`, `CSI > q`, `CSI ? u`, `CSI ? 2026 $ p` and other DECRQM, `OSC 10/11 ; ?`, `CSI 6 n`, `CSI 14/18 t`), what Termy replied (from a debug log of the writer), and every mode it sets. For any query with no reply, decide whether a real terminal answers it; if so add the reply (engine config, or a small pre-parser in `session`), with a test in `tests/session.rs`.

- [ ] **Step 3: Claude Code basics.** Accept the trust prompt; check the input box draws with unbroken borders in `text`; `key shift+enter` adds a line in the input (kitty protocol on: confirm with `modes`); type a line and delete it with `alt+backspace`; send the prompt `Reply with exactly: ok` and `wait` for the reply; exit with `/exit`. Then repeat startup with `--env CLAUDE_CODE_NO_FLICKER=1` and confirm `modes` reports the alternate screen and mouse reporting.

- [ ] **Step 4: Codex startup and basics.** Same as steps 2-3 with `codex` (add `-c` overrides only as needed to get past first-run prompts; note them). Check the composer background is drawn (it depends on the OSC 11 reply) by looking for an RGB background SGR in `raw`.

- [ ] **Step 5: Write the smoke tests** in `tests/agents.rs`, skipped with a printed note unless `TERMY_AGENT_TESTS=1`:

```rust
#[test] fn claude_reaches_its_prompt_without_garbage() { /* start in a temp dir, wait for the input box using the text observed in step 3, assert screen has no leaked sequence fragments */ }
#[test] fn codex_reaches_its_composer_without_garbage() { /* same, for codex */ }
```

"No leaked sequence fragments" means `screen_text()` does not match `\[\??[0-9;]*[a-zA-Z~]` at a position not preceded by a word character, nor `\]\d+;`. Use the wait patterns actually observed; write them into `docs/compat.md` so later plans reuse them.

- [ ] **Step 6: Run** `TERMY_AGENT_TESTS=1 cargo test --all-features --test agents -- --nocapture` — Expected: 2 passed. Then the whole suite without the variable — Expected: all pass, agent tests print "skipped".

- [ ] **Step 7: Commit** `"Verify zsh, Claude Code and Codex in the headless core; add compat notes"`

---

## Self-Review

- Spec coverage for build-order step 1: config (Task 1), PTY and environment (Task 4), session with OSC tap and ordered replies (Tasks 5-6), input encoders (Tasks 2-3), probe (Task 7), real zsh/Claude/Codex headless and startup-query handling (Task 8). Config file watching, bindings-to-actions, rendering, and the app are in later plans, as the spec's build order says.
- Review Focus items 1-5 each name their test.
- Types: `KeyMode`/`KittyFlags` (Task 2) and `MouseMode` (Task 3) are used by `Modes` (Task 6) and the server (Task 7); `PtySize`/`SpawnOptions` (Task 4) by `SessionOptions` (Task 6); `TapEvent` (Task 5) by the reader (Task 6).

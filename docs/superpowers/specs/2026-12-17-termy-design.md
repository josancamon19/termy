# Termy: design

Date: 2026-12-17
Status: working design. Joan said "continue" after the summary below was played back, so this
was not reviewed line by line. Everything marked **(my call)** is Claude's decision and is open
to veto.

## 1. What this is and why

Termy is a small, fast, Mac-native terminal emulator written in Rust.

Joan spends about 99% of terminal time inside Claude Code and Codex. iTerm2 has grown features
they do not want (AI chat, code review and diff popups that appear when `claude` starts) and it
does not feel fast. They want a terminal that:

- is **simple**: a terminal and nothing else;
- is **extremely fast**: opens fast, types with no lag, streams agent output smoothly;
- is **customizable** to their liking, with **cleaner colors** than their iTerm setup (Night Owl);
- runs their existing **zsh setup unchanged**;
- is **verified against real Claude Code and Codex sessions**, in several configurations,
  including getting images into them, so that "everything works".

"Rust, maybe" was their stated language preference.

## 2. Goals, non-goals, anti-goals

### Goals (version 1)

1. Launch to a visible window in about 150 ms and to a usable prompt as fast as zsh allows.
2. Keystroke-to-screen latency below one display refresh; no stutter while an agent streams.
3. Claude Code and Codex look and behave correctly: colors, box drawing, spinners, streaming
   without flicker, Shift+Enter, paste, image paste, drag-and-drop, mouse, resize, links.
4. One plain-text config file, applied live on save.
5. A new neutral dark palette as the default.
6. Native macOS windows and tabs.
7. A quiet signal when a background tab's agent finishes or needs input.

### Non-goals for version 1 (candidates for later)

Split panes; scrollback search (Cmd+F); font ligatures; inline image display protocols (kitty,
iTerm2, sixel); a settings window; theme gallery or automatic light/dark switching; window
transparency and blur; session restore; a global hotkey window; a scrollbar; shell-integration
marks (OSC 133); notification banners; tmux integration; Linux or Windows.

### Anti-goals (would make it a failure even if it works)

- Any AI feature, assistant, panel, popup, or dialog. This includes "are you sure?" close
  confirmations.
- Anything that changes behavior based on *which program* is running (no "claude detected").
- Network access of any kind by the terminal itself: no telemetry, no update checks.
- Feeling slower than iTerm2 in any everyday action.

## 3. What was found on the machine (constraints)

- Apple M1 Max, 32 GB, macOS 15.7. Main display is a 3440x1440 ultrawide at 1x scale, so text
  must look right without Retina.
- Rust 1.86 from Homebrew (no rustup). All chosen crates build on 1.86; no toolchain change.
- zsh: oh-my-zsh (`git` plugin), zsh-autosuggestions, zsh-syntax-highlighting, fzf bindings,
  zoxide, lazy nvm/conda, prompt `%F{cyan}%2~%f$ `. Measured in a real terminal session it takes
  about **0.3 s** from spawn to a drawn prompt (login steps plus plugin widget setup).
- iTerm2 habits to keep: Fira Code Light 14; "natural text editing" keys (Option+arrows by word,
  Cmd+arrows to line ends, Option/Cmd+Backspace delete word/line); Shift+Enter sends a newline;
  Cmd+click opens files in Zed; copy on select; no confirmation when closing; tabs close when
  the shell exits; new tabs start in the home directory; one window with a tab per agent and no
  splits.
- Fira Code and FiraCode Nerd Font are installed. `ls` is aliased to `eza --icons`, so Nerd Font
  icon glyphs must render through font fallback.
- Claude Code 2.1.352 and codex-cli 0.178.0 are installed.

Throwaway timing test on this machine (bare window, GPU setup, shell spawned first):

| Step | Time |
|---|---|
| Process start to `main` | 10-35 ms |
| PTY and shell spawn | 1-2 ms |
| AppKit application init (via winit) | 55-70 ms |
| Run loop start to first callback | 25-65 ms |
| Window creation | 28-32 ms |
| Metal device, layer, pipeline (warm) | about 2 ms (60 ms on the first ever run) |
| First frame | about 3 ms |
| **First frame after `main`** | **115-140 ms** |
| zsh prompt drawn | about 320 ms |

Conclusions: drawing straight to Metal costs almost nothing at startup; AppKit startup is the
app's floor; the shell is the slowest part of "ready to type".

## 4. Approaches considered

1. **Rust app on Alacritty's terminal engine (`alacritty_terminal` crate): chosen.** The engine
   handles escape-code parsing, the grid, scrollback, selection and modes; it is the engine in
   Alacritty and Zed's terminal. Termy owns everything visible and tactile: window, renderer,
   fonts, keys, tabs, config. Trade-off: the core is a dependency. It is Apache-2.0 and can be
   vendored if it ever needs patching.
2. **Engine written from scratch.** Maximum ownership, but months of compatibility work, which
   directly fights "everything works".
3. **Ghostty's engine (`libghostty-vt`) under a Rust shell.** The most complete engine (image
   protocols, grapheme clustering, built-in key encoder), but pre-1.0, needs the Zig toolchain,
   needs Rust 1.90+, and its Rust bindings are young and single-threaded by design. The engine
   sits behind one module (`session`) so it can be swapped later.
4. **Configure Ghostty, or use cmux.** Cheapest route to "fast and clean", raised with Joan at
   the start. They want their own.

For drawing, **Metal directly** was chosen over wgpu: Mac-only, about 2 ms of startup cost,
far fewer dependencies, faster builds. For windows and keyboard input, **winit** was chosen
over hand-written AppKit: it already solves macOS key handling, dead keys/IME and native tabs,
and Alacritty proves the pairing with this engine.

## 5. Decisions

All **(my call)** unless marked as Joan's.

| Topic | Decision |
|---|---|
| Scope | Terminal only. (Joan) |
| Platform | macOS only, Apple Silicon first. |
| Language | Rust, edition 2024, single package: library + `termy` binary + `termy-probe` dev tool. (Rust: Joan) |
| Engine | `alacritty_terminal` 0.26. |
| Window / input | `winit` 0.30, one native window per tab (macOS window tabbing). |
| Drawing | Metal via `objc2-metal`; own cell renderer; glyphs rasterized by CoreText. |
| PTY | Own small PTY module (spawn, reader, writer), not the engine's event loop, so Termy controls latency, can observe escape sequences the engine ignores, and can record sessions. |
| Shell | The user's login shell run as `zsh -l` directly (no `/usr/bin/login` hop). |
| Config | `~/.config/termy/config.toml`, live reload. No settings window. |
| Colors | New neutral dark palette "Termy Dark" (section 8). (Direction: Joan) |
| Layout | Windows and tabs, no splits. (Joan agreed) |
| New tab directory | Home, like their iTerm today; `current` is a config option. |
| Instant tabs | A spare, pre-started shell is kept ready so new tabs show a prompt immediately. Config switch, on by default; only used when new tabs open in home. |
| Attention | Dot in the tab title plus a Dock badge. No banners, no sounds. |
| Closing | No confirmation dialogs. Closing the last window quits the app. |
| Terminal identity | `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=termy`. Variables that identify other terminals are removed from the child environment. |
| Version control | Local git repository, commits on `main`, nothing pushed. |

## 6. Architecture

```
            main thread (winit / AppKit)                    per-tab threads
 +----------------------------------------------+      +----------------------+
 | App: windows, tabs, actions, config reload   |<-----| reader: poll + read   |
 |   input: key / mouse / paste encoding  ------+----->| writer: queued write  |
 |   render: frame builder -> Metal             |      | waiter: child exit    |
 +---------------------+------------------------+      +----------+-----------+
                       | lock (short)                             |
                       v                                          v
                 Session { Term (engine), PTY, OSC tap, title, attention }
```

Modules (`src/`):

- `config`: schema with defaults, loading with precise errors, file watching, the default
  config text written on first run.
- `pty`: open the PTY, spawn the child with the right environment, resize, and the three
  threads. Reads are parsed in chunks of at most 64 KB per lock hold. The session can keep the
  raw stream it received so the probe can save it for replay tests.
- `session`: one terminal: `Term` behind a fair mutex, the event listener (query replies go
  straight to the writer; everything else is forwarded to the main thread), the "OSC tap", and
  helpers such as `screen_text()`. The only module that names engine types in its API.
- `input`: pure functions. `keys` (legacy xterm encoding and the kitty keyboard protocol),
  `mouse` (SGR and legacy reporting), `paste` (bracketed paste, path quoting), `bindings`
  (shortcut to action). No winit types cross this boundary; `KeyInput` is Termy's own struct.
- `render`: `font` (CoreText: metrics, rasterization, fallback, emoji), `atlas`, `sprites`
  (box drawing, block elements, Powerline shapes drawn procedurally), `frame` (Term snapshot to
  draw lists; pure CPU, testable), `metal` (pipelines, on-screen and off-screen targets).
- `platform`: macOS specifics: window styling, pasteboard, Dock badge, opening URLs and files,
  process working directory, locale.
- `app` (binary only): winit glue.

Threading rules: the engine is locked for a few hundred microseconds per frame by the main
thread and for one chunk at a time by the reader. The reader wakes the main thread through the
event-loop proxy, coalesced with an atomic flag. Rendering is on demand, never continuous;
idle CPU is zero apart from cursor blink.

### OSC tap

The engine ignores some sequences Termy needs. The reader scans the byte stream (cheap
`memchr` for ESC) and extracts:

- `OSC 9 ; text` (not `9;4`, which is progress), `OSC 777 ; notify ; title ; body`,
  `OSC 99 ; ...`: attention requests.
- `OSC 1 ; text`: tab title (oh-my-zsh sets a short one). Preferred over the window title.
- `OSC 7 ; file://...`: working directory, when a shell reports it.

BEL arrives through the engine's own `Bell` event.

Added 2026-12-18, after running the real agents in the headless core (`docs/compat.md`):

- `OSC 7501 ; ...` (the Program Status Protocol): what a program says it is doing: idle,
  working, blocked on the user, done, or failed. Codex sends these reports unasked. Claude
  Code first asks whether the terminal keeps them (`OSC 7501 ; ?`) and reports only if it is
  answered, so the session answers. The session keeps the records and passes on the one that
  most needs the user whenever that changes.
- `CSI > q` (which terminal is this) and `CSI 16 t` (how big is a cell): questions the engine
  has no answer for. The session answers them, in the order of the questions together with
  the engine's own answers: the agents end a batch of questions with `CSI c` and read its
  answer as "nothing more is coming".
- `OSC 133 ; A` and `ESC c`: noticed only to drop status records that no longer hold (a new
  shell prompt, a full reset). Shell-integration marks themselves stay a non-goal.

### Rendering

- Two pipelines: solid rectangles (cell backgrounds, selection, cursor, underlines, strikes)
  and textured glyph quads from an atlas (8-bit masks tinted by foreground color; BGRA for
  color emoji). Instanced; the whole visible grid is rebuilt each dirty frame (about 32k cells
  on the ultrawide, well under a millisecond).
- Blending in gamma space on a `BGRA8Unorm` target so text weight matches native Mac apps.
  Font smoothing ("thicken") is off by default, matching their iTerm "thin strokes" setting.
- Box-drawing, block and Powerline characters are drawn procedurally so the frames Claude Code
  and Codex draw have no gaps at any font size or line height.
- Bold uses the family's bold face; italic is synthesized by slanting (Fira Code has no
  italic); dim blends toward the background.
- Fallback order: configured font, configured fallbacks, then whatever CoreText suggests for
  the character. Results are cached per character.
- Presentation: draw as soon as content is dirty, at most once per refresh interval, with
  display sync disabled so the frame is not held for a vsync.
- The same draw code renders to an off-screen texture and writes a PNG. This is how rendering
  is verified without anyone looking at the screen.

### Startup sequence

1. Read config. 2. Spawn PTY and shell (about 1 ms) so zsh initializes in parallel.
3. Start AppKit. While it starts, a worker loads the font and compiles the pipelines.
4. Create the window with its background color preset to the theme background, so there is
   never a white flash. 5. Draw the first frame. 6. Start the spare shell.

`TERMY_TRACE_STARTUP=1` prints a timestamp for each step; this is the measurement tool for
the launch goal.

## 7. Behavior

### Keys

- Text input, dead keys and input methods through winit's IME events (accents must work).
- Legacy encoding by default; kitty keyboard protocol when the program enables it (Claude Code
  and Codex both do). The encoder follows Alacritty's implementation as the reference.
- Explicit bindings always win over protocol encoding. Defaults:

| Shortcut | Action |
|---|---|
| Cmd+N / Cmd+T / Cmd+W | new window / new tab / close tab |
| Cmd+Shift+] / Cmd+Shift+[ , Ctrl+Tab / Ctrl+Shift+Tab | next / previous tab |
| Cmd+1..9 | go to tab |
| Cmd+C / Cmd+V | copy / paste |
| Cmd+K | clear screen and scrollback |
| Cmd+= / Cmd+- / Cmd+0 | font bigger / smaller / reset |
| Cmd+Enter, Cmd+Ctrl+F | toggle full screen |
| Cmd+, | open the config file in the default editor |
| Shift+PageUp/PageDown, Cmd+Home/End | scroll |
| Option+Left / Option+Right | send `ESC b` / `ESC f` (word left / right) |
| Cmd+Left / Cmd+Right | send Ctrl+A / Ctrl+E (line start / end) |
| Option+Backspace / Cmd+Backspace | send `ESC DEL` / Ctrl+U (delete word / line) |
| Shift+Enter | newline: protocol-encoded when the kitty protocol is on, otherwise `\n` |

- Option types Mac special characters by default (`option_as_alt = "none"`), as in their iTerm.

### Mouse

- Drag selects; double-click selects a word; triple-click a line; Shift+click extends.
- Selection is copied on release (`copy_on_select = true`), and Cmd+C also copies.
- When the program asks for mouse events (Claude Code fullscreen, vim), they are reported;
  holding Shift or Option bypasses reporting for local selection.
- Wheel and trackpad scroll the scrollback; on the alternate screen without mouse reporting
  they send arrow keys, so `less` and `man` scroll.
- Cmd+hover underlines URLs, OSC 8 links and existing file paths; Cmd+click opens them. Files
  open with `open_file_command` (default: `zed {path}:{line}` if `zed` exists, else `open`).

### Paste and drag-and-drop

- Text: bracketed paste when the program enabled it (ESC stripped from the content);
  otherwise newlines become carriage returns.
- Clipboard holds files (copied in Finder): their shell-quoted paths are pasted.
- Clipboard holds only an image: an empty bracketed paste is sent, which is what agent CLIs
  watch for before reading the clipboard themselves. If testing shows an agent does not react
  to that, the fallback is to save the image to a temporary PNG and paste its path. Ctrl+V is
  passed through untouched so each agent's own image-paste shortcut works.
- Dropping files on the window pastes their quoted paths.

### Tabs, windows, attention

- Tabs are native macOS window tabs: system tab bar, drag to reorder or tear off.
- Title: tab title from the program (OSC 1), else window title (OSC 0/2), else `termy`.
- A tab that is not frontmost and receives BEL or an attention OSC, or whose program reports
  that it is blocked on the user, done or failed (added 2026-12-18: the status reports above),
  gets a `●` prefix in its title and increments the Dock badge. Focusing the tab clears it.
- When a program asked for focus events, tab and window focus changes are reported, so Codex
  knows when the terminal is unfocused and should notify.
- A tab closes when its shell exits.

### Environment given to the shell

`TERM`, `COLORTERM`, `TERM_PROGRAM`, `TERM_PROGRAM_VERSION`; `LANG` set to a UTF-8 locale when
no locale variable is present (apps launched from the Dock get none); identity variables of
other terminals (`ITERM_*`, `TERM_SESSION_ID`, `LC_TERMINAL*`, `KITTY_*`, `GHOSTTY_*`,
`WEZTERM_*`, `ALACRITTY_*`, `VTE_VERSION`, `TMUX*`, `COLORFGBG`) removed.

## 8. Configuration

`~/.config/termy/config.toml`, created with commented defaults on first run. Reloaded on save;
on a parse error the old config stays active and a one-line message is shown at the bottom of
the window until the file is fixed (this is feedback, not a dialog). Unknown keys are errors
so typos are caught.

```toml
[font]
family = "Fira Code"
style = "Light"
size = 14.0
line_height = 1.0
fallback = ["FiraCode Nerd Font"]
thicken = false

[window]
padding = [12, 10]        # points: horizontal, vertical
columns = 120
rows = 36

[colors]
background = "#0f1112"
foreground = "#d6d9de"
cursor = "#d6d9de"
cursor_text = "#0f1112"
selection = "#293647"
black = "#26282b"
red = "#ef8987"
green = "#82cc8d"
yellow = "#e0c071"
blue = "#73aff1"
magenta = "#cc96dd"
cyan = "#6ecbd6"
white = "#bbbec3"
bright_black = "#787d84"
bright_red = "#fea5a2"
bright_green = "#9be2a5"
bright_yellow = "#f3d489"
bright_blue = "#92c5ff"
bright_magenta = "#e0b0ee"
bright_cyan = "#90e1ea"
bright_white = "#f2f3f6"

[cursor]
style = "block"           # block | beam | underline
blink = false

[scrollback]
lines = 10000

[shell]
program = ""              # empty: the login shell
args = ["-l"]
new_tab_directory = "home"  # home | current
prewarm = true

[mouse]
copy_on_select = true

[keys]
option_as_alt = "none"    # none | left | right | both

[keys.bindings]           # added to (or overriding) the defaults in section 7
# "cmd+t" = "new_tab"
# "ctrl+shift+x" = { send = "\u001b[A" }
# "cmd+k" = "none"        # removes a default

[attention]
tab_marker = true
dock_badge = true

[files]
open_command = ""         # empty: zed if available, else open
```

"Termy Dark" was built in OKLCH: a neutral near-black background, and six accents at equal
lightness and similar chroma so no color shouts over the others. All accents exceed 7:1
contrast on the background. It is the starting point; Joan tunes it live.

## 9. Testing: how "everything works" is established

1. **Unit tests** for every pure module: config parsing and errors, key encoding tables
   (legacy and kitty), mouse and paste encoding, OSC tap (including sequences split across
   reads), path and URL detection, sprite geometry, frame building.
2. **Session tests** against real programs in a PTY, no window: zsh reaches a prompt; echo
   round-trip; resize; synchronized-output handling; replies to the queries TUIs send (device
   attributes, kitty keyboard query, color queries, cursor position).
3. **`termy-probe`**, a dev tool that runs the full stack without a window (PTY, engine, input
   encoders, off-screen renderer) behind a small local control socket: `send`, `key`, `paste`,
   `resize`, `wait <regex>`, `text`, `png`, `raw` (dump what the program wrote). It lets real
   Claude Code and Codex sessions be driven step by step and looked at as screenshots.
4. **Agent compatibility matrix**, run with the probe and repeated in the real app. Runs use
   per-invocation overrides (`claude --settings`, environment variables, `codex -c`) so the
   user's own configuration is never edited, in a scratch directory, with tiny prompts.

| Area | Claude Code | Codex |
|---|---|---|
| Start, trust prompt, idle screen | default renderer; fullscreen (`CLAUDE_CODE_NO_FLICKER=1`) | inline viewport; alternate screen |
| Themes | dark, light, dark-ansi | default; light background reported via color query |
| Typing | Shift+Enter newline, Ctrl+J, history, word/line editing keys, slash menu, `@` file menu | same set, plus composer shortcuts |
| Streaming | long markdown answer, code block, table; resize mid-stream | same |
| Paste | large multi-line bracketed paste | same |
| Images | Ctrl+V, Cmd+V with image on clipboard, dropped file path | Ctrl+V, pasted path, `-i` flag |
| Attention | status reports with default settings; `preferredNotifChannel` = `terminal_bell`, `iterm2`, `ghostty`, `kitty` | status reports with default settings; `notification_method` = `bel`, `osc9` |
| Mouse | fullscreen scrolling and clicks | n/a |
| Exit | Ctrl+C twice, `/exit`; screen restored | same |

   What each program actually sends at startup is recorded with the probe's `raw` capture and
   checked for sequences the engine does not answer.
5. **The real app**: built with an `automation` cargo feature (off in release builds) that adds
   the same control socket to the windowed app, so the matrix can be repeated end to end and
   screenshots taken of the true output. Launch time, key-to-frame time and bulk-output
   throughput are measured with the startup trace and a small benchmark script.
6. **Hands-on checklist for Joan** for what cannot be automated: the feel of typing, accents
   and dead keys, trackpad scrolling, the real Dock badge.

Agent tests need network access and use Joan's subscriptions, so they are opt-in
(`TERMY_AGENT_TESTS=1`) and prompts are kept tiny.

## 10. Performance budgets (this machine)

| Measure | Budget |
|---|---|
| Launch: exec to first frame (warm) | 150 ms |
| New tab to first frame | 50 ms; prompt already drawn when a spare shell is ready |
| Key press to frame submitted | 5 ms |
| Frame build and encode, full ultrawide grid | 4 ms |
| Bulk output (`cat` of 100 MB of text) | within 2x of Alacritty |
| Idle CPU | 0% (cursor blink only) |

## 11. Build order

1. Skeleton, config, PTY, session, probe (text only). Real zsh, Claude Code and Codex run
   headless; startup query handling is settled here.
2. Renderer: fonts, atlas, sprites, frame builder, Metal, off-screen PNG. Probe gains `png`.
3. The app: window, keys, mouse, paste, clipboard, scrollback, resize, font zoom.
4. Tabs and windows, config live reload, attention, links, drag-and-drop, image paste.
5. Compatibility matrix against real agents; fix what it finds.
6. Speed pass (startup overlap, spare shell, benchmarks), app bundle, README, hands-on list.

Each step ends with tests passing and a commit.

## 12. Left to the builder

- Exact struct layouts, shader details and atlas growth policy.
- Whether the writer is a thread or non-blocking writes on the main thread.
- The menu bar beyond winit's default application menu (nice to have at the end).
- App icon.
- Code signing: ad-hoc by default; `TERMY_SIGN_IDENTITY` may name a keychain identity so macOS
  privacy permissions survive rebuilds. Using Joan's identity is their decision.

## 13. Open points for Joan (none block the build)

- Settled 2026-12-18: the tab marker needs no setting. Claude Code only sends desktop
  notifications to terminals it recognizes, and Termy is new, but it reports what it is doing
  through the Program Status Protocol to any terminal that answers its question, and Termy
  now does (seen with the real program: idle, working, blocked on a permission question,
  done). `preferredNotifChannel` remains theirs to set if they also want its notifications;
  Termy will not edit that file itself.
- Their zsh startup (0.3 s) could be roughly halved with small changes to `.zprofile`/`.zshrc`.
  That is their config, so it is an offer, not part of this build.

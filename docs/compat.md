# Compatibility notes

What real programs send to Termy and what Termy sends back, as observed with `termy-probe`
on 2026-12-18 (macOS 15.7, Apple M1 Max). Later plans reuse the wait patterns and build on
the notes at the end. Versions: zsh 5.9 with oh-my-zsh, Claude Code 2.1.352, Codex 0.178.0.

## How this was observed

```sh
termy-probe start --socket S --cols 120 --rows 36 --log LOG --lifetime 1200 -- /bin/zsh -l
termy-probe wait '\$$'            # the prompt
termy-probe send 'claude\r'       # or: key shift+enter, paste, mouse, resize, focus
termy-probe wait-idle --quiet 2000
termy-probe text | modes | events | raw
```

`--log` records every answer the session sends a program (`answered "..."`) and every
sequence the engine did not understand. The shell was started from the environment an app
opened from the Dock has (`env -i` with `HOME`, `USER`, `LOGNAME`, `SHELL`, a bare `PATH`,
`TMPDIR`), in an empty folder outside every project. The shell's history went to a scratch
copy, so the real history file was never written. Model overrides were given per run
(`claude --model haiku`, `codex -m gpt-6-luna -c model_reasoning_effort=low`); no setting of
either agent was changed.

The two smoke tests in `tests/agents.rs` repeat the start of both agents on demand:

```sh
TERMY_AGENT_TESTS=1 cargo test --all-features --test agents -- --nocapture
```

## What the shell gets

`TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=termy`,
`TERM_PROGRAM_VERSION=<version>`, and `LANG=<locale>.UTF-8` when no locale variable is set.
Variables that identify another terminal (iTerm2's, kitty's, tmux's and so on) are removed.
`echo $TERM $COLORTERM $TERM_PROGRAM $TERM_PROGRAM_VERSION $LANG` printed
`xterm-256color truecolor termy 0.1.0 en_US.UTF-8`.

## Questions programs ask, and the answers

Answers go out in the order of the questions, whoever answers (the engine or the session).
That order matters: both agents end a batch of questions with `CSI c` and take its answer to
mean that nothing more is coming.

One exception: inside a synchronized update (`CSI ? 2026 h` to `CSI ? 2026 l`) the engine
answers only when the update ends, while the session's own answers (`CSI > 0 q`, `CSI 16 t`,
`OSC 7501 ; ?`) go out at once. Such an answer can then come ahead of the engine's answers
to earlier questions, never behind a later one. Neither agent asks inside an update.

| Question | Answer | Asked by |
|---|---|---|
| `CSI c` (device attributes) | `CSI ? 6 c` | Claude Code, Codex, at start and at exit |
| `CSI > 0 q` (which terminal) | `DCS > \| termy <version> ST` | Claude Code |
| `CSI ? u` (keyboard protocol flags) | `CSI ? <flags> u` | both |
| `OSC 7501 ; ?` (are status reports kept) | `OSC 7501 ; ? ST` | Claude Code |
| `CSI ? 2026 $ p` (synchronized updates) | `CSI ? 2026 ; 2 $ y` | Claude Code |
| `CSI ? 1016 $ p` (mouse in pixels) | `CSI ? 1016 ; 0 $ y` (not known) | Claude Code |
| `CSI 8 $ p`, `CSI ? 1007 $ p` | `CSI 8 ; 0 $ y`, `CSI ? 1007 ; 1 $ y` | Codex |
| `CSI 16 t` (size of a cell) | `CSI 6 ; <height> ; <width> t` | Claude Code |
| `CSI 14 t` (size of the text area) | `CSI 4 ; <height> ; <width> t` | (tested, not seen from the agents) |
| `CSI 6 n` (cursor position) | `CSI <row> ; <column> R` | Codex, fzf |
| `OSC 10 ; ?`, `OSC 11 ; ?` (colours) | `OSC 10 ; rgb:d6d6/d9d9/dede ST`, `OSC 11 ; rgb:0f0f/1111/1212 ST` | Codex |
| `APC G i=31,...,a=q` (kitty graphics) | none: inline images are not supported | Claude Code |

Reading the clipboard (`OSC 52 ; c ; ?`) is refused.

Answers are kept for a program that is slow to read them, up to a megabyte. Past that, new
answers are dropped until the program has read some: a program that asks without ever
reading cannot fill memory. What is typed or pasted is never dropped.

A window title (`OSC 0`, `OSC 2`) is cut to 1024 bytes, a few more when the cut would fall
inside a character. A title that never ends still swallows the output after it until
something ends it, as in any terminal, but it is not kept.

## zsh (oh-my-zsh, autosuggestions, syntax highlighting, fzf, eza)

All of these worked at 120x36:

- `ls` and `ls -la` (an alias for `eza --icons`): clean output, no stray sequences. The icons
  are Nerd Font private-use characters (for example U+F115, U+E68B, U+F489), so the renderer
  needs a fallback font that has them.
- Autosuggestions appear in bright black (`CSI 90 m`) and are accepted with Right, which is
  `ESC O C` here because oh-my-zsh turns on application cursor keys at the prompt.
- Up recalls history. Ctrl+R opens fzf, which asks `CSI 6 n` twice and turns on mouse
  reporting (1000, 1002, 1006); Esc closes it. After fzf, bracketed paste stays off until the
  next prompt: that is zsh and fzf, in every terminal.
- Alt+Backspace (`ESC DEL`) deletes a word. Tab completion works; an ambiguous completion
  rings the bell twice.
- A pasted block of two lines is bracketed and not run. A resize is followed (`$COLUMNS`,
  `$LINES`).
- The engine's log shows only `OSC 1` (tab title) and `OSC 7` (working directory) as not
  understood; the session's tap handles both.
- The prompt appears 270 to 310 ms after the shell is started (about 500 ms the first time);
  `zsh -lic exit` by itself takes 120 to 200 ms. A bare `zsh -f` shows its prompt in 5 to
  8 ms, so the time is the shell's startup files, not Termy.
- This shell sends no `OSC 133` marks.

Wait pattern for the prompt: `\$$` (the prompt ends in `$ `; trailing blanks are trimmed).

## Claude Code 2.1.352

### Start

1. `CSI ? 2004 h`, `CSI ? 2031 h` (colour scheme reports: not known to Termy, ignored),
   `CSI ? 1004 h` (focus reports), titles with `OSC 0`.
2. Questions: `CSI > 0 q`, `CSI ? u`, `OSC 7501 ; ?`, `CSI c`. Then `CSI < u`, `CSI > 5 u`
   (keyboard protocol flags 5) and `CSI > 4 ; 2 m`.
3. A second batch: `CSI ? 2026 $ p`, the kitty graphics question, `CSI 16 t`,
   `CSI ? 1016 $ p`, `CSI c`.
4. In a folder it has not seen: the question "Quick safety check ... `❯ No, exit` /
   `Yes, I trust this folder`". It starts on "No, exit". About 0.15 s after it appears it is
   drawn anew, back on its first choice, and keys pressed before that are lost, so a script
   must wait for a still screen before pressing Down and Enter. While the question is up,
   Claude Code reports `blocked` (see below).
5. The main screen: `Claude Code v...`, then the input box, which is a rule of `─` across the
   whole width, a line starting with `❯`, and a second rule.

### Two renderers

| | Fullscreen (the default here; `CLAUDE_CODE_NO_FLICKER=1`) | Classic (`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1`) |
|---|---|---|
| Screen | alternate (`CSI ? 1049 h`) | main, the transcript scrolls into history |
| Mouse | 1000, 1002, 1003 (every movement), 1006 | off |
| Keyboard protocol | flags 5, set again after switching screens | flags 5 |
| Bracketed paste, focus reports | on | on |

Both were tried with a prompt and its answer, a prompt of two lines, and a resize to 80
columns and back; borders were redrawn whole each time. The keyboard protocol is switched
on a moment after the input box first appears, so a script should wait for the mode, not
read it at once.

### Keys that were checked

Shift+Enter (`CSI 13 ; 2 u`) adds a line. Alt+Backspace (`CSI 127 ; 3 u`) deletes a word.
Ctrl+A and Ctrl+E (`CSI 97 ; 5 u`, `CSI 101 ; 5 u`), Up, Home and Alt+Left (`CSI 1 ; 3 D`)
move as expected. Ctrl+C clears the input and offers to exit on a second press. Down and
Enter work in its menus. In fullscreen, wheel and click reports were sent in the form it
asked for (`CSI < 64 ; x ; y M` and so on) and nothing broke; with a transcript that short
there was nothing to scroll.

### Status reports

Claude Code reports what it is doing through the Program Status Protocol (`OSC 7501`), but
only when its question at start was answered before the answer to `CSI c`. With the answer
(Termy gives it), and with no setting changed:

| When | Report |
|---|---|
| The trust question is showing | `state=blocked:app=claude-code:kind=permission:msg=<trust this folder>` |
| Waiting at the prompt | `state=idle:app=claude-code` |
| A prompt was sent | `state=working:app=claude-code`, later with `msg=<what it is doing>` |
| It asks whether it may run something | `state=blocked:app=claude-code:kind=permission:msg=<approve Bash: ...>` |
| The request was declined | `state=idle` |
| It finished | `state=done:app=claude-code` (kept while the user types; replaced at the next prompt) |
| It exits | `state=clear` |

`msg` is base64. Claude Code sent no bell and no `OSC 9`/`777`/`99` notification in any of
this: with its default settings the status reports are the only signal Termy gets.

### Exit

`/exit` and Enter, or Ctrl+C twice. It turns its modes off (among them `CSI ? 1016 l`, which
Termy does not know and ignores), leaves the alternate screen, and prints
`Resume this session with:`. Every mode was back to what the shell had set.

### Wait patterns

- Trust question: `Yes, I trust this folder`; chosen when the screen has
  `❯ Yes, I trust this folder`.
- Ready: `Claude Code v` and the input box (rule, `❯`, rule).
- An answer: a line starting with `⏺`.

## Codex 0.178.0

### Start

`CSI ? 2004 h`, `CSI > 4 ; 0 m`, `CSI > 7 u` (keyboard protocol flags 7, which include key
releases), `CSI ? 1004 h`, then one batch of questions: `CSI ? u`, `CSI 8 $ p`,
`CSI ? 1007 $ p`, `CSI c`, `CSI 6 n`, `OSC 10 ; ?`, `OSC 11 ; ?`. Termy answers all seven in
one write, in that order. Then `CSI ? 1049 h` (alternate screen), `CSI ? 1007 l`, mouse
1000, 1002, 1003 and 1006, and every frame inside `CSI ? 2026 h` ... `CSI ? 2026 l`.

No first-run question appeared in a folder without a `.git`. The composer's background is a
shade of the terminal's background, which Codex learns from the answer to `OSC 11`
(`CSI 48 ; 2 ; 43 ; 45 ; 46 m` with Termy's default colours); without that answer it draws
none.

### Keys that were checked

Shift+Enter and Ctrl+J add a line; Alt+Backspace, Ctrl+A, Ctrl+E and Alt+Left edit and move;
Ctrl+C clears the composer; F2 opens its warnings (none of them was about the terminal).

### Status reports

Codex sends them without asking: `state=idle:app=codex` at the composer,
`state=working:app=codex` after a prompt, `state=done:app=codex` when it finished,
`state=idle` again when the next prompt is typed, and `state=clear` at exit. Its source also
has `blocked` with `kind=permission`, `question` or `auth` and ids such as `startup/trust`;
no approval question came up in these runs (in a read-only sandbox the model reported the
refusal instead of asking), so `blocked` from Codex is still to be seen. According to its
source, Codex by default rings the bell for notifications in a terminal it does not know,
and only while it believes the terminal unfocused, which it learns from focus reports.

### Exit

`/exit` and Enter, or Ctrl+C. It turns its modes off (among them `CSI ? 1015 l`, not known
to Termy, ignored), asks `CSI c` once more and waits for the answer, clears its status and
prints `To continue this session, run`.

### Wait patterns

- Ready: `OpenAI Codex` and a line starting with `›` (the composer).
- An answer: a line starting with `•`.

### Overrides used

`-m gpt-6-luna -c model_reasoning_effort=low` (the cheapest model), and for one run
`-s read-only -a on-request`. Any `-c` makes Codex run without its shared background server
and say so in a warning. Plain `codex` needed no override to reach the composer.

## Program status in Termy

`SessionEvent::Status(Option<ProgramStatus>)` carries the report that most needs the user
(blocked, then error, done, working, idle; the latest among equals) each time that changes,
and `None` when nothing is reported any more. Termy keeps up to 256 records per session, as
the protocol (revision 0.4) describes, with these choices where it leaves room:

- A report whose `id` is malformed is ignored rather than applied to the root record.
- Direction overrides and other invisible formatting characters are removed from `title`
  and `msg`.
- `idle`, `working` and `blocked` records are dropped when the program exits, when a shell
  prompt begins (`OSC 133 ; A`), and when the process group in the foreground of the
  terminal is no longer the one that was there when the record was reported. The last rule
  is Termy's own: it is what clears the status of an agent that crashed under a shell that
  sends no prompt marks. `done` and `error` stay until cleared or until a full reset
  (`ESC c`).

What a tab shows for a status, and when a finished task counts as seen, is for the app.

## How it looks

Checked on 2026-12-18 with pictures that the renderer drew without a window. `termy-probe
png` asks the same code that will draw the window (frame builder, glyph cache, shaders) for
the picture of the screen as it is at that moment:

```sh
termy-probe start --socket S --cols 100 --rows 30 [--config FILE] [--scale 2] -- PROGRAM
termy-probe wait-idle --quiet 500
termy-probe png shot.png          # prints WIDTHxHEIGHT
termy-probe status                # cursor_row, cursor_col, cursor_visible
```

`--config` takes a config file as the app will read it, and `--scale 2` draws as a Retina
display does. Without them the picture is the default look (Fira Code Light 14, Termy Dark)
at one pixel a point, which is what the 3440 x 1440 display of this machine shows.

### The look page

`tests/fixtures/look.txt` is one screen of 100 x 30 that holds what a terminal has to draw:
the sixteen colors as text and as backgrounds, the 256 colors, a truecolor gradient, every
attribute and underline kind, a box in each line style (light, heavy, double, rounded,
dashed, and the four mixed) with junctions, diagonals, the block elements and shades,
Powerline arrows, accented and combining letters, CJK, Hangul, half and full width forms,
Greek, Cyrillic, Hebrew, Arabic, emoji, symbols, and Nerd Font icons beside their names.

```sh
termy-probe start --socket S --cols 100 --rows 30 -- /bin/sh -c 'cat tests/fixtures/look.txt; sleep 600'
```

`the_look_page_draws_as_expected` (in `tests/render.rs`) checks by pixel what does not
depend on a font: each background is its color, the 256 colors and the gradient have their
values, every box is closed (nothing leaks out of any of its quarters), a dashed edge has
the number of gaps the rules give, a full block fills its cell, a half block ends on the
row the rules give, and a Powerline arrow meets the band beside it without a seam.

The page was then read by eye with the default config at scale 1 (924 x 560 pixels) and
scale 2 (1848 x 1090), whole and in enlarged parts. Seen at both sizes: letters sharp and
evenly spaced; one baseline across the main font, the icon font and the system's fonts for
CJK and symbols; bold, italic and bold italic distinct (Fira Code has no italic, so the
upright letters are slanted); the five underline kinds distinct, below the baseline, in
their own color where one is set; boxes closed at every corner and junction; dashes with
visible gaps (one pixel at scale 1); blocks, shades and the two staircases without seams;
accents on their letters; wide characters centered in their two cells; emoji in color
inside their two cells; icons whole.

### Programs

At 120 x 36 (1104 x 668 pixels at scale 1), started as the sections above describe, with
nothing asked of either agent:

| Screen | Checked in the picture |
|---|---|
| zsh after `ls` (eza with icons) | prompt colors; an icon in its color before each name; bold and underlined names; the block cursor after the prompt |
| zsh after `git status` | the red file names; the highlighter's green command and underlined path |
| zsh with `cargo t` typed | the suggestion (`est --all-features`) in bright black after the cursor, which sits on the first suggested letter |
| Claude Code: the trust question | the rule across all 120 cells; bold headings; the mark beside the choice; the dim last line |
| Claude Code idle, fullscreen and classic | the logo's block elements form one closed shape; the two rules of the input run the full width; cursor shown by the program at the input and drawn there |
| Codex: its update question | a band of one even color eleven rows high; the chosen line in blue; cursor hidden by the program and not drawn |
| Codex: the composer | the rounded box closed at its corners; the composer's band one even color across three rows; the link underlined; cursor shown and drawn at the input |

Where the cursor is and whether the program hid it was read from `termy-probe status`
(`cursor_visible`) and compared with the picture.

No picture showed a defect in the renderer. One picture had solid lines where dashes
belong: it came from a probe built during a test of the tests (a deliberately broken
build), not from Termy; a probe built from the sources draws the gaps every time.

### Frame time

`a_full_ultrawide_frame_is_built_and_drawn_in_time` (ignored by default) draws the largest
screen this machine has: 379 x 78 cells (3435 x 1424 pixels), a letter in every cell, in
sixteen colors on four backgrounds. After three frames to warm up it times 200 frames from
the snapshot to the GPU having drawn them, and fails when the median is over 4 ms.

```sh
cargo test --release --all-features --test render -- --ignored --nocapture a_full_ultrawide_frame
```

On the M1 Max, over five runs: the frame is built and its commands encoded in 1.5 to
1.6 ms (worst frame 1.9 ms); with the GPU's work the median is 2.0 to 2.4 ms and the worst
frame 2.7 to 3.1 ms. The budget is 4 ms. Taking the snapshot from a session and presenting
the frame in a window are not in these numbers; the app's own measurements add them.

### Characters drawn for the first time

A character that was not drawn before has its picture made first, and a program can print
every character there is. Measured on the M1 Max, 2,160 different characters on one screen:
62 ms for Chinese ones (29 µs each), 270 ms for ones no font has (125 µs each, nearly all of
it the system looking for a font).

A frame drawn for a window spends at most 8 ms on such pictures, shows the screen without
the ones not made yet, and says so (`Renderer::unfinished`); the window draws again. The
2,160 characters no font has took 33 frames, the longest 9.9 ms; a later frame of the same
screen took 0.2 ms. What has no picture is remembered for as long as a screen shows it,
however much that is. A picture taken with `termy-probe png` waits for all of them.

A cell keeps 15 characters on top of its own (accents, joiners, variation selectors), which
is as many as the screen shows; more are dropped before the engine stores them. The engine
alone keeps every one, and a program can ask for one 65,535 times in nine bytes.

### Seen and left as it is

- Hebrew and Arabic are drawn letter by letter from left to right, unjoined: Termy neither
  reorders nor shapes text.
- No ligatures: `->`, `=>`, `!=` are drawn sign by sign, as decided for this version.
- An emoji made of several (a family joined by zero-width joiners), a skin tone, and a flag
  are drawn as their parts, one cell pair each. A keycap and an emoji chosen with a
  variation selector are drawn whole.
- Text in color 0 ("black", `#26282b`) is barely visible on the background, as in most dark
  palettes; programs dim text with bright black (`#787d84`), which reads well.
- `⏺` (Claude Code's mark before an answer) is not in Fira Code. It comes from a system
  font and is a little larger than `●`.
- Fira Code Light is thin at one pixel a point. `font.thicken = true` draws all text a
  little heavier (about 8% more ink on the look page); `font.style = "Regular"` is the
  larger step.
- A cursor whose color is the one its cell is drawn in (the default cursor on inverse
  video) takes the color of the cell's text instead, so that it shows.

## Not handled

- `CSI ? 2031 h` (tell the program when the colour scheme changes): ignored. Claude Code
  does not learn of a palette change made while it runs.
- `CSI ? 1016` (mouse positions in pixels) and `CSI ? 1015` (an old mouse format): not
  known; the agents only turn them off.
- Kitty graphics and other inline images: not supported; the question gets no answer.
- `CSI > 4 ; n m` (modifyOtherKeys): accepted and not used. Both agents use the kitty
  keyboard protocol, which Termy speaks.
- `OSC 9 ; 4` (progress): not mapped to anything.

## In the window

The `termy` app, built with the `automation` feature, was started hidden (`--hidden`: an
accessory app that is never activated and whose window is never shown) from the environment
an app opened from the Dock has, with the user's zsh files run through the scratch wrapper
that keeps history in a scratch file, and with a config path and a pasteboard of its own
(`TERMY_CONFIG`, `--pasteboard`). It was driven with `termy-probe` over its socket: keys were
real `NSEvent`s given to the window's view (`ns-key`), so that winit, the key table, the
shortcuts and the encoder all ran; the mouse and the wheel went through the window's own
handling (`mouse`, `wheel`); pictures are what the window's renderer draws (`png`).
Versions: zsh 5.9 with oh-my-zsh, Claude Code 2.1.353, Codex 0.178.0.

### What was checked

- The shell: the prompt, `ls`, `git status`, `ls /dev/fd` and half a command with its
  suggestion, typed key by key, with the colors of the syntax highlighting, the underlined
  path and eza's icons. `ls /dev/fd` lists 0, 1, 2 and the descriptor `ls` reads with:
  nothing of the app (its socket, Metal, AppKit) reaches the shell. A selection across the
  prompt and the output keeps each color that stands out against the selection's, and the
  text copied is the text selected.
- Claude Code, both renderers: the idle screen, letters typed and deleted, Shift+Enter for a
  second line, a click and the wheel in the full-screen renderer, Cmd+K (nothing, on the
  alternate screen), a selection with Shift (the program has the mouse), and Ctrl+C twice to
  leave, after which every mode was the shell's again. The modes were the probe's: the
  alternate screen, mouse 1000, 1002, 1003 and 1006, keyboard protocol flags 5, bracketed
  paste and focus reports; the classic renderer the main screen and no mouse.
- Codex: its update question skipped with Esc, the composer on its shaded band, two lines
  with Shift+Enter, a selection with Shift, and Ctrl+C to leave. Modes: keyboard protocol
  flags 7 (with key releases), the mouse, the alternate screen.
- The cursor while Claude Code redraws: sampled eight times in the 16 ms after each of 30
  keys, it was never hidden (240 samples), and every picture after typing shows it.
- Shown, once: three times for two seconds with `--inactive`. The window was visible and drew
  (two frames each), the app did not become the active one (the front app stayed the same),
  and it ended cleanly.
- What the window server shows: `shot` asks it for the window's picture, which an app may
  take of its own windows without the permission to record the screen.
  `the_window_shows_what_is_drawn` (run on demand: it shows a window, with `--inactive`)
  finds the frame drawn under the title bar, pixel for pixel within 8 levels in fewer than
  one in a thousand pixels; it fails when the layer is not attached, or when the picture is
  taken at another scale. A picture of the shell with the user's zsh files, on the built-in
  2x display, looked as the frame does.
- While a window is resized, the last frame stays as it was drawn, at the top left, until
  the next: the layer's contents are never stretched. AppKit flips the layer of winit's
  flipped view, and Core Animation's "top" is then the bottom of the window: the gravity
  follows the flip (a throwaway check put a frame of half the layer's size at the bottom left
  with "top left", and at the top left with "bottom left").
- What belongs to the user: the history file kept its size and date, and a marker typed in
  the shell reached the scratch history only; the general pasteboard's change count was the
  same before and after the app's 30 tests; the config folder in the home folder was not
  made. Nothing was asked of either agent.

Nothing in these checks needed a change in Termy.

### Times

`cargo test --release --all-features --test app -- --ignored --nocapture in_time`, three
runs on the M1 Max:

| | Median | Worst | Budget (median) |
|---|---|---|---|
| First frame, from `main` (`TERMY_TRACE_STARTUP=1`, ten starts) | 111 to 116 ms | 130 to 136 ms | 150 ms |
| A key to the frame that shows it (`TERMY_TRACE_KEYS=1`, 200 keys into `cat`) | 0.31 ms | 6 to 13 ms | 5 ms |
| ... of which waiting for a texture to draw into | 0.02 ms | 0.1 to 2.3 ms | |

The first start after a build took 316 ms. A key is timed from its event in the app to the
commit of the frame that shows what it did; the display's own scan-out is not in it.

### Seen and left as it is

- Blue text on a yellow background (eza's colors for devices) has a contrast of 1.3 to 1 in
  Termy Dark: Termy draws the colors a program asks for.
- oh-my-zsh says it is time to update, and Codex offers 0.179.0: neither was updated.

### For the hands-on list

What a test cannot make: the feel of typing; accents and dead keys (an input method gives
nothing for key events made by hand), in Claude Code too; the trackpad and the pointer's
shape; live resizing, with a history of 100,000 lines; full screen, and holding Cmd+Enter;
the click that brings the window to the front (it reaches the program); the weight of the
text on a 1x display; Cmd+keys meeting the menu first.

## Tabs, live config, attention, links, paste and drop

Driven as in the window checks above: the `automation` build, hidden, in the environment an
app opened from the Dock has, with the user's zsh files through the scratch wrapper (history
in a scratch file) and a config file of its own; new tabs run the login shell, as a user's
would. Claude Code 2.1.353 (`--model haiku`) and Codex 0.178.0 (`-m gpt-6-luna`) ran in the
test folders they already trust; nothing was sent to either.

### What was checked

- Tabs: two more with Cmd+T, each with the user's prompt (titles from oh-my-zsh: the folder,
  `~`); Cmd+2, Cmd+Shift+[, Ctrl+Tab and Ctrl+Shift+Tab each chose the tab expected; closing
  the middle one left the tab AppKit then showed as the one the user is in. One picture of a
  window shown (`--inactive`) with three tabs: AppKit's own tab bar, with the programs' titles.
- The config live: a new background on save; a broken line put the message on the bottom row,
  in yellow, while the colors in use stayed; the defaults saved again took the message away.
- Links: with Cmd over `https://example.com/docs` the address is underlined and Cmd+click runs
  `/usr/bin/open` with it. Lines of `grep -n` (`src/links.rs:36:pub fn find…`) first were no
  links: the text glued after the place was read as part of the file's name. Fixed (Task 10:
  `a_file_and_its_line_end_where_text_runs_on_after_them`): now `src/links.rs:36` is
  underlined, and Cmd+click opens zed (found in `~/.local/bin`) at that line.
- Attention: a bell, an `OSC 9` and a `done` status record from a tab without the keyboard gave
  it `● ` and the Dock badge `1`; the keyboard took both away; a second bell from the
  background marked it again.
- Drops: a PNG dropped on Claude Code and on Codex became `[Image #1]` in each one's input: a
  dropped image's path is what both agents take.

### Times

`cargo test --release --all-features --test app -- --ignored --nocapture in_time`, three
runs on the M1 Max, the built-in display (2x):

| | Median | Worst | Budget |
|---|---|---|---|
| A new tab to its first frame | 20.6 to 22.2 ms | 53 to 67 ms | 50 ms |
| First frame, from `main` | 97 to 99 ms | 149 to 281 ms (after a build) | 150 ms from launch |
| A key to the frame that shows it | 0.61 to 0.66 ms | 1.7 to 2.6 ms | 5 ms |

### Seen and left as it is

- oh-my-zsh quotes what is typed after an address (`url-quote-magic`): a line typed key by key
  with an address first runs as one quoted word. That is zsh's; a paste is not changed.
- A long message is cut at the window's width, with `…`: its start says what and where.
- A window shown behind other windows stops drawing while it is covered, so a picture of it
  from the window server can be a frame old.

### For the hands-on list

Tabs dragged to reorder, torn off and merged back; the Dock badge seen; Cmd pressed and let go
with the pointer still over a link; Cmd+click opening Zed for real; an image on the real
clipboard pasted with Cmd+V and with Ctrl+V into both agents (the tests use a pasteboard of
their own, which the agents do not read); the tab bar has no `+` button (Cmd+T opens a tab).
From the final review: Ctrl+Tab and Ctrl+Cmd+F with the Window menu there (AppKit may give
its own tab and full-screen items those keys before Termy's shortcuts); whether a tab in the
background stops drawing while an agent streams in it; Cmd+click on a link to an app or a
`.command` behind a symlink or a `..`, on a Mac without zed: the Finder shows it, nothing runs.

### After the final review

- A Cmd+click opens the link under the pointer on the screen as it is: the link is found again
  with every new frame while Cmd is held, so output that replaced or moved it cannot leave the
  click on an old one.
- What `open` would run is judged by the path written and by the one it leads to (links,
  `..`, Finder aliases), also when the config's command is `open`; Finder is shown the path it
  leads to.
- Whether a file a program named is there is asked on a thread of its own and given up on
  after 15 ms: a network volume that went away cannot hold the windows, and nothing is looked
  at under `/net`, `/Network` or `/home`, which the system would mount from the network. A
  link is opened on a thread of its own.


## The agent matrix

Plan 5 ran the spec's matrix (section 9.4) in the real app on 2026-12-19: Claude Code
2.1.353 with `--model haiku`, Codex 0.178.0 with `-m gpt-6-luna -c
model_reasoning_effort=low -s read-only -a on-request` (it offered 0.179.0, which was left
alone), macOS 15.7.3. The tests are in `tests/matrix.rs`; they use the user's sign-in, the
cheapest models and one-sentence prompts, and run only when asked:

```text
TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture --test-threads 1
```

Each test's comment says how many prompts it sends; a whole run sends 16. Settings are given
for the run only (`claude --settings`, `codex -c`). `TERMY_MATRIX_ONLY=<start of a case's
name>` runs only those cases (and sends only their prompts); `TERMY_MATRIX_PICTURES=<folder>`
keeps a copy of every picture taken.

### Results

| Area | Claude Code | Codex |
|---|---|---|
| Start, idle screen | Full screen (the default here) and classic: ready, nothing leaked, the modes of each renderer. The trust question was answered in plan 1; the folders stay trusted. | Full screen and inline (`--no-alt-screen`): ready, nothing leaked. |
| Themes | `light`, `dark-ansi`, `light-ansi` and `auto`, under Termy Dark and under a light palette: the input's `❯` at 13.4:1 and 15.1:1. `auto` takes the dark theme under Termy Dark and the light one under the light palette. By eye: below. | Under both: its `›` at 9.8:1 and 13.9:1; it reads the light background. |
| Typing | Shift+Enter and Ctrl+J for new lines, Option+Backspace, Cmd+Left and Cmd+Right, Option+Left and Option+Right; the `/` and `@` menus open and close; keys typed before its keyboard protocol was on arrive once; Up brings the last prompt back. | The same (its keyboard protocol was already on when the first keys came). |
| Streaming | A table and a code block, made 80 columns wide and 120 again while it worked, in both renderers: whole, nothing leaked. | The same. |
| Paste | 400 lines: `[Pasted text #1 +399 lines]`; Ctrl+C clears it. | `[Pasted Content 3491 chars]`; the same. |
| Images | `my shot.png` copied as a file and pasted with Cmd+V: `[Image #1]`; dropped: `[Image #2]`. Ctrl+V and Cmd+V with a picture on the clipboard: needs the user's clipboard. | The same for the file; `-i shot.png` with no prompt sends the picture at once (Codex's way). Ctrl+V: needs the user's clipboard. |
| Attention | Default settings, in a background tab: a question reports `blocked`, marks the tab (`● `) and the badge says 1; back in the tab, both go; `ok` reports `done` and marks it. In the tab the user is in: no mark, no badge. Channels: below. | Default settings: `done` marks the tab. Asked to ask before a command the sandbox stops: `blocked`, marked; declined with Esc, nothing written. Channels: below. |
| Mouse | Full screen: the wheel scrolls the transcript (the lowest number shown went from 32 to 14, then back to 60); a click changes nothing; the mouse modes stay on. | n/a |
| Exit | `/exit` and Ctrl+C twice, in both renderers: the shell gets a clean terminal back (no mouse, no keyboard protocol, bracketed paste off, the main screen, the cursor shown, no focus reports). | `/exit` and Ctrl+C twice: the same. |

### What each notification channel sent

- Claude Code, `preferredNotifChannel` set for the run: `terminal_bell` a bell, `iterm2` an
  OSC 9, `kitty` an OSC 99 in three parts, `ghostty` an OSC 777. Each came about six seconds
  after its question was up: Claude Code's docs say a question notifies after about six
  seconds and an answer only after 60 seconds of idle input. With the default `auto` it
  sends nothing in a terminal it does not know; Termy marks the tab from its status reports.
- Codex: with the user's own settings, a bell; `tui.notifications=true` with
  `tui.notification_method=bel` a bell, with `osc9` an OSC 9; each only once its tab had
  lost the keyboard.
- Every time, the tab was marked by the status report before any of these came.

### Pictures looked at

- Each finished answer after the resize: the tables whole, their lines joined, the code
  highlighted, nothing drawn twice.
- The themes: everything readable under Termy Dark. Under the light palette, `light` and
  `auto` are readable; `dark-ansi`, and `light-ansi` under a light palette that keeps Termy
  Dark's sixteen colours, show pale yellow and pink lines. A light palette needs sixteen
  colours of its own, not only a background and a foreground.
- The transcript after the wheel: scrolled, nothing doubled.

### Fixes

The app needed no change. The tests needed:

- The leak check took the agents' labels (`[Image #1]`, `[Pasted text …]`) for escape
  sequences shown as text: `the_leak_check_tells_the_agents_labels_from_leaked_sequences`.
- Automation builds can save and restore every item of a pasteboard, for the one test that
  borrows the user's clipboard: `what_was_on_a_pasteboard_can_be_put_back`.
- Reading a tab in the background: `the_harness_finds_what_a_background_tab_asked_for`.

After the final review the tests ask more of the agents: a long paste's count of lines or
characters, the input exactly as typed, no prompt sent in the tests that send none (a guard
on their status reports), the table whole and the agent drawn for the window's width after
the resize, and focus reports off once an agent has gone. Each check was first seen to
fail: on a sample, or with the test changed for a moment to do the wrong thing (a paste one
line short, a key typed twice, Option+Left sent as Cmd+Left).

### Seen and left as it is

- Codex 0.178.0 has two approval policies, `on-request` (the model decides when to ask) and
  `never`; `approval_policy = "untrusted"` is "no longer supported". Its question came when
  the prompt asked it to ask.
- Claude Code draws its `❯` in the terminal's own text colour in every theme.
- Codex given `-i` and no prompt sends the picture at once.

### For the hands-on list

- The real clipboard: a picture copied with Cmd+Ctrl+Shift+4, then Ctrl+V and Cmd+V in each
  agent; or the gated test (`TERMY_CLIPBOARD_TESTS=1` with `TERMY_AGENT_TESTS=1`), which
  saves the clipboard and puts it back.
- A bell in a background tab: no sound (by design), the dot and the badge.
- The Dock badge seen in the real Dock (the tests read it through the app).

## Notes for later plans

- Drawing: both agents hide and show the cursor on every frame. Codex wraps every frame in
  a synchronized update; Claude Code wraps only some (while two letters were typed, four of
  its five hides came outside one). A snapshot is taken between batches of output, never
  inside one, but a frame of Claude Code's can span two batches: the app has to be watched
  for a cursor that blinks off while an agent redraws.
- App: send focus reports when a program asked for them (both agents do); report mouse
  movement only when the cell changes (both turn on 1003); send key releases when keyboard
  protocol flag 2 is set (Codex); the kitty keyboard flags are per screen.
- Attention: drive the tab marker from `Status` (blocked, done, error) as well as from the
  bell and `OSC 9`/`777`/`99`; rate-limit what a record causes outside the terminal.
- Images: Ctrl+V makes both agents read the pasteboard themselves; a pasted path to an
  image becomes an attachment in Codex; dropped files should be pasted as quoted paths.
- Compat matrix: `blocked` from Codex; Claude Code's themes; long streaming output with a
  resize in the middle.

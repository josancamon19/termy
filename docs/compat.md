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

## Not handled

- `CSI ? 2031 h` (tell the program when the colour scheme changes): ignored. Claude Code
  does not learn of a palette change made while it runs.
- `CSI ? 1016` (mouse positions in pixels) and `CSI ? 1015` (an old mouse format): not
  known; the agents only turn them off.
- Kitty graphics and other inline images: not supported; the question gets no answer.
- `CSI > 4 ; n m` (modifyOtherKeys): accepted and not used. Both agents use the kitty
  keyboard protocol, which Termy speaks.
- `OSC 9 ; 4` (progress): not mapped to anything.

## Notes for later plans

- Renderer: fallback for Nerd Font private-use characters; truecolor everywhere; both
  agents hide and show the cursor on every frame.
- App: send focus reports when a program asked for them (both agents do); report mouse
  movement only when the cell changes (both turn on 1003); send key releases when keyboard
  protocol flag 2 is set (Codex); the kitty keyboard flags are per screen.
- Attention: drive the tab marker from `Status` (blocked, done, error) as well as from the
  bell and `OSC 9`/`777`/`99`; rate-limit what a record causes outside the terminal.
- Images: Ctrl+V makes both agents read the pasteboard themselves; a pasted path to an
  image becomes an attachment in Codex; dropped files should be pasted as quoted paths.
- Compat matrix: `blocked` from Codex; Claude Code's themes; long streaming output with a
  resize in the middle.

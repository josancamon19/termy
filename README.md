# Termy

A fast, minimal terminal for Mac, made for working with Claude Code and Codex. Native tabs,
one settings file applied as you save, and nothing else: no panels, no popups, no settings
window.

[termy-app.web.app](https://termy-app.web.app) · [Compare six terminals](https://termy-app.web.app/comparisons.html)

## Install

Termy runs on Apple silicon Macs with macOS 15 or later.
[Download Termy for Mac](https://github.com/josancamon19/termy/releases/download/continuous/Termy-arm64.dmg),
open the disk image and drag **Termy.app** into **Applications**. Eject the
image and open Termy from Applications. Termy runs your shell directly.

To pin Termy, drag the installed app to the Dock. If an old shortcut opens
Apple Terminal, remove that shortcut first.

The [CI prerelease](https://github.com/josancamon19/termy/releases/tag/continuous)
also includes a ZIP of the app, SHA-256 checksums and test results. The app is
ad hoc signed and has no Apple notarization. macOS may block a downloaded build.

## Build and run

```sh
git clone https://github.com/josancamon19/termy
cd termy
scripts/bundle.sh
open "$HOME/Applications/Termy.app"
```

Use Rust 1.86 or later and the Xcode command line tools. The build embeds
compiled Metal shaders when the compiler is installed. Otherwise the app
compiles them at launch. The script installs the app in `~/Applications`
on first use. To update an existing copy, quit Termy and replace it with
`target/release/Termy.app` in Finder. Use `scripts/bundle.sh --build-only`
to build the packages without installing. The loose `target/release/termy`
executable is for command-line development. Opening it in Finder can start
Apple Terminal.

Termy starts your login shell with your own setup, plugins and all.
By default it keeps one spare interactive shell ready for new tabs starting
at home. This runs shell startup files ahead of time. Set `prewarm = false`
under `[shell]` to disable it. Tabs starting in the current directory and
custom command lines run on demand.

## Settings

Settings live in `~/.config/termy/config.toml`, which ⌘, opens. Changes apply as soon as
you save. The default font is Fira Code Light at 14 points; without Fira Code, Termy uses
Menlo. [`src/config/default.toml`](src/config/default.toml) lists every setting with its
default. At 1×, the Light style gets a little more weight. An explicit
`font.thicken` setting overrides this at all display scales.

```toml
[font]
family = "Fira Code"
size = 15

[colors]
background = "#101214"
```

## Tab names

Choose **Window → Rename Tab…** or press **⌘⇧R**. Type a name and press
Return to save it, or Escape to cancel. To restore automatic naming, press
⌘⇧R, Delete, then Return. To rebind the shortcut, use `rename_tab`.

A name stays with its tab until you clear it or close the tab. Automatic
names use the folder for plain shells and add the agent when recognized,
as in `website · Codex`. Programs can still supply their own descriptive
titles. A dot marks tabs that need your attention in either mode.

## Shortcuts

| Keys | Does |
|---|---|
| ⌘N, ⌘T, ⌘W | New window, new tab, close tab |
| ⌘⇧R | Rename the current tab |
| ⌘⇧], ⌘⇧[, ⌃Tab, ⌃⇧Tab, ⌘1–9 | Switch tabs |
| ⌘⇧A | Jump to the next tab that needs attention, across all windows |
| ⌘C, ⌘V | Copy, paste (copied files paste as their paths) |
| ⌘F | Find literal text in scrollback. Return goes older, Shift+Return goes newer and Escape closes search |
| ⌘K | Clear |
| ⌘=, ⌘−, ⌘0 | Bigger, smaller, default font size |
| ⌘↩ | Full screen |
| ⌘, | Open the settings file |
| ⌥← ⌥→, ⌘← ⌘→ | Move by word, to the line's start or end |
| ⌥⌫, ⌘⌫ | Delete a word, delete to the line's start |
| ⌘-click | Open a file path (also `file:line`) in Zed or its app; open a link |

Any shortcut can be changed under `[keys.bindings]` in the settings file.
The `find` action ignores case until you type an uppercase character.
While searching, ⌘G and ⇧⌘G also move between matches.

## With Claude Code and Codex

- When an agent in a background tab finishes or needs an answer, its tab gets a dot and the
  Dock icon a count. Press ⌘⇧A to cycle through marked tabs in creation order.
  To rebind it, use the action `next_attention`. The tab you're in is never marked.
- Drop a screenshot onto the window, or paste a copied file, and the agent attaches it.
- Shift+Enter adds a line; the Mac's editing keys work in both agents.

[docs/compat.md](docs/compat.md) records what was checked against the real agents.

## Development

To record CPU, resident memory, thread count and context switches every
250 ms, then measure cursor replies, repaints and scrolling, run this inside
a fresh terminal window. Pick a new file for each run.

```sh
python3 scripts/profile_terminal.py run.json --compare
```

[GitHub Actions](https://github.com/josancamon19/termy/actions/workflows/ci.yml)
runs checks on pushes and pull requests. A green push to `main` updates
the `continuous` prerelease. A green version tag such as `v0.1.0` publishes
a stable release. Run `scripts/ci.sh` for the local release checks,
timings and package. [Performance notes](docs/performance.md) describe the
measurements and the terminal comparison.

```sh
cargo test --all-features
```

The [performance guide](docs/performance.md) also covers the visible-window
comparison with Ghostty and a ten-tab soak test. CI runs a ten-second sample.
For a 30-minute run with isolated homes and offline PTYs, use

```sh
cargo build --release --locked --features automation --bin termy
python3 -B scripts/soak.py soak.json
```

To time Claude Code and Codex using your own sign-in, this opt-in test
opens both clients, types into each composer, checks the changed pixels
and clears the text without sending it.

```sh
TERMY_AGENT_TESTS=1 cargo test --release --locked --all-features --test matrix -- \
  --ignored --exact --nocapture live_composer_latency
```

The full opt-in suite sends a few one-line prompts to the cheapest models.

```sh
TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture --test-threads 1
```

The design is in [docs/superpowers/specs](docs/superpowers/specs) and the plans it was built
from in [docs/superpowers/plans](docs/superpowers/plans). The website is in [site](site).

## License

Termy is available under the [MIT license](LICENSE).

# Termy

A fast, minimal terminal for Mac, made for working with Claude Code and Codex. Native tabs,
one settings file applied as you save, and nothing else: no panels, no popups, no settings
window.

[termy.web.app](https://termy.web.app)

## Status

An early version. There's no app to download yet: build it from source. It runs on Apple
silicon Macs with macOS 15 or later.

## Build and run

```sh
git clone https://github.com/josancamon19/termy
cd termy
cargo build --release
target/release/termy
```

Termy starts your login shell with your own setup, plugins and all.

## Settings

Settings live in `~/.config/termy/config.toml`, which ⌘, opens. Changes apply as soon as
you save. The default font is Fira Code Light at 14 points; without Fira Code, Termy uses
Menlo. [`src/config/default.toml`](src/config/default.toml) lists every setting with its
default.

```toml
[font]
family = "Fira Code"
size = 15

[colors]
background = "#101214"
```

## Shortcuts

| Keys | Does |
|---|---|
| ⌘N, ⌘T, ⌘W | New window, new tab, close tab |
| ⌘⇧], ⌘⇧[, ⌃Tab, ⌃⇧Tab, ⌘1–9 | Switch tabs |
| ⌘C, ⌘V | Copy, paste (copied files paste as their paths) |
| ⌘K | Clear |
| ⌘=, ⌘−, ⌘0 | Bigger, smaller, default font size |
| ⌘↩ | Full screen |
| ⌘, | Open the settings file |
| ⌥← ⌥→, ⌘← ⌘→ | Move by word, to the line's start or end |
| ⌥⌫, ⌘⌫ | Delete a word, delete to the line's start |
| ⌘-click | Open a file path (also `file:line`) in Zed or its app; open a link |

Any shortcut can be changed under `[keys.bindings]` in the settings file.

## With Claude Code and Codex

- When an agent in a background tab finishes or needs an answer, its tab gets a dot and the
  Dock icon a count. The tab you're in is never marked.
- Drop a screenshot onto the window, or paste a copied file, and the agent attaches it.
- Shift+Enter adds a line; the Mac's editing keys work in both agents.

[docs/compat.md](docs/compat.md) records what was checked against the real agents.

## Development

```sh
cargo test --all-features
```

The tests that start the real Claude Code and Codex are opt-in, use your own sign-in and send
a few one-line prompts to the cheapest models:

```sh
TERMY_AGENT_TESTS=1 cargo test --all-features --test matrix -- --nocapture --test-threads 1
```

The design is in [docs/superpowers/specs](docs/superpowers/specs) and the plans it was built
from in [docs/superpowers/plans](docs/superpowers/plans). The website is in [site](site).

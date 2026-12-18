# Termy Renderer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Turn a session's screen into pixels: fonts through CoreText, a glyph atlas, box and block characters drawn by Termy itself, a pure frame builder, and Metal drawing into an off-screen texture that is saved as a PNG. `termy-probe png` then shows what any program looks like in Termy, without a window.

**Architecture:** `session` gains `Snapshot`, the visible screen in Termy's own types with colors resolved. `render::frame` turns a snapshot into draw lists (rectangles, glyph quads) and calls neither CoreText nor Metal: glyphs come through the `GlyphSource` trait, implemented by `render::glyphs::GlyphCache` (font rasterizer + sprites + atlas). `render::metal::Gpu` draws the lists into a texture: off-screen in this plan, a window's drawable in plan 3. `render::Renderer` ties the three together.

**Tech Stack:** plan 1's stack plus `objc2` 0.5, `objc2-foundation` 0.2, `objc2-metal` 0.2, `core-text` 21, `core-graphics` 0.24, `core-foundation` 0.10, `foreign-types` 0.5 (already built as a dependency of `core-graphics`). ImageIO is reached through `extern` declarations, without a crate.

**Spec:** `docs/superpowers/specs/2026-12-17-termy-design.md` (sections 6 "Rendering", 8, 9, 10). This is plan 2 of 6 (build-order step 2). `docs/compat.md` records what the real programs draw.

## Global Constraints

- Everything in plan 1's Global Constraints still holds (macOS only; **Rust 1.86**, no let-chains; no new dependencies beyond the Tech Stack line without a commit-message note; tests never touch the real user config; agent tests only with `TERMY_AGENT_TESTS=1`; fmt, clippy with `-D warnings` and `cargo test --all-features` pass at the end of every task; one local commit per task ending with `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`; never push).
- Engine types (`alacritty_terminal::*`) appear in the public API of `session` only. The renderer reads `session::Snapshot`.
- What a program writes is untrusted input. Nothing in the snapshot or the renderer grows without limit, or takes time out of proportion, because of it.
- `render::atlas`, `render::sprite` and `render::frame` call neither CoreText nor Metal; their tests need no font and no GPU.
- All renderer sizes and positions are whole physical pixels. `scale` (1.0 on the main display, 2.0 on Retina) multiplies font size and padding once, when fonts are loaded.
- Colors are 8-bit sRGB values, blended as they are (gamma space) on a `BGRA8Unorm` target. No sRGB pixel formats, no linear-light blending: text weight must match native Mac apps.
- Font smoothing is off unless `font.thicken` is true.
- Tests that need a font use `Menlo` (part of macOS). Tests that need Fira Code or its Nerd Font skip with a note on stderr when the font is not installed.
- A machine without a Metal device fails the GPU tests; they are not skipped.
- Every `unsafe` block carries a `// SAFETY:` line.

## Review Focus

Failure modes the spec implies but does not spell out. Each has a test in the task that owns the code.

1. A character that no installed font has (CoreText answers with its "LastResort" font) is left blank; it never shows a placeholder box and never panics (Task 4, `a_character_no_font_has_is_left_blank`).
2. Sizes and cells at the edge: a grid with no cells, a target smaller than one cell, a one-pixel cell, a wide character in the last column, a spacer without its character, a cell whose cluster index points nowhere. Nothing panics and no zero-sized texture is created (Task 6, `a_grid_with_no_cells_gives_an_empty_frame` and `broken_wide_characters_and_clusters_are_harmless`; Task 7, `a_target_of_one_pixel_still_draws`; Task 3, `every_shape_can_be_drawn_at_any_size`).
3. More distinct glyphs on screen than the atlas holds (a CJK file, a Unicode table): the atlas grows or starts over, and every glyph of the frame is still the right picture (Task 5, `more_glyphs_than_the_atlas_holds_are_still_drawn_right`).
4. Output written to cost memory or time: one cell given combining marks without end, or more distinct characters without a picture than anyone uses. A cluster is cut to 16 characters when the snapshot is taken, and what the fonts and the glyph cache remember about characters without a picture has a fixed limit (Task 1, `a_cell_with_endless_combining_marks_gives_a_short_cluster`; Task 4, `fallback_answers_are_not_remembered_without_limit`; Task 5, `what_cannot_be_drawn_is_not_remembered_without_limit`).
5. A glyph much larger than its cell (emoji, tall icons from a fallback font, any font at `line_height` below 1) is scaled to fit its cells and never drawn over neighbouring rows (Task 4, `a_glyph_taller_than_the_cell_is_scaled_to_fit`).

---

## File Structure

| File | Responsibility |
|---|---|
| `src/session/snapshot.rs` | `Snapshot`, `Cell`, `CellFlags`, `Underline`, `ScreenCursor`; filling one from the engine |
| `src/session/mod.rs` | `Session::snapshot`, `SessionOptions::cursor`, `replay_snapshot` |
| `src/render/mod.rs` | `Renderer`, `View`; re-exports |
| `src/render/atlas.rs` | where pictures go inside a square texture |
| `src/render/sprite.rs` | box drawing, block elements and Powerline shapes as coverage masks |
| `src/render/font.rs` | CoreText: faces, metrics, fallback, rasterization |
| `src/render/glyphs.rs` | `GlyphSource`, `Glyph`, `Style`, `Upload`, `GlyphCache` |
| `src/render/frame.rs` | `Frame`, `Rect`, `Quad`, `Look`; snapshot to draw lists |
| `src/render/metal.rs`, `src/render/shaders.metal` | device, pipelines, atlas textures, drawing, reading pixels back |
| `src/render/png.rs` | `Image` to PNG file through ImageIO |
| `src/control.rs`, `src/bin/termy-probe.rs` | the `png` command; `start --config`, `start --scale` |
| `tests/render.rs` | whole-renderer tests on replayed output |
| `tests/probe.rs` | `png` through the command line |

---

### Task 1: The screen as a snapshot

**Files:**
- Create: `src/session/snapshot.rs`
- Modify: `src/session/mod.rs` (module, re-exports, `SessionOptions`, `Session::snapshot`, `replay_snapshot`, `engine_config`), `src/bin/termy-probe.rs` and tests that build `SessionOptions` (new field)
- Test: inline `#[cfg(test)]` in `src/session/snapshot.rs`; `tests/session.rs`

**Interfaces:**
- Consumes: `config::{Rgb, CursorStyle}`, `session::palette::Palette` (`get(index)`, `FOREGROUND`, `BACKGROUND`, `CURSOR`), the engine behind `Session::term()`.
- Produces (all re-exported from `session`):
  - `bitflags! pub struct CellFlags: u16 { BOLD, ITALIC, DIM, INVERSE, HIDDEN, STRIKEOUT, WIDE, WIDE_SPACER, SELECTED }`.
  - `pub enum Underline { None, Single, Double, Curly, Dotted, Dashed }` (`Copy + Eq + Debug + Default`).
  - `pub struct Cell { pub c: char, pub fg: Rgb, pub bg: Rgb, pub flags: CellFlags, pub underline: Underline, pub underline_color: Option<Rgb>, pub cluster: u32 }` (`Copy + PartialEq + Debug`). `fg` and `bg` are what the program asked for, before inverse, dim and hidden are applied. `cluster` is 0, or 1 + an index into `Snapshot::clusters`.
  - `pub struct ScreenCursor { pub row: usize, pub col: usize, pub style: CursorStyle, pub blinking: bool }`.
  - `pub const MAX_CLUSTER: usize = 16;`: the most characters one cell's cluster holds.
  - `pub struct Snapshot { pub cols: usize, pub rows: usize, pub cells: Vec<Cell>, pub clusters: Vec<String>, pub cursor: Option<ScreenCursor>, pub foreground: Rgb, pub background: Rgb, pub cursor_color: Option<Rgb> }` with `Default`, `pub fn cell(&self, row: usize, col: usize) -> &Cell` and `pub fn cluster(&self, cell: &Cell) -> Option<&str>` (`None` for 0 and for an index that points nowhere). `cells` is row-major, `rows * cols` long.
  - `SessionOptions { pub cursor: CursorStyle, .. }`: the shape a program gets when it asks for the default one.
  - `Session::snapshot(&self, into: &mut Snapshot)`: fills `into`, reusing its allocations; one short lock. It waits while the reader handles a batch of output; plan 3 adds a variant for the main thread that does not wait.
  - `pub fn replay_snapshot(bytes: &[u8], cols: u16, rows: u16, scrollback: usize, palette: &Palette, cursor: CursorStyle) -> Snapshot`: what the screen holds after `bytes`, without a program. Plan 1's `replay` and this share one set-up, which gives the engine the bytes through the tap as the reader does (`give`): what a session withholds from the engine, a replay withholds too.

Rules the tests pin:
- A color is resolved in this order: a direct RGB value as given; otherwise the entry the program set for that index (OSC 4, 10, 11, 12), if any; otherwise the palette's.
- `foreground` and `background` are the default colors as they are now (after OSC 10/11). `cursor_color` is `Some` only when the program set one (OSC 12).
- The engine's `WIDE_CHAR` becomes `WIDE`, `WIDE_CHAR_SPACER` becomes `WIDE_SPACER`, `LEADING_WIDE_CHAR_SPACER` becomes nothing; a tab becomes a space; a cell with zero-width characters gets a cluster holding the base character followed by them, `MAX_CLUSTER` characters in all at most (a program can add such characters to one cell without end).
- `cursor` is `None` when the program hid it or when scrolling back moved its row off the screen; otherwise its row is the row on screen. The engine's hollow shape maps to `Block`.
- Scrolled back, the cells are what is on screen at that offset.

- [ ] **Step 1: Write the failing tests** (in `src/session/snapshot.rs`; helper `fn shot(bytes: &[u8]) -> Snapshot` = `replay_snapshot(bytes, 20, 5, 100, &Palette::from_config(&Colors::default()), CursorStyle::Block)`)

```rust
#[test]
fn plain_text_lands_in_its_cells() {
    let s = shot(b"hi");
    assert_eq!((s.cols, s.rows, s.cells.len()), (20, 5, 100));
    assert_eq!(s.cell(0, 0).c, 'h');
    assert_eq!(s.cell(0, 1).c, 'i');
    assert_eq!(s.cell(0, 2).c, ' ');
    let colors = Colors::default();
    assert_eq!((s.cell(0, 0).fg, s.cell(0, 0).bg), (colors.foreground, colors.background));
    assert_eq!((s.foreground, s.background, s.cursor_color), (colors.foreground, colors.background, None));
    assert_eq!(s.cell(0, 0).flags, CellFlags::empty());
}

#[test]
fn colors_come_resolved() {
    let s = shot(b"\x1b[31ma\x1b[38;5;196mb\x1b[38;2;1;2;3mc\x1b[0;48;5;232md\x1b[0;91me");
    assert_eq!(s.cell(0, 0).fg, Colors::default().red);
    assert_eq!(s.cell(0, 1).fg, Rgb::new(255, 0, 0));
    assert_eq!(s.cell(0, 2).fg, Rgb::new(1, 2, 3));
    assert_eq!(s.cell(0, 3).bg, Rgb::new(8, 8, 8));
    assert_eq!(s.cell(0, 4).fg, Colors::default().bright_red);
}

#[test]
fn a_program_that_changes_a_color_is_obeyed() {
    let s = shot(b"\x1b]4;1;rgb:00/ff/00\x07\x1b]11;rgb:10/20/30\x07\x1b]12;rgb:aa/bb/cc\x07\x1b[31mx");
    assert_eq!(s.cell(0, 0).fg, Rgb::new(0, 255, 0));
    assert_eq!(s.cell(0, 0).bg, Rgb::new(0x10, 0x20, 0x30));
    assert_eq!(s.background, Rgb::new(0x10, 0x20, 0x30));
    assert_eq!(s.cursor_color, Some(Rgb::new(0xaa, 0xbb, 0xcc)));
}

#[test]
fn attributes_are_carried() {
    let s = shot(b"\x1b[1ma\x1b[0;3mb\x1b[0;2mc\x1b[0;7md\x1b[0;8me\x1b[0;9mf\x1b[0;1;3mg");
    let flags: Vec<CellFlags> = (0..7).map(|col| s.cell(0, col).flags).collect();
    assert_eq!(flags, [CellFlags::BOLD, CellFlags::ITALIC, CellFlags::DIM, CellFlags::INVERSE,
        CellFlags::HIDDEN, CellFlags::STRIKEOUT, CellFlags::BOLD | CellFlags::ITALIC]);
}

#[test]
fn every_kind_of_underline_is_told_apart() {
    let s = shot(b"\x1b[4ma\x1b[0;21mb\x1b[0;4:3mc\x1b[0;4:4md\x1b[0;4:5me\x1b[0mf\x1b[4;58;2;9;8;7mg");
    let kinds: Vec<Underline> = (0..6).map(|col| s.cell(0, col).underline).collect();
    assert_eq!(kinds, [Underline::Single, Underline::Double, Underline::Curly, Underline::Dotted,
        Underline::Dashed, Underline::None]);
    assert_eq!(s.cell(0, 0).underline_color, None);
    assert_eq!(s.cell(0, 6).underline_color, Some(Rgb::new(9, 8, 7)));
}

#[test]
fn a_wide_character_takes_two_cells() {
    let s = shot("中x".as_bytes());
    assert_eq!((s.cell(0, 0).c, s.cell(0, 0).flags), ('中', CellFlags::WIDE));
    assert_eq!(s.cell(0, 1).flags, CellFlags::WIDE_SPACER);
    assert_eq!(s.cell(0, 2).c, 'x');
}

#[test]
fn combining_characters_stay_with_their_base() {
    let s = shot("e\u{301}x".as_bytes());
    assert_eq!(s.cell(0, 0).c, 'e');
    assert_eq!(s.cluster(s.cell(0, 0)), Some("e\u{301}"));
    assert_eq!(s.cluster(s.cell(0, 1)), None);
    let stray = Cell { cluster: 99, ..*s.cell(0, 1) };
    assert_eq!(s.cluster(&stray), None);
}

#[test]
fn a_cell_with_endless_combining_marks_gives_a_short_cluster() {
    let mut bytes = b"e".to_vec();
    for _ in 0..5000 { bytes.extend("\u{301}".bytes()); }
    bytes.push(b'x');
    let s = shot(&bytes);
    let cluster = s.cluster(s.cell(0, 0)).expect("a cluster");
    assert_eq!(cluster.chars().count(), MAX_CLUSTER);
    assert!(cluster.starts_with("e\u{301}\u{301}"));
    assert_eq!(s.cell(0, 1).c, 'x');
}

#[test]
fn a_tab_is_blank_cells() {
    let s = shot(b"a\tb");
    assert_eq!((s.cell(0, 1).c, s.cell(0, 8).c), (' ', 'b'));
}

#[test]
fn the_cursor_is_where_the_program_left_it() {
    let at = |bytes: &[u8]| shot(bytes).cursor;
    assert_eq!(at(b"ab"), Some(ScreenCursor { row: 0, col: 2, style: CursorStyle::Block, blinking: false }));
    assert_eq!(at(b"ab\x1b[?25l"), None);
    assert_eq!(at(b"\x1b[6 q").map(|c| (c.style, c.blinking)), Some((CursorStyle::Beam, false)));
    assert_eq!(at(b"\x1b[5 q").map(|c| (c.style, c.blinking)), Some((CursorStyle::Beam, true)));
    assert_eq!(at(b"\x1b[4 q").map(|c| c.style), Some(CursorStyle::Underline));
    assert_eq!(at(b"\r\n\r\nx").map(|c| (c.row, c.col)), Some((2, 1)));
}

#[test]
fn the_default_cursor_shape_is_the_configured_one() {
    let palette = Palette::from_config(&Colors::default());
    let s = replay_snapshot(b"\x1b[6 q\x1b[0 q", 20, 5, 100, &palette, CursorStyle::Underline);
    assert_eq!(s.cursor.map(|c| c.style), Some(CursorStyle::Underline));
}
```

Two more tests need the engine, so they live in `tests/session.rs` and reach it through `Session::term()`, each with a real child (`printf` of numbered lines, then `sleep 5`):
- `scrolled_back_the_snapshot_shows_history_and_no_cursor`: 30 lines into 10 rows, `scroll_display(Scroll::Delta(5))`; row 0 holds the line that is five above the first visible one before scrolling, and `cursor` is `None`.
- `selected_cells_are_marked`: a `Selection` from column 2 to column 5 of row 0; exactly those cells carry `SELECTED`.
- `the_snapshot_shows_what_the_program_printed`: `printf '\033[31mred'`; cells 0..3 spell `red` with the palette's red; taking a second snapshot into the same value gives an equal one.

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test --all-features snapshot 2>&1 | tail -20`
Expected: does not compile: `cannot find function replay_snapshot`, `Snapshot` unknown.

- [ ] **Step 3: Implement** `src/session/snapshot.rs` and the `session` changes. `engine_config` takes the cursor style and sets `default_cursor_style` (not blinking). `Session::snapshot` locks once, reads `renderable_content()`, and marks `SELECTED` with `SelectionRange::contains`.

- [ ] **Step 4: Run the tests**

Run: `cargo test --all-features snapshot 2>&1 | tail -5` and the three session tests by name.
Expected: all pass.

- [ ] **Step 5: Whole suite, then commit**

Run the completion command from plan 1 (fmt, clippy, all tests). Expected: `0 failed`.

```bash
git add -A && git commit -m "Add the screen snapshot the renderer draws from"
```

---

### Task 2: Atlas packing

**Files:**
- Create: `src/render/mod.rs` (`pub mod atlas;`), `src/render/atlas.rs`; Modify: `src/lib.rs` (`pub mod render;`)
- Test: inline in `src/render/atlas.rs`

**Interfaces:**
- Produces: `pub struct Atlas`; `Atlas::new(size: u32) -> Atlas` (a square of `size` pixels); `pub fn size(&self) -> u32`; `pub fn place(&mut self, width: u32, height: u32) -> Option<(u32, u32)>` (the top-left corner of a free rectangle, or `None` when it does not fit); `pub fn clear(&mut self)`.

Packing is by shelves: rectangles go left to right on the current shelf; the current shelf grows to its tallest rectangle; a rectangle that does not fit in the remaining width opens a new shelf below. No gaps are left between rectangles (the shader reads exact texels).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn rectangles_go_left_to_right_then_onto_a_new_shelf() {
    let mut atlas = Atlas::new(20);
    assert_eq!(atlas.place(9, 18), Some((0, 0)));
    assert_eq!(atlas.place(9, 10), Some((9, 0)));
    assert_eq!(atlas.place(9, 2), Some((0, 18)));   // 2 px left on the first shelf: not enough
    assert_eq!(atlas.place(11, 2), Some((9, 18)));
    assert_eq!(atlas.place(1, 1), None);             // the second shelf is 2 high and full; no room below
}

#[test]
fn nothing_overlaps_and_nothing_sticks_out() {
    let mut atlas = Atlas::new(64);
    let mut placed: Vec<(u32, u32, u32, u32)> = Vec::new();
    let mut seed = 7u32;
    for _ in 0..400 {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let (w, h) = (1 + (seed >> 16) % 12, 1 + (seed >> 8) % 12);
        if let Some((x, y)) = atlas.place(w, h) {
            assert!(x + w <= 64 && y + h <= 64);
            for &(ox, oy, ow, oh) in &placed {
                assert!(x + w <= ox || ox + ow <= x || y + h <= oy || oy + oh <= y);
            }
            placed.push((x, y, w, h));
        }
    }
    assert!(placed.len() > 50);
}

#[test]
fn what_cannot_fit_is_refused_and_takes_no_room() {
    let mut atlas = Atlas::new(16);
    assert_eq!(atlas.place(17, 1), None);
    assert_eq!(atlas.place(1, 17), None);
    assert_eq!(atlas.place(16, 16), Some((0, 0)));
    assert_eq!(atlas.place(1, 1), None);
}

#[test]
fn an_empty_rectangle_needs_no_room() {
    let mut atlas = Atlas::new(4);
    assert_eq!(atlas.place(4, 4), Some((0, 0)));
    assert!(atlas.place(0, 0).is_some());
    assert!(atlas.place(0, 3).is_some());
}

#[test]
fn a_cleared_atlas_is_empty_again() {
    let mut atlas = Atlas::new(8);
    assert_eq!(atlas.place(8, 8), Some((0, 0)));
    atlas.clear();
    assert_eq!(atlas.size(), 8);
    assert_eq!(atlas.place(8, 8), Some((0, 0)));
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::atlas 2>&1 | tail -5`. Expected: does not compile (`Atlas` unknown).
- [ ] **Step 3: Implement `Atlas`.**
- [ ] **Step 4: Run the tests.** Expected: 5 passed.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Add the atlas packer"`.

---

### Task 3: Shapes Termy draws itself

**Files:**
- Create: `src/render/sprite.rs`; Modify: `src/render/mod.rs`
- Test: inline in `src/render/sprite.rs`

**Interfaces:**
- Produces:
  - `pub fn draws(c: char) -> bool`: true for box drawing U+2500–U+257F, block elements U+2580–U+259F and the Powerline shapes U+E0B0–U+E0B3.
  - `pub fn sprite(c: char, width: u32, height: u32, stroke: u32) -> Option<Vec<u8>>`: the coverage of `c` in a cell of `width` x `height` pixels, one byte per pixel, rows from the top. `None` exactly when `draws(c)` is false. A zero `width` or `height` gives an empty mask.

Geometry, which the tests pin:
- A light line is `stroke` pixels thick (at least 1, at most the cell), a heavy line `2 * stroke` (at most the cell). A line through the middle starts at `(size - thickness) / 2` (integer division) across its direction: the same number for every character, so neighbours meet.
- Arms run from the edge of the cell to the centre and overlap there. Double lines are two light lines with a gap of `stroke` between them, turning corners without crossing.
- Rounded corners (U+256D–U+2570) are quarter circles that end at the middle of the two edges they join, anti-aliased.
- Dashes (U+2504–U+250B, U+254C–U+254F) split the line into 2, 3 or 4 dashes with gaps of `max(1, stroke)`; each dash pattern starts with a dash at the edge where the character starts and ends with a gap, so a row of them is evenly dashed.
- Diagonals (U+2571–U+2573) run corner to corner, anti-aliased.
- Block elements are cut at eighths: `edge(n, size) = (n * size + 4) / 8`. Left blocks fill columns `0..edge(n, width)`, lower blocks rows `height - edge(n, height)..height`; U+2580 fills rows `0..edge(4, height)`; U+2590 fills columns `edge(4, width)..width`; U+2594 the top eighth; U+2595 the right eighth. Quadrants (U+2596–U+259F) use `edge(4, ..)` in both directions. Shades are flat: U+2591 = 64, U+2592 = 128, U+2593 = 191 everywhere.
- U+E0B0 is a filled triangle from the whole left edge to a point at the middle of the right edge, anti-aliased; U+E0B2 is its mirror image. U+E0B1 and U+E0B3 are the same outlines as lines of `stroke` thickness.

- [ ] **Step 1: Write the failing tests** (helpers: `fn at(mask: &[u8], width: u32, x: u32, y: u32) -> u8`; `fn draw(c: char) -> Vec<u8>` = `sprite(c, 9, 18, 1).unwrap()`)

```rust
#[test]
fn a_light_horizontal_line_is_one_row_at_mid_height() {
    let mask = draw('─');
    for y in 0..18 { for x in 0..9 { assert_eq!(at(&mask, 9, x, y), if y == 8 { 255 } else { 0 }, "{x},{y}"); } }
}

#[test]
fn a_light_vertical_line_is_one_column_in_the_middle() {
    let mask = draw('│');
    for y in 0..18 { for x in 0..9 { assert_eq!(at(&mask, 9, x, y), if x == 4 { 255 } else { 0 }, "{x},{y}"); } }
}

#[test]
fn heavy_lines_are_twice_as_thick() {
    let mask = draw('━');
    let rows: Vec<u32> = (0..18).filter(|&y| at(&mask, 9, 0, y) == 255).collect();
    assert_eq!(rows, [8, 9]);
}

#[test]
fn corners_and_junctions_reach_exactly_the_edges_they_join() {
    // (character, touches top, right, bottom, left)
    let cases = [('┌', false, true, true, false), ('┐', false, false, true, true), ('└', true, true, false, false),
        ('┘', true, false, false, true), ('├', true, true, true, false), ('┤', true, false, true, true),
        ('┬', false, true, true, true), ('┴', true, true, false, true), ('┼', true, true, true, true),
        ('╴', false, false, false, true), ('╵', true, false, false, false), ('╶', false, true, false, false),
        ('╷', false, false, true, false), ('╭', false, true, true, false), ('╮', false, false, true, true),
        ('╯', true, false, false, true), ('╰', true, true, false, false), ('╔', false, true, true, false),
        ('╬', true, true, true, true), ('┏', false, true, true, false), ('╋', true, true, true, true)];
    for (c, top, right, bottom, left) in cases {
        let mask = draw(c);
        let any = |points: &mut dyn Iterator<Item = (u32, u32)>| points.any(|(x, y)| at(&mask, 9, x, y) > 0);
        assert_eq!(any(&mut (0..9).map(|x| (x, 0))), top, "{c} top");
        assert_eq!(any(&mut (0..18).map(|y| (8, y))), right, "{c} right");
        assert_eq!(any(&mut (0..9).map(|x| (x, 17))), bottom, "{c} bottom");
        assert_eq!(any(&mut (0..18).map(|y| (0, y))), left, "{c} left");
    }
}

#[test]
fn lines_of_neighbouring_cells_meet() {
    // What leaves a cell on the right enters the next one on the left at the same rows.
    for (left, right) in [('─', '┐'), ('┌', '─'), ('├', '┼'), ('━', '┓'), ('═', '╗'), ('╭', '─'), ('─', '╮'), ('╶', '╴')] {
        let (a, b) = (draw(left), draw(right));
        for y in 0..18 { assert_eq!(at(&a, 9, 8, y) > 127, at(&b, 9, 0, y) > 127, "{left}{right} row {y}"); }
    }
    for (upper, lower) in [('│', '┘'), ('┌', '│'), ('┬', '┼'), ('┃', '┛'), ('║', '╝'), ('╭', '│'), ('│', '╯'), ('╷', '╵')] {
        let (a, b) = (draw(upper), draw(lower));
        for x in 0..9 { assert_eq!(at(&a, 9, x, 17) > 127, at(&b, 9, x, 0) > 127, "{upper}/{lower} column {x}"); }
    }
}

#[test]
fn a_double_line_is_two_lines_with_a_gap() {
    let mask = draw('═');
    let rows: Vec<u32> = (0..18).filter(|&y| at(&mask, 9, 4, y) == 255).collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1] - rows[0], 2);
}

#[test]
fn a_rounded_corner_is_smooth_and_leaves_its_outer_corner_empty() {
    let mask = draw('╭');
    assert_eq!(at(&mask, 9, 0, 0), 0);
    assert_eq!(at(&mask, 9, 4, 8), 0, "the square corner point is cut off");
    assert!(mask.iter().any(|&v| v > 0 && v < 255), "anti-aliased");
}

#[test]
fn dashed_lines_have_gaps_and_tile_evenly() {
    for (c, dashes) in [('╌', 2), ('┄', 3), ('┈', 4)] {
        let mask = draw(c);
        let row: Vec<bool> = (0..9).map(|x| at(&mask, 9, x, 8) == 255).collect();
        let starts = (0..9).filter(|&x| row[x] && (x == 0 || !row[x - 1])).count();
        assert_eq!(starts, dashes, "{c}");
        assert!(row[0] && !row[8], "{c} starts with a dash and ends with a gap");
    }
}

#[test]
fn halves_and_quadrants_are_cut_at_the_same_place() {
    let (upper, lower, left, right, full) = (draw('▀'), draw('▄'), draw('▌'), draw('▐'), draw('█'));
    assert!(full.iter().all(|&v| v == 255));
    for i in 0..9 * 18 {
        assert_eq!(upper[i] as u32 + lower[i] as u32, 255);
        assert_eq!(left[i] as u32 + right[i] as u32, 255);
    }
    assert_eq!((0..18).filter(|&y| at(&upper, 9, 0, y) == 255).count(), 9);
    assert_eq!((0..9).filter(|&x| at(&left, 9, x, 0) == 255).count(), 5);
    let (three, one) = (draw('▛'), draw('▗'));
    for i in 0..9 * 18 { assert_eq!(three[i] as u32 + one[i] as u32, 255); }
}

#[test]
fn eighths_grow_from_the_bottom_and_from_the_left() {
    let heights: Vec<usize> = "▁▂▃▄▅▆▇█".chars()
        .map(|c| { let mask = draw(c); (0..18).filter(|&y| at(&mask, 9, 0, y) == 255).count() }).collect();
    assert_eq!(heights, [2, 5, 7, 9, 11, 14, 16, 18]);
    let mask = draw('▁');
    assert_eq!((at(&mask, 9, 0, 15), at(&mask, 9, 0, 16), at(&mask, 9, 0, 17)), (0, 255, 255));
    let widths: Vec<usize> = "▏▎▍▌▋▊▉█".chars()
        .map(|c| { let mask = draw(c); (0..9).filter(|&x| at(&mask, 9, x, 0) == 255).count() }).collect();
    assert_eq!(widths, [1, 2, 3, 5, 6, 7, 8, 9]);
}

#[test]
fn shades_are_flat() {
    for (c, value) in [('░', 64), ('▒', 128), ('▓', 191)] { assert!(draw(c).iter().all(|&v| v == value), "{c}"); }
}

#[test]
fn powerline_arrows_fill_from_the_flat_side_to_a_point() {
    let mask = draw('\u{e0b0}');
    assert!((0..18).all(|y| at(&mask, 9, 0, y) > 0));
    assert_eq!((at(&mask, 9, 8, 0), at(&mask, 9, 8, 17)), (0, 0));
    assert!(at(&mask, 9, 7, 8) > 0 || at(&mask, 9, 7, 9) > 0);
    let mirrored = draw('\u{e0b2}');
    for y in 0..18 { for x in 0..9 { assert_eq!(at(&mask, 9, x, y), at(&mirrored, 9, 8 - x, y)); } }
    for y in 0..9 { for x in 0..9 { assert_eq!(at(&mask, 9, x, y), at(&mask, 9, x, 17 - y)); } }
    assert!(draw('\u{e0b1}').iter().map(|&v| v as u32).sum::<u32>() < mask.iter().map(|&v| v as u32).sum::<u32>() / 2);
}

#[test]
fn every_shape_can_be_drawn_at_any_size() {
    let all = ('\u{2500}'..='\u{259f}').chain('\u{e0b0}'..='\u{e0b3}');
    for c in all {
        assert!(draws(c), "{c:?}");
        for (w, h, stroke) in [(0, 0, 1), (1, 1, 1), (1, 1, 5), (2, 3, 1), (7, 15, 1), (9, 18, 1), (10, 20, 2), (18, 36, 2), (30, 61, 4)] {
            assert_eq!(sprite(c, w, h, stroke).map(|mask| mask.len()), Some((w * h) as usize), "{c:?} at {w}x{h}");
        }
    }
    for c in ['a', ' ', '\u{24ff}', '\u{25a0}', '\u{e0b4}', '\u{e0af}'] {
        assert!(!draws(c));
        assert_eq!(sprite(c, 9, 18, 1), None);
    }
}

#[test]
fn no_shape_but_the_blanks_is_empty() {
    // Every character in the ranges draws something at a normal size.
    for c in ('\u{2500}'..='\u{259f}').chain('\u{e0b0}'..='\u{e0b3}') {
        assert!(sprite(c, 9, 18, 1).unwrap().iter().any(|&v| v > 0), "{c:?} is empty");
    }
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::sprite 2>&1 | tail -5`. Expected: does not compile (`sprite` unknown).
- [ ] **Step 3: Implement `draws` and `sprite`.** Box characters come from a table of four arms (up, right, down, left), each none, light, heavy or double, plus the special families (dashes, rounded corners, diagonals); blocks and Powerline shapes from the rules above.
- [ ] **Step 4: Run the tests.** Expected: 14 passed.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Draw box, block and Powerline characters without a font"`.

---

### Task 4: Fonts

**Files:**
- Create: `src/render/font.rs`; Modify: `src/render/mod.rs`, `Cargo.toml` (`core-text = "21"`, `core-graphics = "0.24"`, `core-foundation = "0.10"`, `foreign-types = "0.5"`)
- Test: inline in `src/render/font.rs`

**Interfaces:**
- Consumes: `config::FontConfig { family, style, size, line_height, fallback, thicken }`.
- Produces:
  - `pub struct Metrics { pub cell_width: u32, pub cell_height: u32, pub baseline: u32, pub underline_position: u32, pub underline_thickness: u32, pub strikeout_position: u32, pub stroke: u32 }` (`Copy + PartialEq + Debug`). `baseline` counts pixels from the bottom of the cell up to the baseline; the two positions count from the top of the cell down to the top of the line.
  - `pub struct Bitmap { pub width: u32, pub height: u32, pub left: i32, pub top: i32, pub color: bool, pub data: Vec<u8> }`: a mask of one byte per pixel, or with `color` four bytes per pixel as premultiplied BGRA; rows from the top. `left` and `top` place its top-left corner relative to the top-left corner of the character's first cell.
  - `pub struct Fonts`; `Fonts::load(config: &FontConfig, scale: f32) -> (Fonts, Option<String>)`: the second value is a sentence for the user when the family was not found (Menlo Regular is used instead) or the family has no such style (its regular style is used); `pub fn metrics(&self) -> Metrics`; `pub fn has(&mut self, c: char) -> bool` (the configured font itself has the character); `pub fn rasterize(&mut self, text: &str, bold: bool, italic: bool, cells: u32, room: u32) -> Option<Bitmap>` (`text` is one character, possibly followed by characters that combine with it; `cells` is how many cells the character occupies, 1 or 2; `room` is how many cells its picture may cover, `cells` or one more when the next cell is free; `None` when there is nothing to draw).

Rules the tests pin:
- With the font's advance of `0`, ascent, descent and leading at `size * scale`: `cell_width = ceil(advance)`, natural height `= ascent + descent + leading`, `cell_height = max(1, ceil(natural * line_height))`, `baseline = round((cell_height - natural) / 2 + descent)`, clamped to the cell. `underline_thickness = max(1, round(font's))`; `underline_position = (cell_height - baseline) + max(1, round(-font's position - font's thickness / 2))`, lowered no further than `cell_height - underline_thickness`; `strikeout_position = (cell_height - baseline) - round(x-height / 2)`; `stroke = max(1, round(cell_width / 8))`.
- Bold is the family's bold face; without one the regular face is used. Italic is the family's italic face; without one the regular face is slanted by 12 degrees.
- A single character comes from the first that has it: the configured font, the configured fallbacks in order, then the font CoreText suggests. CoreText suggesting "LastResort" means no font has it. The answer is remembered per character, for 4096 characters at most; one more and that memory starts over.
- Text of several characters is laid out as one line by CoreText, which picks fallbacks itself; "LastResort" again means nothing to draw.
- Text of several characters that CoreText can only draw with "LastResort" is drawn as its first character alone.
- Glyphs of the configured font are drawn at the cell's left edge on the baseline, at their natural size, wherever their ink falls.
- Glyphs from any other font (measured on this machine: an emoji advances 19 px where two cells are 18; a Nerd Font icon advances one cell and its ink reaches up to 1.7 cells to the right) are drawn smaller by one factor until three things hold: the advance fits `cells` cells, the ink fits `room` cells counted from the left edge of the first cell, and the ink is no taller than the cell. The advance is then centred in the `cells` cells, the baseline kept; if the ink still reaches above or below the cell, the picture is moved just inside.
- Whitespace and anything whose picture is empty gives `None`.

- [ ] **Step 1: Write the failing tests** (helpers: `fn menlo() -> Fonts` = Menlo Regular 14 at scale 1 with no fallbacks; `fn installed(family: &str) -> bool` = CoreText finds that family, with a `skipped: <family> is not installed` note on stderr when not; `fn fira() -> Option<Fonts>` = `Config::default().font` when `installed("Fira Code")`; `fn ink(bitmap: &Bitmap) -> u64` = sum of coverage, alpha for color)

```rust
#[test]
fn menlo_14_makes_a_9_by_17_cell() {
    let m = menlo().metrics();
    assert_eq!((m.cell_width, m.cell_height, m.baseline, m.stroke), (9, 17, 4, 1));
    assert_eq!(m.underline_thickness, 1);
    assert_eq!((m.underline_position, m.strikeout_position), (14, 9));
}

#[test]
fn fira_code_light_14_makes_a_9_by_18_cell() {
    let Some(fonts) = fira() else { return };
    let m = fonts.metrics();
    assert_eq!((m.cell_width, m.cell_height, m.baseline), (9, 18, 5));
}

#[test]
fn twice_the_scale_is_twice_the_size() {
    let config = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec![], ..FontConfig::default() };
    let m = Fonts::load(&config, 2.0).0.metrics();
    assert_eq!((m.cell_width, m.cell_height, m.stroke), (17, 33, 2));
}

#[test]
fn line_height_adds_room_above_and_below() {
    let config = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec![], line_height: 1.5, ..FontConfig::default() };
    let m = Fonts::load(&config, 1.0).0.metrics();
    assert_eq!((m.cell_width, m.cell_height, m.baseline), (9, 25, 8));
}

#[test]
fn an_unknown_family_falls_back_with_a_sentence_for_the_user() {
    let config = FontConfig { family: "No Such Font 123".into(), ..FontConfig::default() };
    let (fonts, warning) = Fonts::load(&config, 1.0);
    assert_eq!(fonts.metrics().cell_height, 17, "Menlo's cell");
    let warning = warning.expect("a warning");
    assert!(warning.contains("No Such Font 123") && warning.contains("Menlo"), "{warning}");
    assert!(Fonts::load(&FontConfig { family: "Menlo".into(), style: "Regular".into(), ..FontConfig::default() }, 1.0).1.is_none());
    let (fonts, warning) = Fonts::load(&FontConfig { family: "Menlo".into(), style: "Nonsense".into(), ..FontConfig::default() }, 1.0);
    assert_eq!(fonts.metrics().cell_height, 17);
    let warning = warning.expect("a warning");
    assert!(warning.contains("Nonsense") && warning.contains("Menlo"), "{warning}");
}

#[test]
fn a_letter_is_drawn_inside_its_cell() {
    let mut fonts = menlo();
    let m = fonts.metrics();
    let b = fonts.rasterize("M", false, false, 1, 1).expect("a picture");
    assert!(!b.color);
    assert_eq!(b.data.len() as u32, b.width * b.height);
    assert!(b.left >= 0 && b.top >= 0 && b.left as u32 + b.width <= m.cell_width && b.top as u32 + b.height <= m.cell_height);
    assert!(b.data.iter().any(|&v| v > 200));
    // It stands on the baseline: the lowest inked row is the last one above it.
    assert_eq!(b.top as u32 + b.height, m.cell_height - m.baseline);
}

#[test]
fn blanks_have_no_picture() {
    let mut fonts = menlo();
    for text in [" ", "\u{a0}", "\u{3000}", "\u{200b}"] { assert!(fonts.rasterize(text, false, false, 1, 1).is_none(), "{text:?}"); }
}

#[test]
fn bold_is_heavier_and_italic_leans() {
    let mut fonts = menlo();
    let regular = fonts.rasterize("l", false, false, 1, 1).unwrap();
    let bold = fonts.rasterize("l", true, false, 1, 1).unwrap();
    assert!(ink(&bold) * 10 > ink(&regular) * 12);
    let italic = fonts.rasterize("l", false, true, 1, 1).unwrap();
    assert_ne!((italic.width, &italic.data), (regular.width, &regular.data));
}

#[test]
fn a_font_without_an_italic_is_slanted() {
    let Some(mut fonts) = fira() else { return };
    let upright = fonts.rasterize("|", false, false, 1, 1).unwrap();
    let slanted = fonts.rasterize("|", false, true, 1, 1).unwrap();
    assert!(slanted.width > upright.width, "{} > {}", slanted.width, upright.width);
}

#[test]
fn thicken_makes_strokes_heavier() {
    let base = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec![], ..FontConfig::default() };
    let thin = Fonts::load(&base, 1.0).0.rasterize("e", false, false, 1, 1).unwrap();
    let thick = Fonts::load(&FontConfig { thicken: true, ..base }, 1.0).0.rasterize("e", false, false, 1, 1).unwrap();
    assert!(ink(&thick) > ink(&thin));
}

#[test]
fn a_character_the_font_lacks_comes_from_another() {
    let mut fonts = menlo();
    assert!(fonts.has('a') && !fonts.has('中'));
    let b = fonts.rasterize("中", false, false, 2, 2).expect("a fallback font has it");
    assert!(!b.color && b.width > 9 && b.left >= 2 && b.left as u32 + b.width <= 16, "centred in its two cells: {}+{}", b.left, b.width);
}

#[test]
fn an_emoji_comes_in_color_and_fits_two_cells() {
    let mut fonts = menlo();
    let b = fonts.rasterize("😀", false, false, 2, 2).expect("an emoji");
    assert!(b.color);
    assert_eq!(b.data.len() as u32, b.width * b.height * 4);
    assert!(b.left >= 0 && b.left as u32 + b.width <= 18 && b.top >= 0 && b.top as u32 + b.height <= 17);
    assert!(b.width >= 14, "nearly as wide as its two cells: {}", b.width);
    let one = fonts.rasterize("😀", false, false, 1, 1).expect("an emoji");
    assert!(one.left >= 0 && one.left as u32 + one.width <= 9, "squeezed into one cell when that is all there is");
    // "Warning sign" is a narrow character that turns into an emoji with its variation selector.
    let spare = fonts.rasterize("\u{26a0}\u{fe0f}", false, false, 1, 2).expect("an emoji");
    assert!(spare.color && spare.left as u32 + spare.width > 9 && spare.left as u32 + spare.width <= 18, "it uses the free cell");
}

#[test]
fn the_configured_fallback_is_asked_before_the_system() {
    if !installed("FiraCode Nerd Font") { return; }   // the helper prints the note
    let config = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec!["No Such Font 123".into(), "FiraCode Nerd Font".into()], ..FontConfig::default() };
    let (mut with, warning) = Fonts::load(&config, 1.0);
    assert!(warning.is_none(), "a fallback that is not installed is passed over in silence");
    assert!(with.rasterize("\u{f115}", false, false, 1, 1).is_some());
    assert!(menlo().rasterize("\u{f115}", false, false, 1, 1).is_none(), "without it no font has the icon");
}

#[test]
fn an_icon_wider_than_its_cell_uses_the_free_cell_or_shrinks() {
    if !installed("FiraCode Nerd Font") { return; }
    let config = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec!["FiraCode Nerd Font".into()], ..FontConfig::default() };
    let mut fonts = Fonts::load(&config, 1.0).0;
    let free = fonts.rasterize("\u{f115}", false, false, 1, 2).unwrap();
    assert!(free.left >= 0 && free.left as u32 + free.width > 9 && free.left as u32 + free.width <= 18, "{}+{}", free.left, free.width);
    let tight = fonts.rasterize("\u{f115}", false, false, 1, 1).unwrap();
    assert!(tight.left >= 0 && tight.left as u32 + tight.width <= 9, "{}+{}", tight.left, tight.width);
    assert!(tight.height < free.height, "drawn smaller, not cut off");
}

#[test]
fn a_character_no_font_has_is_left_blank() {
    let mut fonts = menlo();
    for text in ["\u{378}", "\u{10fffd}", "\u{ffff}", "\u{e000}"] {
        assert!(fonts.rasterize(text, false, false, 1, 1).is_none(), "{text:?}");
        assert!(fonts.rasterize(text, true, true, 2, 2).is_none(), "{text:?}");
    }
    // With a character that can be drawn, the one that cannot is left out.
    let alone = fonts.rasterize("a", false, false, 1, 1).unwrap();
    let with = fonts.rasterize("a\u{378}", false, false, 1, 1).unwrap();
    assert_eq!((with.width, with.height, with.data), (alone.width, alone.height, alone.data));
}

#[test]
fn fallback_answers_are_not_remembered_without_limit() {
    // `remembered()` is a private helper for this test: how many characters have their fallback remembered.
    let mut fonts = menlo();
    for c in '\u{e000}'..='\u{f8ff}' { let _ = fonts.rasterize(c.encode_utf8(&mut [0; 4]), false, false, 1, 1); }
    assert!(fonts.remembered() > 0 && fonts.remembered() <= 4096, "{}", fonts.remembered());
    assert!(fonts.rasterize("中", false, false, 2, 2).is_some(), "and it still finds fonts");
}

#[test]
fn combining_marks_are_drawn_with_their_base() {
    let mut fonts = menlo();
    let plain = fonts.rasterize("e", false, false, 1, 1).unwrap();
    let accented = fonts.rasterize("e\u{301}", false, false, 1, 1).unwrap();
    assert!(accented.top < plain.top, "the accent sits above the letter");
    let composed = fonts.rasterize("é", false, false, 1, 1).unwrap();
    assert_eq!((accented.top, accented.height, accented.data), (composed.top, composed.height, composed.data));
}

#[test]
fn a_glyph_taller_than_the_cell_is_scaled_to_fit() {
    let config = FontConfig { family: "Menlo".into(), style: "Regular".into(), fallback: vec![], line_height: 0.5, ..FontConfig::default() };
    let mut fonts = Fonts::load(&config, 1.0).0;
    let m = fonts.metrics();
    for (text, cells) in [("😀", 2), ("中", 2), ("\u{23fa}", 1)] {
        let b = fonts.rasterize(text, false, false, cells, cells).expect(text);
        assert!(b.top >= 0 && b.top as u32 + b.height <= m.cell_height, "{text}: rows {}..{}", b.top, b.top as u32 + b.height);
        assert!(b.left >= 0 && b.left as u32 + b.width <= m.cell_width * cells, "{text}");
    }
}

#[test]
fn the_same_question_gets_the_same_answer() {
    let mut fonts = menlo();
    let first = fonts.rasterize("g", false, false, 1, 1).unwrap();
    let again = fonts.rasterize("g", false, false, 1, 1).unwrap();
    assert_eq!((first.width, first.height, first.left, first.top, first.data), (again.width, again.height, again.left, again.top, again.data));
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::font 2>&1 | tail -5`. Expected: does not compile (`Fonts` unknown).
- [ ] **Step 3: Implement `Fonts`.** Faces by descriptor (family name + style name), checking that the family of what CoreText returned is the family asked for. Masks are drawn into an alpha-only bitmap context (`kCGImageAlphaOnly` is 7; the crate does not export it), color glyphs into a premultiplied BGRA one; sub-pixel positioning and quantization off; smoothing as `thicken` says. `CTFontCreateForString` is declared in an `extern` block of this file (the crate leaves it out). Bitmaps are trimmed to their inked rows and columns.
- [ ] **Step 4: Run the tests.** Expected: all pass (two may print `skipped` on a machine without the Fira fonts; on this machine none is skipped).
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Load fonts and rasterize glyphs with CoreText"` with a note naming the four new dependencies and why (CoreText and CoreGraphics bindings).

---

### Task 5: The glyph cache

**Files:**
- Create: `src/render/glyphs.rs`; Modify: `src/render/mod.rs`
- Test: inline in `src/render/glyphs.rs`

**Interfaces:**
- Consumes: `Atlas` (Task 2), `sprite::{draws, sprite}` (Task 3), `Fonts`, `Bitmap`, `Metrics` (Task 4).
- Produces:
  - `pub struct Style { pub bold: bool, pub italic: bool }` (`Copy + Eq + Hash + Default + Debug`).
  - `pub struct Glyph { pub x: u16, pub y: u16, pub width: u16, pub height: u16, pub left: i16, pub top: i16, pub color: bool }` (`Copy + PartialEq + Debug`): where the picture is in its atlas and where it goes relative to the cell.
  - `pub trait GlyphSource { fn glyph(&mut self, c: char, cluster: Option<&str>, style: Style, cells: u8, room: u8) -> Option<Glyph>; }` (`cells` and `room` as in `Fonts::rasterize`)
  - `pub struct Upload { pub color: bool, pub x: u32, pub y: u32, pub width: u32, pub height: u32, pub data: Vec<u8> }`.
  - `pub struct GlyphCache`; `GlyphCache::new(fonts: Fonts) -> GlyphCache` (the mask atlas starts 1024 pixels square, the color atlas 512; each doubles when it is full, up to 4096); `GlyphCache::with_atlas_sizes(fonts: Fonts, first: u32, largest: u32) -> GlyphCache` (both atlases start at `first` and stop growing at `largest`); `pub const MAX_BLANKS: usize = 16_384;`; `pub fn metrics(&self) -> Metrics`; `pub fn atlas_sizes(&self) -> (u32, u32)` (mask atlas, color atlas); `pub fn begin_frame(&mut self)`; `pub fn started_over(&self) -> bool`; `pub fn take_uploads(&mut self) -> Vec<Upload>`; `impl GlyphSource for GlyphCache`.

Rules the tests pin:
- A character `sprite::draws` is drawn by `sprite` at the cell size with the metrics' stroke, in every style, and placed at `left = 0, top = 0`.
- Everything else comes from `Fonts::rasterize`. `cells` and `room` are part of the key only for characters the configured font lacks and for clusters.
- "Nothing to draw" is remembered too, for `MAX_BLANKS` characters and clusters at most; one more and those answers are forgotten. They hold no picture, so nothing that was handed out changes.
- When a picture does not fit its atlas: if that atlas is smaller than `largest`, it doubles in size. Either way both atlases are emptied, every remembered glyph is forgotten, pending uploads are dropped, and `started_over()` is true until the next `begin_frame()`: positions handed out earlier in this frame are no longer valid. A second overflow within one frame starts over nothing: the glyph is simply `None` for this frame. A picture larger than `largest` is always `None`.

- [ ] **Step 1: Write the failing tests** (helpers: `fn cache() -> GlyphCache` over Menlo 14; `struct Texture { sizes: (u32, u32), masks: Vec<u8>, colors: Vec<u8> }` with `fn apply(&mut self, cache: &mut GlyphCache)` that resizes each atlas to `cache.atlas_sizes()` when its size changed and copies every taken upload in; `fn cut(&self, glyph: Glyph) -> Vec<u8>`)

```rust
#[test]
fn the_same_glyph_is_drawn_once() {
    let mut cache = cache();
    let first = cache.glyph('a', None, Style::default(), 1, 1).expect("a glyph");
    assert_eq!(cache.glyph('a', None, Style::default(), 1, 1), Some(first));
    assert_eq!(cache.take_uploads().len(), 1);
    assert!(cache.take_uploads().is_empty());
}

#[test]
fn each_style_has_its_own_picture() {
    let mut cache = cache();
    let regular = cache.glyph('a', None, Style::default(), 1, 1).unwrap();
    let bold = cache.glyph('a', None, Style { bold: true, italic: false }, 1, 1).unwrap();
    assert_ne!((regular.x, regular.y), (bold.x, bold.y));
}

#[test]
fn the_atlas_holds_what_the_font_drew() {
    let mut cache = cache();
    let glyph = cache.glyph('g', None, Style::default(), 1, 1).unwrap();
    let mut texture = Texture::default();
    texture.apply(&mut cache);
    let drawn = menlo().rasterize("g", false, false, 1, 1).unwrap();
    assert_eq!((glyph.width as u32, glyph.height as u32, glyph.left as i32, glyph.top as i32), (drawn.width, drawn.height, drawn.left, drawn.top));
    assert_eq!(texture.cut(glyph), drawn.data);
}

#[test]
fn box_characters_come_from_sprites() {
    let mut cache = cache();
    let glyph = cache.glyph('─', None, Style { bold: true, italic: true }, 1, 1).unwrap();
    assert_eq!((glyph.width, glyph.height, glyph.left, glyph.top, glyph.color), (9, 17, 0, 0, false));
    let mut texture = Texture::default();
    texture.apply(&mut cache);
    assert_eq!(texture.cut(glyph), sprite::sprite('─', 9, 17, 1).unwrap());
    assert_eq!(cache.glyph('─', None, Style::default(), 1, 2), Some(glyph), "one picture for every style and room");
}

#[test]
fn blanks_have_no_glyph() {
    let mut cache = cache();
    assert_eq!(cache.glyph(' ', None, Style::default(), 1, 1), None);
    assert_eq!(cache.glyph('\u{378}', None, Style::default(), 1, 1), None);
    assert!(cache.take_uploads().is_empty());
}

#[test]
fn room_only_matters_for_characters_the_font_lacks() {
    let mut cache = cache();
    assert_eq!(cache.glyph('a', None, Style::default(), 1, 1), cache.glyph('a', None, Style::default(), 1, 2));
    let narrow = cache.glyph('😀', None, Style::default(), 1, 1).unwrap();
    let roomy = cache.glyph('😀', None, Style::default(), 1, 2).unwrap();
    let wide = cache.glyph('😀', None, Style::default(), 2, 2).unwrap();
    assert!(narrow.width < roomy.width && narrow.width < wide.width);
    assert!(narrow.color && roomy.color && wide.color);
    assert_eq!(cache.take_uploads().len(), 4, "the letter once, the emoji three times");
}

#[test]
fn a_cluster_is_its_own_glyph() {
    let mut cache = cache();
    let plain = cache.glyph('e', None, Style::default(), 1, 1).unwrap();
    let accented = cache.glyph('e', Some("e\u{301}"), Style::default(), 1, 1).unwrap();
    assert!(accented.top < plain.top);
    assert_eq!(cache.glyph('e', Some("e\u{301}"), Style::default(), 1, 1), Some(accented));
}

#[test]
fn color_pictures_go_to_the_color_atlas() {
    let mut cache = cache();
    let glyph = cache.glyph('😀', None, Style::default(), 2, 2).unwrap();
    let uploads = cache.take_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].color);
    assert_eq!(uploads[0].data.len() as u32, uploads[0].width * uploads[0].height * 4);
    assert_eq!((uploads[0].x, uploads[0].y), (glyph.x as u32, glyph.y as u32));
}

#[test]
fn more_glyphs_than_the_atlas_holds_are_still_drawn_right() {
    let mut cache = GlyphCache::with_atlas_sizes(menlo(), 32, 64);
    let mut texture = Texture::default();
    let letters: Vec<char> = ('!'..='~').collect();
    let mut started_over = 0;
    // Frame after frame of different text, as scrolling through a file would give.
    for frame in 0..12 {
        let wanted: Vec<char> = letters.iter().copied().skip(frame * 7).take(12).collect();
        let mut glyphs;
        loop {
            cache.begin_frame();
            glyphs = wanted.iter().map(|&c| (c, cache.glyph(c, None, Style::default(), 1, 1))).collect::<Vec<_>>();
            if !cache.started_over() { break; }
            started_over += 1;
        }
        texture.apply(&mut cache);
        for (c, glyph) in glyphs {
            let glyph = glyph.unwrap_or_else(|| panic!("{c:?} was dropped"));
            assert_eq!(texture.cut(glyph), menlo().rasterize(&c.to_string(), false, false, 1, 1).unwrap().data, "{c:?} in frame {frame}");
        }
    }
    assert!(started_over >= 2, "the atlas grew once and was cleared at least once");
    assert_eq!(cache.atlas_sizes(), (64, 32), "only the atlas that was full grew");
}

#[test]
fn what_cannot_be_drawn_is_not_remembered_without_limit() {
    // `blanks()` is a private helper for this test: how many "nothing to draw" answers are remembered.
    let mut cache = cache();
    cache.begin_frame();
    let letter = cache.glyph('a', None, Style::default(), 1, 1).unwrap();
    // 20,480 characters nobody has assigned: no font draws any of them.
    for c in '\u{e1000}'..='\u{e5fff}' { assert_eq!(cache.glyph(c, None, Style::default(), 1, 1), None); }
    assert!(cache.blanks() > 0 && cache.blanks() <= MAX_BLANKS, "{}", cache.blanks());
    assert!(!cache.started_over(), "pictures are not thrown away for it");
    assert_eq!(cache.glyph('a', None, Style::default(), 1, 1), Some(letter));
}

#[test]
fn a_frame_that_cannot_fit_at_all_drops_glyphs_instead_of_looping() {
    let mut cache = GlyphCache::with_atlas_sizes(menlo(), 16, 16);
    cache.begin_frame();
    let first: Vec<bool> = ('a'..='z').map(|c| cache.glyph(c, None, Style::default(), 1, 1).is_some()).collect();
    assert!(cache.started_over());
    cache.begin_frame();
    let second: Vec<bool> = ('a'..='z').map(|c| cache.glyph(c, None, Style::default(), 1, 1).is_some()).collect();
    assert!(second.iter().any(|&some| some) && second.iter().any(|&some| !some));
    let _ = first;
    let mut tiny = GlyphCache::with_atlas_sizes(menlo(), 4, 4);
    tiny.begin_frame();
    assert_eq!(tiny.glyph('M', None, Style::default(), 1, 1), None, "larger than the largest atlas");
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::glyphs 2>&1 | tail -5`. Expected: does not compile (`GlyphCache` unknown).
- [ ] **Step 3: Implement the cache.**
- [ ] **Step 4: Run the tests.** Expected: 11 passed.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Cache glyph pictures in atlases that grow and start over"`.

---

### Task 6: The frame builder

**Files:**
- Create: `src/render/frame.rs`; Modify: `src/render/mod.rs`
- Test: inline in `src/render/frame.rs`

**Interfaces:**
- Consumes: `session::{Snapshot, Cell, CellFlags, Underline, ScreenCursor}` (Task 1), `Metrics` (Task 4), `GlyphSource`, `Glyph`, `Style` (Task 5), `config::{Rgb, CursorStyle}`.
- Produces:
  - `#[repr(C)] pub struct Rect { pub x: i16, pub y: i16, pub width: u16, pub height: u16, pub color: [u8; 4] }` (12 bytes; `Copy + PartialEq + Debug`). `color` is red, green, blue, alpha.
  - `#[repr(C)] pub struct Quad { pub x: i16, pub y: i16, pub width: u16, pub height: u16, pub u: u16, pub v: u16, pub color: [u8; 4], pub kind: u32 }` (20 bytes); `pub const MASK: u32 = 0; pub const COLOR: u32 = 1;`.
  - `pub struct Frame { pub width: u32, pub height: u32, pub background: Rgb, pub under: Vec<Rect>, pub glyphs: Vec<Quad>, pub over: Vec<Rect> }` with `Default`. Drawn in that order: the background, `under`, `glyphs`, `over`.
  - `pub struct Look { pub metrics: Metrics, pub padding: (u32, u32), pub cursor: Rgb, pub cursor_text: Rgb, pub selection: Rgb, pub cursor_shown: bool, pub focused: bool }`.
  - `pub fn frame_size(cols: usize, rows: usize, metrics: &Metrics, padding: (u32, u32)) -> (u32, u32)`: `cols * cell_width + 2 * padding.0` by `rows * cell_height + 2 * padding.1`, each at least 1.
  - `pub fn build(snapshot: &Snapshot, look: &Look, glyphs: &mut dyn GlyphSource, frame: &mut Frame)`: clears and refills `frame`.

Rules the tests pin (cell `(row, col)` has its top-left corner at `x0 = padding.0 + col * cell_width`, `y0 = padding.1 + row * cell_height`):
- Colors: start from the cell's `fg` and `bg`; `INVERSE` swaps them; `SELECTED` then sets the background to `look.selection`; `DIM` then moves the text color one third of the way to that background (`(2 * fg + bg) / 3` per channel, rounded to nearest); `HIDDEN` draws no glyph and no decoration.
- A background different from `snapshot.background` gives a rectangle in `under`; horizontally adjacent cells of one row with the same background color share one rectangle. A `WIDE_SPACER` cell takes the background of the cell to its left.
- A glyph is asked for with the cell's character, its cluster if any, `Style` from `BOLD`/`ITALIC`, `cells` (2 for a `WIDE` cell that has a cell to its right, otherwise 1) and `room` (2 for a narrow cell whose right neighbour exists and is a blank (`' '` without cluster, not a spacer) with the same background; otherwise the same as `cells`). Blank cells without a cluster ask for nothing. The quad goes to `(x0 + glyph.left, y0 + glyph.top)` with the glyph's size and atlas position, the text color with alpha 255, `kind` `COLOR` when the glyph is a color picture.
- Underlines go to `over`, in `underline_color` or else the text color, starting at `y0 + underline_position`, `underline_thickness` high and the cell wide: `Single` one rectangle; `Double` two, the second `2 * underline_thickness` lower, both moved up as needed to stay inside the cell; `Dotted` rectangles `underline_thickness` wide every `2 * underline_thickness`; `Dashed` two dashes per cell of `cell_width / 4` (at least 1) with equal gaps; `Curly` one rectangle per pixel column following a triangle wave of period `cell_width` and height `2 * underline_thickness`, inside the cell. `STRIKEOUT` is one rectangle at `y0 + strikeout_position`, `underline_thickness` high, in the text color.
- The cursor is drawn when `snapshot.cursor` is `Some`, inside the grid, and `look.cursor_shown`. Its color is `snapshot.cursor_color` or else `look.cursor`. It is as wide as its cell (two cells on a `WIDE` cell; on a `WIDE_SPACER` it moves to the character's cell). Focused `Block`: a rectangle in `under` after the backgrounds, and the glyph of that cell in `look.cursor_text`. Unfocused, any style: four rectangles in `over` forming an outline `stroke` thick: the top edge, the bottom edge, then the left and right sides between them. Focused `Beam`: a rectangle in `over` at the left edge, `max(1, (cell_width + 3) / 6)` wide and the cell high. Focused `Underline`: a rectangle in `over` at the bottom of the cell, that same thickness high.
- Positions that do not fit `i16`/`u16` are clamped; a snapshot whose `cells` is shorter than `rows * cols` is drawn as far as it goes.

- [ ] **Step 1: Write the failing tests.** Helpers in the test module: `fn metrics() -> Metrics` = cell 10 x 20, baseline 5, underline_position 17, underline_thickness 1, strikeout_position 10, stroke 1; `fn look() -> Look` = those metrics, padding (4, 2), cursor `Rgb::new(200, 200, 200)`, cursor_text `Rgb::new(1, 1, 1)`, selection `Rgb::new(0, 0, 99)`, shown, focused; `const FG`, `const BG` = `Rgb::new(210, 210, 210)`, `Rgb::new(10, 10, 10)`; `fn screen(cols: usize, rows: usize) -> Snapshot` with every cell `' '` in `FG` on `BG` and no cursor; `fn put(snapshot: &mut Snapshot, row: usize, col: usize, c: char) -> &mut Cell`; `struct Fake { asked: Vec<(char, Option<String>, Style, u8, u8)> }` implementing `GlyphSource` by recording the question and answering `Some(Glyph { x: (c as u32 % 100) as u16, y: 7, width: 8, height: 12, left: 1, top: 3, color: c == '😀' })` for everything but `' '`; `fn built(snapshot: &Snapshot, look: &Look) -> (Frame, Fake)`.

```rust
#[test]
fn an_empty_screen_is_only_background() {
    let (frame, fake) = built(&screen(80, 24), &look());
    assert_eq!((frame.width, frame.height, frame.background), (808, 484, BG));
    assert!(frame.under.is_empty() && frame.glyphs.is_empty() && frame.over.is_empty() && fake.asked.is_empty());
    assert_eq!(frame_size(80, 24, &metrics(), (4, 2)), (808, 484));
}

#[test]
fn text_becomes_glyphs_at_cell_positions() {
    let mut s = screen(80, 24);
    put(&mut s, 1, 2, 'a');
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.glyphs, [Quad { x: 4 + 20 + 1, y: 2 + 20 + 3, width: 8, height: 12, u: 97, v: 7, color: [210, 210, 210, 255], kind: MASK }]);
}

#[test]
fn backgrounds_become_one_rectangle_per_run() {
    let mut s = screen(80, 24);
    for col in 3..6 { put(&mut s, 0, col, 'x').bg = Rgb::new(90, 0, 0); }
    put(&mut s, 0, 6, 'y').bg = Rgb::new(0, 90, 0);
    put(&mut s, 1, 3, 'z').bg = Rgb::new(90, 0, 0);
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.under, [
        Rect { x: 34, y: 2, width: 30, height: 20, color: [90, 0, 0, 255] },
        Rect { x: 64, y: 2, width: 10, height: 20, color: [0, 90, 0, 255] },
        Rect { x: 34, y: 22, width: 10, height: 20, color: [90, 0, 0, 255] },
    ]);
}

#[test]
fn inverse_swaps_the_colors() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').flags = CellFlags::INVERSE;
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.under, [Rect { x: 4, y: 2, width: 10, height: 20, color: [210, 210, 210, 255] }]);
    assert_eq!(frame.glyphs[0].color, [10, 10, 10, 255]);
}

#[test]
fn dim_text_moves_a_third_of_the_way_to_its_background() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').flags = CellFlags::DIM;
    let cell = put(&mut s, 0, 1, 'b');
    cell.flags = CellFlags::DIM;
    cell.bg = Rgb::new(110, 10, 10);
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.glyphs[0].color, [143, 143, 143, 255]);
    assert_eq!(frame.glyphs[1].color, [177, 143, 143, 255]);
}

#[test]
fn hidden_text_is_not_drawn_but_its_background_is() {
    let mut s = screen(80, 24);
    let cell = put(&mut s, 0, 0, 'a');
    cell.flags = CellFlags::HIDDEN | CellFlags::STRIKEOUT;
    cell.underline = Underline::Single;
    cell.bg = Rgb::new(90, 0, 0);
    let (frame, _) = built(&s, &look());
    assert!(frame.glyphs.is_empty() && frame.over.is_empty());
    assert_eq!(frame.under.len(), 1);
}

#[test]
fn bold_and_italic_ask_for_their_own_glyphs() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').flags = CellFlags::BOLD;
    put(&mut s, 0, 1, 'b').flags = CellFlags::ITALIC | CellFlags::BOLD;
    put(&mut s, 0, 2, 'c');
    let (_, fake) = built(&s, &look());
    let styles: Vec<Style> = fake.asked.iter().map(|asked| asked.2).collect();
    assert_eq!(styles, [Style { bold: true, italic: false }, Style { bold: true, italic: true }, Style::default()]);
}

#[test]
fn a_wide_character_gets_two_cells_and_its_spacer_nothing() {
    let mut s = screen(80, 24);
    let cell = put(&mut s, 0, 0, '中');
    cell.flags = CellFlags::WIDE;
    cell.bg = Rgb::new(90, 0, 0);
    put(&mut s, 0, 1, ' ').flags = CellFlags::WIDE_SPACER;
    let (frame, fake) = built(&s, &look());
    assert_eq!(fake.asked, [('中', None, Style::default(), 2, 2)]);
    assert_eq!(frame.glyphs.len(), 1);
    assert_eq!(frame.under, [Rect { x: 4, y: 2, width: 20, height: 20, color: [90, 0, 0, 255] }]);
}

#[test]
fn a_character_followed_by_a_blank_is_offered_its_room() {
    let mut s = screen(4, 1);
    put(&mut s, 0, 0, '\u{f115}');
    put(&mut s, 0, 2, 'a');
    put(&mut s, 0, 3, 'b');
    let (_, fake) = built(&s, &look());
    let rooms: Vec<(u8, u8)> = fake.asked.iter().map(|asked| (asked.3, asked.4)).collect();
    assert_eq!(rooms, [(1, 2), (1, 1), (1, 1)], "a blank follows; a letter follows; the edge follows");
    let mut s = screen(4, 1);
    put(&mut s, 0, 0, 'a');
    put(&mut s, 0, 1, ' ').bg = Rgb::new(90, 0, 0);
    assert_eq!(built(&s, &look()).1.asked[0].4, 1, "a blank of another color is not room");
}

#[test]
fn clusters_are_passed_on() {
    let mut s = screen(80, 24);
    s.clusters.push("e\u{301}".into());
    put(&mut s, 0, 0, 'e').cluster = 1;
    let (_, fake) = built(&s, &look());
    assert_eq!(fake.asked[0].1.as_deref(), Some("e\u{301}"));
}

#[test]
fn color_glyphs_are_marked() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, '😀').flags = CellFlags::WIDE;
    put(&mut s, 0, 1, ' ').flags = CellFlags::WIDE_SPACER;
    assert_eq!(built(&s, &look()).0.glyphs[0].kind, COLOR);
}

#[test]
fn selected_cells_get_the_selection_color() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').flags = CellFlags::SELECTED;
    put(&mut s, 0, 1, ' ').flags = CellFlags::SELECTED;
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.under, [Rect { x: 4, y: 2, width: 20, height: 20, color: [0, 0, 99, 255] }]);
    assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
}

#[test]
fn underlines_and_strikeout_are_thin_rectangles_over_the_text() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').underline = Underline::Single;
    let cell = put(&mut s, 0, 1, 'b');
    cell.underline = Underline::Double;
    cell.underline_color = Some(Rgb::new(9, 8, 7));
    put(&mut s, 0, 2, 'c').flags = CellFlags::STRIKEOUT;
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.over, [
        Rect { x: 4, y: 19, width: 10, height: 1, color: [210, 210, 210, 255] },
        Rect { x: 14, y: 19, width: 10, height: 1, color: [9, 8, 7, 255] },
        Rect { x: 14, y: 21, width: 10, height: 1, color: [9, 8, 7, 255] },
        Rect { x: 24, y: 12, width: 10, height: 1, color: [210, 210, 210, 255] },
    ]);
}

#[test]
fn dotted_dashed_and_curly_underlines_stay_inside_their_cell() {
    for kind in [Underline::Dotted, Underline::Dashed, Underline::Curly] {
        let mut s = screen(80, 24);
        put(&mut s, 2, 5, 'a').underline = kind;
        let (frame, _) = built(&s, &look());
        assert!(frame.over.len() >= 2, "{kind:?}");
        for rect in &frame.over {
            assert!(rect.x >= 54 && rect.x as i32 + rect.width as i32 <= 64, "{kind:?} {rect:?}");
            assert!(rect.y >= 42 + 10 && rect.y as i32 + rect.height as i32 <= 62, "{kind:?} {rect:?}");
        }
        let covered: u32 = frame.over.iter().map(|rect| rect.width as u32).sum();
        assert!(covered <= 10, "{kind:?} covers each column at most once");
        if kind == Underline::Curly {
            let rows: std::collections::BTreeSet<i16> = frame.over.iter().map(|rect| rect.y).collect();
            assert!(rows.len() >= 2, "a wave, not a line");
            assert_eq!(covered, 10);
        } else {
            assert!(covered < 10, "{kind:?} has gaps");
        }
    }
}

#[test]
fn the_block_cursor_covers_its_cell_and_recolors_the_text() {
    let mut s = screen(80, 24);
    put(&mut s, 1, 2, 'a');
    s.cursor = Some(ScreenCursor { row: 1, col: 2, style: CursorStyle::Block, blinking: false });
    let (frame, _) = built(&s, &look());
    assert_eq!(frame.under, [Rect { x: 24, y: 22, width: 10, height: 20, color: [200, 200, 200, 255] }]);
    assert_eq!(frame.glyphs[0].color, [1, 1, 1, 255]);
    assert!(frame.over.is_empty());
    s.cursor_color = Some(Rgb::new(5, 6, 7));
    assert_eq!(built(&s, &look()).0.under[0].color, [5, 6, 7, 255]);
}

#[test]
fn a_cursor_that_is_off_or_outside_draws_nothing() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a');
    s.cursor = Some(ScreenCursor { row: 0, col: 0, style: CursorStyle::Block, blinking: true });
    let (frame, _) = built(&s, &Look { cursor_shown: false, ..look() });
    assert!(frame.under.is_empty() && frame.over.is_empty());
    assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
    for (row, col) in [(24, 0), (0, 80), (usize::MAX, usize::MAX)] {
        s.cursor = Some(ScreenCursor { row, col, style: CursorStyle::Block, blinking: false });
        let (frame, _) = built(&s, &look());
        assert!(frame.under.is_empty() && frame.over.is_empty());
    }
}

#[test]
fn without_focus_the_cursor_is_an_outline() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a');
    for style in [CursorStyle::Block, CursorStyle::Beam, CursorStyle::Underline] {
        s.cursor = Some(ScreenCursor { row: 0, col: 0, style, blinking: false });
        let (frame, _) = built(&s, &Look { focused: false, ..look() });
        assert!(frame.under.is_empty());
        assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
        assert_eq!(frame.over, [
            Rect { x: 4, y: 2, width: 10, height: 1, color: [200, 200, 200, 255] },
            Rect { x: 4, y: 21, width: 10, height: 1, color: [200, 200, 200, 255] },
            Rect { x: 4, y: 3, width: 1, height: 18, color: [200, 200, 200, 255] },
            Rect { x: 13, y: 3, width: 1, height: 18, color: [200, 200, 200, 255] },
        ]);
    }
}

#[test]
fn the_beam_and_underline_cursors_are_thin() {
    let mut s = screen(80, 24);
    s.cursor = Some(ScreenCursor { row: 0, col: 1, style: CursorStyle::Beam, blinking: false });
    assert_eq!(built(&s, &look()).0.over, [Rect { x: 14, y: 2, width: 2, height: 20, color: [200, 200, 200, 255] }]);
    s.cursor = Some(ScreenCursor { row: 0, col: 1, style: CursorStyle::Underline, blinking: false });
    assert_eq!(built(&s, &look()).0.over, [Rect { x: 14, y: 20, width: 10, height: 2, color: [200, 200, 200, 255] }]);
}

#[test]
fn the_cursor_on_a_wide_character_covers_both_cells() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 3, '中').flags = CellFlags::WIDE;
    put(&mut s, 0, 4, ' ').flags = CellFlags::WIDE_SPACER;
    for col in [3, 4] {
        s.cursor = Some(ScreenCursor { row: 0, col, style: CursorStyle::Block, blinking: false });
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under, [Rect { x: 34, y: 2, width: 20, height: 20, color: [200, 200, 200, 255] }], "cursor at column {col}");
        assert_eq!(frame.glyphs[0].color, [1, 1, 1, 255]);
    }
}

#[test]
fn broken_wide_characters_and_clusters_are_harmless() {
    let mut s = screen(3, 2);
    put(&mut s, 0, 2, '中').flags = CellFlags::WIDE;            // no cell to its right
    put(&mut s, 1, 0, ' ').flags = CellFlags::WIDE_SPACER;     // nothing to its left
    put(&mut s, 1, 1, 'e').cluster = 99;                       // points nowhere
    s.cursor = Some(ScreenCursor { row: 1, col: 0, style: CursorStyle::Block, blinking: false });
    let (frame, fake) = built(&s, &look());
    assert_eq!(fake.asked, [('中', None, Style::default(), 1, 1), ('e', None, Style::default(), 1, 2)]);
    assert_eq!(frame.glyphs.len(), 2);
    assert_eq!(frame.under.len(), 1, "the cursor");
}

#[test]
fn a_grid_with_no_cells_gives_an_empty_frame() {
    for (cols, rows) in [(0, 0), (0, 5), (5, 0)] {
        let mut s = screen(cols, rows);
        s.cursor = Some(ScreenCursor { row: 0, col: 0, style: CursorStyle::Block, blinking: false });
        let (frame, _) = built(&s, &Look { padding: (0, 0), ..look() });
        assert!(frame.width >= 1 && frame.height >= 1);
        assert!(frame.under.is_empty() && frame.glyphs.is_empty() && frame.over.is_empty());
    }
    let mut short = screen(4, 4);
    short.cells.truncate(6);
    let _ = built(&short, &look());
    let mut huge = screen(5000, 1);
    put(&mut huge, 0, 4999, 'a');
    let (frame, _) = built(&huge, &look());
    assert_eq!(frame.glyphs[0].x, i16::MAX, "clamped, not wrapped");
}

#[test]
fn a_frame_is_refilled_not_added_to() {
    let mut s = screen(80, 24);
    put(&mut s, 0, 0, 'a').underline = Underline::Single;
    let mut frame = Frame::default();
    let mut fake = Fake::default();
    build(&s, &look(), &mut fake, &mut frame);
    build(&s, &look(), &mut fake, &mut frame);
    assert_eq!((frame.glyphs.len(), frame.over.len()), (1, 1));
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::frame 2>&1 | tail -5`. Expected: does not compile (`build` unknown).
- [ ] **Step 3: Implement `frame_size` and `build`.**
- [ ] **Step 4: Run the tests.** Expected: 23 passed.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Build draw lists from a screen snapshot"`.

---

### Task 7: Drawing with Metal

**Files:**
- Create: `src/render/metal.rs`, `src/render/shaders.metal`; Modify: `src/render/mod.rs`, `Cargo.toml` (`objc2 = "0.5"`, `objc2-foundation = { version = "0.2", features = ["NSString", "NSError"] }`, `objc2-metal = { version = "0.2", features = ["all"] }`)
- Test: inline in `src/render/metal.rs`

**Interfaces:**
- Consumes: `Frame`, `Rect`, `Quad`, `MASK`, `COLOR` (Task 6), `Upload` (Task 5), `config::Rgb`.
- Produces:
  - `pub struct Image { pub width: u32, pub height: u32, pub bgra: Vec<u8> }` (rows from the top, 4 bytes per pixel, alpha 255) with `pub fn pixel(&self, x: u32, y: u32) -> Rgb`.
  - `pub struct Gpu`; `Gpu::new() -> Result<Gpu, String>` (`Err` with a sentence when the machine has no Metal device or the shaders do not compile); `pub fn upload(&mut self, atlas_sizes: (u32, u32), uploads: &[Upload])` (the sizes of the mask atlas and the color atlas; creates each texture at its size on first use and whenever that size changes, then copies the pictures in); `pub fn encode(&mut self, frame: &Frame, target: &ProtocolObject<dyn MTLTexture>) -> Retained<ProtocolObject<dyn MTLCommandBuffer>>` (everything to draw `frame` into `target`, not yet committed: plan 3 presents a drawable with it); `pub fn render(&mut self, frame: &Frame) -> Image` (draws into an off-screen texture of the frame's size, waits, reads the pixels back).

Decisions:
- Shader source lives in `shaders.metal`, compiled at start with `newLibraryWithSource`. One vertex function for both lists (four vertices per instance as a triangle strip, the corner from the vertex id, the instance from a buffer pointer); `fs_rect` returns the color; `fs_glyph` reads the mask atlas (`R8Unorm`) or the color atlas (`BGRA8Unorm`, premultiplied) with `texture.read` at whole texels and returns premultiplied color.
- Both pipelines blend premultiplied: source factor one, destination factor one minus source alpha. Rectangle colors are premultiplied in the shader.
- The target is cleared to the frame's background; the off-screen target is `BGRA8Unorm`, shared storage, usage render target + shader read.
- Instance buffers are kept between frames and replaced by larger ones when a list outgrows them. A frame whose width or height is 0 is drawn as 1.
- A new atlas texture is filled with zeros by this code, not left as the driver made it. Until the first upload there are no atlases, and glyph quads draw nothing.
- `Gpu` is used from one thread at a time; it is not `Sync`.

- [ ] **Step 1: Write the failing tests** (helpers: `const BG: Rgb = Rgb::new(15, 17, 18)`; `fn frame(width: u32, height: u32) -> Frame`; `fn close(a: Rgb, b: Rgb) -> bool` = each channel within 1; `fn mix(over: Rgb, under: Rgb, alpha: u8) -> Rgb`)

```rust
#[test]
fn the_background_fills_the_target() {
    let image = Gpu::new().unwrap().render(&frame(20, 10));
    assert_eq!((image.width, image.height, image.bgra.len()), (20, 10, 800));
    for y in 0..10 { for x in 0..20 { assert_eq!(image.pixel(x, y), BG); } }
    assert!(image.bgra.chunks(4).all(|pixel| pixel[3] == 255));
}

#[test]
fn a_rectangle_lands_exactly_where_it_was_put() {
    let mut f = frame(20, 10);
    f.under.push(Rect { x: 2, y: 3, width: 4, height: 5, color: [255, 0, 0, 255] });
    let image = Gpu::new().unwrap().render(&f);
    for y in 0..10 { for x in 0..20 {
        let inside = (2..6).contains(&x) && (3..8).contains(&y);
        assert_eq!(image.pixel(x, y), if inside { Rgb::new(255, 0, 0) } else { BG }, "{x},{y}");
    } }
}

#[test]
fn a_translucent_rectangle_blends_the_values_as_they_are() {
    let mut f = frame(4, 4);
    f.under.push(Rect { x: 0, y: 0, width: 4, height: 4, color: [0, 255, 0, 128] });
    let image = Gpu::new().unwrap().render(&f);
    assert!(close(image.pixel(1, 1), mix(Rgb::new(0, 255, 0), BG, 128)), "{:?}", image.pixel(1, 1));
}

#[test]
fn a_mask_glyph_takes_its_color_from_the_quad() {
    let mut gpu = Gpu::new().unwrap();
    gpu.upload((64, 64), &[Upload { color: false, x: 5, y: 7, width: 2, height: 2, data: vec![255, 128, 0, 255] }]);
    let mut f = frame(8, 8);
    let ink = Rgb::new(214, 217, 222);
    f.glyphs.push(Quad { x: 3, y: 3, width: 2, height: 2, u: 5, v: 7, color: [214, 217, 222, 255], kind: MASK });
    let image = gpu.render(&f);
    assert_eq!(image.pixel(3, 3), ink);
    assert!(close(image.pixel(4, 3), mix(ink, BG, 128)));
    assert_eq!(image.pixel(3, 4), BG);
    assert_eq!(image.pixel(4, 4), ink);
    assert_eq!((image.pixel(2, 3), image.pixel(5, 3), image.pixel(3, 2), image.pixel(3, 5)), (BG, BG, BG, BG));
}

#[test]
fn a_color_glyph_keeps_its_own_colors() {
    let mut gpu = Gpu::new().unwrap();
    // Premultiplied BGRA: opaque orange, then half-transparent white.
    gpu.upload((64, 64), &[Upload { color: true, x: 0, y: 0, width: 2, height: 1, data: vec![0, 128, 255, 255, 128, 128, 128, 128] }]);
    let mut f = frame(4, 2);
    f.glyphs.push(Quad { x: 1, y: 0, width: 2, height: 1, u: 0, v: 0, color: [9, 9, 9, 255], kind: COLOR });
    let image = gpu.render(&f);
    assert_eq!(image.pixel(1, 0), Rgb::new(255, 128, 0));
    assert!(close(image.pixel(2, 0), mix(Rgb::new(255, 255, 255), BG, 128)));
}

#[test]
fn the_lists_are_drawn_in_order() {
    let mut gpu = Gpu::new().unwrap();
    gpu.upload((64, 64), &[Upload { color: false, x: 0, y: 0, width: 1, height: 1, data: vec![255] }]);
    let mut f = frame(3, 1);
    f.under.push(Rect { x: 0, y: 0, width: 3, height: 1, color: [255, 0, 0, 255] });
    f.glyphs.push(Quad { x: 1, y: 0, width: 1, height: 1, u: 0, v: 0, color: [0, 255, 0, 255], kind: MASK });
    f.glyphs.push(Quad { x: 2, y: 0, width: 1, height: 1, u: 0, v: 0, color: [0, 255, 0, 255], kind: MASK });
    f.over.push(Rect { x: 2, y: 0, width: 1, height: 1, color: [0, 0, 255, 255] });
    let image = gpu.render(&f);
    assert_eq!((image.pixel(0, 0), image.pixel(1, 0), image.pixel(2, 0)), (Rgb::new(255, 0, 0), Rgb::new(0, 255, 0), Rgb::new(0, 0, 255)));
}

#[test]
fn what_reaches_outside_the_target_is_cut_off() {
    let mut gpu = Gpu::new().unwrap();
    gpu.upload((64, 64), &[Upload { color: false, x: 0, y: 0, width: 2, height: 2, data: vec![255; 4] }]);
    let mut f = frame(3, 3);
    f.under.push(Rect { x: -5, y: -5, width: 6, height: 6, color: [255, 0, 0, 255] });
    f.glyphs.push(Quad { x: 2, y: 2, width: 2, height: 2, u: 0, v: 0, color: [0, 255, 0, 255], kind: MASK });
    f.over.push(Rect { x: i16::MAX, y: i16::MIN, width: u16::MAX, height: u16::MAX, color: [0, 0, 255, 255] });
    let image = gpu.render(&f);
    assert_eq!((image.pixel(0, 0), image.pixel(1, 1), image.pixel(2, 2)), (Rgb::new(255, 0, 0), BG, Rgb::new(0, 255, 0)));
}

#[test]
fn a_target_of_one_pixel_still_draws() {
    let mut gpu = Gpu::new().unwrap();
    let image = gpu.render(&frame(1, 1));
    assert_eq!((image.width, image.height, image.pixel(0, 0)), (1, 1, BG));
    let image = gpu.render(&frame(0, 0));
    assert_eq!((image.width, image.height), (1, 1));
}

#[test]
fn glyphs_drawn_before_anything_was_uploaded_draw_nothing() {
    let mut f = frame(4, 4);
    f.glyphs.push(Quad { x: 0, y: 0, width: 4, height: 4, u: 0, v: 0, color: [255, 255, 255, 255], kind: MASK });
    f.glyphs.push(Quad { x: 0, y: 0, width: 4, height: 4, u: 0, v: 0, color: [255, 255, 255, 255], kind: COLOR });
    let image = Gpu::new().unwrap().render(&f);
    assert_eq!(image.pixel(1, 1), BG);
}

#[test]
fn the_atlas_can_change_size_between_frames() {
    let mut gpu = Gpu::new().unwrap();
    gpu.upload((32, 32), &[Upload { color: false, x: 31, y: 31, width: 1, height: 1, data: vec![255] }]);
    let mut f = frame(2, 1);
    f.glyphs.push(Quad { x: 0, y: 0, width: 1, height: 1, u: 31, v: 31, color: [255, 255, 255, 255], kind: MASK });
    assert_eq!(gpu.render(&f).pixel(0, 0), Rgb::new(255, 255, 255));
    gpu.upload((64, 32), &[Upload { color: false, x: 63, y: 63, width: 1, height: 1, data: vec![255] }]);
    assert_eq!(gpu.render(&f).pixel(0, 0), BG, "the old picture did not move to the new atlas");
    f.glyphs[0].u = 63;
    f.glyphs[0].v = 63;
    assert_eq!(gpu.render(&f).pixel(0, 0), Rgb::new(255, 255, 255));
}

#[test]
fn many_frames_of_many_quads_draw() {
    let mut gpu = Gpu::new().unwrap();
    gpu.upload((64, 64), &[Upload { color: false, x: 0, y: 0, width: 1, height: 1, data: vec![255] }]);
    for count in [1usize, 40_000, 3, 90_000] {
        let mut f = frame(300, 300);
        for i in 0..count {
            let (x, y) = ((i % 300) as i16, (i / 300 % 300) as i16);
            f.under.push(Rect { x, y, width: 1, height: 1, color: [9, 9, 9, 255] });
            f.glyphs.push(Quad { x, y, width: 1, height: 1, u: 0, v: 0, color: [255, 255, 255, 255], kind: MASK });
        }
        let image = gpu.render(&f);
        assert_eq!(image.pixel(0, 0), Rgb::new(255, 255, 255), "{count}");
        assert_eq!(image.pixel(299, 299), if count == 90_000 { Rgb::new(255, 255, 255) } else { BG }, "{count}");
    }
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --lib render::metal 2>&1 | tail -5`. Expected: does not compile (`Gpu` unknown).
- [ ] **Step 3: Implement `Gpu` and the shaders.** The instance structs in the shader mirror `Rect` and `Quad` field by field (`short2`, `ushort2`, `ushort2`, `uchar4`, `uint`); add `const _: () = assert!(size_of::<Rect>() == 12 && size_of::<Quad>() == 20);` next to the buffer code.
- [ ] **Step 4: Run the tests.** Expected: 11 passed.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Draw frames with Metal into an off-screen texture"` with a note naming the three new dependencies and why (Metal bindings).

---

### Task 8: `Renderer`, PNG files and `termy-probe png`

**Files:**
- Create: `src/render/png.rs`, `tests/render.rs`
- Modify: `src/render/mod.rs`, `src/control.rs`, `src/bin/termy-probe.rs`, `tests/probe.rs`
- Test: inline in `src/render/png.rs`; `tests/render.rs`; `tests/probe.rs`

**Interfaces:**
- Consumes: everything above; `config::Config`; `control::{Request, Server}`.
- Produces:
  - `pub struct View { pub cursor_shown: bool, pub focused: bool }` with `Default` = both true.
  - `pub struct Renderer`; `Renderer::new(config: &Config, scale: f32) -> Result<(Renderer, Option<String>), String>` (the `Option` is the font warning of Task 4; `Err` is `Gpu::new`'s); `pub fn metrics(&self) -> Metrics`; `pub fn size_for(&self, cols: usize, rows: usize) -> (u32, u32)`; `pub fn image(&mut self, snapshot: &Snapshot, view: View) -> Image`.
  - `pub fn write_png(image: &Image, path: &Path) -> io::Result<()>` in `render::png`, re-exported from `render`.
  - `Request::Png { path: String }`: the server renders the screen as it is now and writes it; the answer's output is `WIDTHxHEIGHT`. A relative path is refused (`"the path must be absolute"`), as the server's working directory is not the client's.
  - `termy-probe png FILE` (the client makes `FILE` absolute) and `termy-probe start --config FILE --scale N`: the session's palette, default cursor shape, fonts and padding come from that config (the defaults when absent); the cell size programs are told is the font's, replacing the fixed 9 x 18.

Decisions:
- `Renderer::image` builds the frame again while the cache started over during it, eight times at most (each atlas can double a few times before it is merely emptied); the last attempt is drawn as it is. Then it uploads and renders. Padding is `window.padding` in points times `scale`, rounded.
- The probe loads fonts at start, for the cell size; it creates the `Renderer` at the first `png`, so that a probe on a machine without a GPU still runs everything else. `Server::bind(socket, session, events, config: Config, scale: f32)` takes what the renderer needs; `status` gains `cell_width` and `cell_height`.
- PNG files are written by ImageIO (`CGImageDestinationCreateWithURL`, type `public.png`) from an sRGB `CGImage`; the file is written to `PATH.tmp-<pid>` and renamed, so that a reader never sees half a file.

- [ ] **Step 1: Write the failing tests**

`src/render/png.rs` (helper `fn read_png(path: &Path) -> Image` in the test module: decodes with ImageIO and draws into a BGRA bitmap context):

```rust
#[test]
fn a_written_file_reads_back_as_the_same_pixels() {
    let dir = scratch("png-round-trip");
    let image = Image { width: 3, height: 2, bgra: vec![
        0, 0, 255, 255,  0, 255, 0, 255,  255, 0, 0, 255,
        18, 17, 15, 255,  222, 217, 214, 255,  0, 0, 0, 255] };
    let path = dir.join("out.png");
    write_png(&image, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!((&bytes[16..20], &bytes[20..24]), (&[0, 0, 0, 3][..], &[0, 0, 0, 2][..]));
    let back = read_png(&path);
    assert_eq!((back.width, back.height), (3, 2));
    assert!(back.bgra.iter().zip(&image.bgra).all(|(a, b)| a.abs_diff(*b) <= 1), "{:?}", back.bgra);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");
}

#[test]
fn a_file_that_cannot_be_written_is_an_error() {
    let image = Image { width: 1, height: 1, bgra: vec![0, 0, 0, 255] };
    assert!(write_png(&image, Path::new("/nonexistent-dir-for-termy/out.png")).is_err());
    assert!(write_png(&Image { width: 0, height: 0, bgra: vec![] }, &scratch("png-empty").join("out.png")).is_err());
}
```

`tests/render.rs` (helpers: `fn renderer() -> Renderer` over `Config::default()` with font family Menlo, style Regular, no fallbacks, at scale 1; `fn shot(bytes: &[u8]) -> Snapshot` = `replay_snapshot` at 20 x 4 with the default palette; `fn cell(image: &Image, row: u32, col: u32) -> Vec<Rgb>` = the pixels of that cell, using the renderer's metrics and the default padding of 12 x 10):

```rust
#[test]
fn text_shows_up_where_it_was_printed_and_nowhere_else() {
    let mut renderer = renderer();
    let image = renderer.image(&shot(b"hello"), View { cursor_shown: false, focused: true });
    assert_eq!((image.width, image.height), renderer.size_for(20, 4));
    assert_eq!((image.width, image.height), (20 * 9 + 24, 4 * 17 + 20));
    let background = Colors::default().background;
    for col in 0..5 { assert!(cell(&image, 0, col).iter().any(|&pixel| pixel != background), "column {col}"); }
    assert!(cell(&image, 0, 5).iter().all(|&pixel| pixel == background));
    assert!(cell(&image, 1, 0).iter().all(|&pixel| pixel == background));
    assert_eq!(image.pixel(0, 0), background, "the padding");
    // The strongest pixel of a letter is nearly the text color.
    let brightest = cell(&image, 0, 0).into_iter().max_by_key(|pixel| pixel.g).unwrap();
    assert!(brightest.g > 120, "{brightest:?}");
}

#[test]
fn colors_and_the_cursor_are_drawn() {
    let mut renderer = renderer();
    let image = renderer.image(&shot(b"\x1b[41m  \x1b[0m\x1b[7mx\x1b[0m\r\n"), View::default());
    let colors = Colors::default();
    assert!(cell(&image, 0, 0).iter().all(|&pixel| pixel == colors.red));
    assert!(cell(&image, 0, 2).iter().filter(|&&pixel| pixel == colors.foreground).count() > 60, "inverse: mostly foreground");
    assert!(cell(&image, 1, 0).iter().all(|&pixel| pixel == colors.cursor), "the block cursor on an empty cell");
    let hidden = renderer.image(&shot(b"\r\n"), View { cursor_shown: false, focused: true });
    assert!(cell(&hidden, 1, 0).iter().all(|&pixel| pixel == colors.background));
}

#[test]
fn box_characters_join_across_cells() {
    let mut renderer = renderer();
    let image = renderer.image(&shot("┌──┐\r\n│  │\r\n└──┘".as_bytes()), View { cursor_shown: false, focused: true });
    let foreground = Colors::default().foreground;
    // The top edge: one unbroken row of foreground pixels from the middle of cell 0 to the middle of cell 3.
    let y = 10 + 8;
    for x in (12 + 4)..=(12 + 3 * 9 + 4) { assert_eq!(image.pixel(x, y), foreground, "x {x}"); }
    // The left edge: one unbroken column from the middle of row 0 to the middle of row 2.
    for y in (10 + 8)..=(10 + 2 * 17 + 8) { assert_eq!(image.pixel(12 + 4, y), foreground, "y {y}"); }
}

#[test]
fn the_same_screen_twice_gives_the_same_picture() {
    let mut renderer = renderer();
    let snapshot = shot("a\u{301} 中 😀 \x1b[1mbold\x1b[0m".as_bytes());
    let first = renderer.image(&snapshot, View::default());
    let second = renderer.image(&snapshot, View::default());
    assert_eq!(first.bgra, second.bgra);
    assert_eq!(renderer().image(&snapshot, View::default()).bgra, first.bgra, "a fresh renderer agrees");
}

#[test]
fn a_screen_of_every_kind_of_cell_draws() {
    // Review focus, end to end: nothing here may panic.
    let mut renderer = renderer();
    let mut bytes = Vec::new();
    for c in ('\u{20}'..='\u{7e}').chain('\u{a0}'..='\u{17f}').chain('\u{2500}'..='\u{259f}').chain(['中', '😀', '\u{f115}', '\u{378}', '\u{10fffd}']) {
        bytes.extend(format!("\x1b[{};{};4:{}m{c}", 30 + c as u32 % 8, 40 + c as u32 % 8, c as u32 % 6).bytes());
    }
    let snapshot = replay_snapshot(&bytes, 40, 30, 0, &Palette::from_config(&Colors::default()), CursorStyle::Block);
    let image = renderer.image(&snapshot, View::default());
    assert_eq!((image.width, image.height), renderer.size_for(40, 30));
    let empty = replay_snapshot(b"", 1, 1, 0, &Palette::from_config(&Colors::default()), CursorStyle::Beam);
    assert_eq!(renderer.image(&empty, View::default()).width, 9 + 24);
}
```

`tests/probe.rs` (with the helpers already there for starting a probe and running the command line):

```rust
#[test]
fn the_command_line_saves_a_picture_of_the_screen() {
    // start: printf 'hello'; sleep 5   at 40x10, default config
    // `termy-probe png <dir>/shot.png` prints WIDTHxHEIGHT and exits 0;
    // the file starts with the PNG signature and its header carries the same size;
    // the size is 40 cells and 10 cells of the default font plus the padding of 12 x 10 on each side:
    //   Renderer::new(&Config::default(), 1.0).size_for(40, 10)
    // `termy-probe png relative.png` run from <dir> writes <dir>/relative.png (the client makes it absolute);
    // a request with a relative path sent straight to the socket is refused with "the path must be absolute";
    // `termy-probe png /nonexistent-dir-for-termy/x.png` exits 1 and names the path.
}

#[test]
fn a_config_file_and_a_scale_change_the_picture_and_the_cell_size_programs_see() {
    // config file in a temp dir: [font] family = "Menlo", style = "Regular", size = 20.0  [colors] background = "#ffffff"
    // start --config FILE --scale 2 -- that child
    // `status` (JSON) now also has "cell_width" and "cell_height": the metrics of Menlo 20 at scale 2
    //   (Fonts::load of that config, scale 2.0), and `text` shows the program's own view of them is the same:
    //   the child is `sh -c "printf '\033[16t'; read -rs -d t answer; printf '%s' \"$answer\" | od -c; sleep 5"`
    //   and the screen then holds `6 ; <cell_height> ; <cell_width>`;
    // `png` gives a picture whose top-left pixel is white and whose size is size_for(cols, rows) of that renderer.
    // start --config /nonexistent exits 2 with a message naming the file; a config with a parse error exits 2 with line and column.
}
```

- [ ] **Step 2: Run them to see them fail.** Run: `cargo test --all-features --test render 2>&1 | tail -5`. Expected: does not compile (`Renderer` unknown).
- [ ] **Step 3: Implement** `png.rs`, `Renderer`, the `Png` request, the probe's `png` command and the two `start` flags; `status` gains the cell size.
- [ ] **Step 4: Run the tests.** Expected: the two PNG tests, the five in `tests/render.rs` and the two new probe tests pass.
- [ ] **Step 5: Whole suite, then commit:** `git commit -m "Render sessions to PNG; add termy-probe png"`.

---

### Task 9: Real programs, by eye and by the clock

**Files:**
- Modify: whatever the pictures show to be wrong (each fix with its own failing test first); `docs/compat.md` (a "How it looks" section: how the pictures were taken and what was checked)
- Create: `tests/fixtures/look.txt` (a page of escape sequences), test `the_look_page_draws_as_expected` in `tests/render.rs`, ignored test `a_full_ultrawide_frame_is_built_and_drawn_in_time` in `tests/render.rs`

**Interfaces:**
- Consumes: `termy-probe start/png` (Task 8), the wrapper scripts and wait patterns recorded in `docs/compat.md`.

- [ ] **Step 1: The look page.** Write `tests/fixtures/look.txt`: one screen (100 x 30) with the sixteen colors as text and as backgrounds, a 256-color strip, a truecolor gradient, every attribute and underline kind, a box of each line style (light, heavy, double, rounded, dashed) with a junction in it, the block elements and shades, Powerline arrows, a line of accented and combining text, CJK, emoji, and Nerd Font icons followed by names. Add `the_look_page_draws_as_expected` with pixel checks that do not depend on the font: each background swatch is its color; each box's outline is unbroken; a cell holding `█` is entirely the text color; a `▄` cell is half and half at the row the sprite rules give.
- [ ] **Step 2: Run it.** Expected: passes; if it fails, the cause is in Tasks 3-8 and is fixed there, test first.
- [ ] **Step 3: Look at it.** Render the page with the default config (Fira Code Light 14) at scale 1 and scale 2 through the probe (`cat tests/fixtures/look.txt; sleep 600`) and read both PNG files. Check by eye: letters sharp and evenly spaced, baselines level across fonts, bold and italic distinct, underlines below the baseline and clear of descenders where the font allows, boxes closed at every corner and junction, icons not cut off, emoji inside their two cells, no stray pixels between cells.
- [ ] **Step 4: The user's shell.** With the wrapper from `docs/compat.md` (history protected, `env -i` login shell), start zsh at 120 x 36, run `ls` in a directory with several file types, `git status` in this repository, and type a command half-way so that the autosuggestion shows. Take a picture after each. Check: prompt colors, icon glyphs, the dim suggestion, the cursor.
- [ ] **Step 5: Claude Code and Codex.** Start each as `docs/compat.md` describes (no prompt is sent, so nothing is spent beyond a start), in the scratch folder, at 120 x 36: the trust question, the idle screen in both renderers for Claude Code; the composer for Codex. Take pictures. Check: the logo's block characters form closed shapes, rules run the full width without gaps, the input box corners meet, the composer's background band is one even color across its rows, the cursor is where the program put it and hidden where it hid it.
- [ ] **Step 6: Fix what the pictures show.** Each defect gets a test that fails first (a pixel check in `tests/render.rs`, or a unit test in the module at fault), then the fix, then the picture again.
- [ ] **Step 7: The clock.** Add `a_full_ultrawide_frame_is_built_and_drawn_in_time` (`#[ignore]`, run in release): a 379 x 78 snapshot (the 3440 x 1440 display at 9 x 18 with the default padding) with every cell a letter in one of sixteen colors on one of four backgrounds; warm up with three frames, then time 200 frames of snapshot-to-`encode`-to-commit-and-wait; print the median and the worst; fail when the median is over 4 ms (the budget in spec section 10).

Run: `cargo test --release --all-features --test render -- --ignored --nocapture a_full_ultrawide_frame`
Expected: prints the two numbers; passes.

- [ ] **Step 8: Write "How it looks" in `docs/compat.md`** (what was looked at, at which sizes, what was found and fixed, the frame times) and commit.

```bash
git add -A && git commit -m "Check the renderer against real programs; measure frame time"
```

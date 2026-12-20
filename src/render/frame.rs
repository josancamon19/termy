//! From a screen to lists of rectangles and glyphs to draw.
//!
//! [`build`] turns a [`Snapshot`] into a [`Frame`]: the background color, the
//! rectangles under the text (cell backgrounds and the block cursor), the glyphs,
//! and the rectangles over the text (underlines, lines through the text and the
//! other cursors). Nothing here touches a font or the GPU: glyphs come from a
//! [`GlyphSource`].

use crate::config::{CursorStyle, Rgb};
use crate::session::{Cell, CellFlags, Snapshot, Underline};

use super::font::Metrics;
use super::geometry::Geometry;
use super::glyphs::{GlyphSource, Style};

/// A rectangle of one color. `x` and `y` are pixels from the frame's top left
/// corner.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// Red, green, blue, alpha.
    pub color: [u8; 4],
}

/// A glyph: a rectangle of the frame filled from a rectangle of the same size in
/// an atlas.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quad {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// Where the picture is in its atlas.
    pub u: u16,
    pub v: u16,
    /// The color of the text: red, green, blue, alpha. A picture with colors of
    /// its own takes only the alpha.
    pub color: [u8; 4],
    /// [`MASK`] or [`COLOR`]: which atlas the picture is in.
    pub kind: u32,
}

/// A picture that says how much of the text color each pixel gets.
pub const MASK: u32 = 0;
/// A picture with colors of its own.
pub const COLOR: u32 = 1;

/// What to draw, in this order: the background, `under`, `glyphs`, `over`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub background: Rgb,
    pub under: Vec<Rect>,
    pub glyphs: Vec<Quad>,
    pub over: Vec<Rect>,
}

/// What a screen looks like apart from what is on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub metrics: Metrics,
    /// Empty pixels left and right of the cells, and above and below them.
    pub padding: (u32, u32),
    /// The cursor's color, unless the program set one.
    pub cursor: Rgb,
    /// The color of the character under a block cursor.
    pub cursor_text: Rgb,
    /// The background of selected cells.
    pub selection: Rgb,
    /// The text of selected cells whose own color would not stand out against the
    /// selection's.
    pub selection_text: Rgb,
    /// `false` while a blinking cursor is off.
    pub cursor_shown: bool,
    /// Whether the window has the keyboard.
    pub focused: bool,
}

/// The size in pixels of a frame of `cols` by `rows` cells: at least one pixel each
/// way.
pub fn frame_size(cols: usize, rows: usize, metrics: &Metrics, padding: (u32, u32)) -> (u32, u32) {
    let geometry = Geometry {
        cell: (metrics.cell_width, metrics.cell_height),
        padding,
    };
    geometry.size_for(cols, rows)
}

/// Clears `frame` and fills it with what `snapshot` shows.
pub fn build(snapshot: &Snapshot, look: &Look, glyphs: &mut dyn GlyphSource, frame: &mut Frame) {
    build_rows(snapshot, look, glyphs, frame, None);
}

/// Cached geometry refers to positions in this renderer's glyph atlases.
/// A drawable is still drawn in full, even when only one line changes.
#[derive(Default)]
pub(super) struct Rows {
    key: Option<(Look, Rgb, usize)>,
    lines: Vec<Row>,
}

#[derive(Default)]
struct Row {
    cells: Vec<Cell>,
    under: Vec<Rect>,
    glyphs: Vec<Quad>,
    over: Vec<Rect>,
}

pub(super) fn build_rows(
    snapshot: &Snapshot,
    look: &Look,
    glyphs: &mut dyn GlyphSource,
    frame: &mut Frame,
    mut cached: Option<(&mut Rows, &[bool])>,
) {
    if let Some((rows, _)) = &mut cached {
        // Blink and focus change the separately drawn cursor. A focused
        // block cursor already bypasses the cache for the row it covers.
        let text_look = Look {
            cursor_shown: false,
            focused: false,
            ..*look
        };
        let key = Some((text_look, snapshot.background, snapshot.cols));
        if rows.key != key {
            rows.lines.clear();
            rows.key = key;
        }
        rows.lines.resize_with(snapshot.rows, Row::default);
    }
    let metrics = &look.metrics;
    (frame.width, frame.height) = frame_size(snapshot.cols, snapshot.rows, metrics, look.padding);
    frame.background = snapshot.background;
    frame.under.clear();
    frame.glyphs.clear();
    frame.over.clear();
    let (cell_width, cell_height) = (
        i64::from(metrics.cell_width),
        i64::from(metrics.cell_height),
    );
    if snapshot.cols == 0 || snapshot.rows == 0 || cell_width == 0 || cell_height == 0 {
        return;
    }
    let left = |col: usize| {
        let col = i64::try_from(col).unwrap_or(i64::MAX);
        i64::from(look.padding.0).saturating_add(col.saturating_mul(cell_width))
    };
    let top = |row: usize| {
        let row = i64::try_from(row).unwrap_or(i64::MAX);
        i64::from(look.padding.1).saturating_add(row.saturating_mul(cell_height))
    };

    let cursor = place(snapshot, look);
    // The cell whose text is on a block cursor.
    let covered = cursor
        .filter(|cursor| look.focused && cursor.style == CursorStyle::Block)
        .map(|cursor| (cursor.row, cursor.col));
    // The color of the cursor, and of the text on a block.
    let (cursor_color, on_cursor) = cursor.map_or((look.cursor, look.cursor_text), |at| {
        let own = snapshot.cursor_color.unwrap_or(look.cursor);
        let index = at.row.saturating_mul(snapshot.cols).saturating_add(at.col);
        match snapshot.cells.get(index) {
            // A cursor of the color its cell is drawn in would not be seen, as on
            // inverse video with the colors a config has by default: there it has
            // the color of the cell's text, and the text on it that of the cell.
            Some(cell) if colors(cell, look).1 == own => colors(cell, look),
            _ => (own, look.cursor_text),
        }
    });

    let lines = snapshot.cells.chunks(snapshot.cols).take(snapshot.rows);
    for (row, line) in lines.enumerate() {
        // The renderer can serve several tabs. Damage avoids comparing changed
        // rows, but equality is essential for tab switches and UI overlays.
        let save = if let Some((rows, damage)) = &mut cached {
            let old = &mut rows.lines[row];
            if covered.is_some_and(|(r, _)| r == row) {
                None
            } else if !damage[row] && old.cells == line {
                frame.under.extend_from_slice(&old.under);
                frame.glyphs.extend_from_slice(&old.glyphs);
                frame.over.extend_from_slice(&old.over);
                continue;
            } else {
                Some((old, frame.under.len(), frame.glyphs.len(), frame.over.len()))
            }
        } else {
            None
        };
        let y = top(row);
        // The cells in one background color so far: where they start, and the color.
        let mut run: Option<(usize, Rgb)> = None;
        let mut close = |run: &mut Option<(usize, Rgb)>, end: usize| {
            if let Some((start, color)) = run.take() {
                let width = left(end).saturating_sub(left(start));
                push(
                    &mut frame.under,
                    left(start),
                    y,
                    width,
                    cell_height,
                    rgba(color),
                );
            }
        };
        let mut before = snapshot.background;
        for (col, cell) in line.iter().enumerate() {
            let spacer = cell.flags.contains(CellFlags::WIDE_SPACER);
            let (text, background) = match colors(cell, look) {
                // The second half of a wide character looks like the first.
                (text, _) if spacer && col > 0 => (text, before),
                own => own,
            };
            before = background;
            if run.is_some_and(|(_, color)| color != background) {
                close(&mut run, col);
            }
            if run.is_none() && background != snapshot.background {
                run = Some((col, background));
            }
            if spacer || cell.flags.contains(CellFlags::HIDDEN) {
                continue;
            }

            let text = match covered {
                Some(at) if at == (row, col) => rgba(on_cursor),
                _ => rgba(text),
            };
            let x = left(col);
            let next = line.get(col + 1);
            let wide = cell.flags.contains(CellFlags::WIDE);
            let cells: u8 = if wide && next.is_some() { 2 } else { 1 };
            let cluster = snapshot.cluster(cell);
            if cell.c != ' ' || cluster.is_some() {
                // A picture too wide for its cell may reach into an empty cell
                // that looks the same.
                let free =
                    |next: &Cell| blank(snapshot, next) && colors(next, look).1 == background;
                let room = if next.is_some_and(free) { 2 } else { cells };
                let style = Style {
                    bold: cell.flags.contains(CellFlags::BOLD),
                    italic: cell.flags.contains(CellFlags::ITALIC),
                };
                if let Some(glyph) = glyphs.glyph(cell.c, cluster, style, cells, room) {
                    frame.glyphs.push(Quad {
                        x: near(x.saturating_add(glyph.left.into())),
                        y: near(y.saturating_add(glyph.top.into())),
                        width: glyph.width,
                        height: glyph.height,
                        u: glyph.x,
                        v: glyph.y,
                        color: text,
                        kind: if glyph.color { COLOR } else { MASK },
                    });
                }
            }

            // A wide character's lines go under and through both its cells.
            let parts = || (0..i64::from(cells)).map(|part| x.saturating_add(part * cell_width));
            if cell.underline != Underline::None {
                let color = cell.underline_color.map_or(text, rgba);
                for x in parts() {
                    underline(&mut frame.over, cell.underline, x, y, metrics, color);
                }
            }
            if cell.flags.contains(CellFlags::STRIKEOUT) {
                let thickness = i64::from(metrics.underline_thickness).clamp(1, cell_height);
                let down = i64::from(metrics.strikeout_position).min(cell_height - thickness);
                for x in parts() {
                    push(&mut frame.over, x, y + down, cell_width, thickness, text);
                }
            }
        }
        close(&mut run, line.len());
        // A cluster index is local to this snapshot. Never reuse it as a key.
        if let Some((old, under, glyphs, over)) = save {
            if line.iter().all(|cell| cell.cluster == 0) {
                old.cells.clear();
                old.cells.extend_from_slice(line);
                old.under.clear();
                old.under.extend_from_slice(&frame.under[under..]);
                old.glyphs.clear();
                old.glyphs.extend_from_slice(&frame.glyphs[glyphs..]);
                old.over.clear();
                old.over.extend_from_slice(&frame.over[over..]);
            }
        }
    }

    let Some(cursor) = cursor else { return };
    let color = rgba(cursor_color);
    let (x, y) = (left(cursor.col), top(cursor.row));
    let (width, height) = (cursor.cells * cell_width, cell_height);
    if !look.focused {
        let stroke = i64::from(metrics.stroke).clamp(1, width.min(height));
        let sides = height - 2 * stroke;
        push(&mut frame.over, x, y, width, stroke, color);
        push(
            &mut frame.over,
            x,
            y + height - stroke,
            width,
            stroke,
            color,
        );
        push(&mut frame.over, x, y + stroke, stroke, sides, color);
        push(
            &mut frame.over,
            x + width - stroke,
            y + stroke,
            stroke,
            sides,
            color,
        );
        return;
    }
    let thin = ((cell_width + 3) / 6).max(1);
    match cursor.style {
        CursorStyle::Block => push(&mut frame.under, x, y, width, height, color),
        CursorStyle::Beam => push(&mut frame.over, x, y, thin, height, color),
        CursorStyle::Underline => {
            let thin = thin.min(height);
            push(&mut frame.over, x, y + height - thin, width, thin, color);
        }
    }
}

/// Where a cursor is drawn.
#[derive(Clone, Copy)]
struct Place {
    row: usize,
    /// The column of the character it is on.
    col: usize,
    /// How many cells wide it is: two on a wide character.
    cells: i64,
    style: CursorStyle,
}

/// Where the cursor of `snapshot` is drawn, if it is: it is shown, and there is a
/// cell where it is.
fn place(snapshot: &Snapshot, look: &Look) -> Option<Place> {
    let cursor = snapshot.cursor.filter(|_| look.cursor_shown)?;
    if cursor.row >= snapshot.rows || cursor.col >= snapshot.cols {
        return None;
    }
    let index = cursor
        .row
        .checked_mul(snapshot.cols)?
        .checked_add(cursor.col)?;
    let cell = snapshot.cells.get(index)?;
    let is = |cell: &Cell, flag: CellFlags| cell.flags.contains(flag);
    // On the second half of a wide character, it is on that character.
    let second = is(cell, CellFlags::WIDE_SPACER)
        && cursor.col > 0
        && is(&snapshot.cells[index - 1], CellFlags::WIDE);
    let first = is(cell, CellFlags::WIDE)
        && cursor.col + 1 < snapshot.cols
        && index + 1 < snapshot.cells.len();
    Some(Place {
        row: cursor.row,
        col: cursor.col - usize::from(second),
        cells: if second || first { 2 } else { 1 },
        style: cursor.style,
    })
}

/// The least contrast selected text keeps its own color with, as WCAG measures it:
/// below it, the text takes the selection's text color.
const SELECTED_CONTRAST: f64 = 2.0;

/// The colors a cell is drawn in: its text's and its background's.
fn colors(cell: &Cell, look: &Look) -> (Rgb, Rgb) {
    let (mut text, mut background) = (cell.fg, cell.bg);
    if cell.flags.contains(CellFlags::INVERSE) {
        std::mem::swap(&mut text, &mut background);
    }
    if cell.flags.contains(CellFlags::SELECTED) {
        background = look.selection;
        if contrast(text, background) < SELECTED_CONTRAST {
            text = look.selection_text;
        }
    }
    if cell.flags.contains(CellFlags::DIM) {
        text = crate::session::palette::dimmed(text, background);
    }
    (text, background)
}

/// How much two colors stand out against each other, from 1 (not at all) to 21
/// (black on white): the ratio of their relative luminances as WCAG defines it.
pub(crate) fn contrast(one: Rgb, other: Rgb) -> f64 {
    let luminance = |color: Rgb| {
        let linear = |part: u8| {
            let part = f64::from(part) / 255.0;
            if part <= 0.04045 {
                part / 12.92
            } else {
                ((part + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// Whether nothing is drawn in `cell` but its background.
fn blank(snapshot: &Snapshot, cell: &Cell) -> bool {
    cell.c == ' '
        && !cell.flags.contains(CellFlags::WIDE_SPACER)
        && snapshot.cluster(cell).is_none()
}

/// The underline of the cell whose top left corner is at `x`, `y`.
fn underline(
    over: &mut Vec<Rect>,
    kind: Underline,
    x: i64,
    y: i64,
    metrics: &Metrics,
    color: [u8; 4],
) {
    let (cell_width, cell_height) = (
        i64::from(metrics.cell_width),
        i64::from(metrics.cell_height),
    );
    let thickness = i64::from(metrics.underline_thickness).clamp(1, cell_height);
    // Two lines and a wave are three lines high. All of it stays inside the cell.
    let high = match kind {
        Underline::Double | Underline::Curly => (3 * thickness).min(cell_height),
        _ => thickness,
    };
    let y = y + i64::from(metrics.underline_position).min(cell_height - high);
    match kind {
        Underline::None => {}
        Underline::Single => push(over, x, y, cell_width, thickness, color),
        Underline::Double => {
            push(over, x, y, cell_width, thickness, color);
            push(over, x, y + high - thickness, cell_width, thickness, color);
        }
        Underline::Dotted => {
            let mut at = 0;
            while at < cell_width {
                push(
                    over,
                    x + at,
                    y,
                    thickness.min(cell_width - at),
                    thickness,
                    color,
                );
                at += 2 * thickness;
            }
        }
        Underline::Dashed => {
            // Two dashes and two gaps as long as they are.
            let dash = (cell_width / 4).max(1);
            let second = cell_width / 2;
            push(over, x, y, dash, thickness, color);
            push(over, x + second, y, dash, thickness, color);
        }
        Underline::Curly => {
            // Down to the middle of the cell and up again, so that the wave goes
            // on in the next cell.
            let deep = high - thickness;
            for column in 0..cell_width {
                let from_edge = cell_width - (2 * column + 1 - cell_width).abs();
                let down = (deep * from_edge + cell_width / 2) / cell_width;
                push(over, x + column, y + down, 1, thickness, color);
            }
        }
    }
}

/// Adds a rectangle, unless it is empty. What does not fit the numbers of a
/// [`Rect`] is the nearest number that does.
fn push(list: &mut Vec<Rect>, x: i64, y: i64, width: i64, height: i64, color: [u8; 4]) {
    if width <= 0 || height <= 0 {
        return;
    }
    let size = |pixels: i64| u16::try_from(pixels).unwrap_or(u16::MAX);
    list.push(Rect {
        x: near(x),
        y: near(y),
        width: size(width),
        height: size(height),
        color,
    });
}

/// The position nearest to `pixels` that a rectangle can have.
fn near(pixels: i64) -> i16 {
    pixels.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

fn rgba(color: Rgb) -> [u8; 4] {
    [color.r, color.g, color.b, 255]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::glyphs::Glyph;
    use crate::session::ScreenCursor;

    fn metrics() -> Metrics {
        Metrics {
            cell_width: 10,
            cell_height: 20,
            baseline: 5,
            underline_position: 17,
            underline_thickness: 1,
            strikeout_position: 10,
            stroke: 1,
        }
    }

    fn look() -> Look {
        Look {
            metrics: metrics(),
            padding: (4, 2),
            cursor: Rgb::new(200, 200, 200),
            cursor_text: Rgb::new(1, 1, 1),
            selection: Rgb::new(0, 0, 99),
            selection_text: Rgb::new(250, 250, 250),
            cursor_shown: true,
            focused: true,
        }
    }

    const FG: Rgb = Rgb::new(210, 210, 210);
    const BG: Rgb = Rgb::new(10, 10, 10);
    const RED: Rgb = Rgb::new(90, 0, 0);
    const PLAIN: Style = Style {
        bold: false,
        italic: false,
    };

    /// A screen of blanks in `FG` on `BG`, without a cursor.
    fn screen(cols: usize, rows: usize) -> Snapshot {
        let blank = Cell {
            c: ' ',
            fg: FG,
            bg: BG,
            flags: CellFlags::empty(),
            underline: Underline::None,
            underline_color: None,
            cluster: 0,
            link: 0,
        };
        Snapshot {
            cols,
            rows,
            cells: vec![blank; cols * rows],
            clusters: Vec::new(),
            cursor: None,
            foreground: FG,
            background: BG,
            cursor_color: None,
            scrolled_back: 0,
            links: Vec::new(),
            wrapped: vec![false; rows],
        }
    }

    fn put(snapshot: &mut Snapshot, row: usize, col: usize, c: char) -> &mut Cell {
        let cell = &mut snapshot.cells[row * snapshot.cols + col];
        cell.c = c;
        cell
    }

    fn cursor(row: usize, col: usize, style: CursorStyle) -> Option<ScreenCursor> {
        Some(ScreenCursor {
            row,
            col,
            style,
            blinking: false,
        })
    }

    /// Answers every question but the one for a blank with the same picture, and
    /// keeps the questions.
    #[derive(Default)]
    struct Fake {
        asked: Vec<(char, Option<String>, Style, u8, u8)>,
    }

    impl GlyphSource for Fake {
        fn glyph(
            &mut self,
            c: char,
            cluster: Option<&str>,
            style: Style,
            cells: u8,
            room: u8,
        ) -> Option<Glyph> {
            self.asked
                .push((c, cluster.map(String::from), style, cells, room));
            (c != ' ').then_some(Glyph {
                x: (c as u32 % 100) as u16,
                y: 7,
                width: 8,
                height: 12,
                left: 1,
                top: 3,
                color: c == '😀',
            })
        }
    }

    fn built(snapshot: &Snapshot, look: &Look) -> (Frame, Fake) {
        let (mut frame, mut fake) = (Frame::default(), Fake::default());
        build(snapshot, look, &mut fake, &mut frame);
        (frame, fake)
    }

    fn rect(x: i16, y: i16, width: u16, height: u16, color: Rgb) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
            color: [color.r, color.g, color.b, 255],
        }
    }

    /// Real CoreText glyph lookup and list building, even on a Mac without
    /// Metal. Each timing is paired with a full rebuild of the same cells.
    #[test]
    #[ignore = "measure CPU rendering in release mode"]
    fn cpu_frame_latency() {
        use crate::render::{font::Fonts, glyphs::GlyphCache};
        use std::time::Instant;
        let mut cache = GlyphCache::new(Fonts::load(&crate::config::FontConfig::default(), 1.).0);
        let mut snapshot = screen(379, 78);
        for (n, cell) in snapshot.cells.iter_mut().enumerate() {
            cell.c = (33 + n % 94) as u8 as char;
            cell.flags.set(CellFlags::BOLD, n % 5 == 0);
            if n % 11 == 0 {
                cell.bg = RED;
            }
        }
        let look = Look {
            metrics: cache.metrics(),
            ..look()
        };
        let (mut rows, mut full, mut partial) =
            (Rows::default(), Frame::default(), Frame::default());
        let (mut all, mut one) = (Vec::new(), Vec::new());
        for step in 0..205 {
            let mut damage = [false; 78];
            damage[step % 78] = true;
            put(&mut snapshot, step % 78, step % 379, 'a');
            cache.begin_frame();
            let start = Instant::now();
            build(&snapshot, &look, &mut cache, &mut full);
            let elapsed = start.elapsed();
            let start = Instant::now();
            build_rows(
                &snapshot,
                &look,
                &mut cache,
                &mut partial,
                Some((&mut rows, &damage)),
            );
            let single = start.elapsed();
            assert!(partial == full, "frame {step} differs");
            assert!(!cache.left_out() && !cache.started_over());
            if step >= 5 {
                all.push(elapsed.as_secs_f64() * 1000.);
                one.push(single.as_secs_f64() * 1000.);
            }
        }
        let full = crate::perf::report("CPU full frame", &all);
        let row = crate::perf::report("CPU single row", &one);
        assert!(
            row < full * 0.9 && full < 4.,
            "full {full} ms, one row {row} ms"
        );
    }

    #[test]
    fn blink_and_focus_reuse_text_outside_the_cursor_row() {
        let mut snap = screen(30, 15);
        for cell in &mut snap.cells {
            cell.c = 'a';
        }
        snap.cursor = cursor(2, 8, CursorStyle::Block);
        let (mut rows, mut frame) = (Rows::default(), Frame::default());
        let mut look = look();
        let mut damage = [false; 15];
        damage[2] = true;
        for (step, (visible, focused)) in [(true, true), (false, true), (true, false), (true, true)]
            .into_iter()
            .enumerate()
        {
            look.cursor_shown = visible;
            look.focused = focused;
            let mut glyphs = Fake::default();
            build_rows(
                &snap,
                &look,
                &mut glyphs,
                &mut frame,
                Some((&mut rows, &damage)),
            );
            assert_eq!(frame, built(&snap, &look).0);
            if step != 0 {
                assert_eq!(glyphs.asked.len(), snap.cols, "step {step}");
            }
        }
    }

    #[test]
    fn only_changed_rows_are_rebuilt_and_the_lists_match_a_full_redraw() {
        let mut snapshot = screen(12, 6);
        for row in 0..6 {
            put(&mut snapshot, row, 3, 'z').underline = Underline::Double;
            put(&mut snapshot, row, 5, 'q').bg = RED;
        }
        let mut rows = Rows::default();
        let mut frame = Frame::default();
        let mut look = look();
        for step in 0..9 {
            let mut fake = Fake::default();
            let mut damage = [false; 6];
            match step {
                1 => {
                    put(&mut snapshot, 1, 3, 'y');
                    damage[1] = true;
                }
                2 => snapshot.cursor = cursor(3, 3, CursorStyle::Block),
                3 => snapshot.cursor = cursor(4, 5, CursorStyle::Block),
                // There is no engine damage for overlays or a switch between tabs.
                4 => snapshot.cells[3].flags |= CellFlags::SELECTED,
                5 => look.selection = RED,
                6 => {
                    snapshot.clusters.push("ź".into());
                    snapshot.cells[3].cluster = 1;
                }
                7 => snapshot.clusters[0] = "z̀".into(),
                8 => look.padding.0 += 2,
                _ => (),
            }
            build_rows(
                &snapshot,
                &look,
                &mut fake,
                &mut frame,
                Some((&mut rows, &damage)),
            );
            assert_eq!(frame, built(&snapshot, &look).0, "step {step}");
            if step == 1 {
                assert_eq!(fake.asked.len(), 2);
            }
            if step == 7 {
                assert_eq!(fake.asked[0].1.as_deref(), Some("z̀"));
            }
        }
    }

    #[test]
    fn rectangles_and_quads_have_the_layout_the_gpu_reads() {
        assert_eq!(
            (std::mem::size_of::<Rect>(), std::mem::size_of::<Quad>()),
            (12, 20)
        );
        assert_eq!((MASK, COLOR), (0, 1));
    }

    #[test]
    fn an_empty_screen_is_only_background() {
        let (frame, fake) = built(&screen(80, 24), &look());
        assert_eq!(
            (frame.width, frame.height, frame.background),
            (808, 484, BG)
        );
        assert!(
            frame.under.is_empty()
                && frame.glyphs.is_empty()
                && frame.over.is_empty()
                && fake.asked.is_empty()
        );
        assert_eq!(frame_size(80, 24, &metrics(), (4, 2)), (808, 484));
    }

    #[test]
    fn the_background_is_the_one_the_program_set() {
        // A program can change the default colors; cells in them follow.
        let mut s = screen(80, 24);
        s.background = Rgb::new(40, 40, 60);
        for cell in &mut s.cells {
            cell.bg = s.background;
        }
        put(&mut s, 0, 0, 'a').bg = BG;
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.background, Rgb::new(40, 40, 60));
        assert_eq!(frame.under, [rect(4, 2, 10, 20, BG)]);
    }

    #[test]
    fn text_becomes_glyphs_at_cell_positions() {
        let mut s = screen(80, 24);
        put(&mut s, 1, 2, 'a');
        let (frame, _) = built(&s, &look());
        assert_eq!(
            frame.glyphs,
            [Quad {
                x: 4 + 20 + 1,
                y: 2 + 20 + 3,
                width: 8,
                height: 12,
                u: 97,
                v: 7,
                color: [210, 210, 210, 255],
                kind: MASK
            }]
        );
    }

    #[test]
    fn what_has_no_glyph_draws_none() {
        /// A font without anything.
        struct Empty;
        impl GlyphSource for Empty {
            fn glyph(&mut self, _: char, _: Option<&str>, _: Style, _: u8, _: u8) -> Option<Glyph> {
                None
            }
        }
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').underline = Underline::Single;
        let mut frame = Frame::default();
        build(&s, &look(), &mut Empty, &mut frame);
        assert!(frame.glyphs.is_empty());
        assert_eq!(frame.over.len(), 1, "its underline is still drawn");
    }

    #[test]
    fn backgrounds_become_one_rectangle_per_run() {
        let mut s = screen(80, 24);
        for col in 3..6 {
            put(&mut s, 0, col, 'x').bg = RED;
        }
        put(&mut s, 0, 6, 'y').bg = Rgb::new(0, 90, 0);
        put(&mut s, 1, 3, 'z').bg = RED;
        // To the end of a row, and from the start of the next: two rectangles.
        put(&mut s, 2, 79, ' ').bg = RED;
        put(&mut s, 3, 0, ' ').bg = RED;
        // Two runs of one color with a cell between them.
        put(&mut s, 5, 0, ' ').bg = RED;
        put(&mut s, 5, 2, ' ').bg = RED;
        let (frame, _) = built(&s, &look());
        assert_eq!(
            frame.under,
            [
                rect(34, 2, 30, 20, RED),
                rect(64, 2, 10, 20, Rgb::new(0, 90, 0)),
                rect(34, 22, 10, 20, RED),
                rect(794, 42, 10, 20, RED),
                rect(4, 62, 10, 20, RED),
                rect(4, 102, 10, 20, RED),
                rect(24, 102, 10, 20, RED),
            ]
        );
    }

    #[test]
    fn inverse_swaps_the_colors() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').flags = CellFlags::INVERSE;
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under, [rect(4, 2, 10, 20, FG)]);
        assert_eq!(frame.glyphs[0].color, [10, 10, 10, 255]);
    }

    #[test]
    fn ansi_black_is_visible_but_distinct_from_bright_black() {
        let theme = crate::config::Colors::default();
        assert!(contrast(theme.black, theme.background) >= 3.0);
        assert!(contrast(theme.black, theme.bright_black) >= 1.4);
        assert!(contrast(theme.black, theme.selection) < SELECTED_CONTRAST);
    }

    #[test]
    fn dim_text_moves_a_quarter_of_the_way_to_its_background() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').flags = CellFlags::DIM;
        let cell = put(&mut s, 0, 1, 'b');
        cell.flags = CellFlags::DIM;
        cell.bg = Rgb::new(110, 10, 10);
        // Inverse first, then the selection, then dim: the cell's background color
        // does not stand out against the selection's, so the selection's text color
        // is dimmed towards the selection's.
        put(&mut s, 0, 2, 'c').flags = CellFlags::DIM | CellFlags::INVERSE | CellFlags::SELECTED;
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.glyphs[0].color, [160, 160, 160, 255]);
        assert_eq!(frame.glyphs[1].color, [185, 160, 160, 255]);
        assert_eq!(frame.glyphs[2].color, [188, 188, 212, 255]);
        // Its lines are dim with it.
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, 'a');
        cell.flags = CellFlags::DIM | CellFlags::STRIKEOUT;
        cell.underline = Underline::Single;
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.over[0].color, [160, 160, 160, 255]);
        assert_eq!(frame.over[1].color, [160, 160, 160, 255]);
    }

    #[test]
    fn hidden_text_is_not_drawn_but_its_background_is() {
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, 'a');
        cell.flags = CellFlags::HIDDEN | CellFlags::STRIKEOUT;
        cell.underline = Underline::Single;
        cell.bg = RED;
        let (frame, fake) = built(&s, &look());
        assert!(frame.glyphs.is_empty() && frame.over.is_empty() && fake.asked.is_empty());
        assert_eq!(frame.under.len(), 1);
        // Under the cursor too.
        s.cursor = cursor(0, 0, CursorStyle::Block);
        let (frame, fake) = built(&s, &look());
        assert!(frame.glyphs.is_empty() && frame.over.is_empty() && fake.asked.is_empty());
        assert_eq!(frame.under.len(), 2);
    }

    #[test]
    fn bold_and_italic_ask_for_their_own_glyphs() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').flags = CellFlags::BOLD;
        put(&mut s, 0, 1, 'b').flags = CellFlags::ITALIC | CellFlags::BOLD;
        put(&mut s, 0, 2, 'c');
        put(&mut s, 0, 3, 'd').flags = CellFlags::ITALIC;
        let (_, fake) = built(&s, &look());
        let styles: Vec<(bool, bool)> = fake
            .asked
            .iter()
            .map(|asked| (asked.2.bold, asked.2.italic))
            .collect();
        assert_eq!(
            styles,
            [(true, false), (true, true), (false, false), (false, true)]
        );
    }

    #[test]
    fn a_wide_character_gets_two_cells_and_its_spacer_nothing() {
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, '中');
        cell.flags = CellFlags::WIDE;
        cell.bg = RED;
        put(&mut s, 0, 1, ' ').flags = CellFlags::WIDE_SPACER;
        let (frame, fake) = built(&s, &look());
        assert_eq!(fake.asked, [('中', None, PLAIN, 2, 2)]);
        assert_eq!(frame.glyphs.len(), 1);
        assert_eq!(frame.under, [rect(4, 2, 20, 20, RED)]);
    }

    #[test]
    fn the_lines_of_a_wide_character_span_both_its_cells() {
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, '中');
        cell.flags = CellFlags::WIDE | CellFlags::STRIKEOUT;
        cell.underline = Underline::Single;
        // The second cell says nothing itself, whatever it holds.
        let spacer = put(&mut s, 0, 1, ' ');
        spacer.flags = CellFlags::WIDE_SPACER | CellFlags::STRIKEOUT;
        spacer.underline = Underline::Double;
        let (frame, _) = built(&s, &look());
        assert_eq!(
            frame.over,
            [
                rect(4, 19, 10, 1, FG),
                rect(14, 19, 10, 1, FG),
                rect(4, 12, 10, 1, FG),
                rect(14, 12, 10, 1, FG),
            ]
        );
    }

    #[test]
    fn a_character_followed_by_a_blank_is_offered_its_room() {
        let mut s = screen(4, 1);
        put(&mut s, 0, 0, '\u{f115}');
        put(&mut s, 0, 2, 'a');
        put(&mut s, 0, 3, 'b');
        let (_, fake) = built(&s, &look());
        let rooms: Vec<(u8, u8)> = fake.asked.iter().map(|asked| (asked.3, asked.4)).collect();
        assert_eq!(
            rooms,
            [(1, 2), (1, 1), (1, 1)],
            "a blank follows; a letter follows; the edge follows"
        );
        let mut s = screen(4, 1);
        put(&mut s, 0, 0, 'a');
        put(&mut s, 0, 1, ' ').bg = RED;
        assert_eq!(
            built(&s, &look()).1.asked[0].4,
            1,
            "a blank of another color is not room"
        );
    }

    #[test]
    fn room_is_a_blank_that_looks_like_the_cell_before_it() {
        let asked = |change: &dyn Fn(&mut Snapshot)| {
            let mut s = screen(4, 1);
            put(&mut s, 0, 0, 'a');
            change(&mut s);
            let fake = built(&s, &look()).1;
            (fake.asked[0].3, fake.asked[0].4)
        };
        assert_eq!(asked(&|_| ()), (1, 2));
        // Selected or inverse, a blank has another background.
        assert_eq!(asked(&|s| s.cells[1].flags = CellFlags::SELECTED), (1, 1));
        assert_eq!(asked(&|s| s.cells[1].flags = CellFlags::INVERSE), (1, 1));
        // Both selected, both have the selection's.
        assert_eq!(
            asked(&|s| {
                s.cells[0].flags = CellFlags::SELECTED;
                s.cells[1].flags = CellFlags::SELECTED;
            }),
            (1, 2)
        );
        // A blank that carries a mark is not empty, nor is half a wide character.
        assert_eq!(
            asked(&|s| {
                s.clusters.push(" \u{301}".into());
                s.cells[1].cluster = 1;
            }),
            (1, 1)
        );
        assert_eq!(
            asked(&|s| s.cells[1].flags = CellFlags::WIDE_SPACER),
            (1, 1)
        );
        // A wide character has its two cells and no more.
        assert_eq!(asked(&|s| s.cells[0].flags = CellFlags::WIDE), (2, 2));
    }

    #[test]
    fn clusters_are_passed_on() {
        let mut s = screen(80, 24);
        s.clusters.push("e\u{301}".into());
        put(&mut s, 0, 0, 'e').cluster = 1;
        // A blank with a mark on it is not nothing.
        s.clusters.push(" \u{301}".into());
        put(&mut s, 0, 5, ' ').cluster = 2;
        let (_, fake) = built(&s, &look());
        assert_eq!(fake.asked[0].1.as_deref(), Some("e\u{301}"));
        assert_eq!(fake.asked[1].1.as_deref(), Some(" \u{301}"));
        assert_eq!(fake.asked.len(), 2);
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
        assert_eq!(frame.under, [rect(4, 2, 20, 20, Rgb::new(0, 0, 99))]);
        assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
    }

    #[test]
    fn selected_text_that_would_not_show_takes_a_color_that_does() {
        let theme = crate::config::Colors::default();
        let look = Look {
            selection: theme.selection,
            selection_text: theme.foreground,
            ..look()
        };
        let cell = |fg: Rgb, flags: CellFlags| Cell {
            c: 'x',
            fg,
            bg: theme.background,
            flags,
            underline: Underline::None,
            underline_color: None,
            cluster: 0,
            link: 0,
        };
        let selected = CellFlags::SELECTED;
        for (name, fg, flags, text) in [
            // Too close to the selection's color: the selection's text color.
            ("black", theme.black, selected, theme.foreground),
            (
                "inverse",
                theme.foreground,
                selected | CellFlags::INVERSE,
                theme.foreground,
            ),
            // They stand out: kept.
            ("red", theme.red, selected, theme.red),
            (
                "bright black",
                theme.bright_black,
                selected,
                theme.bright_black,
            ),
            ("foreground", theme.foreground, selected, theme.foreground),
        ] {
            assert_eq!(
                colors(&cell(fg, flags), &look),
                (text, theme.selection),
                "{name}"
            );
        }
        // Not selected: nothing changes.
        assert_eq!(
            colors(&cell(theme.black, CellFlags::empty()), &look),
            (theme.black, theme.background)
        );
        // Dimmed after: a quarter of the way to the selection's color.
        let (dim, _) = colors(&cell(theme.black, selected | CellFlags::DIM), &look);
        let mix = |text: u8, back: u8| ((3 * u16::from(text) + u16::from(back) + 2) / 4) as u8;
        let (f, s) = (theme.foreground, theme.selection);
        assert_eq!(dim, Rgb::new(mix(f.r, s.r), mix(f.g, s.g), mix(f.b, s.b)));
    }

    #[test]
    fn underlines_and_strikeout_are_thin_rectangles_over_the_text() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').underline = Underline::Single;
        let cell = put(&mut s, 0, 1, 'b');
        cell.underline = Underline::Double;
        cell.underline_color = Some(Rgb::new(9, 8, 7));
        put(&mut s, 0, 2, 'c').flags = CellFlags::STRIKEOUT;
        // Both on one cell: the line through the text keeps the text's color.
        let cell = put(&mut s, 0, 3, 'd');
        cell.flags = CellFlags::STRIKEOUT;
        cell.underline = Underline::Single;
        cell.underline_color = Some(Rgb::new(9, 8, 7));
        // A blank can be underlined.
        put(&mut s, 0, 4, ' ').underline = Underline::Single;
        let (frame, _) = built(&s, &look());
        assert_eq!(
            frame.over,
            [
                rect(4, 19, 10, 1, FG),
                rect(14, 19, 10, 1, Rgb::new(9, 8, 7)),
                rect(14, 21, 10, 1, Rgb::new(9, 8, 7)),
                rect(24, 12, 10, 1, FG),
                rect(34, 19, 10, 1, Rgb::new(9, 8, 7)),
                rect(34, 12, 10, 1, FG),
                rect(44, 19, 10, 1, FG),
            ]
        );
    }

    #[test]
    fn underlines_are_moved_up_to_stay_inside_the_cell() {
        // A font twice the size, with its underline at the very bottom.
        let thick = Metrics {
            cell_width: 20,
            cell_height: 40,
            underline_position: 38,
            underline_thickness: 2,
            ..metrics()
        };
        let look = Look {
            metrics: thick,
            padding: (0, 0),
            ..look()
        };
        let lines = |kind| {
            let mut s = screen(4, 2);
            put(&mut s, 1, 1, 'a').underline = kind;
            built(&s, &look).0.over
        };
        assert_eq!(lines(Underline::Single), [rect(20, 78, 20, 2, FG)]);
        assert_eq!(
            lines(Underline::Double),
            [rect(20, 74, 20, 2, FG), rect(20, 78, 20, 2, FG)]
        );
        let dots = lines(Underline::Dotted);
        assert_eq!(dots.len(), 5);
        assert_eq!(
            (dots[0], dots[1]),
            (rect(20, 78, 2, 2, FG), rect(24, 78, 2, 2, FG))
        );
        assert_eq!(
            lines(Underline::Dashed),
            [rect(20, 78, 5, 2, FG), rect(30, 78, 5, 2, FG)]
        );
        let wave = lines(Underline::Curly);
        let rows: Vec<i16> = wave.iter().map(|rect| rect.y).collect();
        assert_eq!(rows.iter().min(), Some(&74));
        assert_eq!(rows.iter().max(), Some(&78));
        assert!(wave.iter().all(|rect| rect.height == 2));
        assert_eq!(
            wave.iter().map(|rect| u32::from(rect.width)).sum::<u32>(),
            20
        );
    }

    #[test]
    fn dotted_dashed_and_curly_underlines_stay_inside_their_cell() {
        for kind in [Underline::Dotted, Underline::Dashed, Underline::Curly] {
            let mut s = screen(80, 24);
            put(&mut s, 2, 5, 'a').underline = kind;
            let (frame, _) = built(&s, &look());
            assert!(frame.over.len() >= 2, "{kind:?}");
            for rect in &frame.over {
                assert!(
                    rect.x >= 54 && rect.x as i32 + rect.width as i32 <= 64,
                    "{kind:?} {rect:?}"
                );
                assert!(
                    rect.y >= 42 + 10 && rect.y as i32 + rect.height as i32 <= 62,
                    "{kind:?} {rect:?}"
                );
            }
            let covered: u32 = frame.over.iter().map(|rect| rect.width as u32).sum();
            assert!(covered <= 10, "{kind:?} covers each column at most once");
            if kind == Underline::Curly {
                let rows: std::collections::BTreeSet<i16> =
                    frame.over.iter().map(|rect| rect.y).collect();
                assert!(rows.len() >= 2, "a wave, not a line");
                assert_eq!(covered, 10);
            } else {
                assert!(covered < 10, "{kind:?} has gaps");
            }
        }
    }

    #[test]
    fn a_wave_goes_down_and_comes_back_within_its_cell() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').underline = Underline::Curly;
        put(&mut s, 0, 1, 'b').underline = Underline::Curly;
        let (frame, _) = built(&s, &look());
        // Column by column, how far below the top of the wave.
        let mut depth = [9; 20];
        for rect in &frame.over {
            for x in rect.x..rect.x + rect.width as i16 {
                depth[(x - 4) as usize] = rect.y - 19;
            }
        }
        assert_eq!(depth[..10], [0, 1, 1, 1, 2, 2, 1, 1, 1, 0]);
        assert_eq!(
            depth[10..],
            depth[..10],
            "the next cell goes on where this one ends"
        );
    }

    #[test]
    fn the_narrowest_cells_still_get_their_lines() {
        // Nothing divides by a cell's size, loops over a thickness of nothing or
        // draws outside its cell.
        let sizes = [
            (1, 1, 1),
            (2, 3, 1),
            (3, 2, 0),
            (1, 1, 9),
            (17, 1, 1),
            (5, 9, 2),
        ];
        for (width, height, thickness) in sizes {
            let tiny = Metrics {
                cell_width: width,
                cell_height: height,
                baseline: 0,
                underline_position: height,
                underline_thickness: thickness,
                strikeout_position: height,
                stroke: 4,
            };
            let look = Look {
                metrics: tiny,
                padding: (0, 0),
                ..look()
            };
            // There is something, all of it in the cell at row 1, column 1.
            let check = |frame: &Frame, what: &str| {
                let rects: Vec<&Rect> = frame.over.iter().chain(&frame.under).collect();
                assert!(!rects.is_empty(), "{what} at {width}x{height}");
                for rect in rects {
                    let (x, y) = (i64::from(rect.x), i64::from(rect.y));
                    let inside = x >= i64::from(width)
                        && x + i64::from(rect.width) <= 2 * i64::from(width)
                        && y >= i64::from(height)
                        && y + i64::from(rect.height) <= 2 * i64::from(height);
                    assert!(inside, "{what} at {width}x{height}: {rect:?}");
                    assert!(rect.width > 0 && rect.height > 0, "{what}: {rect:?}");
                }
            };
            let kinds = [
                Underline::Single,
                Underline::Double,
                Underline::Dotted,
                Underline::Dashed,
                Underline::Curly,
            ];
            for kind in kinds {
                let mut s = screen(2, 2);
                put(&mut s, 1, 1, 'a').underline = kind;
                check(&built(&s, &look).0, &format!("{kind:?}"));
            }
            let mut s = screen(2, 2);
            put(&mut s, 1, 1, 'a').flags = CellFlags::STRIKEOUT;
            check(&built(&s, &look).0, "a line through the text");
            for style in [
                CursorStyle::Block,
                CursorStyle::Beam,
                CursorStyle::Underline,
            ] {
                for focused in [true, false] {
                    let mut s = screen(2, 2);
                    s.cursor = cursor(1, 1, style);
                    let look = Look { focused, ..look };
                    check(&built(&s, &look).0, &format!("{style:?} cursor"));
                }
            }
        }
    }

    #[test]
    fn cells_beyond_the_grid_are_not_drawn() {
        // A third row of cells in a grid of two.
        let mut s = screen(2, 2);
        let mut more = screen(2, 1).cells;
        more[0].c = 'x';
        more[1].bg = RED;
        s.cells.append(&mut more);
        s.cursor = cursor(2, 0, CursorStyle::Block);
        let (frame, fake) = built(&s, &look());
        assert!(frame.under.is_empty() && frame.glyphs.is_empty() && fake.asked.is_empty());
    }

    #[test]
    fn cells_without_a_size_draw_nothing() {
        for (width, height) in [(0, 20), (10, 0), (0, 0)] {
            let look = Look {
                metrics: Metrics {
                    cell_width: width,
                    cell_height: height,
                    ..metrics()
                },
                ..look()
            };
            let mut s = screen(2, 2);
            let cell = put(&mut s, 0, 0, 'a');
            cell.underline = Underline::Curly;
            cell.flags = CellFlags::STRIKEOUT;
            cell.bg = RED;
            s.cursor = cursor(0, 0, CursorStyle::Block);
            let (frame, fake) = built(&s, &look);
            assert!(frame.under.is_empty() && frame.glyphs.is_empty() && frame.over.is_empty());
            assert!(fake.asked.is_empty());
            assert!(frame.width >= 1 && frame.height >= 1);
        }
    }

    #[test]
    fn the_block_cursor_covers_its_cell_and_recolors_the_text() {
        let mut s = screen(80, 24);
        put(&mut s, 1, 2, 'a');
        s.cursor = cursor(1, 2, CursorStyle::Block);
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under, [rect(24, 22, 10, 20, Rgb::new(200, 200, 200))]);
        assert_eq!(frame.glyphs[0].color, [1, 1, 1, 255]);
        assert!(frame.over.is_empty());
        s.cursor_color = Some(Rgb::new(5, 6, 7));
        assert_eq!(built(&s, &look()).0.under[0].color, [5, 6, 7, 255]);
    }

    #[test]
    fn the_block_cursor_lies_over_backgrounds_and_under_the_lines_of_its_cell() {
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, 'a');
        cell.bg = RED;
        cell.flags = CellFlags::DIM | CellFlags::SELECTED | CellFlags::STRIKEOUT;
        cell.underline = Underline::Single;
        put(&mut s, 1, 0, 'b').bg = RED;
        s.cursor = cursor(0, 0, CursorStyle::Block);
        let (frame, _) = built(&s, &look());
        assert_eq!(
            frame.under,
            [
                rect(4, 2, 10, 20, Rgb::new(0, 0, 99)),
                rect(4, 22, 10, 20, RED),
                rect(4, 2, 10, 20, Rgb::new(200, 200, 200)),
            ],
            "after every background"
        );
        // The text on the cursor has the cursor's text color, not dimmed, and so
        // have its lines.
        assert_eq!(frame.glyphs[0].color, [1, 1, 1, 255]);
        assert_eq!(
            frame.over,
            [
                rect(4, 19, 10, 1, Rgb::new(1, 1, 1)),
                rect(4, 12, 10, 1, Rgb::new(1, 1, 1))
            ]
        );
        assert_eq!(
            frame.glyphs[1].color,
            [210, 210, 210, 255],
            "only that cell"
        );
    }

    #[test]
    fn a_cursor_that_is_off_or_outside_draws_nothing() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a');
        s.cursor = Some(ScreenCursor {
            row: 0,
            col: 0,
            style: CursorStyle::Block,
            blinking: true,
        });
        let hidden = Look {
            cursor_shown: false,
            ..look()
        };
        let (frame, _) = built(&s, &hidden);
        assert!(frame.under.is_empty() && frame.over.is_empty());
        assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
        for (row, col) in [(24, 0), (0, 80), (usize::MAX, usize::MAX), (usize::MAX, 0)] {
            s.cursor = cursor(row, col, CursorStyle::Block);
            let (frame, _) = built(&s, &look());
            assert!(frame.under.is_empty() && frame.over.is_empty());
        }
    }

    #[test]
    fn without_focus_the_cursor_is_an_outline() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a');
        for style in [
            CursorStyle::Block,
            CursorStyle::Beam,
            CursorStyle::Underline,
        ] {
            s.cursor = cursor(0, 0, style);
            let unfocused = Look {
                focused: false,
                ..look()
            };
            let (frame, _) = built(&s, &unfocused);
            assert!(frame.under.is_empty());
            assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
            let color = Rgb::new(200, 200, 200);
            assert_eq!(
                frame.over,
                [
                    rect(4, 2, 10, 1, color),
                    rect(4, 21, 10, 1, color),
                    rect(4, 3, 1, 18, color),
                    rect(13, 3, 1, 18, color),
                ]
            );
        }
    }

    #[test]
    fn an_outline_is_as_thick_as_the_lines_of_boxes() {
        let mut s = screen(80, 24);
        s.cursor = cursor(0, 0, CursorStyle::Block);
        let outline = |stroke: u32| {
            let look = Look {
                metrics: Metrics {
                    stroke,
                    ..metrics()
                },
                focused: false,
                ..look()
            };
            built(&s, &look).0.over
        };
        let color = Rgb::new(200, 200, 200);
        assert_eq!(
            outline(2),
            [
                rect(4, 2, 10, 2, color),
                rect(4, 20, 10, 2, color),
                rect(4, 4, 2, 16, color),
                rect(12, 4, 2, 16, color),
            ]
        );
        // Never thinner than a pixel.
        assert_eq!(outline(0), outline(1));
        assert_eq!(outline(0).len(), 4);
    }

    #[test]
    fn the_beam_and_underline_cursors_are_thin() {
        let mut s = screen(80, 24);
        s.cursor = cursor(0, 1, CursorStyle::Beam);
        let color = Rgb::new(200, 200, 200);
        assert_eq!(built(&s, &look()).0.over, [rect(14, 2, 2, 20, color)]);
        s.cursor = cursor(0, 1, CursorStyle::Underline);
        assert_eq!(built(&s, &look()).0.over, [rect(14, 20, 10, 2, color)]);
        // They leave the text its color, and are drawn after its lines.
        let cell = put(&mut s, 0, 1, 'a');
        cell.underline = Underline::Single;
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.glyphs[0].color, [210, 210, 210, 255]);
        assert_eq!(
            frame.over,
            [rect(14, 19, 10, 1, FG), rect(14, 20, 10, 2, color)]
        );
        assert!(frame.under.is_empty());
        // In a cell 17 pixels wide they are 3 thick; in the narrowest, 1.
        let sizes: [(u16, u16); 5] = [(17, 3), (2, 1), (9, 2), (8, 1), (3, 1)];
        for (width, thickness) in sizes {
            let look = Look {
                metrics: Metrics {
                    cell_width: width.into(),
                    ..metrics()
                },
                ..look()
            };
            let mut s = screen(2, 1);
            s.cursor = cursor(0, 0, CursorStyle::Beam);
            assert_eq!(built(&s, &look).0.over, [rect(4, 2, thickness, 20, color)]);
            s.cursor = cursor(0, 0, CursorStyle::Underline);
            assert_eq!(
                built(&s, &look).0.over,
                [rect(4, 22 - thickness as i16, width, thickness, color)]
            );
        }
    }

    #[test]
    fn a_cursor_of_the_color_behind_it_takes_the_color_of_the_text() {
        // With the colors a config has by default the cursor is as light as the
        // text, and so is a cell in inverse video behind its text: a cursor of
        // that color would not be seen on it.
        let look = Look {
            cursor: FG,
            cursor_text: BG,
            ..look()
        };
        let (light, dark) = ([210, 210, 210, 255], [10, 10, 10, 255]);
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').flags = CellFlags::INVERSE;
        s.cursor = cursor(0, 0, CursorStyle::Block);
        let (frame, _) = built(&s, &look);
        assert_eq!(
            frame.under,
            [rect(4, 2, 10, 20, FG), rect(4, 2, 10, 20, BG)],
            "a block of the text's color"
        );
        assert_eq!(frame.glyphs[0].color, light, "and on it, of the cell's");

        // The other shapes leave the text as it was.
        s.cursor = cursor(0, 0, CursorStyle::Beam);
        let (frame, _) = built(&s, &look);
        assert_eq!(frame.over, [rect(4, 2, 2, 20, BG)]);
        assert_eq!(frame.glyphs[0].color, dark);
        s.cursor = cursor(0, 0, CursorStyle::Underline);
        assert_eq!(built(&s, &look).0.over, [rect(4, 20, 10, 2, BG)]);
        let unfocused = Look {
            focused: false,
            ..look
        };
        let outline = built(&s, &unfocused).0.over;
        assert_eq!(outline.len(), 4);
        assert!(outline.iter().all(|line| line.color == dark));

        // It is the color the cell is drawn in that counts: a selected cell is
        // drawn in the selection's, and a wide character is where it begins.
        s.cursor = cursor(0, 0, CursorStyle::Block);
        s.cells[0].flags |= CellFlags::SELECTED;
        let own = [
            rect(4, 2, 10, 20, Rgb::new(0, 0, 99)),
            rect(4, 2, 10, 20, FG),
        ];
        assert_eq!(built(&s, &look).0.under, own);
        let selected = Look {
            cursor: Rgb::new(0, 0, 99),
            ..look
        };
        // The cell's text is the selection's text color: its own would not show.
        let (frame, _) = built(&s, &selected);
        assert_eq!(frame.under[1], rect(4, 2, 10, 20, Rgb::new(250, 250, 250)));
        assert_eq!(frame.glyphs[0].color, [0, 0, 99, 255]);
        let mut s = screen(80, 24);
        put(&mut s, 0, 3, '中').flags = CellFlags::WIDE | CellFlags::INVERSE;
        put(&mut s, 0, 4, ' ').flags = CellFlags::WIDE_SPACER;
        s.cursor = cursor(0, 4, CursorStyle::Block);
        let (frame, _) = built(&s, &look);
        assert_eq!(frame.under.last(), Some(&rect(34, 2, 20, 20, BG)));
        assert_eq!(frame.glyphs[0].color, light);

        // A color the program gave the cursor is treated the same.
        let mut s = screen(80, 24);
        put(&mut s, 0, 0, 'a').bg = RED;
        s.cursor = cursor(0, 0, CursorStyle::Block);
        s.cursor_color = Some(RED);
        let (frame, _) = built(&s, &look);
        assert_eq!(frame.under[1], rect(4, 2, 10, 20, FG));
        assert_eq!(frame.glyphs[0].color, [90, 0, 0, 255]);
        // Everywhere else the cursor has its own colors.
        s.cursor_color = None;
        let (frame, _) = built(&s, &look);
        assert_eq!(frame.under[1], rect(4, 2, 10, 20, FG));
        assert_eq!(frame.glyphs[0].color, dark);
    }

    #[test]
    fn the_cursor_on_a_wide_character_covers_both_cells() {
        let mut s = screen(80, 24);
        put(&mut s, 0, 3, '中').flags = CellFlags::WIDE;
        put(&mut s, 0, 4, ' ').flags = CellFlags::WIDE_SPACER;
        let color = Rgb::new(200, 200, 200);
        for col in [3, 4] {
            s.cursor = cursor(0, col, CursorStyle::Block);
            let (frame, _) = built(&s, &look());
            assert_eq!(
                frame.under,
                [rect(34, 2, 20, 20, color)],
                "cursor at column {col}"
            );
            assert_eq!(frame.glyphs[0].color, [1, 1, 1, 255]);
            // The other shapes: an outline around both, a beam before the
            // character, a line under both.
            let unfocused = Look {
                focused: false,
                ..look()
            };
            let outline = built(&s, &unfocused).0.over;
            assert_eq!(
                (outline[0], outline[3]),
                (rect(34, 2, 20, 1, color), rect(53, 3, 1, 18, color))
            );
            s.cursor = cursor(0, col, CursorStyle::Beam);
            assert_eq!(built(&s, &look()).0.over, [rect(34, 2, 2, 20, color)]);
            s.cursor = cursor(0, col, CursorStyle::Underline);
            assert_eq!(built(&s, &look()).0.over, [rect(34, 20, 20, 2, color)]);
        }
    }

    #[test]
    fn broken_wide_characters_and_clusters_are_harmless() {
        let mut s = screen(3, 2);
        put(&mut s, 0, 2, '中').flags = CellFlags::WIDE; // no cell to its right
        put(&mut s, 1, 0, ' ').flags = CellFlags::WIDE_SPACER; // nothing to its left
        put(&mut s, 1, 1, 'e').cluster = 99; // points nowhere
        s.cursor = cursor(1, 0, CursorStyle::Block);
        let (frame, fake) = built(&s, &look());
        assert_eq!(
            fake.asked,
            [('中', None, PLAIN, 1, 1), ('e', None, PLAIN, 1, 2)]
        );
        assert_eq!(frame.glyphs.len(), 2);
        assert_eq!(
            frame.under,
            [rect(4, 22, 10, 20, Rgb::new(200, 200, 200))],
            "the cursor"
        );
        // A second half after a character that is not wide stays a cell of its own.
        let mut s = screen(3, 1);
        put(&mut s, 0, 0, 'a').bg = RED;
        put(&mut s, 0, 1, ' ').flags = CellFlags::WIDE_SPACER;
        s.cursor = cursor(0, 1, CursorStyle::Block);
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under[1], rect(14, 2, 10, 20, Rgb::new(200, 200, 200)));
        // A second half at the start of a row has its own background.
        let mut s = screen(3, 1);
        let cell = put(&mut s, 0, 0, ' ');
        cell.flags = CellFlags::WIDE_SPACER;
        cell.bg = RED;
        assert_eq!(built(&s, &look()).0.under, [rect(4, 2, 10, 20, RED)]);
        // The cursor on a wide character at the end of a screen cut short is one
        // cell wide,
        let mut s = screen(4, 4);
        s.cells.truncate(6);
        put(&mut s, 1, 1, '中').flags = CellFlags::WIDE;
        s.cursor = cursor(1, 1, CursorStyle::Block);
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under, [rect(14, 22, 10, 20, Rgb::new(200, 200, 200))]);
        // and so it is at the edge, whatever the next row starts with.
        let mut s = screen(3, 2);
        put(&mut s, 0, 2, '中').flags = CellFlags::WIDE;
        s.cursor = cursor(0, 2, CursorStyle::Block);
        let (frame, _) = built(&s, &look());
        assert_eq!(frame.under, [rect(24, 2, 10, 20, Rgb::new(200, 200, 200))]);
    }

    #[test]
    fn a_grid_with_no_cells_gives_an_empty_frame() {
        for (cols, rows) in [(0, 0), (0, 5), (5, 0)] {
            let mut s = screen(cols, rows);
            s.cursor = cursor(0, 0, CursorStyle::Block);
            let bare = Look {
                padding: (0, 0),
                ..look()
            };
            let (frame, _) = built(&s, &bare);
            assert!(frame.width >= 1 && frame.height >= 1);
            assert!(frame.under.is_empty() && frame.glyphs.is_empty() && frame.over.is_empty());
        }
        let mut short = screen(4, 4);
        short.cells.truncate(6);
        put(&mut short, 1, 1, 'a');
        short.cursor = cursor(3, 3, CursorStyle::Block);
        let (frame, fake) = built(&short, &look());
        assert_eq!(
            fake.asked,
            [('a', None, PLAIN, 1, 1)],
            "its row ends with it"
        );
        assert!(frame.under.is_empty(), "no cell, no cursor");
        // More rows and columns than a program could have: nothing is counted
        // that is not there.
        let places = [
            (usize::MAX, usize::MAX, usize::MAX - 1, usize::MAX - 1),
            // Counting these cells would come round to the first ones again.
            (1 << (usize::BITS - 1), usize::MAX, 2, 1),
            (usize::MAX, 2, 1, 2),
        ];
        for (cols, rows, row, col) in places {
            let mut vast = screen(2, 2);
            (vast.cols, vast.rows) = (cols, rows);
            vast.cursor = cursor(row, col, CursorStyle::Block);
            let (frame, _) = built(&vast, &look());
            assert_eq!(frame.width, u32::MAX);
            assert!(frame.under.is_empty(), "{cols} by {rows}");
        }
        let mut huge = screen(5000, 1);
        put(&mut huge, 0, 4999, 'a').bg = RED;
        let (frame, _) = built(&huge, &look());
        assert_eq!(frame.glyphs[0].x, i16::MAX, "clamped, not wrapped");
        assert_eq!(frame.under[0].x, i16::MAX);
        // A run of background wider than a rectangle can say.
        let mut long = screen(7000, 1);
        for cell in &mut long.cells {
            cell.bg = RED;
        }
        let (frame, _) = built(&long, &look());
        assert_eq!(frame.under, [rect(4, 2, u16::MAX, 20, RED)]);
    }

    #[test]
    fn a_frame_is_refilled_not_added_to() {
        let mut s = screen(80, 24);
        let cell = put(&mut s, 0, 0, 'a');
        cell.underline = Underline::Single;
        cell.bg = RED;
        let mut frame = Frame::default();
        let mut fake = Fake::default();
        build(&s, &look(), &mut fake, &mut frame);
        build(&s, &look(), &mut fake, &mut frame);
        assert_eq!(
            (frame.under.len(), frame.glyphs.len(), frame.over.len()),
            (1, 1, 1)
        );
    }

    #[test]
    fn a_frame_is_at_least_a_pixel_and_never_overflows() {
        assert_eq!(frame_size(0, 0, &metrics(), (0, 0)), (1, 1));
        assert_eq!(frame_size(0, 3, &metrics(), (2, 0)), (4, 60));
        assert_eq!(
            frame_size(usize::MAX, usize::MAX, &metrics(), (u32::MAX, u32::MAX)),
            (u32::MAX, u32::MAX)
        );
    }
}

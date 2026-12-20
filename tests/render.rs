//! Whole pictures: what a program wrote goes in, pixels come out.

use std::collections::HashSet;
use std::ffi::c_void;
use std::io::Write;
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_metal::{
    MTLCommandBuffer, MTLDevice, MTLOrigin, MTLPixelFormat, MTLRegion, MTLSize, MTLStorageMode,
    MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use termy::config::{Colors, Config, CursorConfig, CursorStyle, Rgb};
use termy::render::{CommandBuffer, Geometry, Image, Renderer, Texture, View};
use termy::session::palette::Palette;
use termy::session::{CellFlags, Snapshot, ViewPoint, replay_snapshot};

/// Menlo 14 at one pixel a point: cells of 9 by 17 pixels.
const CELL: (u32, u32) = (9, 17);
/// The default space around the cells.
const PADDING: (u32, u32) = (12, 10);

/// The defaults, with a font every Mac has and no others.
fn config() -> Config {
    let mut config = Config::default();
    config.font.family = "Menlo".into();
    config.font.style = "Regular".into();
    config.font.fallback.clear();
    config
}

fn renderer() -> Renderer {
    let (renderer, warning) = Renderer::new(&config(), 1.0).unwrap();
    assert_eq!(warning, None);
    renderer
}

fn replay(bytes: &[u8], cols: u16, rows: u16, cursor: CursorStyle) -> Snapshot {
    let palette = Palette::from_config(&Colors::default());
    let cursor = CursorConfig {
        style: cursor,
        ..CursorConfig::default()
    };
    replay_snapshot(bytes, cols, rows, 0, &palette, cursor)
}

fn shot(bytes: &[u8]) -> Snapshot {
    replay(bytes, 20, 4, CursorStyle::Block)
}

const NO_CURSOR: View = View {
    cursor_shown: false,
    focused: true,
};

/// The pixels of a cell, row after row.
fn cell(image: &Image, row: u32, col: u32) -> Vec<Rgb> {
    let (left, top) = (PADDING.0 + col * CELL.0, PADDING.1 + row * CELL.1);
    (0..CELL.1)
        .flat_map(|y| (0..CELL.0).map(move |x| (x, y)))
        .map(|(x, y)| image.pixel(left + x, top + y))
        .collect()
}

#[test]
fn text_shows_up_where_it_was_printed_and_nowhere_else() {
    let mut renderer = renderer();
    let metrics = renderer.metrics();
    assert_eq!((metrics.cell_width, metrics.cell_height), CELL);
    let image = renderer.image(&shot(b"hello"), NO_CURSOR).unwrap();
    assert_eq!((image.width, image.height), renderer.size_for(20, 4));
    assert_eq!((image.width, image.height), (20 * 9 + 24, 4 * 17 + 20));
    let background = Colors::default().background;
    for col in 0..5 {
        let inked = cell(&image, 0, col)
            .iter()
            .any(|&pixel| pixel != background);
        assert!(inked, "column {col}");
    }
    assert!(cell(&image, 0, 5).iter().all(|&pixel| pixel == background));
    assert!(cell(&image, 1, 0).iter().all(|&pixel| pixel == background));
    assert_eq!(image.pixel(0, 0), background, "the padding");
    // The strongest pixel of a letter is nearly the text color.
    let brightest = cell(&image, 0, 0)
        .into_iter()
        .max_by_key(|pixel| pixel.g)
        .unwrap();
    assert!(brightest.g > 120, "{brightest:?}");
}

#[test]
fn colors_and_the_cursor_are_drawn() {
    let mut renderer = renderer();
    let screen = shot(b"\x1b[41m  \x1b[0m\x1b[7mx\x1b[0m\r\n");
    let image = renderer.image(&screen, View::default()).unwrap();
    let colors = Colors::default();
    assert!(cell(&image, 0, 0).iter().all(|&pixel| pixel == colors.red));
    let inverse = cell(&image, 0, 2);
    let lit = inverse.iter().filter(|&&pixel| pixel == colors.foreground);
    assert!(lit.count() > 60, "inverse: mostly foreground");
    let cursor = cell(&image, 1, 0);
    assert!(
        cursor.iter().all(|&pixel| pixel == colors.cursor),
        "the block cursor on an empty cell"
    );
    let hidden = renderer.image(&shot(b"\r\n"), NO_CURSOR).unwrap();
    let background = colors.background;
    assert!(cell(&hidden, 1, 0).iter().all(|&pixel| pixel == background));
}

#[test]
fn the_cursor_shows_on_inverse_video() {
    // With the default colors the cursor is the color of the text, which is what
    // a cell in inverse video has behind its character.
    let mut renderer = renderer();
    let colors = Colors::default();
    assert_eq!(colors.cursor, colors.foreground);
    let count = |cell: &[Rgb], color: Rgb| cell.iter().filter(|&&pixel| pixel == color).count();
    for (style, least) in [
        (CursorStyle::Block, 80),
        (CursorStyle::Beam, 20),
        (CursorStyle::Underline, 14),
    ] {
        let screen = replay(b"\x1b[7mX\x1b[0m\r", 20, 4, style);
        // Without the cursor only the middle of the letter's strokes is as dark
        // as the background.
        let hidden = renderer.image(&screen, NO_CURSOR).unwrap();
        let letter = count(&cell(&hidden, 0, 0), colors.background);
        assert!(letter < 10, "{style:?}: {letter}");
        let shown = renderer.image(&screen, View::default()).unwrap();
        let dark = count(&cell(&shown, 0, 0), colors.background);
        assert!(dark >= least, "{style:?}: {dark} pixels of the cursor");
    }
    // The outline of a window without the keyboard, too.
    let screen = shot(b"\x1b[7mX\x1b[0m\r");
    let unfocused = View {
        cursor_shown: true,
        focused: false,
    };
    let outline = renderer.image(&screen, unfocused).unwrap();
    let outline = cell(&outline, 0, 0);
    assert_eq!(outline[0], colors.background);
    assert_eq!(outline[outline.len() - 1], colors.background);
}

#[test]
fn a_window_without_the_keyboard_shows_the_cursor_as_an_outline() {
    let mut renderer = renderer();
    let colors = Colors::default();
    let unfocused = View {
        cursor_shown: true,
        focused: false,
    };
    let image = renderer.image(&shot(b""), unfocused).unwrap();
    let cursor = cell(&image, 0, 0);
    let at = |x: u32, y: u32| cursor[(y * CELL.0 + x) as usize];
    assert_eq!(at(0, 0), colors.cursor);
    assert_eq!(at(CELL.0 - 1, CELL.1 - 1), colors.cursor);
    assert_eq!(at(4, 8), colors.background);
    let focused = renderer.image(&shot(b""), View::default()).unwrap();
    assert_eq!(cell(&focused, 0, 0)[8 * 9 + 4], colors.cursor);
}

#[test]
fn box_characters_join_across_cells() {
    let mut renderer = renderer();
    let screen = shot("┌──┐\r\n│  │\r\n└──┘".as_bytes());
    let image = renderer.image(&screen, NO_CURSOR).unwrap();
    let foreground = Colors::default().foreground;
    // The top edge: one unbroken row of foreground pixels from the middle of cell
    // 0 to the middle of cell 3.
    let y = 10 + 8;
    for x in (12 + 4)..=(12 + 3 * 9 + 4) {
        assert_eq!(image.pixel(x, y), foreground, "x {x}");
    }
    // The left edge: one unbroken column from the middle of row 0 to the middle of
    // row 2.
    for y in (10 + 8)..=(10 + 2 * 17 + 8) {
        assert_eq!(image.pixel(12 + 4, y), foreground, "y {y}");
    }
}

#[test]
fn the_same_screen_twice_gives_the_same_picture() {
    let mut renderer = renderer();
    let snapshot = shot("a\u{301} 中 😀 \x1b[1mbold\x1b[0m".as_bytes());
    let first = renderer.image(&snapshot, View::default()).unwrap();
    let second = renderer.image(&snapshot, View::default()).unwrap();
    assert!(first == second);
    let fresh = self::renderer().image(&snapshot, View::default()).unwrap();
    assert!(fresh == first, "a fresh renderer agrees");
}

#[test]
fn a_screen_of_every_kind_of_cell_draws() {
    // Review focus, end to end: nothing here may panic.
    let mut renderer = renderer();
    let mut bytes = Vec::new();
    let characters = ('\u{20}'..='\u{7e}')
        .chain('\u{a0}'..='\u{17f}')
        .chain('\u{2500}'..='\u{259f}')
        .chain(['中', '😀', '\u{f115}', '\u{378}', '\u{10fffd}']);
    for c in characters {
        let n = c as u32;
        let colors = format!("\x1b[{};{};4:{}m{c}", 30 + n % 8, 40 + n % 8, n % 6);
        bytes.extend(colors.bytes());
    }
    let snapshot = replay(&bytes, 40, 30, CursorStyle::Block);
    let image = renderer.image(&snapshot, View::default()).unwrap();
    assert_eq!((image.width, image.height), renderer.size_for(40, 30));
    let empty = replay(b"", 1, 1, CursorStyle::Beam);
    // A session is never narrower than two cells, but a snapshot can be.
    let image = renderer.image(&empty, View::default()).unwrap();
    assert_eq!(image.width, empty.cols as u32 * 9 + 24);
}

#[test]
fn the_rect_of_a_cell_is_where_the_renderer_draws_it() {
    let mut renderer = renderer();
    let geometry = renderer.geometry();
    assert_eq!(
        geometry,
        Geometry {
            cell: CELL,
            padding: PADDING
        }
    );
    assert_eq!(renderer.size_for(20, 4), geometry.size_for(20, 4));

    // One cell with a background of its own, and no cursor to share its color.
    let red = Colors::default().red;
    let snapshot = shot(b"\x1b[2;5H\x1b[41m \x1b[0m");
    let image = renderer.image(&snapshot, NO_CURSOR).unwrap();
    assert_eq!((image.width, image.height), geometry.size_for(20, 4));
    let drawn: HashSet<(u32, u32)> = (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .filter(|&(x, y)| image.pixel(x, y) == red)
        .collect();
    let (left, top, width, height) = geometry.cell_rect(ViewPoint { row: 1, col: 4 });
    let rect: HashSet<(u32, u32)> = (top..top + height)
        .flat_map(|y| (left..left + width).map(move |x| (x, y)))
        .collect();
    assert_eq!((width, height), CELL);
    assert_eq!(drawn, rect);
    // And a point on that cell is found to be on it.
    let middle = (f64::from(left) + 4.0, f64::from(top) + 8.0);
    assert_eq!(
        geometry.cell_at(middle.0, middle.1, 20, 4).0,
        ViewPoint { row: 1, col: 4 }
    );
}

#[test]
fn the_scale_multiplies_the_font_and_the_padding() {
    let (renderer, _) = Renderer::new(&config(), 2.0).unwrap();
    let metrics = renderer.metrics();
    // Menlo at 28 pixels.
    assert_eq!((metrics.cell_width, metrics.cell_height), (17, 33));
    assert_eq!(renderer.size_for(20, 4), (20 * 17 + 48, 4 * 33 + 40));
    let mut config = config();
    config.window.padding = [0.4, 1.5];
    let (renderer, _) = Renderer::new(&config, 1.0).unwrap();
    assert_eq!(
        renderer.size_for(1, 1),
        (9, 17 + 4),
        "rounded to whole pixels"
    );
    assert_eq!(renderer.size_for(0, 0), (1, 4), "never without a pixel");
}

#[test]
fn the_colors_around_the_text_come_from_the_config() {
    let mut config = config();
    config.colors.cursor = Rgb::new(1, 2, 3);
    config.colors.cursor_text = Rgb::new(250, 0, 250);
    config.colors.selection = Rgb::new(0, 99, 0);
    let (mut renderer, _) = Renderer::new(&config, 1.0).unwrap();
    // The cursor stands on the X, and the cell after it is selected.
    let mut screen = shot(b"X\x08");
    screen.cells[1].flags |= CellFlags::SELECTED;
    let image = renderer.image(&screen, View::default()).unwrap();
    let cursor = cell(&image, 0, 0);
    assert_eq!(cursor[0], Rgb::new(1, 2, 3));
    assert!(
        cursor.contains(&Rgb::new(250, 0, 250)),
        "the letter under it"
    );
    let selected = cell(&image, 0, 1);
    assert!(selected.iter().all(|&pixel| pixel == Rgb::new(0, 99, 0)));
}

#[test]
fn a_font_that_is_not_installed_is_said_and_stood_in_for() {
    let mut config = config();
    config.font.family = "No Such Font Of Termy".into();
    let (mut renderer, warning) = Renderer::new(&config, 1.0).unwrap();
    let warning = warning.expect("a warning");
    assert!(warning.contains("No Such Font Of Termy"), "{warning}");
    let image = renderer.image(&shot(b"hello"), NO_CURSOR).unwrap();
    let background = Colors::default().background;
    assert!(cell(&image, 0, 0).iter().any(|&pixel| pixel != background));
}

#[test]
fn a_picture_that_makes_an_atlas_grow_is_whole() {
    // Letters 200 pixels high: all of these do not fit the atlas a renderer starts
    // with, so it starts over with a larger one half-way through the screen.
    let mut config = config();
    config.font.size = 100.0;
    let (mut renderer, _) = Renderer::new(&config, 2.0).unwrap();
    let text: String = ('!'..='~').collect();
    let snapshot = replay(text.as_bytes(), 32, 3, CursorStyle::Block);
    let first = renderer.image(&snapshot, NO_CURSOR).unwrap();
    // Drawn again, with every letter in the atlas by now, it is the same picture.
    let second = renderer.image(&snapshot, NO_CURSOR).unwrap();
    assert!(
        first == second,
        "the first picture had letters in the wrong places"
    );
    let metrics = renderer.metrics();
    let background = Colors::default().background;
    for (i, c) in text.chars().enumerate() {
        let (row, col) = (i as u32 / 32, i as u32 % 32);
        let (left, top) = (
            24 + col * metrics.cell_width,
            20 + row * metrics.cell_height,
        );
        let inked = (0..metrics.cell_height)
            .flat_map(|y| (0..metrics.cell_width).map(move |x| (x, y)))
            .any(|(x, y)| first.pixel(left + x, top + y) != background);
        assert!(inked, "{c:?} is missing");
    }
}

#[test]
fn a_screen_too_large_for_a_picture_is_an_error() {
    let mut renderer = renderer();
    // 2000 cells of 9 pixels are more than a texture is wide.
    let wide = replay(b"x", 2000, 2, CursorStyle::Block);
    let error = renderer.image(&wide, View::default()).unwrap_err();
    assert!(error.contains("18024"), "{error}");
    // The renderer is as good as before.
    let image = renderer.image(&shot(b"hello"), NO_CURSOR).unwrap();
    assert_eq!(image.width, 204);
}

/// The look page on its screen of 100 by 30: `cat tests/fixtures/look.txt` shows it.
fn look_page() -> Snapshot {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/look.txt");
    replay(&std::fs::read(path).unwrap(), 100, 30, CursorStyle::Block)
}

/// Where the pixels of a cell begin.
fn corner(row: u32, col: u32) -> (u32, u32) {
    (PADDING.0 + col * CELL.0, PADDING.1 + row * CELL.1)
}

/// The pixel in the middle of a cell.
fn middle(row: u32, col: u32) -> (u32, u32) {
    let (left, top) = corner(row, col);
    (left + CELL.0 / 2, top + CELL.1 / 2)
}

/// The pixels reached from `from` over pixels of its color, inside the rectangle from
/// `within.0` to `within.1`, the latter not included. `None` when they reach the edge
/// of the rectangle: nothing closes them in.
fn enclosed(
    image: &Image,
    from: (u32, u32),
    within: ((u32, u32), (u32, u32)),
) -> Option<HashSet<(u32, u32)>> {
    let color = image.pixel(from.0, from.1);
    let ((left, top), (right, bottom)) = within;
    let mut reached = HashSet::from([from]);
    let mut ahead = vec![from];
    while let Some((x, y)) = ahead.pop() {
        if x == left || y == top || x + 1 == right || y + 1 == bottom {
            return None;
        }
        for next in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
            if image.pixel(next.0, next.1) == color && reached.insert(next) {
                ahead.push(next);
            }
        }
    }
    Some(reached)
}

/// How many stretches of `color` there are among `pixels`.
fn stretches(pixels: &[Rgb], color: Rgb) -> usize {
    let starts = |i: usize| pixels[i] == color && (i == 0 || pixels[i - 1] != color);
    (0..pixels.len()).filter(|&i| starts(i)).count()
}

#[test]
fn the_look_page_draws_as_expected() {
    let page = look_page();
    assert_eq!((page.cols, page.rows), (100, 30));
    let mut renderer = renderer();
    let metrics = renderer.metrics();
    let image = renderer.image(&page, NO_CURSOR).unwrap();
    let colors = Colors::default();
    let (background, foreground) = (colors.background, colors.foreground);
    let is = |row: u32, col: u32, color: Rgb| cell(&image, row, col).iter().all(|&p| p == color);

    // Row 3: the sixteen colors as backgrounds, four cells each.
    let sixteen = [
        colors.black,
        colors.red,
        colors.green,
        colors.yellow,
        colors.blue,
        colors.magenta,
        colors.cyan,
        colors.white,
        colors.bright_black,
        colors.bright_red,
        colors.bright_green,
        colors.bright_yellow,
        colors.bright_blue,
        colors.bright_magenta,
        colors.bright_cyan,
        colors.bright_white,
    ];
    for (index, &color) in sixteen.iter().enumerate() {
        for col in index as u32 * 4..index as u32 * 4 + 4 {
            assert!(is(3, col, color), "color {index}, column {col}");
        }
    }
    assert!(is(3, 64, background));
    // Rows 4 to 6: the cube of 216 colors, 72 a row, and after the first row the 24
    // grays. The colors are xterm's.
    let level = |step: u32| if step == 0 { 0 } else { (55 + 40 * step) as u8 };
    for index in 16..232u32 {
        let n = index - 16;
        let color = Rgb::new(level(n / 36), level(n / 6 % 6), level(n % 6));
        assert!(is(4 + n / 72, n % 72, color), "color {index}");
    }
    for index in 232..256u32 {
        let gray = (8 + 10 * (index - 232)) as u8;
        let color = Rgb::new(gray, gray, gray);
        assert!(is(4, 74 + index - 232, color), "color {index}");
    }
    // Row 7: from red over green to blue, a color a cell.
    for (col, color) in [
        (0, Rgb::new(255, 0, 0)),
        (49, Rgb::new(3, 252, 0)),
        (50, Rgb::new(0, 252, 3)),
        (99, Rgb::new(0, 0, 255)),
    ] {
        assert!(is(7, col, color), "column {col}");
    }

    // Rows 12 to 16: boxes of every kind of line, each cut in four by a cross. Every
    // quarter is closed in: no line stops short of the one it meets.
    for (left, width, first) in [
        (0, 9, '┌'),
        (12, 9, '┏'),
        (24, 9, '╔'),
        (36, 9, '╭'),
        (60, 7, '┍'),
        (69, 7, '╒'),
        (78, 7, '╓'),
        (87, 7, '┎'),
    ] {
        assert_eq!(page.cell(12, left as usize).c, first);
        let within = (corner(12, left), corner(17, left + width));
        let far = left + width / 2 + 1;
        let quarters = [(13, left + 1), (13, far), (15, left + 1), (15, far)];
        for (index, &(row, col)) in quarters.iter().enumerate() {
            let from = middle(row, col);
            assert_eq!(image.pixel(from.0, from.1), background);
            let Some(room) = enclosed(&image, from, within) else {
                panic!("the {first} box is open at quarter {index}");
            };
            // The cells of the quarter, and of no other.
            assert!(room.contains(&middle(row, col + width / 2 - 2)), "{first}");
            for (other, &(row, col)) in quarters.iter().enumerate() {
                let reached = room.contains(&middle(row, col));
                assert_eq!(
                    reached,
                    other == index,
                    "the {first} box, {index} and {other}"
                );
            }
        }
    }
    // The dashed box: two dashes a cell, the first joined to what comes before it.
    assert_eq!((page.cell(12, 48).c, page.cell(12, 49).c), ('┌', '╌'));
    assert_eq!((page.cell(13, 48).c, page.cell(12, 52).c), ('╎', '┬'));
    let line = (
        (metrics.cell_width - metrics.stroke) / 2,
        (metrics.cell_height - metrics.stroke) / 2,
    );
    let (from, to) = (corner(12, 48), corner(12, 52));
    let along: Vec<Rgb> = (from.0 + line.0..=to.0 + line.0)
        .map(|x| image.pixel(x, from.1 + line.1))
        .collect();
    assert_eq!(stretches(&along, background), 6, "{along:?}");
    assert_eq!(stretches(&along, foreground), 7, "{along:?}");
    let to = corner(14, 48);
    let down: Vec<Rgb> = (from.1 + line.1..=to.1 + line.1)
        .map(|y| image.pixel(from.0 + line.0, y))
        .collect();
    assert_eq!(stretches(&down, background), 2, "{down:?}");
    assert_eq!(stretches(&down, foreground), 3, "{down:?}");

    // Row 19: a full block is the text color and nothing else; a lower half block is
    // the background above the middle the block elements share, the text color below.
    assert_eq!((page.cell(19, 0).c, page.cell(19, 2).c), ('█', '▄'));
    assert!(is(19, 0, foreground));
    let half = cell(&image, 19, 2);
    let middle_row = ((4 * CELL.1 + 4) / 8) as usize;
    for (y, row) in half.chunks(CELL.0 as usize).enumerate() {
        let expected = if y < middle_row {
            background
        } else {
            foreground
        };
        assert!(row.iter().all(|&pixel| pixel == expected), "row {y}");
    }
    // Row 20: a Powerline arrow is flat against the band it ends and comes to a
    // point on the band that follows.
    assert_eq!(page.cell(20, 6).c, '\u{e0b0}');
    let arrow = cell(&image, 20, 6);
    let (width, height) = (CELL.0 as usize, CELL.1 as usize);
    let rows: Vec<&[Rgb]> = arrow.chunks(width).collect();
    // Its flat side, but for the two corners, where the slopes begin.
    assert!(rows[1..height - 1].iter().all(|row| row[0] == colors.blue));
    // The middle row is the arrow's up to its point.
    let across = rows[height / 2];
    assert!(
        across[..width - 1]
            .iter()
            .all(|&pixel| pixel == colors.blue)
    );
    // And the corners on the far side are the next band's.
    assert_eq!(rows[0][width - 1], colors.green);
    assert_eq!(rows[height - 1][width - 1], colors.green);
    // Every pixel is one of the two colors or between them: no third color, no seam.
    let between = |pixel: Rgb| {
        let inside = |p: u8, a: u8, b: u8| p >= a.min(b) && p <= a.max(b);
        inside(pixel.r, colors.blue.r, colors.green.r)
            && inside(pixel.g, colors.blue.g, colors.green.g)
            && inside(pixel.b, colors.blue.b, colors.green.b)
    };
    assert!(arrow.iter().all(|&pixel| between(pixel)), "{arrow:?}");
    assert!(is(20, 7, colors.green));
}

/// A texture of the renderer's GPU to draw into, as a window hands them out.
/// Draws a screen as a window does: again while the renderer says that it left
/// something out for want of time. Says how many frames that took.
fn draw_whole(
    renderer: &mut Renderer,
    screen: &Snapshot,
    view: View,
    target: &Texture,
) -> (Option<Retained<CommandBuffer>>, usize) {
    let mut frames = 1;
    loop {
        let commands = renderer.draw(screen, view, target);
        if !renderer.unfinished() {
            return (commands, frames);
        }
        frames += 1;
        assert!(frames < 10_000, "a frame that is never finished");
    }
}

fn texture(renderer: &Renderer, size: (u32, u32), format: MTLPixelFormat) -> Retained<Texture> {
    // SAFETY: the format is one there is, and the size one a texture can have.
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            format,
            size.0 as usize,
            size.1 as usize,
            false,
        )
    };
    descriptor.setUsage(MTLTextureUsage::RenderTarget);
    descriptor.setStorageMode(MTLStorageMode::Shared);
    renderer
        .device()
        .newTextureWithDescriptor(&descriptor)
        .unwrap()
}

/// Sends commands to the GPU and waits until it has done them.
fn run(commands: &CommandBuffer) {
    commands.commit();
    // SAFETY: the commands are committed, so the wait ends.
    unsafe { commands.waitUntilCompleted() };
}

/// What a texture of four bytes a pixel holds, row after row.
fn bytes_of(texture: &Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let mut bytes = vec![0u8; width * height * 4];
    let all = MTLRegion {
        origin: MTLOrigin { x: 0, y: 0, z: 0 },
        size: MTLSize {
            width,
            height,
            depth: 1,
        },
    };
    // SAFETY: the texture has four bytes a pixel in memory the CPU reads, and
    // `bytes` has room for all its `height` rows of `width * 4` bytes.
    unsafe {
        texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
            NonNull::from(bytes.as_mut_slice()).cast::<c_void>(),
            width * 4,
            all,
            0,
        );
    }
    bytes
}

#[test]
fn a_screen_drawn_into_a_texture_is_the_picture_of_it() {
    let mut renderer = renderer();
    let screen = shot("into \x1b[44m a \x1b[0m window\r\n┌─┐ 中 😀\r\n$ ".as_bytes());
    let size = renderer.size_for(20, 4);
    let target = texture(&renderer, size, MTLPixelFormat::BGRA8Unorm);
    let (commands, _) = draw_whole(&mut renderer, &screen, View::default(), &target);
    run(&commands.expect("commands that draw the screen"));
    assert!(!renderer.unfinished());
    let image = renderer.image(&screen, View::default()).unwrap();
    assert_eq!((image.width, image.height), size);
    assert!(
        bytes_of(&target) == image.bgra,
        "not the picture of the screen"
    );

    // Another view of it, into the same texture: without the cursor.
    let commands = renderer.draw(&screen, NO_CURSOR, &target);
    run(&commands.expect("commands that draw the screen"));
    let without = renderer.image(&screen, NO_CURSOR).unwrap();
    assert!(without.bgra != image.bgra);
    assert!(
        bytes_of(&target) == without.bgra,
        "not the picture without the cursor"
    );

    // Commands that are never sent hold up nothing.
    drop(renderer.draw(&screen, View::default(), &target));
    assert!(
        bytes_of(&target) == without.bgra,
        "drawn without being sent"
    );
    assert!(renderer.image(&screen, View::default()).unwrap() == image);

    // A texture of another kind is not drawn into.
    let gray = texture(&renderer, size, MTLPixelFormat::R8Unorm);
    assert!(renderer.draw(&screen, View::default(), &gray).is_none());
}

#[test]
fn a_screen_no_font_can_draw_is_drawn_a_little_at_a_time() {
    // A window of 120 by 36 cells full of characters nobody has assigned, and which
    // no other test here prints: asking the system's fonts about all of them takes
    // some hundred times what a frame may take.
    let text: String = ('\u{e8000}'..).take(120 * 36).collect();
    let palette = Palette::from_config(&Colors::default());
    let screen = replay_snapshot(
        text.as_bytes(),
        120,
        36,
        0,
        &palette,
        CursorConfig::default(),
    );
    let mut renderer = renderer();
    let target = texture(
        &renderer,
        renderer.size_for(120, 36),
        MTLPixelFormat::BGRA8Unorm,
    );
    // Every frame comes in a time a person does not notice, with room for a
    // machine that is busy running other tests.
    let in_time = Duration::from_millis(250);
    let frame = |renderer: &mut Renderer| {
        let start = Instant::now();
        let commands = renderer.draw(&screen, NO_CURSOR, &target);
        let took = start.elapsed();
        assert!(commands.is_some());
        assert!(took < in_time, "a frame took {took:?}");
        renderer.unfinished()
    };
    assert!(frame(&mut renderer), "all of it in one frame");
    let mut frames = 1;
    while frame(&mut renderer) {
        frames += 1;
        assert!(frames < 10_000, "never finished");
    }
    assert!(frames > 2, "{frames}");
    // Now the renderer knows the screen: nothing is left to do but draw it.
    assert!(!frame(&mut renderer));

    // A picture is always whole, however long it takes: here, of 512 more such
    // characters and three letters after them, several times what a frame may take.
    let text: String = ('\u{ea000}'..'\u{ea200}').chain("abc".chars()).collect();
    let screen = replay_snapshot(
        text.as_bytes(),
        120,
        36,
        0,
        &palette,
        CursorConfig::default(),
    );
    let image = renderer.image(&screen, NO_CURSOR).unwrap();
    assert!(!renderer.unfinished());
    let (commands, _) = draw_whole(&mut renderer, &screen, NO_CURSOR, &target);
    run(&commands.unwrap());
    assert!(bytes_of(&target) == image.bgra);
}

#[test]
#[ignore = "a measurement: run it in release mode, by itself"]
fn a_full_ultrawide_frame_is_built_and_drawn_in_time() {
    // A display of 3440 by 1440 pixels in cells of 9 by 18 with the default space
    // around them: every cell a letter in one of sixteen colors, on one of four
    // backgrounds that change every third cell.
    let (cols, rows) = (379u16, 78u16);
    let mut bytes = Vec::new();
    for at in 0..u32::from(cols) * u32::from(rows) {
        let n = at % u32::from(cols) + at / u32::from(cols) * 7;
        let color = if n % 16 < 8 { 30 + n % 16 } else { 82 + n % 16 };
        let background = [49, 40, 44, 100][(n / 3 % 4) as usize];
        let letter = char::from(b'a' + (n % 26) as u8);
        write!(bytes, "\x1b[{color};{background}m{letter}").unwrap();
    }
    let palette = Palette::from_config(&Colors::default());
    let screen = replay_snapshot(&bytes, cols, rows, 0, &palette, CursorConfig::default());
    assert!(screen.cells.iter().all(|cell| cell.c.is_ascii_lowercase()));
    let colors: HashSet<Rgb> = screen.cells.iter().map(|cell| cell.fg).collect();
    let backgrounds: HashSet<Rgb> = screen.cells.iter().map(|cell| cell.bg).collect();
    assert_eq!((colors.len(), backgrounds.len()), (16, 4));

    let (mut renderer, _) = Renderer::new(&Config::default(), 1.0).unwrap();
    let size = renderer.size_for(cols.into(), rows.into());
    let target = texture(&renderer, size, MTLPixelFormat::BGRA8Unorm);
    // How long until the commands were made, and until the GPU had done them.
    let mut frame = || {
        let start = Instant::now();
        let commands = renderer.draw(&screen, View::default(), &target);
        let made = start.elapsed();
        run(&commands.expect("commands that draw the screen"));
        (made, start.elapsed())
    };
    for _ in 0..3 {
        frame();
    }
    let (mut made, mut drawn): (Vec<Duration>, Vec<Duration>) = (0..200).map(|_| frame()).unzip();
    made.sort();
    drawn.sort();
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    perf::report(
        "Ultrawide encode",
        &made.iter().copied().map(ms).collect::<Vec<_>>(),
    );
    perf::report(
        "Ultrawide incl GPU",
        &drawn.iter().copied().map(ms).collect::<Vec<_>>(),
    );
    let (median, worst) = (drawn[drawn.len() / 2], drawn[drawn.len() - 1]);
    let said = format!(
        "a frame of {cols} by {rows} cells, {} by {} pixels: built and encoded in {:.2} ms \
         (worst {:.2}); with the GPU's work, median {:.2} ms, worst {:.2} ms\n",
        size.0,
        size.1,
        ms(made[made.len() / 2]),
        ms(made[made.len() - 1]),
        ms(median),
        ms(worst)
    );
    std::io::stderr().write_all(said.as_bytes()).unwrap();
    // The budget is for building and encoding; the GPU's own work is held to it too.
    assert!(median <= Duration::from_millis(4), "{said}");
    // What was timed is the picture of the screen.
    let image = renderer.image(&screen, View::default()).unwrap();
    assert!(
        bytes_of(&target) == image.bgra,
        "not the picture of the screen"
    );
}

#[test]
fn a_renderer_made_on_another_thread_draws_here() {
    // Made and used on a thread of its own, as the app's starter thread makes the
    // first one, then handed over.
    let (mut moved, there) = std::thread::spawn(|| {
        let mut renderer = renderer();
        let picture = renderer.image(&look_page(), View::default()).unwrap();
        (renderer, picture)
    })
    .join()
    .unwrap();
    let here = moved.image(&look_page(), View::default()).unwrap();
    let made_here = renderer().image(&look_page(), View::default()).unwrap();
    assert_eq!(
        (here.width, here.height, there.width, there.height),
        (
            made_here.width,
            made_here.height,
            made_here.width,
            made_here.height
        )
    );
    assert!(
        here.bgra == made_here.bgra,
        "drawn otherwise after the move"
    );
    assert!(
        there.bgra == made_here.bgra,
        "drawn otherwise on that thread"
    );

    // It draws into a texture here as well.
    let size = (made_here.width, made_here.height);
    let target = texture(&moved, size, MTLPixelFormat::BGRA8Unorm);
    let (commands, _) = draw_whole(&mut moved, &look_page(), View::default(), &target);
    let commands = commands.expect("commands that draw the screen");
    commands.commit();
    // SAFETY: committed above, so the wait ends.
    unsafe { commands.waitUntilCompleted() };
    assert!(
        bytes_of(&target) == made_here.bgra,
        "drawn otherwise into a texture"
    );
}
#[test]
fn selected_dark_text_can_be_read() {
    // Black text on a blue band, as status lines have.
    let mut screen = replay(b"\x1b[30;44m text \x1b[0m", 20, 2, CursorStyle::Block);
    screen.cursor = None;
    let mut renderer = renderer();
    let geometry = renderer.geometry();
    let foreground = config().colors.foreground;
    let band = |image: &Image| {
        let width = image.width as usize;
        let mut found = 0;
        for y in geometry.padding.1..geometry.padding.1 + geometry.cell.1 {
            for x in geometry.padding.0..geometry.padding.0 + 6 * geometry.cell.0 {
                let at = (y as usize * width + x as usize) * 4;
                let pixel = &image.bgra[at..at + 3];
                if pixel == [foreground.b, foreground.g, foreground.r] {
                    found += 1;
                }
            }
        }
        found
    };
    let plain = renderer.image(&screen, View::default()).unwrap();
    assert_eq!(band(&plain), 0, "black text shows no foreground color");
    for cell in &mut screen.cells[..6] {
        cell.flags |= CellFlags::SELECTED;
    }
    let selected = renderer.image(&screen, View::default()).unwrap();
    assert!(
        band(&selected) > 10,
        "the selected text is not in a color that shows"
    );
}

mod perf;

/// Pair each full redraw with a single-row edit on the same renderer.
/// Alternate which goes first so a change in VM scheduling, GPU load or
/// CPU frequency affects both workloads throughout the measurement.
#[test]
#[ignore = "time full and single-row updates on the same GPU"]
fn streaming_frame() {
    let config = Config::default();
    let (mut renderer, _) = Renderer::new(&config, 1.).unwrap();
    let mut screen = replay_snapshot(
        &vec![b'a'; 379 * 78],
        379,
        78,
        0,
        &Palette::from_config(&config.colors),
        config.cursor,
    );
    let target = texture(
        &renderer,
        renderer.size_for(379, 78),
        MTLPixelFormat::BGRA8Unorm,
    );
    let (mut full, mut partial) = (Vec::with_capacity(200), Vec::with_capacity(200));
    for pair in 0..205 {
        let order = if pair % 2 == 0 { [78, 1] } else { [1, 78] };
        for rows in order {
            let mut damage = [false; 78];
            damage[..rows].fill(true);
            for cell in &mut screen.cells[..379 * rows] {
                cell.c = if cell.c == 'a' { 'b' } else { 'a' };
            }
            let start = Instant::now();
            let buffer = renderer
                .draw_window(&screen, View::default(), &target, &damage)
                .unwrap();
            let ms = start.elapsed().as_secs_f64() * 1000.;
            run(&buffer);
            if pair >= 5 {
                if rows == 78 {
                    full.push(ms);
                } else {
                    partial.push(ms);
                }
            }
            // Check both kinds of update after warmup and at the end.
            if pair == 4 || pair == 204 {
                let (mut reference, _) = Renderer::new(&config, 1.).unwrap();
                assert!(
                    bytes_of(&target) == reference.image(&screen, View::default()).unwrap().bgra
                );
            }
        }
    }
    let full = perf::report("Full redraw", &full);
    let single = perf::report("Streaming row", &partial);
    assert!(
        single < full * 0.9,
        "a row took {single} ms vs {full} ms for the full grid"
    );
}

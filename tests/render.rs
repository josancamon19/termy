//! Whole pictures: what a program wrote goes in, pixels come out.

use termy::config::{Colors, Config, CursorConfig, CursorStyle, Rgb};
use termy::render::{Image, Renderer, View};
use termy::session::palette::Palette;
use termy::session::{CellFlags, Snapshot, replay_snapshot};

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

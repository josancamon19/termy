//! The visible screen in Termy's own types, with every color resolved: what the
//! renderer draws from.

use std::collections::HashMap;

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use bitflags::bitflags;

use super::palette::Palette;
use crate::config::{CursorStyle, Rgb};

/// The most characters one cell's cluster holds: its own and the ones that combine
/// with it. A program can add such characters to one cell without end; these are
/// more than any writing system stacks.
pub const MAX_CLUSTER: usize = 16;

/// The most links one snapshot tells apart; the cells of others have none. A
/// program can make a link of every cell.
pub const MAX_LINKS: usize = 4096;

/// The longest address a link may have, in bytes.
const MAX_LINK_BYTES: usize = 2048;

/// How many rows a wrapped line reaches at most on either side of a row, for
/// [`Snapshot::line`].
const LINE_REACH: usize = 16;

/// The id the engine makes up for a link a program gave none: such links are told
/// apart by their address alone.
const MADE_UP_ID: &str = "_alacritty";

bitflags! {
    /// How a cell is drawn, apart from its colors and its underline.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct CellFlags: u16 {
        const BOLD = 1;
        const ITALIC = 1 << 1;
        const DIM = 1 << 2;
        /// Text and background colors change places.
        const INVERSE = 1 << 3;
        /// The character is there and is not shown.
        const HIDDEN = 1 << 4;
        const STRIKEOUT = 1 << 5;
        /// The character takes this cell and the next one.
        const WIDE = 1 << 6;
        /// The second cell of a wide character.
        const WIDE_SPACER = 1 << 7;
        const SELECTED = 1 << 8;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// One cell of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    /// The colors the program asked for. [`CellFlags::INVERSE`], [`CellFlags::DIM`]
    /// and [`CellFlags::HIDDEN`] are not applied to them.
    pub fg: Rgb,
    pub bg: Rgb,
    pub flags: CellFlags,
    pub underline: Underline,
    /// `None`: the underline has the color of the text.
    pub underline_color: Option<Rgb>,
    /// 0, or 1 + the index in [`Snapshot::clusters`] of this cell's character together
    /// with the characters that combine with it. See [`Snapshot::cluster`].
    pub cluster: u32,
    /// 0, or 1 + the index in [`Snapshot::links`] of the link (OSC 8) the cell is part
    /// of. See [`Snapshot::link`].
    pub link: u32,
}

/// Where the cursor is and what it looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenCursor {
    /// The row on screen, counted from the top.
    pub row: usize,
    pub col: usize,
    pub style: CursorStyle,
    pub blinking: bool,
}

/// What the screen shows at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    /// Row after row from the top, `rows * cols` cells.
    pub cells: Vec<Cell>,
    pub clusters: Vec<String>,
    /// `None` when the program hid the cursor or scrolling back moved it off screen.
    pub cursor: Option<ScreenCursor>,
    /// The default colors as they are now: a program can change them.
    pub foreground: Rgb,
    pub background: Rgb,
    /// The cursor's color, if the program set one.
    pub cursor_color: Option<Rgb>,
    /// How many lines the view is above the bottom: 0 unless scrolled back.
    pub scrolled_back: usize,
    /// The addresses of the links (OSC 8) on the screen; cells of one link share one.
    pub links: Vec<String>,
    /// For each row, whether its text goes on in the next row.
    pub wrapped: Vec<bool>,
}

impl Snapshot {
    /// The cell at `row` and `col`, both counted from 0.
    ///
    /// # Panics
    ///
    /// When there is no such cell.
    pub fn cell(&self, row: usize, col: usize) -> &Cell {
        assert!(col < self.cols, "column {col} of {}", self.cols);
        &self.cells[row * self.cols + col]
    }

    /// The cell's character with the characters that combine with it, when it has any.
    pub fn cluster(&self, cell: &Cell) -> Option<&str> {
        let index = usize::try_from(cell.cluster.checked_sub(1)?).ok()?;
        self.clusters.get(index).map(String::as_str)
    }

    /// The address of the link the cell is part of, if it is part of one.
    pub fn link(&self, cell: &Cell) -> Option<&str> {
        let index = usize::try_from(cell.link.checked_sub(1)?).ok()?;
        self.links.get(index).map(String::as_str)
    }

    /// The line that holds `row`, its rows joined where they wrap: the first of its
    /// rows, and a character for each of its cells, `'\0'` for the second half of a
    /// wide character. It reaches at most 16 rows to either side of `row`.
    ///
    /// # Panics
    ///
    /// When there is no such row.
    pub fn line(&self, row: usize) -> (usize, Vec<char>) {
        assert!(row < self.rows, "row {row} of {}", self.rows);
        let wraps = |row: usize| self.wrapped.get(row).copied().unwrap_or(false);
        let mut first = row;
        while first > 0 && wraps(first - 1) && row - first < LINE_REACH {
            first -= 1;
        }
        let mut last = row;
        while last + 1 < self.rows && wraps(last) && last - row < LINE_REACH {
            last += 1;
        }
        let chars = self.cells[first * self.cols..(last + 1) * self.cols]
            .iter()
            .map(|cell| {
                if cell.flags.contains(CellFlags::WIDE_SPACER) {
                    '\0'
                } else {
                    cell.c
                }
            })
            .collect();
        (first, chars)
    }
}

/// Fills `into` with what `engine` shows, reusing what `into` has allocated. Colors
/// the program has not set come from `palette`.
pub(super) fn fill<T: EventListener>(engine: &Term<T>, palette: &Palette, into: &mut Snapshot) {
    fill_window(engine, palette, into, &[]);
}

/// Reuse the clean rows of this window's previous frame. Rebuild the screen
/// if it held any links or clusters, since their indices are frame-local.
/// A scrolled view, a selection and an unknown damage set also use the full path.
pub(super) fn fill_window<T: EventListener>(
    engine: &Term<T>,
    palette: &Palette,
    into: &mut Snapshot,
    damage: &[bool],
) {
    let content = engine.renderable_content();
    let colors = content.colors;
    let indexed = |index: usize| match colors[index] {
        Some(set) => Rgb::new(set.r, set.g, set.b),
        None => palette.get(index),
    };
    let resolve = |color: Color| match color {
        Color::Spec(rgb) => Rgb::new(rgb.r, rgb.g, rgb.b),
        Color::Named(name) => indexed(name as usize),
        Color::Indexed(index) => indexed(index.into()),
    };

    let partial = damage.len() == engine.screen_lines()
        && into.cols == engine.columns()
        && into.rows == engine.screen_lines()
        && into.clusters.is_empty()
        && into.links.is_empty()
        && into.scrolled_back == 0
        && content.display_offset == 0
        && content.selection.is_none()
        && damage.contains(&true);
    into.cols = engine.columns();
    into.rows = engine.screen_lines();
    into.scrolled_back = content.display_offset;
    let blank = Cell {
        c: ' ',
        fg: indexed(NamedColor::Foreground as usize),
        bg: indexed(NamedColor::Background as usize),
        flags: CellFlags::empty(),
        underline: Underline::None,
        underline_color: None,
        cluster: 0,
        link: 0,
    };
    into.cells.resize(into.rows * into.cols, blank);
    into.clusters.clear();
    into.links.clear();
    into.wrapped.resize(into.rows, false);
    // The links told apart so far, by their address.
    let mut known = HashMap::new();
    for (row, out) in into.cells.chunks_exact_mut(into.cols).enumerate() {
        if partial && !damage[row] {
            continue;
        }
        let line = Line(row as i32 - content.display_offset as i32);
        let source = &engine.grid()[line][..];
        into.wrapped[row] = source[into.cols - 1].flags.contains(Flags::WRAPLINE);
        for (col, (cell, dest)) in source.iter().zip(out).enumerate() {
            let mut flags = CellFlags::empty();
            for (theirs, ours) in [
                (Flags::BOLD, CellFlags::BOLD),
                (Flags::ITALIC, CellFlags::ITALIC),
                (Flags::DIM, CellFlags::DIM),
                (Flags::INVERSE, CellFlags::INVERSE),
                (Flags::HIDDEN, CellFlags::HIDDEN),
                (Flags::STRIKEOUT, CellFlags::STRIKEOUT),
                (Flags::WIDE_CHAR, CellFlags::WIDE),
                (Flags::WIDE_CHAR_SPACER, CellFlags::WIDE_SPACER),
            ] {
                flags.set(ours, cell.flags.contains(theirs));
            }
            let selected = content
                .selection
                .is_some_and(|selection| selection.contains(Point::new(line, Column(col))));
            flags.set(CellFlags::SELECTED, selected);

            let underline = if cell.flags.contains(Flags::UNDERLINE) {
                Underline::Single
            } else if cell.flags.contains(Flags::DOUBLE_UNDERLINE) {
                Underline::Double
            } else if cell.flags.contains(Flags::UNDERCURL) {
                Underline::Curly
            } else if cell.flags.contains(Flags::DOTTED_UNDERLINE) {
                Underline::Dotted
            } else if cell.flags.contains(Flags::DASHED_UNDERLINE) {
                Underline::Dashed
            } else {
                Underline::None
            };

            // The engine remembers a tab in the cell where it started; on the screen it
            // is blank.
            let c = if cell.c == '\t' { ' ' } else { cell.c };
            let cluster = match cell.zerowidth() {
                Some(marks) if !marks.is_empty() => {
                    let mut text = String::from(c);
                    text.extend(marks.iter().take(MAX_CLUSTER - 1));
                    into.clusters.push(text);
                    u32::try_from(into.clusters.len()).unwrap_or(0)
                }
                _ => 0,
            };

            let link = match cell.hyperlink() {
                Some(hyperlink) if hyperlink.uri().len() <= MAX_LINK_BYTES => {
                    link_index(&mut into.links, &mut known, &hyperlink)
                }
                _ => 0,
            };

            *dest = Cell {
                c,
                fg: resolve(cell.fg),
                bg: resolve(cell.bg),
                flags,
                underline,
                underline_color: cell.underline_color().map(resolve),
                cluster,
                link,
            };
        }
    }

    into.foreground = indexed(NamedColor::Foreground as usize);
    into.background = indexed(NamedColor::Background as usize);
    into.cursor_color = colors[NamedColor::Cursor].map(|set| Rgb::new(set.r, set.g, set.b));

    let style = match content.cursor.shape {
        CursorShape::Hidden => None,
        CursorShape::Block | CursorShape::HollowBlock => Some(CursorStyle::Block),
        CursorShape::Underline => Some(CursorStyle::Underline),
        CursorShape::Beam => Some(CursorStyle::Beam),
    };
    // The cursor stays on its line of the text; scrolled back, that line is lower
    // on the screen or below it.
    let scrolled = i32::try_from(content.display_offset).unwrap_or(i32::MAX);
    let row = usize::try_from(content.cursor.point.line.0.saturating_add(scrolled)).ok();
    into.cursor = match (style, row) {
        (Some(style), Some(row)) if row < into.rows => Some(ScreenCursor {
            row,
            col: content.cursor.point.column.0,
            style,
            blinking: engine.cursor_style().blinking,
        }),
        _ => None,
    };
}

/// 1 + the index in `links` of a link, which is added unless it is there (by its id
/// when the program gave one, else by its address) or there are [`MAX_LINKS`]
/// already; 0 then. `known` finds the links added so far by their address.
fn link_index(
    links: &mut Vec<String>,
    known: &mut HashMap<String, Vec<(Option<String>, u32)>>,
    hyperlink: &Hyperlink,
) -> u32 {
    let id = Some(hyperlink.id()).filter(|id| !id.ends_with(MADE_UP_ID));
    let uri = hyperlink.uri();
    if let Some(same) = known.get(uri) {
        if let Some((_, index)) = same.iter().find(|(known, _)| known.as_deref() == id) {
            return *index;
        }
    }
    if links.len() >= MAX_LINKS {
        return 0;
    }
    links.push(uri.to_owned());
    let index = u32::try_from(links.len()).unwrap_or(0);
    known
        .entry(uri.to_owned())
        .or_default()
        .push((id.map(str::to_owned), index));
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Colors, CursorConfig, CursorStyle, Rgb};
    use crate::session::palette::Palette;
    use crate::session::{replay_snapshot, replayed};

    /// Exercise the same partial refresh used by a window against a fresh
    /// snapshot, including changes outside the engine's damage hints.
    #[test]
    fn window_matches_rebuild_across_edits_and_invalidations() {
        use crate::session::guard::Guard;
        use alacritty_terminal::vte::ansi::Processor;
        let mut engine = replayed(b"one\r\ntwo\r\nthree", 20, 5, 100, CursorConfig::default());
        let mut parser: Processor = Processor::new();
        let palette = Palette::from_config(&Colors::default());
        let mut screen = Snapshot::default();
        for bytes in [
            "",
            "\x1b[3;3Hx",
            "\x1b[1;1H\x1b[1;31mAB\x1b[0m",
            "\x1b[2;3H界e\u{301}",
            "\x1b[4;1H\x1b]8;;https://test/\x07web\x1b]8;;\x07",
            "\x1b[2J",
            "\x1b[1;1H123456789012345678901",
            "\x1b[?1049halt",
            "\x1b[?1049l",
            "\x1b[H\x1b[4:3;58;2;255;0;0mtest\x1b[0m",
            "\x1b]10;#0000ff\x07",
            "\x1b[5;1H\r\nscroll",
            "\x1b[H\x1b[2Jdone",
        ] {
            parser.advance(&mut Guard::new(&mut engine), bytes.as_bytes());
            let mut full = Snapshot::default();
            fill(&engine, &palette, &mut full);
            let mut damage = Vec::new();
            if let alacritty_terminal::term::TermDamage::Partial(lines) = engine.damage() {
                damage.resize(5, false);
                for line in lines {
                    damage[line.line] = true;
                }
            }
            engine.reset_damage();
            fill_window(&engine, &palette, &mut screen, &damage);
            assert_eq!(screen, full, "after {bytes:?}");
        }
    }

    #[test]
    #[ignore = "compare partial and full snapshots at 379 × 78"]
    fn snapshot_latency() {
        use std::time::Instant;
        let palette = Palette::from_config(&Colors::default());
        let mut engine = replayed(&vec![b'x'; 379 * 78], 379, 78, 100, CursorConfig::default());
        let (mut full, mut partial) = (Snapshot::default(), Snapshot::default());
        let (mut all, mut one) = (Vec::new(), Vec::new());
        for i in 0..205 {
            let mut damage = [false; 78];
            damage[i % 78] = true;
            engine.grid_mut()[Line((i % 78) as i32)][Column(i)].c = 'y';
            for first in [true, false] {
                let start = Instant::now();
                let times = if first == (i % 2 == 0) {
                    fill(&engine, &palette, &mut full);
                    &mut all
                } else {
                    fill_window(&engine, &palette, &mut partial, &damage);
                    &mut one
                };
                if i >= 5 {
                    times.push(start.elapsed().as_secs_f64() * 1000.);
                }
            }
            assert_eq!(partial, full, "frame {i}");
        }
        let full = crate::perf::report("Full snapshot", &all);
        let row = crate::perf::report("Single row snapshot", &one);
        assert!(row < full * 0.75, "full {full}, one row {row}");
    }

    fn shot(bytes: &[u8]) -> Snapshot {
        let palette = Palette::from_config(&Colors::default());
        replay_snapshot(bytes, 20, 5, 100, &palette, CursorConfig::default())
    }

    fn link_of(s: &Snapshot, col: usize) -> Option<&str> {
        s.link(s.cell(0, col))
    }

    #[test]
    fn osc8_links_come_with_their_cells() {
        let s = shot(
            b"\x1b]8;;https://a.test/\x1b\\one\x1b]8;;\x1b\\ two \
              \x1b]8;id=x;https://b.test/\x1b\\th\x1b]8;;\x1b\\ \
              \x1b]8;id=x;https://b.test/\x1b\\ree\x1b]8;;\x1b\\",
        );
        // one two th ree
        for col in 0..3 {
            assert_eq!(link_of(&s, col), Some("https://a.test/"), "at {col}");
        }
        for col in 3..8 {
            assert_eq!(link_of(&s, col), None, "at {col}");
            assert_eq!(s.cell(0, col).link, 0);
        }
        for col in [8, 9, 11, 12, 13] {
            assert_eq!(link_of(&s, col), Some("https://b.test/"), "at {col}");
            assert_eq!(s.cell(0, col).link, s.cell(0, 8).link);
        }
        assert_ne!(s.cell(0, 0).link, s.cell(0, 8).link);
        assert_eq!(s.links.len(), 2);
    }

    #[test]
    fn links_without_an_id_are_one_link_per_address() {
        let s = shot(
            b"\x1b]8;;https://a.test/\x1b\\ab\x1b]8;;\x1b\\ \
              \x1b]8;;https://a.test/\x1b\\cd\x1b]8;;\x1b\\ \
              \x1b]8;;https://c.test/\x1b\\ef\x1b]8;;\x1b\\",
        );
        assert_eq!(s.cell(0, 0).link, s.cell(0, 3).link);
        assert_ne!(s.cell(0, 0).link, s.cell(0, 6).link);
        assert_eq!(s.links.len(), 2);
        // Two ids on one address are two links.
        let s = shot(
            b"\x1b]8;id=1;https://a.test/\x1b\\ab\x1b]8;;\x1b\\ \
              \x1b]8;id=2;https://a.test/\x1b\\cd\x1b]8;;\x1b\\",
        );
        assert_ne!(s.cell(0, 0).link, s.cell(0, 3).link);
    }

    #[test]
    fn a_flood_of_links_is_bounded() {
        let mut bytes = Vec::new();
        for i in 0..5000 {
            bytes.extend(format!("\x1b]8;;https://x.test/{i}\x1b\\a\x1b]8;;\x1b\\").bytes());
        }
        let palette = Palette::from_config(&Colors::default());
        let s = replay_snapshot(&bytes, 100, 50, 0, &palette, CursorConfig::default());
        assert_eq!(s.links.len(), MAX_LINKS);
        assert_eq!(s.cell(0, 0).link, 1);
        assert_eq!(s.cell(49, 99).link, 0);
        let long = format!(
            "\x1b]8;;https://x.test/{}\x1b\\z\x1b]8;;\x1b\\",
            "a".repeat(3000)
        );
        let s = shot(long.as_bytes());
        assert_eq!(s.cell(0, 0).c, 'z');
        assert_eq!(s.cell(0, 0).link, 0);
    }

    #[test]
    fn wrapped_rows_make_one_line() {
        let palette = Palette::from_config(&Colors::default());
        let letters = "abcdefghijklmnopqrstuvwxyz";
        let s = replay_snapshot(
            letters.as_bytes(),
            10,
            5,
            0,
            &palette,
            CursorConfig::default(),
        );
        assert_eq!(s.wrapped, [true, true, false, false, false]);
        for row in 0..3 {
            let (first, chars) = s.line(row);
            assert_eq!(first, 0);
            assert_eq!(chars.len(), 30);
            assert_eq!(chars[..26].iter().collect::<String>(), letters);
        }
        assert_eq!(s.line(3), (3, vec![' '; 10]));
    }

    #[test]
    fn wide_characters_take_two_cells_in_a_line() {
        let s = shot("日本".as_bytes());
        assert_eq!(s.line(0).1[..5], ['日', '\0', '本', '\0', ' ']);
    }

    #[test]
    fn plain_text_lands_in_its_cells() {
        let s = shot(b"hi");
        assert_eq!((s.cols, s.rows, s.cells.len()), (20, 5, 100));
        assert_eq!(s.cell(0, 0).c, 'h');
        assert_eq!(s.cell(0, 1).c, 'i');
        assert_eq!(s.cell(0, 2).c, ' ');
        let colors = Colors::default();
        assert_eq!(
            (s.cell(0, 0).fg, s.cell(0, 0).bg),
            (colors.foreground, colors.background)
        );
        assert_eq!(
            (s.foreground, s.background, s.cursor_color),
            (colors.foreground, colors.background, None)
        );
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
        let s = shot(
            b"\x1b]4;1;rgb:00/ff/00\x07\x1b]11;rgb:10/20/30\x07\x1b]12;rgb:aa/bb/cc\x07\x1b[31mx",
        );
        assert_eq!(s.cell(0, 0).fg, Rgb::new(0, 255, 0));
        assert_eq!(s.cell(0, 0).bg, Rgb::new(0x10, 0x20, 0x30));
        assert_eq!(s.background, Rgb::new(0x10, 0x20, 0x30));
        assert_eq!(s.cursor_color, Some(Rgb::new(0xaa, 0xbb, 0xcc)));
    }

    #[test]
    fn attributes_are_carried() {
        let s = shot(b"\x1b[1ma\x1b[0;3mb\x1b[0;2mc\x1b[0;7md\x1b[0;8me\x1b[0;9mf\x1b[0;1;3mg");
        let flags: Vec<CellFlags> = (0..7).map(|col| s.cell(0, col).flags).collect();
        assert_eq!(
            flags,
            [
                CellFlags::BOLD,
                CellFlags::ITALIC,
                CellFlags::DIM,
                CellFlags::INVERSE,
                CellFlags::HIDDEN,
                CellFlags::STRIKEOUT,
                CellFlags::BOLD | CellFlags::ITALIC
            ]
        );
    }

    #[test]
    fn every_kind_of_underline_is_told_apart() {
        let s = shot(
            b"\x1b[4ma\x1b[0;4:2mb\x1b[0;4:3mc\x1b[0;4:4md\x1b[0;4:5me\x1b[0mf\x1b[4;58;2;9;8;7mg",
        );
        let kinds: Vec<Underline> = (0..6).map(|col| s.cell(0, col).underline).collect();
        assert_eq!(
            kinds,
            [
                Underline::Single,
                Underline::Double,
                Underline::Curly,
                Underline::Dotted,
                Underline::Dashed,
                Underline::None
            ]
        );
        assert_eq!(s.cell(0, 0).underline_color, None);
        assert_eq!(s.cell(0, 6).underline_color, Some(Rgb::new(9, 8, 7)));
    }

    #[test]
    fn a_wide_character_takes_two_cells() {
        let s = shot("中x".as_bytes());
        assert_eq!(
            (s.cell(0, 0).c, s.cell(0, 0).flags),
            ('中', CellFlags::WIDE)
        );
        assert_eq!(s.cell(0, 1).flags, CellFlags::WIDE_SPACER);
        assert_eq!(s.cell(0, 2).c, 'x');
    }

    #[test]
    fn a_wide_character_that_does_not_fit_leaves_a_plain_gap() {
        // 19 letters, then a wide character: it moves to the next row whole.
        let mut bytes = vec![b'a'; 19];
        bytes.extend("中".bytes());
        let s = shot(&bytes);
        assert_eq!(
            (s.cell(0, 19).c, s.cell(0, 19).flags),
            (' ', CellFlags::empty())
        );
        assert_eq!(
            (s.cell(1, 0).c, s.cell(1, 0).flags),
            ('中', CellFlags::WIDE)
        );
    }

    #[test]
    fn combining_characters_stay_with_their_base() {
        let s = shot("e\u{301}x".as_bytes());
        assert_eq!(s.cell(0, 0).c, 'e');
        assert_eq!(s.cluster(s.cell(0, 0)), Some("e\u{301}"));
        assert_eq!(s.cluster(s.cell(0, 1)), None);
        let stray = Cell {
            cluster: 99,
            ..*s.cell(0, 1)
        };
        assert_eq!(s.cluster(&stray), None);
    }

    #[test]
    fn a_cell_with_endless_combining_marks_gives_a_short_cluster() {
        let mut bytes = b"e".to_vec();
        for _ in 0..5000 {
            bytes.extend("\u{301}".bytes());
        }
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
        assert_eq!(
            at(b"ab"),
            Some(ScreenCursor {
                row: 0,
                col: 2,
                style: CursorStyle::Block,
                blinking: false
            })
        );
        assert_eq!(at(b"ab\x1b[?25l"), None);
        let look = |bytes: &[u8]| at(bytes).map(|cursor| (cursor.style, cursor.blinking));
        assert_eq!(look(b"\x1b[6 q"), Some((CursorStyle::Beam, false)));
        assert_eq!(look(b"\x1b[5 q"), Some((CursorStyle::Beam, true)));
        assert_eq!(look(b"\x1b[4 q"), Some((CursorStyle::Underline, false)));
        assert_eq!(look(b"\x1b[1 q"), Some((CursorStyle::Block, true)));
        assert_eq!(
            at(b"\r\n\r\nx").map(|cursor| (cursor.row, cursor.col)),
            Some((2, 1))
        );
    }

    #[test]
    fn the_cursor_on_the_second_half_of_a_wide_character_is_on_the_character() {
        // The program moves the cursor onto the spacer cell.
        let s = shot("中\x1b[1;2H".as_bytes());
        assert_eq!(
            s.cursor.map(|cursor| (cursor.row, cursor.col)),
            Some((0, 0))
        );
    }

    #[test]
    fn the_default_cursor_is_the_configured_one() {
        let palette = Palette::from_config(&Colors::default());
        let configured = CursorConfig {
            style: CursorStyle::Underline,
            blink: true,
        };
        let look = |bytes: &[u8]| {
            replay_snapshot(bytes, 20, 5, 100, &palette, configured)
                .cursor
                .map(|cursor| (cursor.style, cursor.blinking))
        };
        assert_eq!(look(b""), Some((CursorStyle::Underline, true)));
        assert_eq!(
            look(b"\x1b[6 q\x1b[0 q"),
            Some((CursorStyle::Underline, true))
        );
        // A shape the program asked for by name is as it asked, blinking or not.
        assert_eq!(look(b"\x1b[2 q"), Some((CursorStyle::Block, false)));
    }

    #[test]
    fn a_snapshot_is_refilled_not_added_to() {
        let palette = Palette::from_config(&Colors::default());
        let cursor = CursorConfig::default();
        let mut snapshot = Snapshot::default();
        fill(
            &replayed("e\u{301}".as_bytes(), 20, 5, 100, cursor),
            &palette,
            &mut snapshot,
        );
        assert_eq!((snapshot.cells.len(), snapshot.clusters.len()), (100, 1));
        assert!(snapshot.cursor.is_some());
        let other = b"x\x1b[?25l";
        fill(&replayed(other, 4, 2, 0, cursor), &palette, &mut snapshot);
        assert_eq!(snapshot, replay_snapshot(other, 4, 2, 0, &palette, cursor));
        assert_eq!(
            (snapshot.cols, snapshot.rows, snapshot.cells.len()),
            (4, 2, 8)
        );
        assert_eq!((snapshot.clusters.len(), snapshot.cursor), (0, None));
    }
}

//! What a session's owner asks of its screen: moving the view over the scrollback,
//! selecting, clearing, and the queue such changes wait in while the engine is busy.

use std::collections::VecDeque;

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Scroll as EngineScroll};
use alacritty_terminal::index::{Column, Line, Point, Side as EngineSide};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{TermMode, viewport_to_point};

use crate::config::CursorConfig;
use crate::pty::PtySize;

/// How to move the view over the scrollback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    /// By this many lines: back into the scrollback when positive. It stops at
    /// either end.
    Lines(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// What a selection grows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Cells,
    /// Whole words, by the engine's idea of a word.
    Words,
    /// Whole lines, with the rows they wrap onto.
    Lines,
}

/// A half of a cell: a selection starts or ends in the middle of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// A cell of what the screen shows now, counted from the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewPoint {
    pub row: usize,
    pub col: usize,
}

/// Which occurrence of a literal query to select. Navigation wraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Find {
    Latest,
    Older,
    Newer,
}

/// One change to the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Op {
    Scroll(Scroll),
    Select(SelectionKind, ViewPoint, Side),
    SelectTo(ViewPoint, Side),
    Find(String, Find),
    ClearSelection,
    CopySelection,
    Clear,
}

/// How many changes wait at most. A pointer that is dragged asks for one with every
/// move, so those fold into one; what still fills the queue has not been attended to
/// for a long time.
pub(super) const MAX_QUEUED: usize = 256;

/// A selection longer than this is not copied.
const MAX_COPY: usize = 16 << 20;

/// What was taken from a [`Queue`]: to be made in this order.
pub(super) struct Waiting {
    pub resize: Option<PtySize>,
    pub options: Option<(usize, CursorConfig)>,
    pub ops: VecDeque<Op>,
}

/// The changes that wait for the engine.
#[derive(Debug, Default)]
pub(super) struct Queue {
    /// The size last asked for. A resize is made before the other changes.
    resize: Option<PtySize>,
    /// The options last asked for (the lines of history kept, and the cursor of a
    /// program that chooses none), made after the resize.
    options: Option<(usize, CursorConfig)>,
    ops: VecDeque<Op>,
    /// Nobody takes from the queue any more: its reader has ended.
    pub unattended: bool,
}

impl Queue {
    /// Queues `op`. One that only moves on what the change before it did joins that
    /// one; with [`MAX_QUEUED`] waiting, it is dropped.
    pub fn push(&mut self, op: Op) {
        if let Some(last) = self.ops.back_mut() {
            match (last, &op) {
                (Op::Find(previous, Find::Latest), Op::Find(query, Find::Latest)) => {
                    previous.clone_from(query);
                    return;
                }
                (Op::SelectTo(at, side), Op::SelectTo(new_at, new_side)) => {
                    (*at, *side) = (*new_at, *new_side);
                    return;
                }
                (Op::Scroll(Scroll::Lines(lines)), Op::Scroll(Scroll::Lines(more))) => {
                    *lines = lines.saturating_add(*more);
                    return;
                }
                _ => {}
            }
        }
        if self.ops.len() < MAX_QUEUED {
            self.ops.push_back(op);
        }
    }

    pub fn resize(&mut self, size: PtySize) {
        self.resize = Some(size);
    }

    pub fn reconfigure(&mut self, scrollback: usize, cursor: CursorConfig) {
        self.options = Some((scrollback, cursor));
    }

    pub fn is_empty(&self) -> bool {
        self.resize.is_none() && self.options.is_none() && self.ops.is_empty()
    }

    /// What waits, leaving the queue empty.
    pub fn take(&mut self) -> Waiting {
        Waiting {
            resize: self.resize.take(),
            options: self.options.take(),
            ops: std::mem::take(&mut self.ops),
        }
    }

    /// Nobody will take from the queue again: what waits is dropped.
    pub fn abandon(&mut self) {
        self.take();
        self.unattended = true;
    }
}

/// Makes one change. Gives the selected text when that is what was asked for and
/// there is some.
pub(super) fn apply<T: EventListener>(engine: &mut Term<T>, op: Op) -> Option<String> {
    match op {
        Op::Scroll(scroll) => scroll_view(engine, scroll),
        Op::Select(kind, at, side) => {
            let kind = match kind {
                SelectionKind::Cells => SelectionType::Simple,
                SelectionKind::Words => SelectionType::Semantic,
                SelectionKind::Lines => SelectionType::Lines,
            };
            engine.selection = Some(Selection::new(kind, point(engine, at), side.into()));
        }
        Op::SelectTo(at, side) => {
            let point = point(engine, at);
            if let Some(selection) = engine.selection.as_mut() {
                selection.update(point, side.into());
            }
        }
        Op::Find(query, direction) => find(engine, &query, direction),
        Op::ClearSelection => engine.selection = None,
        Op::CopySelection => return selected_text(engine),
        Op::Clear => clear(engine),
    }
    None
}

impl From<Side> for EngineSide {
    fn from(side: Side) -> EngineSide {
        match side {
            Side::Left => EngineSide::Left,
            Side::Right => EngineSide::Right,
        }
    }
}

/// The engine's name for a cell of the view; a point outside the view is taken for
/// the nearest cell in it.
fn point<T>(engine: &Term<T>, at: ViewPoint) -> Point {
    let row = at.row.min(engine.screen_lines().saturating_sub(1));
    let col = at.col.min(engine.columns().saturating_sub(1));
    viewport_to_point(engine.grid().display_offset(), Point::new(row, Column(col)))
}

fn scroll_view<T: EventListener>(engine: &mut Term<T>, scroll: Scroll) {
    let grid = engine.grid();
    let (now, most, page) = (
        grid.display_offset(),
        grid.history_size(),
        grid.screen_lines(),
    );
    let to = match scroll {
        Scroll::Lines(lines) => match usize::try_from(lines) {
            Ok(back) => now.saturating_add(back),
            Err(_) => now.saturating_sub(usize::try_from(lines.unsigned_abs()).unwrap_or(now)),
        },
        Scroll::PageUp => now.saturating_add(page),
        Scroll::PageDown => now.saturating_sub(page),
        Scroll::Top => most,
        Scroll::Bottom => 0,
    }
    .min(most);
    // The engine takes the way there, not the place, and adds it up in an `i32`.
    let way = if to >= now {
        i32::try_from(to - now)
    } else {
        i32::try_from(now - to).map(|way| -way)
    };
    match way {
        Ok(0) => {}
        Ok(way) => engine.scroll_display(EngineScroll::Delta(way)),
        Err(_) if to > now => engine.scroll_display(EngineScroll::Top),
        Err(_) => engine.scroll_display(EngineScroll::Bottom),
    }
}

/// Use the engine's search so a wrapped line and wide characters use the
/// same coordinates as the selection. The user's text is always literal.
fn find<T: EventListener>(engine: &mut Term<T>, query: &str, direction: Find) {
    use alacritty_terminal::index::{Boundary, Direction};
    use alacritty_terminal::term::search::RegexSearch;
    let current = engine.selection.take().and_then(|s| s.to_range(engine));
    if query.is_empty() {
        return;
    }
    let Ok(mut regex) = RegexSearch::new(&regex_syntax::escape(query)) else {
        return;
    };
    let (origin, way) = match (current, direction) {
        (Some(range), Find::Older) => (range.start.sub(engine, Boundary::None, 1), Direction::Left),
        (Some(range), Find::Newer) => (range.end.add(engine, Boundary::None, 1), Direction::Right),
        _ => (
            Point::new(engine.bottommost_line(), engine.last_column()),
            Direction::Left,
        ),
    };
    let Some(found) = engine.search_next(&mut regex, origin, way, way, None) else {
        return;
    };
    let mut selected = Selection::new(SelectionType::Simple, *found.start(), EngineSide::Left);
    selected.update(*found.end(), EngineSide::Right);
    engine.scroll_to_point(*found.end());
    engine.scroll_to_point(*found.start());
    engine.selection = Some(selected);
}

fn selected_text<T>(engine: &Term<T>) -> Option<String> {
    let mut text = engine.selection_to_string()?;
    // The engine ends a selection of whole lines with a line end. Pasted at a
    // prompt, that would run what was pasted.
    let lines = engine
        .selection
        .as_ref()
        .is_some_and(|selection| selection.ty == SelectionType::Lines);
    if lines && text.ends_with('\n') {
        text.pop();
    }
    // Blanks alone are nothing to copy: a pointer that slips over an empty part of
    // the screen must not cost the user what is on the clipboard.
    (!text.trim().is_empty() && text.len() <= MAX_COPY).then_some(text)
}

/// Removes the scrollback and what is above the line the cursor is on, which becomes
/// the first line. The program is not told: its cursor is still on the line it was on.
fn clear<T>(engine: &mut Term<T>) {
    // A full-screen program owns its screen, and its scrollback is not in view.
    if engine.mode().contains(TermMode::ALT_SCREEN) {
        return;
    }
    let (rows, last_column) = (engine.screen_lines(), engine.last_column());
    let grid = engine.grid_mut();
    let bottom = i32::try_from(rows).unwrap_or(i32::MAX);
    // The line starts on the first of the rows that wrap into the cursor's row.
    let mut first = grid.cursor.point.line.0.clamp(0, bottom - 1);
    while first > 0
        && grid[Line(first - 1)][last_column]
            .flags
            .contains(Flags::WRAPLINE)
    {
        first -= 1;
    }
    if let Ok(above @ 1..) = usize::try_from(first) {
        grid.scroll_up(&(Line(0)..Line(bottom)), above);
        grid.cursor.point.line -= above;
        // A cursor position the program saved moves with its line, as far as there
        // is a line left for it.
        let saved = &mut grid.saved_cursor.point.line;
        *saved = (*saved - above).max(Line(0));
    }
    grid.clear_history();
    engine.selection = None;
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::vte::ansi::Processor;

    use super::*;
    use crate::config::CursorConfig;

    fn at(row: usize, col: usize) -> ViewPoint {
        ViewPoint { row, col }
    }

    fn size(cols: u16) -> PtySize {
        PtySize {
            cols,
            rows: 24,
            cell_width: 9,
            cell_height: 18,
        }
    }

    fn lines(lines: i32) -> Op {
        Op::Scroll(Scroll::Lines(lines))
    }

    fn taken(queue: &mut Queue) -> Vec<Op> {
        queue.take().ops.into()
    }

    #[test]
    fn queued_changes_of_a_kind_are_folded() {
        let mut queue = Queue::default();
        assert!(queue.is_empty() && !queue.unattended);

        // A drag: the place it has reached is all that matters.
        let start = Op::Select(SelectionKind::Cells, at(0, 0), Side::Left);
        queue.push(start.clone());
        for col in 0..1000 {
            queue.push(Op::SelectTo(at(1, col), Side::Right));
        }
        assert!(!queue.is_empty());
        assert_eq!(
            taken(&mut queue),
            [start, Op::SelectTo(at(1, 999), Side::Right)]
        );
        assert!(queue.is_empty());

        // The wheel: lines add up, either way, and stop at the ends of the number.
        for _ in 0..1000 {
            queue.push(lines(1));
        }
        queue.push(lines(-400));
        assert_eq!(taken(&mut queue), [lines(600)]);
        for _ in 0..3 {
            queue.push(lines(i32::MAX));
        }
        assert_eq!(taken(&mut queue), [lines(i32::MAX)]);
        for _ in 0..3 {
            queue.push(lines(i32::MIN));
        }
        assert_eq!(taken(&mut queue), [lines(i32::MIN)]);

        // Only what follows its own kind joins it.
        let page = Op::Scroll(Scroll::PageUp);
        let to = Op::SelectTo(at(2, 2), Side::Left);
        for op in [
            lines(1),
            page.clone(),
            page.clone(),
            lines(1),
            to.clone(),
            lines(1),
            to.clone(),
        ] {
            queue.push(op);
        }
        assert_eq!(
            taken(&mut queue),
            [
                lines(1),
                page.clone(),
                page,
                lines(1),
                to.clone(),
                lines(1),
                to
            ]
        );
    }

    #[test]
    fn the_queue_has_an_end_and_resizes_take_no_room_in_it() {
        assert_eq!(MAX_QUEUED, 256);
        let mut queue = Queue::default();
        for cols in 10..500 {
            queue.resize(size(cols));
        }
        assert!(!queue.is_empty());
        for _ in 0..255 {
            queue.push(Op::ClearSelection);
        }
        queue.push(Op::SelectTo(at(0, 1), Side::Left));
        // Full: one more is dropped, but one that joins the last still does.
        queue.push(Op::Clear);
        queue.push(Op::SelectTo(at(0, 2), Side::Left));
        let waiting = queue.take();
        assert_eq!(waiting.resize, Some(size(499)));
        let ops = waiting.ops;
        assert_eq!(ops.len(), 256);
        assert_eq!(ops.back(), Some(&Op::SelectTo(at(0, 2), Side::Left)));
        assert!(!ops.contains(&Op::Clear));
        assert!(queue.is_empty());
        let rest = queue.take();
        assert!(rest.resize.is_none() && rest.options.is_none() && rest.ops.is_empty());
        // Options asked for again replace those still waiting, and take no room.
        let beam = CursorConfig {
            style: crate::config::CursorStyle::Beam,
            blink: false,
        };
        queue.reconfigure(100, CursorConfig::default());
        queue.reconfigure(50, beam);
        assert!(!queue.is_empty());
        let waiting = queue.take();
        assert_eq!(waiting.options, Some((50, beam)));
        assert!(waiting.ops.is_empty());
        assert!(queue.is_empty());

        // An abandoned queue holds nothing.
        queue.resize(size(80));
        queue.push(Op::Clear);
        queue.abandon();
        assert!(queue.is_empty() && queue.unattended);
    }

    /// An engine of `cols` x `rows` that has been given `bytes`, and what feeds it.
    fn engine(bytes: &[u8], cols: u16, rows: u16) -> (Term<VoidListener>, Processor) {
        let engine = crate::session::replayed(bytes, cols, rows, 100, CursorConfig::default());
        (engine, Processor::new())
    }

    fn text(engine: &Term<VoidListener>) -> String {
        crate::session::rows_text(engine, true)
    }

    fn cursor(engine: &Term<VoidListener>) -> (i32, usize) {
        let point = engine.grid().cursor.point;
        (point.line.0, point.column.0)
    }

    #[test]
    fn clearing_moves_a_saved_cursor_with_its_line() {
        // Saved on the third row, then the cursor goes on to the fourth.
        let (mut engine, mut parser) = engine(b"one\r\ntwo\r\nthree\x1b7\r\nfour", 10, 6);
        assert_eq!(cursor(&engine), (3, 4));
        assert_eq!(apply(&mut engine, Op::Clear), None);
        assert_eq!(text(&engine), "four\n\n\n\n\n");
        assert_eq!(cursor(&engine), (0, 4));
        // The line it was saved on is gone: the first line is the nearest there is.
        parser.advance(&mut engine, b"\x1b8");
        assert_eq!(cursor(&engine), (0, 5));

        let (mut engine, mut parser) = engine_at_the_bottom();
        apply(&mut engine, Op::Clear);
        assert_eq!(text(&engine), "three\nfour\n\n\n\n");
        parser.advance(&mut engine, b"\x1b8X");
        assert_eq!(text(&engine), "three\nfourX\n\n\n\n");
    }

    /// Four lines, the cursor saved at the end of the fourth and then moved up one.
    fn engine_at_the_bottom() -> (Term<VoidListener>, Processor) {
        engine(b"one\r\ntwo\r\nthree\r\nfour\x1b7\x1b[A", 10, 6)
    }

    #[test]
    fn scrolling_without_a_scrollback_stays_where_it_is() {
        let (mut engine, _) = engine(b"one\r\ntwo", 10, 6);
        for scroll in [
            Scroll::Lines(5),
            Scroll::Lines(-5),
            Scroll::Lines(i32::MAX),
            Scroll::Lines(i32::MIN),
            Scroll::PageUp,
            Scroll::PageDown,
            Scroll::Top,
            Scroll::Bottom,
        ] {
            apply(&mut engine, Op::Scroll(scroll));
            assert_eq!(engine.grid().display_offset(), 0, "{scroll:?}");
        }
    }

    #[test]
    fn nothing_selected_is_nothing_to_copy() {
        let (mut engine, _) = engine(b"word   ", 10, 3);
        assert_eq!(apply(&mut engine, Op::CopySelection), None);
        // Cells that hold nothing, on one row and on several: blanks are no text.
        apply(
            &mut engine,
            Op::Select(SelectionKind::Cells, at(0, 4), Side::Left),
        );
        apply(&mut engine, Op::SelectTo(at(0, 6), Side::Right));
        assert_eq!(apply(&mut engine, Op::CopySelection), None);
        apply(
            &mut engine,
            Op::Select(SelectionKind::Cells, at(1, 0), Side::Left),
        );
        apply(&mut engine, Op::SelectTo(at(2, 9), Side::Right));
        assert_eq!(apply(&mut engine, Op::CopySelection), None);
        apply(
            &mut engine,
            Op::Select(SelectionKind::Lines, at(2, 0), Side::Left),
        );
        assert_eq!(apply(&mut engine, Op::CopySelection), None);
        apply(
            &mut engine,
            Op::Select(SelectionKind::Words, at(0, 1), Side::Left),
        );
        assert_eq!(apply(&mut engine, Op::CopySelection), Some("word".into()));
    }
}

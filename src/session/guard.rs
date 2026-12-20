//! What stands between the parser and the engine.
//!
//! The engine adds every character that has no width of its own (an accent, a
//! joiner, a variation selector) to the cell before the cursor, and a cell keeps
//! every one it is given. A program can print them without end, or ask for the last
//! one again 65,535 times in nine bytes; the guard lets a cell have as many as a
//! screen shows, and drops the rest.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::cursor_icon::CursorIcon;
use alacritty_terminal::vte::ansi::{
    Attr, CharsetIndex, ClearMode, CursorShape, CursorStyle, Handler, Hyperlink, KeyboardModes,
    KeyboardModesApplyBehavior, LineClearMode, Mode, ModifyOtherKeys, PrivateMode, Rgb,
    ScpCharPath, ScpUpdateMode, StandardCharset, TabulationClearMode,
};
use unicode_width::UnicodeWidthChar;

use super::snapshot::MAX_CLUSTER;

/// The engine, as the parser is to see it: give the parser this in the engine's
/// place, every time.
pub(super) struct Guard<'a, T: EventListener>(pub &'a mut Term<T>);

impl<T: EventListener> Guard<'_, T> {
    /// Whether the cell that a character without a width would be added to has all
    /// that a cell keeps. The engine picks that cell in `Term::input`: the one
    /// before the cursor, or the one under it when the line is full, and the first
    /// half of a wide character rather than its second.
    fn full(&self) -> bool {
        let grid = self.0.grid();
        let cursor = &grid.cursor;
        let line = cursor.point.line;
        let mut column = cursor.point.column;
        if !cursor.input_needs_wrap {
            column.0 = column.0.saturating_sub(1);
        }
        if grid[line][column].flags.contains(Flags::WIDE_CHAR_SPACER) {
            column.0 = column.0.saturating_sub(1);
        }
        let kept = grid[line][column].zerowidth().map_or(0, <[char]>::len);
        kept >= MAX_CLUSTER - 1
    }
}

/// Whether the engine adds `c` to a cell rather than give it one of its own: it has
/// no width, by the measure the engine uses. Text is mostly ASCII, where only NUL
/// has none, so the rest of ASCII is not looked up.
#[inline]
fn without_width(c: char) -> bool {
    (!c.is_ascii() || c == '\0') && c.width() == Some(0)
}

/// Hands each of these on to the engine as it came.
macro_rules! hand_on {
    ($($name:ident($($arg:ident: $kind:ty),*);)*) => {
        $(
            #[inline]
            fn $name(&mut self, $($arg: $kind),*) {
                Handler::$name(&mut *self.0, $($arg),*)
            }
        )*
    };
}

// Every method the parser's `Handler` has in vte 0.15.0, 71 of them: one that is
// missing here does nothing, and the engine never hears of what the program asked.
// `the_guard_is_for_this_version_of_the_parser` says when to compare them again.
impl<T: EventListener> Handler for Guard<'_, T> {
    #[inline]
    fn input(&mut self, c: char) {
        // The parser still consumes every byte, including REP and partial
        // sequences. Only specialize a one-cell overwrite in the middle of
        // a row. Let Term handle charset mapping, wrap, insert, wide-cell
        // cleanup and decoration metadata.
        if (' '..='~').contains(&c) && !self.0.mode().contains(TermMode::INSERT) {
            let grid = self.0.grid_mut();
            let cursor = &grid.cursor;
            if !cursor.input_needs_wrap
                && cursor.point.column.0 + 1 < grid.columns()
                && cursor.charsets == Default::default()
                && cursor.template.extra.is_none()
            {
                let template = &cursor.template;
                let (fg, bg, flags) = (template.fg, template.bg, template.flags);
                let cell = grid.cursor_cell();
                if !cell
                    .flags
                    .intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER)
                {
                    cell.c = c;
                    cell.fg = fg;
                    cell.bg = bg;
                    cell.flags = flags;
                    cell.extra = None;
                    grid.cursor.point.column += 1;
                    return;
                }
            }
        }
        if without_width(c) && self.full() {
            return;
        }
        self.0.input(c);
    }

    hand_on! {
        set_title(a: Option<String>);
        set_cursor_style(a: Option<CursorStyle>);
        set_cursor_shape(shape: CursorShape);
        goto(line: i32, col: usize);
        goto_line(line: i32);
        goto_col(col: usize);
        insert_blank(a: usize);
        move_up(a: usize);
        move_down(a: usize);
        identify_terminal(intermediate: Option<char>);
        device_status(a: usize);
        move_forward(col: usize);
        move_backward(col: usize);
        move_down_and_cr(row: usize);
        move_up_and_cr(row: usize);
        put_tab(count: u16);
        backspace();
        carriage_return();
        linefeed();
        bell();
        substitute();
        newline();
        set_horizontal_tabstop();
        scroll_up(a: usize);
        scroll_down(a: usize);
        insert_blank_lines(a: usize);
        delete_lines(a: usize);
        erase_chars(a: usize);
        delete_chars(a: usize);
        move_backward_tabs(count: u16);
        move_forward_tabs(count: u16);
        save_cursor_position();
        restore_cursor_position();
        clear_line(mode: LineClearMode);
        clear_screen(mode: ClearMode);
        clear_tabs(mode: TabulationClearMode);
        set_tabs(interval: u16);
        reset_state();
        reverse_index();
        terminal_attribute(attr: Attr);
        set_mode(mode: Mode);
        unset_mode(mode: Mode);
        report_mode(mode: Mode);
        set_private_mode(mode: PrivateMode);
        unset_private_mode(mode: PrivateMode);
        report_private_mode(mode: PrivateMode);
        set_scrolling_region(top: usize, bottom: Option<usize>);
        set_keypad_application_mode();
        unset_keypad_application_mode();
        set_active_charset(a: CharsetIndex);
        configure_charset(a: CharsetIndex, b: StandardCharset);
        set_color(a: usize, b: Rgb);
        dynamic_color_sequence(a: String, b: usize, c: &str);
        reset_color(a: usize);
        clipboard_store(a: u8, b: &[u8]);
        clipboard_load(a: u8, b: &str);
        decaln();
        push_title();
        pop_title();
        text_area_size_pixels();
        text_area_size_chars();
        set_hyperlink(a: Option<Hyperlink>);
        set_mouse_cursor_icon(a: CursorIcon);
        report_keyboard_mode();
        push_keyboard_mode(mode: KeyboardModes);
        pop_keyboard_modes(to_pop: u16);
        set_keyboard_mode(mode: KeyboardModes, behavior: KeyboardModesApplyBehavior);
        set_modify_other_keys(mode: ModifyOtherKeys);
        report_modify_other_keys();
        set_scp(char_path: ScpCharPath, update_mode: ScpUpdateMode);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use alacritty_terminal::event::{Event, VoidListener};
    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::vte::ansi::Processor;

    use alacritty_terminal::term::Osc52;

    use super::super::{GridSize, engine_config};
    use super::*;
    use crate::config::CursorConfig;
    use crate::pty::PtySize;

    fn engine<T: EventListener>(cols: u16, rows: u16, listener: T) -> Term<T> {
        let size = PtySize {
            cols,
            rows,
            cell_width: 0,
            cell_height: 0,
        };
        // As a session's engine, but one that lets a program ask for the clipboard,
        // so that the question is seen to reach it.
        let mut config = engine_config(100, CursorConfig::default());
        config.osc52 = Osc52::CopyPaste;
        Term::new(config, &GridSize::of(size), listener)
    }

    /// An engine of ten columns that was given `text` through the guard.
    fn guarded(text: &str) -> Term<VoidListener> {
        let mut engine = engine(10, 4, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut Guard(&mut engine), text.as_bytes());
        engine
    }

    /// The character of a cell and the ones added to it.
    fn cell(engine: &Term<VoidListener>, line: i32, column: usize) -> String {
        let cell = &engine.grid()[Line(line)][Column(column)];
        let mut text = String::from(cell.c);
        text.extend(cell.zerowidth().into_iter().flatten());
        text
    }

    const ACUTE: char = '\u{301}';
    const GRAVE: char = '\u{300}';

    fn with(first: &str, mark: char, marks: usize) -> String {
        let mut text = String::from(first);
        text.extend(std::iter::repeat_n(mark, marks));
        text
    }

    #[test]
    fn a_cell_keeps_as_many_combining_characters_as_a_screen_shows() {
        let all = MAX_CLUSTER - 1;
        // As many as that are kept, and the cell after it has its own.
        let text = with("e", ACUTE, all) + &with("x", GRAVE, 2);
        let engine = guarded(&text);
        assert_eq!(cell(&engine, 0, 0), with("e", ACUTE, all));
        assert_eq!(cell(&engine, 0, 1), with("x", GRAVE, 2));
        // More are dropped: the first ones stay, and what follows is printed.
        let text = with("e", ACUTE, all) + &with("", GRAVE, 40) + "x";
        let engine = guarded(&text);
        assert_eq!(cell(&engine, 0, 0), with("e", ACUTE, all));
        assert_eq!(cell(&engine, 0, 1), "x");
        // Coming back to the cell does not start the count again.
        let text = with("e", ACUTE, 10) + "\r\n\x1b[1;2H" + &with("", GRAVE, 40);
        let engine = guarded(&text);
        assert_eq!(
            cell(&engine, 0, 0),
            with("e", ACUTE, 10) + &with("", GRAVE, 5)
        );
    }

    #[test]
    fn a_character_is_measured_as_the_engine_measures_it() {
        for c in '\0'..=char::MAX {
            assert_eq!(without_width(c), c.width() == Some(0), "{c:?}");
        }
        assert!(without_width(ACUTE) && without_width('\u{200d}') && without_width('\u{fe0f}'));
        assert!(!without_width('e') && !without_width('中') && !without_width('\u{1f600}'));
    }

    #[test]
    fn repeating_a_combining_character_stops_at_as_many() {
        let engine = guarded("e\u{301}\x1b[65535b");
        assert_eq!(cell(&engine, 0, 0), with("e", ACUTE, MAX_CLUSTER - 1));
        // Other characters are repeated as before.
        let engine = guarded("ab\x1b[3bc");
        let row: String = (0..6).map(|column| cell(&engine, 0, column)).collect();
        assert_eq!(row, "abbbbc");
    }

    #[test]
    fn the_count_is_of_the_cell_the_engine_adds_to() {
        // After a wide character that is its first half, two cells back.
        let engine = guarded(&with("中", ACUTE, 40));
        assert_eq!(cell(&engine, 0, 0), with("中", ACUTE, MAX_CLUSTER - 1));
        assert_eq!(cell(&engine, 0, 1), " ");
        // In the last column the cursor stays on the cell just printed.
        let engine = guarded(&with("0123456789", ACUTE, 40));
        assert_eq!(cell(&engine, 0, 9), with("9", ACUTE, MAX_CLUSTER - 1));
        assert_eq!(cell(&engine, 0, 8), "8");
        assert_eq!(cell(&engine, 1, 0), " ");
        // At the start of a line it is the first cell, printed or not.
        let engine = guarded(&with("", ACUTE, 40));
        assert_eq!(cell(&engine, 0, 0), with(" ", ACUTE, MAX_CLUSTER - 1));
    }

    /// Keeps what the engine tells its window.
    #[derive(Clone, Default)]
    struct Heard(Arc<Mutex<Vec<String>>>);

    impl EventListener for Heard {
        fn send_event(&self, event: Event) {
            self.0.lock().unwrap().push(format!("{event:?}"));
        }
    }

    /// Output that has the parser call every method of its `Handler` that the
    /// engine does something for; the engines are compared after each piece, so a
    /// piece ends where what a method did still shows.
    ///
    /// Taking any one line out of the guard's list fails the comparison, but for
    /// seven: the parser of this version never calls `newline`, and the engine does
    /// nothing for `substitute`, `set_tabs`, `set_mouse_cursor_icon`,
    /// `set_modify_other_keys`, `report_modify_other_keys` and `set_scp`.
    const EVERYTHING: &[&str] = &[
        "plain text\r\nand a second line\r\n",
        "e\u{301}\u{302} 中文 😀 a\u{200d}b\r\n",
        // Titles: set, saved, set again, taken back.
        "\x1b]0;a title\x07\x1b[22;0t\x1b]2;another\x07\x1b[23;0t\x1b]2;\x07",
        // The cursor's shape, both ways of asking.
        "\x1b[5 q\x1b[0 q\x1b[4 q\x1b]50;CursorShape=1\x07",
        // Moving: to a place, a line, a column; by cells and by lines.
        "\x1b[5;7Ha\x1b[3db\x1b[4Gc\x1b[2Ad\x1b[2Be\x1b[3Cf\x1b[2Dg\x1b[2Eh\x1b[1Fi",
        // Room made in a line.
        "\r\nabcdef\r\x1b[2@",
        // Questions the engine answers.
        "\x1b[c\x1b[>c\x1b[5n\x1b[6n\x1b[14t\x1b[18t\x1b[?u\x1b[?4m\x1b[4$p\x1b[?2026$p",
        // Tab stops: forward and back; all cleared and one set; that one cleared;
        // set at an interval, which the engine ignores.
        "\r\n\ta\x1b[2Ib\x1b[1Zc\r\n",
        "\x1b[3g\x1b[5C\x1bH\rx\ty\r\n",
        "\x1b[6G\x1b[g\rx\ty\r\n",
        "\x1b[?5W\rp\tq\r\n",
        // Single controls.
        "abc\x08\x08d\x07\x1a\x1bEnel\x1bMri\x1bDind\r\n",
        // Scrolling and editing lines.
        "1\r\n2\r\n3\r\n4\r\n5\x1b[2S\x1b[1T\x1b[2;1H\x1b[2L\x1b[1M",
        // Characters erased, and taken out.
        "abcdefgh\r\x1b[2C\x1b[3X",
        "\x1b[2P",
        // The cursor saved and put back, both ways.
        "\x1b7\x1b[10;10Hs\x1b8t\x1b[s\x1b[1;1Hu\x1b[uv",
        // Erasing in the line: after the cursor, before it, all of it.
        "\x1b[5;1Hxxxxxxxxxx\x1b[5D\x1b[K",
        "\x1b[6;1Hyyyyyyyyyy\x1b[5D\x1b[1K",
        "\x1b[7;1Hzzzz\x1b[2K",
        // And on the screen.
        "\x1b[5;5Hxxxxxxxx\x1b[4D\x1b[J",
        "\x1b[1J",
        // How text looks.
        "\x1b[1;3;4;31;48;2;1;2;3mstyled\x1b[4:3;58:2::9:8:7mcurly\x1b[0;7;9minverse\x1b[m\r\n",
        // Modes: inserting, wrapping, the origin, the other screen, the mouse.
        "abcdef\r\x1b[4hXY\x1b[4l\r\n\x1b[20h\n\x1b[20l",
        "\x1b[?7l0123456789012345678901234567890123456789\x1b[?7h\r\n",
        "\x1b[?6h\x1b[2;2Ho\x1b[?6l\x1b[?25l\x1b[?25h\x1b[?2004h\x1b[?1000;1006h\x1b[?1004h",
        "\x1b[?1049halt screen\x1b[?1049l",
        // A part of the screen that scrolls.
        "\x1b[3;6r\x1b[6;1H\n\n\nin a region\x1b[r",
        // The keypad, and the sets of characters.
        "\x1b=",
        "\x1b>\x1b(0lqqk\x1b(B\x1b)0\x0elqk\x0flqk\r\n",
        // Colors: set, asked for, taken back.
        "\x1b]4;1;rgb:12/34/56\x07\x1b]11;#101010\x07\x1b]12;#abcdef\x07",
        "\x1b]4;1;?\x07\x1b]10;?\x07",
        "\x1b]104;1\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07",
        // The clipboard, set and asked for.
        "\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07",
        // The screen test pattern, a link, the pointer's shape.
        "\x1b#8\x1b[1;1H\x1b]8;id=x;https://example.com\x07link\x1b]8;;\x07\x1b]22;pointer\x07",
        // How keys are reported: each step by itself, as the next one undoes it.
        "\x1b[>1u\x1b[?u",
        "\x1b[=5;1u",
        "\x1b[<1u\x1b[?u",
        "\x1b[>4;2m\x1b[?4m",
        "\x1b[>4m",
        // The direction of writing, which the engine ignores.
        "\x1b[1 k",
        // The character before, again; and a whole update at once.
        "r\x1b[3b\x1b[?2026hheld back\x1b[2J\x1b[Hand shown\x1b[?2026l",
        // Back to the start.
        "\x1b[!p\x1bcafter a reset",
    ];

    /// What an engine holds and has said, as text to compare.
    fn state(engine: &Term<Heard>, heard: &Heard) -> String {
        let grid = engine.grid();
        let colors = engine.colors();
        let set: Vec<_> = (0..alacritty_terminal::term::color::COUNT)
            .filter_map(|index| Some((index, colors[index]?)))
            .collect();
        let mut text = format!(
            "{:?} {:?} {:?} {:?} {set:?}\n",
            grid.cursor.point,
            grid.cursor.template,
            engine.mode(),
            engine.cursor_style()
        );
        for line in engine.topmost_line().0..engine.screen_lines() as i32 {
            for column in 0..engine.columns() {
                let cell = &grid[Line(line)][Column(column)];
                text.push_str(&format!("{cell:?}\n"));
            }
        }
        for said in heard.0.lock().unwrap().iter() {
            text.push_str(said);
            text.push('\n');
        }
        text
    }

    #[test]
    fn everything_else_reaches_the_engine_as_it_came() {
        let (heard, heard_guarded) = (Heard::default(), Heard::default());
        let mut bare = engine(40, 12, heard.clone());
        let mut guarded = engine(40, 12, heard_guarded.clone());
        let mut parsers: (Processor, Processor) = (Processor::new(), Processor::new());
        for output in EVERYTHING {
            parsers.0.advance(&mut bare, output.as_bytes());
            parsers
                .1
                .advance(&mut Guard(&mut guarded), output.as_bytes());
            let (bare, guarded) = (state(&bare, &heard), state(&guarded, &heard_guarded));
            assert!(
                bare == guarded,
                "after {output:?}:\n{bare}\n-- guarded:\n{guarded}"
            );
        }
        // The engine heard of it: all of this is more than text.
        let said = heard.0.lock().unwrap().join("\n");
        for part in [
            "Title(another)",
            "ClipboardStore(Clipboard, hello)",
            "ClipboardLoad",
            "PtyWrite(\u{1b}[?6c)",
            "PtyWrite(\u{1b}[8;12;40t)",
            "PtyWrite(\u{1b}[?1u)",
            "PtyWrite(\u{1b}[?2026;2$y)",
            "ColorRequest(256)",
            "TextAreaSizeRequest",
            "Bell",
            "CursorBlinkingChange",
            "MouseCursorDirty",
        ] {
            assert!(said.contains(part), "{part} is not in:\n{said}");
        }
    }

    #[test]
    fn ascii_overwrites_match_the_engine_at_every_boundary() {
        let output = [
            "12345678",
            "abcdefghi",
            "\r\x1b[4hinsert\x1b[4l",
            "\x1b[?7lno wrap     \x1b[?7h",
            "\r日文😀\rXX\x1b[1CY\rZ",
            "\x1b[1;3;4;31mred\x1b[0m",
            "e\u{301}\x08z",
            "\x1b(0lqqqqk\x1b(Babc",
            "\x1b)0\x0exxx\x0fxxx\x1b)B",
            "\x1b]8;id=A;https://a.test\x07link\x1b]8;;\x07end",
            "\x1b[3b",
            "\x1b[?1049h\x1b[2;4r\x1b[4;1Hregion\r\nmore\x1b[?1049l",
            "back\x1b[6n\x1b[?2026hsync\x1b[?2026l",
            "\x1bcreset",
        ]
        .concat();
        for cols in [2, 8, 17] {
            let (a, b) = (Heard::default(), Heard::default());
            let mut reference = engine(cols, 4, a.clone());
            let mut guarded = engine(cols, 4, b.clone());
            let (mut parser, mut other): (Processor, Processor) =
                (Processor::new(), Processor::new());
            for (index, byte) in output.as_bytes().chunks(1).enumerate() {
                parser.advance(&mut reference, byte);
                other.advance(&mut Guard(&mut guarded), byte);
                assert_eq!(
                    reference.grid().cursor,
                    guarded.grid().cursor,
                    "byte {index}"
                );
                assert_eq!(state(&reference, &a), state(&guarded, &b), "byte {index}");
            }
        }
    }

    #[test]
    fn the_guard_is_for_this_version_of_the_parser() {
        // A newer parser may have methods the guard does not hand on. Compare its
        // `Handler` with the guard's, method by method, then name the version here.
        let lock = include_str!("../../Cargo.lock");
        assert!(
            lock.contains("name = \"alacritty_terminal\"\nversion = \"0.26.0\"\n"),
            "verify the ASCII overwrite path against the new Term::input"
        );
        assert!(
            lock.contains("name = \"vte\"\nversion = \"0.15.0\"\n"),
            "another version of vte: see the comment in this test"
        );
    }
}

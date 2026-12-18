//! Mouse reporting: SGR (1006) and the legacy X10-style encoding.

use super::Mods;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    /// No button: the pointer moved with nothing held.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseKind {
    Press,
    Release,
    /// The pointer moved to another cell.
    Motion,
}

/// One mouse event at a grid cell (0-based, from the top left of the screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseInput {
    pub button: MouseButton,
    pub kind: MouseKind,
    pub mods: Mods,
    pub col: usize,
    pub row: usize,
}

/// What the running program asked to be told about the mouse, and in which encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseMode {
    /// Button presses and releases (mode 1000, and implied by the two below).
    pub click: bool,
    /// Motion while a button is held (mode 1002).
    pub drag: bool,
    /// All motion (mode 1003).
    pub motion: bool,
    /// SGR encoding (mode 1006): decimal coordinates, no size limit.
    pub sgr: bool,
    /// UTF-8 coordinates for the legacy encoding (mode 1005).
    pub utf8: bool,
}

impl MouseMode {
    /// Whether the program wants mouse events at all.
    pub fn any(&self) -> bool {
        self.click || self.drag || self.motion
    }
}

/// Encodes a mouse event as the report to send, or `None` when the program did not ask
/// for this kind of event or the encoding cannot express it.
pub fn encode_mouse(input: &MouseInput, mode: MouseMode) -> Option<Vec<u8>> {
    use MouseButton::*;

    let wheel = matches!(input.button, WheelUp | WheelDown | WheelLeft | WheelRight);
    let wanted = match (input.kind, input.button) {
        // A wheel step is a single press; a press needs a button.
        (MouseKind::Release | MouseKind::Motion, _) if wheel => false,
        (MouseKind::Press | MouseKind::Release, None) => false,
        (MouseKind::Press | MouseKind::Release, _) => mode.any(),
        (MouseKind::Motion, None) => mode.motion,
        (MouseKind::Motion, _) => mode.drag || mode.motion,
    };
    if !wanted {
        return Option::None;
    }

    let button = match input.button {
        Left => 0,
        Middle => 1,
        Right => 2,
        None => 3,
        WheelUp => 64,
        WheelDown => 65,
        WheelLeft => 66,
        WheelRight => 67,
    };
    let mut flags = 0;
    if input.mods.contains(Mods::SHIFT) {
        flags += 4;
    }
    if input.mods.contains(Mods::ALT) {
        flags += 8;
    }
    if input.mods.contains(Mods::CTRL) {
        flags += 16;
    }
    if input.kind == MouseKind::Motion {
        flags += 32;
    }

    if mode.sgr {
        let end = if input.kind == MouseKind::Release {
            'm'
        } else {
            'M'
        };
        let report = format!(
            "\x1b[<{};{};{}{end}",
            button + flags,
            input.col + 1,
            input.row + 1
        );
        return Some(report.into_bytes());
    }

    // Legacy form: three values, each offset by 32. A release does not say which button.
    let limit = if mode.utf8 { 2015 } else { 223 };
    if input.col >= limit || input.row >= limit {
        return Option::None;
    }
    let button = if input.kind == MouseKind::Release {
        3
    } else {
        button
    };
    let mut report = vec![0x1b, b'[', b'M', 32 + button + flags];
    for position in [input.col, input.row] {
        let value = 32 + 1 + position;
        if mode.utf8 && position >= 95 {
            report.push(0xc0 + (value / 64) as u8);
            report.push(0x80 + (value % 64) as u8);
        } else {
            report.push(value as u8);
        }
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(button: MouseButton, kind: MouseKind, col: usize, row: usize) -> MouseInput {
        MouseInput {
            button,
            kind,
            mods: Mods::empty(),
            col,
            row,
        }
    }

    const SGR: MouseMode = MouseMode {
        click: true,
        drag: false,
        motion: false,
        sgr: true,
        utf8: false,
    };

    #[test]
    fn sgr_buttons_and_wheel() {
        use MouseButton::*;
        use MouseKind::*;
        assert_eq!(
            encode_mouse(&m(Left, Press, 0, 0), SGR).unwrap(),
            b"\x1b[<0;1;1M"
        );
        assert_eq!(
            encode_mouse(&m(Left, Release, 0, 0), SGR).unwrap(),
            b"\x1b[<0;1;1m"
        );
        assert_eq!(
            encode_mouse(&m(Middle, Press, 2, 1), SGR).unwrap(),
            b"\x1b[<1;3;2M"
        );
        assert_eq!(
            encode_mouse(&m(Right, Press, 2, 1), SGR).unwrap(),
            b"\x1b[<2;3;2M"
        );
        assert_eq!(
            encode_mouse(&m(WheelUp, Press, 9, 4), SGR).unwrap(),
            b"\x1b[<64;10;5M"
        );
        assert_eq!(
            encode_mouse(&m(WheelDown, Press, 9, 4), SGR).unwrap(),
            b"\x1b[<65;10;5M"
        );
    }

    #[test]
    fn sgr_modifiers() {
        let mut i = m(MouseButton::Left, MouseKind::Press, 0, 0);
        i.mods = Mods::SHIFT;
        assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<4;1;1M");
        i.mods = Mods::ALT;
        assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<8;1;1M");
        i.mods = Mods::CTRL;
        assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<16;1;1M");
    }

    #[test]
    fn motion_needs_the_right_mode() {
        use MouseButton::*;
        use MouseKind::*;
        assert_eq!(encode_mouse(&m(Left, Motion, 2, 1), SGR), Option::None);
        let drag = MouseMode { drag: true, ..SGR };
        assert_eq!(
            encode_mouse(&m(Left, Motion, 2, 1), drag).unwrap(),
            b"\x1b[<32;3;2M"
        );
        assert_eq!(encode_mouse(&m(None, Motion, 2, 1), drag), Option::None);
        let all = MouseMode {
            motion: true,
            ..SGR
        };
        assert_eq!(
            encode_mouse(&m(None, Motion, 2, 1), all).unwrap(),
            b"\x1b[<35;3;2M"
        );
    }

    #[test]
    fn nothing_is_sent_when_reporting_is_off() {
        assert_eq!(
            encode_mouse(
                &m(MouseButton::Left, MouseKind::Press, 0, 0),
                MouseMode::default()
            ),
            None
        );
        assert!(!MouseMode::default().any() && SGR.any());
    }

    #[test]
    fn legacy_encoding_and_its_limit() {
        let x10 = MouseMode { sgr: false, ..SGR };
        assert_eq!(
            encode_mouse(&m(MouseButton::Left, MouseKind::Press, 0, 0), x10).unwrap(),
            b"\x1b[M\x20\x21\x21"
        );
        assert_eq!(
            encode_mouse(&m(MouseButton::Left, MouseKind::Release, 0, 0), x10).unwrap(),
            b"\x1b[M\x23\x21\x21"
        );
        assert_eq!(
            encode_mouse(&m(MouseButton::Left, MouseKind::Press, 300, 0), x10),
            None
        );
    }

    // ---- beyond the plan's table ----

    #[test]
    fn sgr_more_buttons_modifiers_and_large_coordinates() {
        use MouseButton::*;
        use MouseKind::*;
        assert_eq!(
            encode_mouse(&m(WheelLeft, Press, 0, 0), SGR).unwrap(),
            b"\x1b[<66;1;1M"
        );
        assert_eq!(
            encode_mouse(&m(WheelRight, Press, 0, 0), SGR).unwrap(),
            b"\x1b[<67;1;1M"
        );
        assert_eq!(
            encode_mouse(&m(Right, Release, 499, 199), SGR).unwrap(),
            b"\x1b[<2;500;200m"
        );
        let mut i = m(Left, Press, 0, 0);
        i.mods = Mods::SHIFT | Mods::CTRL | Mods::SUPER;
        assert_eq!(encode_mouse(&i, SGR).unwrap(), b"\x1b[<20;1;1M"); // Cmd has no bit
        let all = MouseMode {
            motion: true,
            ..SGR
        };
        assert_eq!(
            encode_mouse(&m(Left, Motion, 2, 1), all).unwrap(),
            b"\x1b[<32;3;2M"
        );
        assert_eq!(
            encode_mouse(&m(Right, Motion, 2, 1), all).unwrap(),
            b"\x1b[<34;3;2M"
        );
    }

    #[test]
    fn any_tracking_mode_reports_clicks() {
        use MouseButton::*;
        use MouseKind::*;
        let drag_only = MouseMode {
            click: false,
            drag: true,
            sgr: true,
            ..MouseMode::default()
        };
        assert_eq!(
            encode_mouse(&m(Left, Press, 0, 0), drag_only).unwrap(),
            b"\x1b[<0;1;1M"
        );
        let motion_only = MouseMode {
            motion: true,
            sgr: true,
            ..MouseMode::default()
        };
        assert_eq!(
            encode_mouse(&m(Left, Release, 0, 0), motion_only).unwrap(),
            b"\x1b[<0;1;1m"
        );
        assert!(drag_only.any() && motion_only.any());
        // An encoding without a tracking mode reports nothing.
        let encoding_only = MouseMode {
            sgr: true,
            ..MouseMode::default()
        };
        assert!(!encoding_only.any());
        assert_eq!(
            encode_mouse(&m(Left, Press, 0, 0), encoding_only),
            Option::None
        );
    }

    #[test]
    fn events_that_do_not_exist_are_not_sent() {
        use MouseButton::*;
        use MouseKind::*;
        let all = MouseMode {
            motion: true,
            ..SGR
        };
        assert_eq!(encode_mouse(&m(WheelUp, Release, 0, 0), all), Option::None);
        assert_eq!(encode_mouse(&m(WheelDown, Motion, 0, 0), all), Option::None);
        assert_eq!(encode_mouse(&m(None, Press, 0, 0), all), Option::None);
        assert_eq!(encode_mouse(&m(None, Release, 0, 0), all), Option::None);
    }

    #[test]
    fn legacy_wheel_motion_and_modifiers() {
        use MouseButton::*;
        use MouseKind::*;
        let x10 = MouseMode {
            sgr: false,
            drag: true,
            ..SGR
        };
        assert_eq!(
            encode_mouse(&m(WheelUp, Press, 0, 0), x10).unwrap(),
            b"\x1b[M\x60\x21\x21"
        );
        assert_eq!(
            encode_mouse(&m(WheelDown, Press, 1, 2), x10).unwrap(),
            b"\x1b[M\x61\x22\x23"
        );
        assert_eq!(
            encode_mouse(&m(Left, Motion, 0, 0), x10).unwrap(),
            b"\x1b[M\x40\x21\x21"
        );
        let mut i = m(Right, Press, 0, 0);
        i.mods = Mods::SHIFT;
        assert_eq!(encode_mouse(&i, x10).unwrap(), b"\x1b[M\x26\x21\x21");
        i.kind = Release;
        assert_eq!(encode_mouse(&i, x10).unwrap(), b"\x1b[M\x27\x21\x21");
        // The last cell the one-byte form can address is 222 (0-based); 223 cannot be sent.
        assert_eq!(
            encode_mouse(&m(Left, Press, 222, 222), x10).unwrap(),
            b"\x1b[M\x20\xff\xff"
        );
        assert_eq!(encode_mouse(&m(Left, Press, 223, 0), x10), Option::None);
        assert_eq!(encode_mouse(&m(Left, Press, 0, 223), x10), Option::None);
    }

    #[test]
    fn legacy_utf8_extends_the_range() {
        use MouseButton::*;
        use MouseKind::*;
        let utf8 = MouseMode {
            sgr: false,
            utf8: true,
            ..SGR
        };
        assert_eq!(
            encode_mouse(&m(Left, Press, 94, 0), utf8).unwrap(),
            b"\x1b[M\x20\x7f\x21"
        );
        // 32 + 1 + 95 = 128 = U+0080 = C2 80.
        assert_eq!(
            encode_mouse(&m(Left, Press, 95, 0), utf8).unwrap(),
            b"\x1b[M\x20\xc2\x80\x21"
        );
        assert_eq!(
            encode_mouse(&m(Left, Press, 300, 100), utf8).unwrap(),
            b"\x1b[M\x20\xc5\x8d\xc2\x85"
        );
        assert_eq!(
            encode_mouse(&m(Left, Press, 2014, 0), utf8).unwrap(),
            b"\x1b[M\x20\xdf\xbf\x21"
        );
        assert_eq!(encode_mouse(&m(Left, Press, 2015, 0), utf8), Option::None);
    }
}

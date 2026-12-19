//! Keyboard encoding: the classic xterm sequences and the kitty keyboard protocol.
//!
//! [`encode_key`] is the whole interface: a key event plus the modes the running program
//! has set, in; the bytes to write to the program, out.
//!
//! The kitty-protocol behavior follows Alacritty's encoder (`alacritty/src/input/keyboard.rs`,
//! Apache-2.0) with two deliberate differences: the application-cursor (`SS3`) forms are
//! used only when no kitty flag is active, as the protocol specifies, and the base-layout
//! key is reported when it is known.

use std::fmt::Write;

use super::Mods;

/// A key, identified by what it is rather than where it sits on the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A key that types a character. Holds the character typed *without* Shift in the
    /// current layout: `'a'`, `'1'`, `' '`.
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    /// Forward delete.
    Delete,
    /// A function key, `F(1)` to `F(35)`.
    F(u8),
    Keypad(Keypad),
    /// A modifier key pressed or released by itself.
    Modifier(ModKey),
    CapsLock,
}

/// A key on the numeric keypad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keypad {
    /// `Digit(0)` to `Digit(9)`.
    Digit(u8),
    Decimal,
    Divide,
    Multiply,
    Subtract,
    Add,
    Enter,
    Equal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModKey {
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    SuperLeft,
    SuperRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyAction {
    Press,
    /// The key is held down and auto-repeating.
    Repeat,
    Release,
}

/// One keyboard event, in the terms the encoder needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInput {
    pub key: Key,
    /// Modifiers held. `ALT` must be left out when Option was used to type a special
    /// character rather than as Alt.
    pub mods: Mods,
    pub action: KeyAction,
    /// The text this event typed, if it typed any (never set while Ctrl or Cmd is held).
    pub text: Option<String>,
    /// The character the key types with Shift, when Shift is held and it is known.
    pub shifted: Option<char>,
    /// The character at this key's position on a US keyboard, when the layout differs.
    pub base: Option<char>,
}

impl KeyInput {
    /// A key press as a US keyboard would produce it: fills in `text` and `shifted`.
    pub fn press(key: Key, mods: Mods) -> KeyInput {
        let (text, shifted) = match key {
            Key::Char(c) => {
                let shifted = if mods.contains(Mods::SHIFT) {
                    us_shifted(c)
                } else {
                    None
                };
                let text = if mods.intersects(Mods::CTRL | Mods::ALT | Mods::SUPER) {
                    None
                } else {
                    Some(shifted.unwrap_or(c).to_string())
                };
                (text, shifted)
            }
            _ => (None, None),
        };
        KeyInput {
            key,
            mods,
            action: KeyAction::Press,
            text,
            shifted,
            base: None,
        }
    }
}

bitflags::bitflags! {
    /// The kitty keyboard protocol's "progressive enhancement" flags.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct KittyFlags: u8 {
        const DISAMBIGUATE = 1;
        const REPORT_EVENTS = 2;
        const REPORT_ALTERNATES = 4;
        const REPORT_ALL = 8;
        const REPORT_TEXT = 16;
    }
}

/// The keyboard-related modes the running program has set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyMode {
    /// DECCKM: arrow keys send `SS3` instead of `CSI`.
    pub app_cursor: bool,
    /// DECKPAM: keypad keys send `SS3` sequences instead of digits.
    pub app_keypad: bool,
    pub kitty: KittyFlags,
}

/// Encodes a key event as the bytes to send to the program, or `None` when the event
/// sends nothing (a key release in legacy mode, a bare modifier, a Cmd shortcut).
pub fn encode_key(input: &KeyInput, mode: KeyMode) -> Option<Vec<u8>> {
    let flags = mode.kitty;

    if input.action == KeyAction::Release {
        if !flags.contains(KittyFlags::REPORT_EVENTS) {
            return None;
        }
        // The protocol keeps these three silent on release unless every key is reported,
        // so that a program started from a shell does not see the Enter that launched it.
        let editing = matches!(input.key, Key::Enter | Key::Tab | Key::Backspace);
        if editing && !flags.contains(KittyFlags::REPORT_ALL) {
            return None;
        }
        return sequence(input, mode);
    }

    // Cmd shortcuts belong to the app. Without the kitty protocol there is no way to
    // express them, and sending the bare key would type into the program.
    if flags.is_empty() && input.mods.contains(Mods::SUPER) {
        return None;
    }

    if wants_sequence(input, flags) {
        sequence(input, mode)
    } else {
        legacy_text(input, mode)
    }
}

/// Whether the event is sent as an escape sequence rather than as text or a control code.
fn wants_sequence(input: &KeyInput, flags: KittyFlags) -> bool {
    if flags.contains(KittyFlags::REPORT_ALL) {
        return true;
    }

    let (key, mods) = (input.key, input.mods);
    if flags.contains(KittyFlags::DISAMBIGUATE) {
        let editing = matches!(key, Key::Tab | Key::Enter | Key::Backspace);
        let modified = !mods.is_empty() && (mods != Mods::SHIFT || editing);
        if key == Key::Escape || matches!(key, Key::Keypad(_)) || modified {
            return true;
        }
    }

    // Keys with no text or control-code form always need a sequence.
    !matches!(
        key,
        Key::Char(_) | Key::Enter | Key::Tab | Key::Backspace | Key::Escape | Key::Keypad(_)
    )
}

/// Builds `CSI number ; modifiers : event-type ; text final`.
fn sequence(input: &KeyInput, mode: KeyMode) -> Option<Vec<u8>> {
    let flags = mode.kitty;
    let kitty = flags
        .intersects(KittyFlags::REPORT_ALL | KittyFlags::DISAMBIGUATE | KittyFlags::REPORT_EVENTS);
    let report_all = flags.contains(KittyFlags::REPORT_ALL);
    let event_type = flags.contains(KittyFlags::REPORT_EVENTS) && input.action != KeyAction::Press;
    let mut mods = input.mods;

    let text = input.text.as_deref().filter(|text| {
        flags.contains(KittyFlags::REPORT_TEXT)
            && input.action != KeyAction::Release
            && !text.is_empty()
            && !text.chars().any(char::is_control)
    });

    if !kitty && mods.is_empty() {
        let ss3 = match input.key {
            Key::Up if mode.app_cursor => Some(b'A'),
            Key::Down if mode.app_cursor => Some(b'B'),
            Key::Right if mode.app_cursor => Some(b'C'),
            Key::Left if mode.app_cursor => Some(b'D'),
            Key::Home if mode.app_cursor => Some(b'H'),
            Key::End if mode.app_cursor => Some(b'F'),
            Key::F(1) => Some(b'P'),
            Key::F(2) => Some(b'Q'),
            Key::F(3) => Some(b'R'),
            Key::F(4) => Some(b'S'),
            _ => None,
        };
        if let Some(final_byte) = ss3 {
            return Some(vec![0x1b, b'O', final_byte]);
        }
    }

    // The first parameter defaults to 1 and is written only when another field follows.
    let one = if mods.is_empty() && !event_type && text.is_none() {
        ""
    } else {
        "1"
    };

    let (number, final_char): (String, char) = match input.key {
        Key::Keypad(key) if kitty => (keypad_code(key).to_string(), 'u'),
        Key::Up => (one.into(), 'A'),
        Key::Down => (one.into(), 'B'),
        Key::Right => (one.into(), 'C'),
        Key::Left => (one.into(), 'D'),
        Key::Home => (one.into(), 'H'),
        Key::End => (one.into(), 'F'),
        Key::Insert => ("2".into(), '~'),
        Key::Delete => ("3".into(), '~'),
        Key::PageUp => ("5".into(), '~'),
        Key::PageDown => ("6".into(), '~'),
        Key::F(number) => function_key(number, kitty, one)?,
        Key::Tab if kitty => ("9".into(), 'u'),
        Key::Enter if kitty => ("13".into(), 'u'),
        Key::Escape if kitty => ("27".into(), 'u'),
        Key::Backspace if kitty => ("127".into(), 'u'),
        Key::Char(c) if kitty => (key_code_field(input, c, flags), 'u'),
        Key::Modifier(which) if report_all => {
            let (code, modifier) = match which {
                ModKey::ShiftLeft => (57441, Mods::SHIFT),
                ModKey::ControlLeft => (57442, Mods::CTRL),
                ModKey::AltLeft => (57443, Mods::ALT),
                ModKey::SuperLeft => (57444, Mods::SUPER),
                ModKey::ShiftRight => (57447, Mods::SHIFT),
                ModKey::ControlRight => (57448, Mods::CTRL),
                ModKey::AltRight => (57449, Mods::ALT),
                ModKey::SuperRight => (57450, Mods::SUPER),
            };
            // The protocol wants a modifier key's own bit set on press and clear on
            // release, whatever the window system reported.
            mods.set(modifier, input.action != KeyAction::Release);
            (code.to_string(), 'u')
        }
        Key::CapsLock if report_all => ("57358".into(), 'u'),
        _ => return None,
    };

    let mut out = format!("\x1b[{number}");
    if event_type || !mods.is_empty() || text.is_some() {
        let _ = write!(out, ";{}", 1 + mods.bits());
    }
    if event_type {
        out.push_str(if input.action == KeyAction::Repeat {
            ":2"
        } else {
            ":3"
        });
    }
    if let Some(text) = text {
        for (index, c) in text.chars().enumerate() {
            let _ = write!(out, "{}{}", if index == 0 { ';' } else { ':' }, c as u32);
        }
    }
    out.push(final_char);
    Some(out.into_bytes())
}

/// The number and final character for a function key.
fn function_key(number: u8, kitty: bool, one: &str) -> Option<(String, char)> {
    let legacy = |code: &str| Some((code.to_string(), '~'));
    match number {
        1 => Some((one.into(), 'P')),
        2 => Some((one.into(), 'Q')),
        // The xterm form of F3 (`CSI R`) collides with cursor position reports, so the
        // kitty protocol moves it.
        3 if kitty => legacy("13"),
        3 => Some((one.into(), 'R')),
        4 => Some((one.into(), 'S')),
        5 => legacy("15"),
        6 => legacy("17"),
        7 => legacy("18"),
        8 => legacy("19"),
        9 => legacy("20"),
        10 => legacy("21"),
        11 => legacy("23"),
        12 => legacy("24"),
        13..=35 if kitty => Some(((57376 + u32::from(number) - 13).to_string(), 'u')),
        13 => legacy("25"),
        14 => legacy("26"),
        15 => legacy("28"),
        16 => legacy("29"),
        17 => legacy("31"),
        18 => legacy("32"),
        19 => legacy("33"),
        20 => legacy("34"),
        _ => None,
    }
}

/// `code`, `code:shifted`, `code::base` or `code:shifted:base`.
fn key_code_field(input: &KeyInput, c: char, flags: KittyFlags) -> String {
    let code = c as u32;
    if !flags.contains(KittyFlags::REPORT_ALTERNATES) {
        return code.to_string();
    }
    let shifted = input
        .shifted
        .filter(|&shifted| input.mods.contains(Mods::SHIFT) && shifted != c);
    let base = input.base.filter(|&base| base != c);
    match (shifted, base) {
        (Some(shifted), Some(base)) => format!("{code}:{}:{}", shifted as u32, base as u32),
        (Some(shifted), None) => format!("{code}:{}", shifted as u32),
        (None, Some(base)) => format!("{code}::{}", base as u32),
        (None, None) => code.to_string(),
    }
}

/// Text and control codes: what a key sends when it is not sent as a sequence.
fn legacy_text(input: &KeyInput, mode: KeyMode) -> Option<Vec<u8>> {
    let mods = input.mods;
    if mods.contains(Mods::SUPER) {
        return None;
    }
    let shift = mods.contains(Mods::SHIFT);
    let ctrl = mods.contains(Mods::CTRL);

    let mut out = Vec::new();
    match input.key {
        // Shift+Enter is a line feed so that programs can tell it from Enter and insert
        // a newline instead of submitting.
        Key::Enter => out.push(if shift { b'\n' } else { b'\r' }),
        Key::Tab if shift => out.extend_from_slice(b"\x1b[Z"),
        Key::Tab => out.push(b'\t'),
        Key::Backspace => out.push(if ctrl { 0x08 } else { 0x7f }),
        Key::Escape => out.push(0x1b),
        Key::Keypad(key) => {
            if mode.app_keypad && mods.is_empty() {
                return Some(vec![0x1b, b'O', keypad_application_final(key)]);
            }
            out.push(keypad_text(key));
        }
        Key::Char(c) => {
            let shifted = if shift {
                input.shifted.or_else(|| us_shifted(c))
            } else {
                None
            };
            // Shift changes which character Ctrl applies to: Ctrl+Shift+2 is Ctrl+@.
            // A letter with no control code of its own, as in another alphabet, takes
            // that of the US key at its place: Ctrl+C on a Russian layout is ^C.
            let control = if ctrl {
                shifted
                    .and_then(control_code)
                    .or_else(|| control_code(c))
                    .or_else(|| input.base.and_then(control_code))
            } else {
                None
            };
            match (control, input.text.as_deref()) {
                (Some(code), _) => out.push(code),
                (None, Some(text)) => out.extend_from_slice(text.as_bytes()),
                (None, None) => {
                    let mut utf8 = [0; 4];
                    let typed = shifted.unwrap_or(c).encode_utf8(&mut utf8);
                    out.extend_from_slice(typed.as_bytes());
                }
            }
        }
        _ => return None,
    }

    if out.is_empty() {
        return None;
    }
    if mods.contains(Mods::ALT) {
        out.insert(0, 0x1b);
    }
    Some(out)
}

/// The C0 control code Ctrl produces with a character, if it has one.
fn control_code(c: char) -> Option<u8> {
    Some(match c {
        'a'..='z' => c as u8 - 0x60,
        'A'..='Z' => c as u8 - 0x40,
        ' ' | '@' | '2' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '~' | '6' => 0x1e,
        // Ctrl+- is included because that is what macOS itself produces.
        '_' | '/' | '-' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// What Shift makes of a character on a US keyboard, when that differs from it.
fn us_shifted(c: char) -> Option<char> {
    let shifted = match c {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        _ => {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        }
    };
    (shifted != c).then_some(shifted)
}

/// The kitty protocol's key code for a keypad key.
fn keypad_code(key: Keypad) -> u32 {
    match key {
        Keypad::Digit(digit) => 57399 + u32::from(digit % 10),
        Keypad::Decimal => 57409,
        Keypad::Divide => 57410,
        Keypad::Multiply => 57411,
        Keypad::Subtract => 57412,
        Keypad::Add => 57413,
        Keypad::Enter => 57414,
        Keypad::Equal => 57415,
    }
}

/// The final byte of a keypad key's `SS3` sequence in application keypad mode.
fn keypad_application_final(key: Keypad) -> u8 {
    match key {
        Keypad::Digit(digit) => b'p' + digit % 10,
        Keypad::Multiply => b'j',
        Keypad::Add => b'k',
        Keypad::Subtract => b'm',
        Keypad::Decimal => b'n',
        Keypad::Divide => b'o',
        Keypad::Enter => b'M',
        Keypad::Equal => b'X',
    }
}

/// What a keypad key types in numeric mode.
fn keypad_text(key: Keypad) -> u8 {
    match key {
        Keypad::Digit(digit) => b'0' + digit % 10,
        Keypad::Decimal => b'.',
        Keypad::Divide => b'/',
        Keypad::Multiply => b'*',
        Keypad::Subtract => b'-',
        Keypad::Add => b'+',
        Keypad::Enter => b'\r',
        Keypad::Equal => b'=',
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::chord::parse_chord;

    fn legacy() -> KeyMode {
        KeyMode::default()
    }

    fn kitty(bits: u8) -> KeyMode {
        KeyMode {
            kitty: KittyFlags::from_bits_truncate(bits),
            ..KeyMode::default()
        }
    }

    fn enc(chord: &str, mode: KeyMode) -> Option<Vec<u8>> {
        let (mods, key) = parse_chord(chord).unwrap();
        encode_key(&KeyInput::press(key, mods), mode)
    }

    fn b(s: &str) -> Option<Vec<u8>> {
        Some(s.as_bytes().to_vec())
    }

    fn with_action(key: Key, mods: Mods, action: KeyAction) -> KeyInput {
        KeyInput {
            action,
            ..KeyInput::press(key, mods)
        }
    }

    // ---- the plan's table ----

    #[test]
    fn ctrl_with_a_letter_of_another_alphabet_is_the_us_key_at_its_place() {
        let typed = |key: char, mods: Mods, base: Option<char>| KeyInput {
            base,
            ..KeyInput::press(Key::Char(key), mods)
        };
        // Russian: the key of c types с.
        assert_eq!(
            encode_key(&typed('с', Mods::CTRL, Some('c')), legacy()),
            b("\x03")
        );
        assert_eq!(
            encode_key(&typed('с', Mods::CTRL | Mods::ALT, Some('c')), legacy()),
            b("\x1b\x03")
        );
        // A letter of the layout's own that has a control code keeps it (French: a
        // where a US keyboard has q).
        assert_eq!(
            encode_key(&typed('a', Mods::CTRL, Some('q')), legacy()),
            b("\x01")
        );
        // Without Ctrl, the layout's letter is what is typed.
        let plain = KeyInput {
            text: Some("с".into()),
            ..typed('с', Mods::empty(), Some('c'))
        };
        assert_eq!(encode_key(&plain, legacy()), b("с"));
    }

    #[test]
    fn legacy_text_and_control() {
        assert_eq!(enc("a", legacy()), b("a"));
        assert_eq!(enc("shift+a", legacy()), b("A"));
        assert_eq!(enc("shift+1", legacy()), b("!"));
        assert_eq!(enc("ctrl+c", legacy()), b("\x03"));
        assert_eq!(enc("ctrl+space", legacy()), b("\x00"));
        assert_eq!(enc("ctrl+[", legacy()), b("\x1b"));
        assert_eq!(enc("alt+b", legacy()), b("\x1bb"));
        assert_eq!(enc("ctrl+alt+c", legacy()), b("\x1b\x03"));
        assert_eq!(enc("cmd+a", legacy()), None);
    }

    #[test]
    fn legacy_editing_keys() {
        assert_eq!(enc("enter", legacy()), b("\r"));
        assert_eq!(enc("shift+enter", legacy()), b("\n")); // spec: newline for agent CLIs
        assert_eq!(enc("alt+enter", legacy()), b("\x1b\r"));
        assert_eq!(enc("tab", legacy()), b("\t"));
        assert_eq!(enc("shift+tab", legacy()), b("\x1b[Z"));
        assert_eq!(enc("backspace", legacy()), b("\x7f"));
        assert_eq!(enc("alt+backspace", legacy()), b("\x1b\x7f"));
        assert_eq!(enc("ctrl+backspace", legacy()), b("\x08"));
        assert_eq!(enc("esc", legacy()), b("\x1b"));
    }

    #[test]
    fn legacy_navigation_and_function_keys() {
        let app = KeyMode {
            app_cursor: true,
            ..KeyMode::default()
        };
        assert_eq!(enc("up", legacy()), b("\x1b[A"));
        assert_eq!(enc("up", app), b("\x1bOA"));
        assert_eq!(enc("shift+up", legacy()), b("\x1b[1;2A"));
        assert_eq!(enc("shift+up", app), b("\x1b[1;2A"));
        assert_eq!(enc("alt+right", legacy()), b("\x1b[1;3C"));
        assert_eq!(enc("ctrl+left", legacy()), b("\x1b[1;5D"));
        assert_eq!(enc("ctrl+shift+up", legacy()), b("\x1b[1;6A"));
        assert_eq!(enc("home", legacy()), b("\x1b[H"));
        assert_eq!(enc("home", app), b("\x1bOH"));
        assert_eq!(enc("end", legacy()), b("\x1b[F"));
        assert_eq!(enc("pageup", legacy()), b("\x1b[5~"));
        assert_eq!(enc("pagedown", legacy()), b("\x1b[6~"));
        assert_eq!(enc("delete", legacy()), b("\x1b[3~"));
        assert_eq!(enc("shift+delete", legacy()), b("\x1b[3;2~"));
        assert_eq!(enc("f1", legacy()), b("\x1bOP"));
        assert_eq!(enc("f4", legacy()), b("\x1bOS"));
        assert_eq!(enc("f5", legacy()), b("\x1b[15~"));
        assert_eq!(enc("f12", legacy()), b("\x1b[24~"));
        assert_eq!(enc("shift+f1", legacy()), b("\x1b[1;2P"));
        assert_eq!(enc("ctrl+f5", legacy()), b("\x1b[15;5~"));
    }

    #[test]
    fn legacy_ignores_releases_and_bare_modifiers() {
        let mut k = KeyInput::press(Key::Char('a'), Mods::empty());
        k.action = KeyAction::Release;
        assert_eq!(encode_key(&k, legacy()), None);
        assert_eq!(
            encode_key(
                &KeyInput::press(Key::Modifier(ModKey::ShiftLeft), Mods::SHIFT),
                legacy()
            ),
            None
        );
    }

    #[test]
    fn composed_text_is_sent_as_is() {
        let k = KeyInput {
            key: Key::Char('3'),
            mods: Mods::empty(),
            action: KeyAction::Press,
            text: Some("#".into()),
            shifted: None,
            base: None,
        };
        assert_eq!(encode_key(&k, legacy()), b("#"));
        let k = KeyInput {
            key: Key::Char('e'),
            mods: Mods::empty(),
            action: KeyAction::Press,
            text: Some("é".into()),
            shifted: None,
            base: None,
        };
        assert_eq!(encode_key(&k, kitty(1)), b("é"));
    }

    #[test]
    fn kitty_disambiguate() {
        assert_eq!(enc("a", kitty(1)), b("a"));
        assert_eq!(enc("shift+a", kitty(1)), b("A"));
        assert_eq!(enc("enter", kitty(1)), b("\r"));
        assert_eq!(enc("tab", kitty(1)), b("\t"));
        assert_eq!(enc("backspace", kitty(1)), b("\x7f"));
        assert_eq!(enc("shift+enter", kitty(1)), b("\x1b[13;2u"));
        assert_eq!(enc("ctrl+enter", kitty(1)), b("\x1b[13;5u"));
        assert_eq!(enc("alt+enter", kitty(1)), b("\x1b[13;3u"));
        assert_eq!(enc("shift+tab", kitty(1)), b("\x1b[9;2u"));
        assert_eq!(enc("esc", kitty(1)), b("\x1b[27u"));
        assert_eq!(enc("ctrl+c", kitty(1)), b("\x1b[99;5u"));
        assert_eq!(enc("alt+b", kitty(1)), b("\x1b[98;3u"));
        assert_eq!(enc("ctrl+shift+c", kitty(1)), b("\x1b[99;6u"));
        assert_eq!(enc("cmd+a", kitty(1)), b("\x1b[97;9u"));
        assert_eq!(enc("up", kitty(1)), b("\x1b[A"));
        assert_eq!(enc("shift+up", kitty(1)), b("\x1b[1;2A"));
        assert_eq!(enc("delete", kitty(1)), b("\x1b[3~"));
    }

    #[test]
    fn kitty_event_types_and_report_all() {
        let mut rel = KeyInput::press(Key::Char('a'), Mods::empty());
        rel.action = KeyAction::Release;
        assert_eq!(encode_key(&rel, kitty(1)), None);
        assert_eq!(encode_key(&rel, kitty(1 | 2)), b("\x1b[97;1:3u"));
        let mut rep = KeyInput::press(Key::Up, Mods::empty());
        rep.action = KeyAction::Repeat;
        assert_eq!(encode_key(&rep, kitty(1 | 2)), b("\x1b[1;1:2A"));
        let mut enter_rel = KeyInput::press(Key::Enter, Mods::empty());
        enter_rel.action = KeyAction::Release;
        assert_eq!(encode_key(&enter_rel, kitty(1 | 2)), None);
        assert_eq!(enc("a", kitty(1 | 8)), b("\x1b[97u"));
        assert_eq!(enc("enter", kitty(1 | 8)), b("\x1b[13u"));
        // The reference implementation writes the default modifier value (1) explicitly
        // when text follows, rather than leaving the field empty.
        assert_eq!(enc("a", kitty(1 | 8 | 16)), b("\x1b[97;1;97u"));
        assert_eq!(enc("shift+a", kitty(1 | 4 | 8)), b("\x1b[97:65;2u"));
    }

    // ---- further cases from the reference implementation and the protocol spec ----

    #[test]
    fn legacy_control_mapping() {
        assert_eq!(enc("ctrl+a", legacy()), b("\x01"));
        assert_eq!(enc("ctrl+z", legacy()), b("\x1a"));
        assert_eq!(enc("ctrl+shift+c", legacy()), b("\x03"));
        assert_eq!(enc("ctrl+2", legacy()), b("\x00"));
        assert_eq!(enc("ctrl+3", legacy()), b("\x1b"));
        assert_eq!(enc("ctrl+\\", legacy()), b("\x1c"));
        assert_eq!(enc("ctrl+]", legacy()), b("\x1d"));
        assert_eq!(enc("ctrl+6", legacy()), b("\x1e"));
        assert_eq!(enc("ctrl+/", legacy()), b("\x1f"));
        assert_eq!(enc("ctrl+minus", legacy()), b("\x1f"));
        assert_eq!(enc("ctrl+8", legacy()), b("\x7f"));
        // Shift changes which character Ctrl applies to: Ctrl+? is DEL, Ctrl+/ is US.
        assert_eq!(enc("ctrl+shift+/", legacy()), b("\x7f"));
        assert_eq!(enc("ctrl+shift+2", legacy()), b("\x00"));
        // Keys with no control code are sent as plain text.
        assert_eq!(enc("ctrl+1", legacy()), b("1"));
        assert_eq!(enc("ctrl+;", legacy()), b(";"));
    }

    #[test]
    fn legacy_alt_and_modified_editing_keys() {
        assert_eq!(enc("alt+shift+b", legacy()), b("\x1bB"));
        assert_eq!(enc("alt+space", legacy()), b("\x1b "));
        assert_eq!(enc("shift+space", legacy()), b(" "));
        assert_eq!(enc("alt+esc", legacy()), b("\x1b\x1b"));
        assert_eq!(enc("alt+shift+tab", legacy()), b("\x1b\x1b[Z"));
        assert_eq!(enc("alt+tab", legacy()), b("\x1b\t"));
        assert_eq!(enc("ctrl+enter", legacy()), b("\r"));
        assert_eq!(enc("shift+backspace", legacy()), b("\x7f"));
        assert_eq!(enc("ctrl+alt+backspace", legacy()), b("\x1b\x08"));
    }

    #[test]
    fn legacy_more_function_and_navigation_keys() {
        assert_eq!(enc("f2", legacy()), b("\x1bOQ"));
        assert_eq!(enc("f3", legacy()), b("\x1bOR"));
        assert_eq!(enc("f6", legacy()), b("\x1b[17~"));
        assert_eq!(enc("f7", legacy()), b("\x1b[18~"));
        assert_eq!(enc("f8", legacy()), b("\x1b[19~"));
        assert_eq!(enc("f9", legacy()), b("\x1b[20~"));
        assert_eq!(enc("f10", legacy()), b("\x1b[21~"));
        assert_eq!(enc("f11", legacy()), b("\x1b[23~"));
        assert_eq!(enc("f13", legacy()), b("\x1b[25~"));
        assert_eq!(enc("f20", legacy()), b("\x1b[34~"));
        assert_eq!(enc("f21", legacy()), None);
        assert_eq!(enc("ctrl+f3", legacy()), b("\x1b[1;5R"));
        assert_eq!(enc("insert", legacy()), b("\x1b[2~"));
        assert_eq!(enc("alt+pageup", legacy()), b("\x1b[5;3~"));
        assert_eq!(enc("down", legacy()), b("\x1b[B"));
        assert_eq!(enc("left", legacy()), b("\x1b[D"));
        let app = KeyMode {
            app_cursor: true,
            ..KeyMode::default()
        };
        assert_eq!(enc("end", app), b("\x1bOF"));
        assert_eq!(enc("left", app), b("\x1bOD"));
    }

    #[test]
    fn command_shortcuts_send_nothing_in_legacy_mode() {
        assert_eq!(enc("cmd+up", legacy()), None);
        assert_eq!(enc("cmd+enter", legacy()), None);
        assert_eq!(enc("cmd+shift+a", legacy()), None);
        assert_eq!(enc("cmd+f1", legacy()), None);
    }

    #[test]
    fn repeat_is_a_press_in_legacy_mode() {
        let rep = with_action(Key::Char('a'), Mods::empty(), KeyAction::Repeat);
        assert_eq!(encode_key(&rep, legacy()), b("a"));
        let rep = with_action(Key::Left, Mods::empty(), KeyAction::Repeat);
        assert_eq!(encode_key(&rep, legacy()), b("\x1b[D"));
    }

    #[test]
    fn keypad_keys() {
        let app = KeyMode {
            app_keypad: true,
            ..KeyMode::default()
        };
        let pad = |k: Keypad, mode: KeyMode| {
            encode_key(&KeyInput::press(Key::Keypad(k), Mods::empty()), mode)
        };
        assert_eq!(pad(Keypad::Digit(5), legacy()), b("5"));
        assert_eq!(pad(Keypad::Enter, legacy()), b("\r"));
        assert_eq!(pad(Keypad::Add, legacy()), b("+"));
        assert_eq!(pad(Keypad::Digit(0), app), b("\x1bOp"));
        assert_eq!(pad(Keypad::Digit(5), app), b("\x1bOu"));
        assert_eq!(pad(Keypad::Digit(9), app), b("\x1bOy"));
        assert_eq!(pad(Keypad::Enter, app), b("\x1bOM"));
        assert_eq!(pad(Keypad::Multiply, app), b("\x1bOj"));
        assert_eq!(pad(Keypad::Add, app), b("\x1bOk"));
        assert_eq!(pad(Keypad::Subtract, app), b("\x1bOm"));
        assert_eq!(pad(Keypad::Decimal, app), b("\x1bOn"));
        assert_eq!(pad(Keypad::Divide, app), b("\x1bOo"));
        assert_eq!(pad(Keypad::Equal, app), b("\x1bOX"));
        assert_eq!(pad(Keypad::Digit(0), kitty(1)), b("\x1b[57399u"));
        assert_eq!(pad(Keypad::Digit(5), kitty(1)), b("\x1b[57404u"));
        assert_eq!(pad(Keypad::Decimal, kitty(1)), b("\x1b[57409u"));
        assert_eq!(pad(Keypad::Divide, kitty(1)), b("\x1b[57410u"));
        assert_eq!(pad(Keypad::Multiply, kitty(1)), b("\x1b[57411u"));
        assert_eq!(pad(Keypad::Subtract, kitty(1)), b("\x1b[57412u"));
        assert_eq!(pad(Keypad::Add, kitty(1)), b("\x1b[57413u"));
        assert_eq!(pad(Keypad::Enter, kitty(1)), b("\x1b[57414u"));
        assert_eq!(pad(Keypad::Equal, kitty(1)), b("\x1b[57415u"));
    }

    #[test]
    fn kitty_function_keys() {
        assert_eq!(enc("f1", kitty(1)), b("\x1b[P"));
        assert_eq!(enc("f2", kitty(1)), b("\x1b[Q"));
        assert_eq!(enc("f3", kitty(1)), b("\x1b[13~"));
        assert_eq!(enc("shift+f3", kitty(1)), b("\x1b[13;2~"));
        assert_eq!(enc("f4", kitty(1)), b("\x1b[S"));
        assert_eq!(enc("f5", kitty(1)), b("\x1b[15~"));
        assert_eq!(enc("f12", kitty(1)), b("\x1b[24~"));
        assert_eq!(enc("f13", kitty(1)), b("\x1b[57376u"));
        assert_eq!(enc("f35", kitty(1)), b("\x1b[57398u"));
        assert_eq!(enc("cmd+up", kitty(1)), b("\x1b[1;9A"));
    }

    #[test]
    fn kitty_mode_never_uses_the_application_cursor_form() {
        let app = KeyMode {
            app_cursor: true,
            ..kitty(1)
        };
        assert_eq!(enc("up", app), b("\x1b[A"));
        assert_eq!(enc("home", app), b("\x1b[H"));
    }

    #[test]
    fn kitty_space_and_plain_shift() {
        assert_eq!(enc("space", kitty(1)), b(" "));
        assert_eq!(enc("shift+space", kitty(1)), b(" "));
        assert_eq!(enc("ctrl+space", kitty(1)), b("\x1b[32;5u"));
        assert_eq!(enc("shift+1", kitty(1)), b("!"));
        assert_eq!(enc("alt+shift+tab", kitty(1)), b("\x1b[9;4u"));
        assert_eq!(enc("shift+backspace", kitty(1)), b("\x1b[127;2u"));
    }

    #[test]
    fn kitty_flags_without_disambiguate_keep_legacy_text() {
        assert_eq!(enc("ctrl+c", kitty(2)), b("\x03"));
        assert_eq!(enc("esc", kitty(2)), b("\x1b"));
        assert_eq!(enc("shift+tab", kitty(2)), b("\x1b[Z"));
        assert_eq!(enc("up", kitty(2)), b("\x1b[A"));
    }

    #[test]
    fn kitty_report_all_covers_every_key() {
        assert_eq!(enc("esc", kitty(8)), b("\x1b[27u"));
        assert_eq!(enc("tab", kitty(8)), b("\x1b[9u"));
        assert_eq!(enc("backspace", kitty(8)), b("\x1b[127u"));
        assert_eq!(enc("space", kitty(8)), b("\x1b[32u"));
        assert_eq!(enc("shift+a", kitty(8)), b("\x1b[97;2u"));
        let shift_down = KeyInput::press(Key::Modifier(ModKey::ShiftLeft), Mods::SHIFT);
        assert_eq!(encode_key(&shift_down, kitty(8)), b("\x1b[57441;2u"));
        assert_eq!(encode_key(&shift_down, kitty(1)), None);
        let shift_up = with_action(
            Key::Modifier(ModKey::ShiftRight),
            Mods::empty(),
            KeyAction::Release,
        );
        assert_eq!(encode_key(&shift_up, kitty(2 | 8)), b("\x1b[57447;1:3u"));
        let ctrl_down = KeyInput::press(Key::Modifier(ModKey::ControlLeft), Mods::empty());
        assert_eq!(encode_key(&ctrl_down, kitty(8)), b("\x1b[57442;5u"));
        let alt_right = KeyInput::press(Key::Modifier(ModKey::AltRight), Mods::ALT);
        assert_eq!(encode_key(&alt_right, kitty(8)), b("\x1b[57449;3u"));
        let cmd_left = KeyInput::press(Key::Modifier(ModKey::SuperLeft), Mods::SUPER);
        assert_eq!(encode_key(&cmd_left, kitty(8)), b("\x1b[57444;9u"));
        let caps = KeyInput::press(Key::CapsLock, Mods::empty());
        assert_eq!(encode_key(&caps, kitty(8)), b("\x1b[57358u"));
        assert_eq!(encode_key(&caps, kitty(1)), None);
        let enter_up = with_action(Key::Enter, Mods::empty(), KeyAction::Release);
        assert_eq!(encode_key(&enter_up, kitty(2 | 8)), b("\x1b[13;1:3u"));
    }

    #[test]
    fn kitty_alternate_keys() {
        assert_eq!(enc("shift+1", kitty(1 | 4 | 8)), b("\x1b[49:33;2u"));
        assert_eq!(enc("a", kitty(1 | 4 | 8)), b("\x1b[97u"));
        // A Cyrillic layout: the key that types "с" sits where "c" is on a US keyboard.
        let es = KeyInput {
            base: Some('c'),
            ..KeyInput::press(Key::Char('с'), Mods::CTRL)
        };
        assert_eq!(encode_key(&es, kitty(1 | 4)), b("\x1b[1089::99;5u"));
        assert_eq!(encode_key(&es, kitty(1)), b("\x1b[1089;5u"));
        let es_shift = KeyInput {
            base: Some('c'),
            shifted: Some('С'),
            ..KeyInput::press(Key::Char('с'), Mods::CTRL | Mods::SHIFT)
        };
        assert_eq!(
            encode_key(&es_shift, kitty(1 | 4)),
            b("\x1b[1089:1057:99;6u")
        );
        // A base key equal to the key itself adds nothing.
        let same = KeyInput {
            base: Some('c'),
            ..KeyInput::press(Key::Char('c'), Mods::CTRL)
        };
        assert_eq!(encode_key(&same, kitty(1 | 4)), b("\x1b[99;5u"));
    }

    #[test]
    fn kitty_associated_text() {
        assert_eq!(enc("shift+a", kitty(1 | 8 | 16)), b("\x1b[97;2;65u"));
        assert_eq!(enc("ctrl+a", kitty(1 | 8 | 16)), b("\x1b[97;5u"));
        assert_eq!(enc("enter", kitty(1 | 8 | 16)), b("\x1b[13u"));
        let release = with_action(Key::Char('a'), Mods::empty(), KeyAction::Release);
        assert_eq!(
            encode_key(&release, kitty(1 | 2 | 8 | 16)),
            b("\x1b[97;1:3u")
        );
        let repeat = with_action(Key::Char('a'), Mods::empty(), KeyAction::Repeat);
        assert_eq!(
            encode_key(&repeat, kitty(1 | 2 | 8 | 16)),
            b("\x1b[97;1:2;97u")
        );
    }

    #[test]
    fn press_fills_text_like_a_us_keyboard() {
        let k = KeyInput::press(Key::Char('a'), Mods::SHIFT);
        assert_eq!(
            (k.text.as_deref(), k.shifted, k.base),
            (Some("A"), Some('A'), None)
        );
        let k = KeyInput::press(Key::Char('1'), Mods::SHIFT);
        assert_eq!((k.text.as_deref(), k.shifted), (Some("!"), Some('!')));
        let k = KeyInput::press(Key::Char('/'), Mods::SHIFT);
        assert_eq!((k.text.as_deref(), k.shifted), (Some("?"), Some('?')));
        let k = KeyInput::press(Key::Char('a'), Mods::empty());
        assert_eq!((k.text.as_deref(), k.shifted), (Some("a"), None));
        let k = KeyInput::press(Key::Char('a'), Mods::CTRL | Mods::SHIFT);
        assert_eq!((k.text.as_deref(), k.shifted), (None, Some('A')));
        assert_eq!(KeyInput::press(Key::Char('a'), Mods::ALT).text, None);
        assert_eq!(KeyInput::press(Key::Char('a'), Mods::SUPER).text, None);
        let k = KeyInput::press(Key::Enter, Mods::SHIFT);
        assert_eq!(
            (k.text, k.shifted, k.action),
            (None, None, KeyAction::Press)
        );
    }
}

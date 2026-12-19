//! Keys as winit hands them over, in the terms of the encoder.

use termy::input::{Key, KeyAction, KeyInput, Keypad, ModKey, Mods};
use winit::keyboard::{Key as Logical, KeyCode, KeyLocation, NamedKey, PhysicalKey};

/// What winit says of one key event.
pub struct KeyParts<'a> {
    /// The key with the modifiers applied, as the layout has it.
    pub logical: &'a Logical,
    /// The key with no modifier applied.
    pub unmodified: &'a Logical,
    /// The text the event typed.
    pub text: Option<&'a str>,
    pub location: KeyLocation,
    pub physical: PhysicalKey,
    pub pressed: bool,
    pub repeat: bool,
    /// Option acts as Alt for this event, as the config's `option_as_alt` says for
    /// the Option key held: winit then typed the key as if Option were not held.
    pub option_is_alt: bool,
}

/// The key event as the encoder takes it; `None` for a key that is nothing to send:
/// a dead key, or a key with neither a character nor a name.
pub fn key_input(parts: &KeyParts, mods: Mods) -> Option<KeyInput> {
    let key = key_of(parts)?;
    let action = match (parts.pressed, parts.repeat) {
        (false, _) => KeyAction::Release,
        (true, true) => KeyAction::Repeat,
        (true, false) => KeyAction::Press,
    };
    let mut input = KeyInput {
        key,
        mods,
        action,
        text: None,
        shifted: None,
        base: None,
    };
    let Key::Char(c) = key else {
        return Some(input);
    };
    let typed = parts.text.filter(|text| !text.is_empty());
    let command = mods.intersects(Mods::CTRL | Mods::SUPER);
    // Option typed a character of its own (©, or — with Shift): it was not held as
    // Alt, and the character goes as it is.
    let option_typed = mods.contains(Mods::ALT)
        && !parts.option_is_alt
        && !command
        && typed.is_some_and(|typed| !plain(typed, c));
    if option_typed {
        input.mods.remove(Mods::ALT);
    } else if mods.contains(Mods::SHIFT) {
        input.shifted = one_character(parts.logical).filter(|shifted| *shifted != c);
    }
    if !command {
        input.text = typed.map(str::to_owned);
    }
    input.base = us_character(parts.physical).filter(|base| *base != c);
    Some(input)
}

/// Whether `typed` is the key's own character `c`, or its capital.
fn plain(typed: &str, c: char) -> bool {
    let mut capital = c.to_uppercase();
    let one = |text: &str| {
        let mut chars = text.chars();
        chars.next().filter(|_| chars.next().is_none())
    };
    one(typed).is_some_and(|typed| {
        typed == c || (Some(typed) == capital.next() && capital.next().is_none())
    })
}

/// The key, by what it is: a character key by its character without modifiers, in
/// lower case; the keypad by where it is.
fn key_of(parts: &KeyParts) -> Option<Key> {
    if parts.location == KeyLocation::Numpad {
        if let Some(key) = keypad(parts.physical) {
            return Some(Key::Keypad(key));
        }
    }
    match parts.logical {
        Logical::Named(named) => named_key(*named, parts.location),
        Logical::Character(_) => one_character(parts.unmodified)
            .or_else(|| one_character(parts.logical))
            .map(|c| Key::Char(lower(c))),
        Logical::Dead(_) | Logical::Unidentified(_) => None,
    }
}

/// The one character a key is, if it is one.
fn one_character(key: &Logical) -> Option<char> {
    let Logical::Character(text) = key else {
        return None;
    };
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// `c` in lower case, when that is one character.
fn lower(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => c,
    }
}

/// The function keys, from F1.
const FUNCTION_KEYS: [NamedKey; 35] = [
    NamedKey::F1,
    NamedKey::F2,
    NamedKey::F3,
    NamedKey::F4,
    NamedKey::F5,
    NamedKey::F6,
    NamedKey::F7,
    NamedKey::F8,
    NamedKey::F9,
    NamedKey::F10,
    NamedKey::F11,
    NamedKey::F12,
    NamedKey::F13,
    NamedKey::F14,
    NamedKey::F15,
    NamedKey::F16,
    NamedKey::F17,
    NamedKey::F18,
    NamedKey::F19,
    NamedKey::F20,
    NamedKey::F21,
    NamedKey::F22,
    NamedKey::F23,
    NamedKey::F24,
    NamedKey::F25,
    NamedKey::F26,
    NamedKey::F27,
    NamedKey::F28,
    NamedKey::F29,
    NamedKey::F30,
    NamedKey::F31,
    NamedKey::F32,
    NamedKey::F33,
    NamedKey::F34,
    NamedKey::F35,
];

fn named_key(named: NamedKey, location: KeyLocation) -> Option<Key> {
    let side = |left, right| {
        Key::Modifier(if location == KeyLocation::Right {
            right
        } else {
            left
        })
    };
    if let Some(at) = FUNCTION_KEYS.iter().position(|key| *key == named) {
        return u8::try_from(at + 1).ok().map(Key::F);
    }
    Some(match named {
        NamedKey::Enter => Key::Enter,
        NamedKey::Tab => Key::Tab,
        NamedKey::Space => Key::Char(' '),
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Escape => Key::Escape,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::Insert => Key::Insert,
        NamedKey::Delete => Key::Delete,
        NamedKey::CapsLock => Key::CapsLock,
        NamedKey::Shift => side(ModKey::ShiftLeft, ModKey::ShiftRight),
        NamedKey::Control => side(ModKey::ControlLeft, ModKey::ControlRight),
        NamedKey::Alt => side(ModKey::AltLeft, ModKey::AltRight),
        NamedKey::Super | NamedKey::Meta => side(ModKey::SuperLeft, ModKey::SuperRight),
        _ => return None,
    })
}

fn keypad(physical: PhysicalKey) -> Option<Keypad> {
    let PhysicalKey::Code(code) = physical else {
        return None;
    };
    const DIGITS: [KeyCode; 10] = [
        KeyCode::Numpad0,
        KeyCode::Numpad1,
        KeyCode::Numpad2,
        KeyCode::Numpad3,
        KeyCode::Numpad4,
        KeyCode::Numpad5,
        KeyCode::Numpad6,
        KeyCode::Numpad7,
        KeyCode::Numpad8,
        KeyCode::Numpad9,
    ];
    if let Some(digit) = DIGITS.iter().position(|key| *key == code) {
        return u8::try_from(digit).ok().map(Keypad::Digit);
    }
    Some(match code {
        KeyCode::NumpadDecimal => Keypad::Decimal,
        KeyCode::NumpadDivide => Keypad::Divide,
        KeyCode::NumpadMultiply => Keypad::Multiply,
        KeyCode::NumpadSubtract => Keypad::Subtract,
        KeyCode::NumpadAdd => Keypad::Add,
        KeyCode::NumpadEnter => Keypad::Enter,
        KeyCode::NumpadEqual => Keypad::Equal,
        _ => return None,
    })
}

/// The character the key at this place types on a US keyboard.
fn us_character(physical: PhysicalKey) -> Option<char> {
    const KEYS: [(KeyCode, char); 48] = [
        (KeyCode::KeyA, 'a'),
        (KeyCode::KeyB, 'b'),
        (KeyCode::KeyC, 'c'),
        (KeyCode::KeyD, 'd'),
        (KeyCode::KeyE, 'e'),
        (KeyCode::KeyF, 'f'),
        (KeyCode::KeyG, 'g'),
        (KeyCode::KeyH, 'h'),
        (KeyCode::KeyI, 'i'),
        (KeyCode::KeyJ, 'j'),
        (KeyCode::KeyK, 'k'),
        (KeyCode::KeyL, 'l'),
        (KeyCode::KeyM, 'm'),
        (KeyCode::KeyN, 'n'),
        (KeyCode::KeyO, 'o'),
        (KeyCode::KeyP, 'p'),
        (KeyCode::KeyQ, 'q'),
        (KeyCode::KeyR, 'r'),
        (KeyCode::KeyS, 's'),
        (KeyCode::KeyT, 't'),
        (KeyCode::KeyU, 'u'),
        (KeyCode::KeyV, 'v'),
        (KeyCode::KeyW, 'w'),
        (KeyCode::KeyX, 'x'),
        (KeyCode::KeyY, 'y'),
        (KeyCode::KeyZ, 'z'),
        (KeyCode::Digit0, '0'),
        (KeyCode::Digit1, '1'),
        (KeyCode::Digit2, '2'),
        (KeyCode::Digit3, '3'),
        (KeyCode::Digit4, '4'),
        (KeyCode::Digit5, '5'),
        (KeyCode::Digit6, '6'),
        (KeyCode::Digit7, '7'),
        (KeyCode::Digit8, '8'),
        (KeyCode::Digit9, '9'),
        (KeyCode::Minus, '-'),
        (KeyCode::Equal, '='),
        (KeyCode::BracketLeft, '['),
        (KeyCode::BracketRight, ']'),
        (KeyCode::Backslash, '\\'),
        (KeyCode::Semicolon, ';'),
        (KeyCode::Quote, '\''),
        (KeyCode::Backquote, '`'),
        (KeyCode::Comma, ','),
        (KeyCode::Period, '.'),
        (KeyCode::Slash, '/'),
        (KeyCode::Space, ' '),
    ];
    let PhysicalKey::Code(code) = physical else {
        return None;
    };
    KEYS.iter().find(|(key, _)| *key == code).map(|(_, c)| *c)
}

#[cfg(test)]
pub mod tests {
    use winit::keyboard::NativeKey;

    use super::*;

    /// A row of the table: what winit says, and what the encoder is to get.
    pub struct Row {
        pub name: &'static str,
        pub logical: Logical,
        pub unmodified: Logical,
        pub text: Option<&'static str>,
        pub location: KeyLocation,
        pub physical: PhysicalKey,
        pub pressed: bool,
        pub repeat: bool,
        pub option_is_alt: bool,
        pub mods: Mods,
        pub expected: Option<KeyInput>,
    }

    impl Row {
        pub fn parts(&self) -> KeyParts<'_> {
            KeyParts {
                logical: &self.logical,
                unmodified: &self.unmodified,
                text: self.text,
                location: self.location,
                physical: self.physical,
                pressed: self.pressed,
                repeat: self.repeat,
                option_is_alt: self.option_is_alt,
            }
        }
    }

    fn character(text: &str) -> Logical {
        Logical::Character(text.into())
    }

    /// A character key pressed: `logical` with the modifiers, `unmodified` without.
    fn typed(
        name: &'static str,
        logical: &str,
        unmodified: &str,
        text: Option<&'static str>,
        code: KeyCode,
        mods: Mods,
        expected: Option<KeyInput>,
    ) -> Row {
        Row {
            name,
            logical: character(logical),
            unmodified: character(unmodified),
            text,
            location: KeyLocation::Standard,
            physical: PhysicalKey::Code(code),
            pressed: true,
            repeat: false,
            option_is_alt: false,
            mods,
            expected,
        }
    }

    /// A named key pressed.
    fn named(
        name: &'static str,
        key: NamedKey,
        text: Option<&'static str>,
        code: KeyCode,
        mods: Mods,
        expected: Option<KeyInput>,
    ) -> Row {
        Row {
            name,
            logical: Logical::Named(key),
            unmodified: Logical::Named(key),
            text,
            location: KeyLocation::Standard,
            physical: PhysicalKey::Code(code),
            pressed: true,
            repeat: false,
            option_is_alt: false,
            mods,
            expected,
        }
    }

    fn input(
        key: Key,
        mods: Mods,
        text: Option<&str>,
        shifted: Option<char>,
        base: Option<char>,
    ) -> Option<KeyInput> {
        Some(KeyInput {
            key,
            mods,
            action: KeyAction::Press,
            text: text.map(str::to_owned),
            shifted,
            base,
        })
    }

    /// Every rule of `key_input`, one row or more each.
    pub fn table() -> Vec<Row> {
        let none = Mods::empty();
        let (shift, ctrl, alt, cmd) = (Mods::SHIFT, Mods::CTRL, Mods::ALT, Mods::SUPER);
        let plain = |key: Key, mods: Mods| input(key, mods, None, None, None);
        let mut rows = vec![
            typed(
                "a",
                "a",
                "a",
                Some("a"),
                KeyCode::KeyA,
                none,
                input(Key::Char('a'), none, Some("a"), None, None),
            ),
            typed(
                "shift+a",
                "A",
                "a",
                Some("A"),
                KeyCode::KeyA,
                shift,
                input(Key::Char('a'), shift, Some("A"), Some('A'), None),
            ),
            // Text comes with Ctrl and Cmd, and does not go on.
            typed(
                "ctrl+c",
                "c",
                "c",
                Some("c"),
                KeyCode::KeyC,
                ctrl,
                input(Key::Char('c'), ctrl, None, None, None),
            ),
            typed(
                "cmd+v",
                "v",
                "v",
                Some("v"),
                KeyCode::KeyV,
                cmd,
                input(Key::Char('v'), cmd, None, None, None),
            ),
            // Option typed a character of its own: it was not Alt.
            typed(
                "option+g typing ©",
                "©",
                "g",
                Some("©"),
                KeyCode::KeyG,
                alt,
                input(Key::Char('g'), none, Some("©"), None, None),
            ),
            typed(
                "shift+option+minus typing —",
                "—",
                "-",
                Some("—"),
                KeyCode::Minus,
                shift | alt,
                input(Key::Char('-'), shift, Some("—"), None, None),
            ),
            typed(
                "ctrl+option+c",
                "c",
                "c",
                Some("c"),
                KeyCode::KeyC,
                ctrl | alt,
                input(Key::Char('c'), ctrl | alt, None, None, None),
            ),
            // With Ctrl, winit types the key with Shift alone: Option is Alt.
            typed(
                "ctrl+shift+option+1",
                "!",
                "1",
                Some("!"),
                KeyCode::Digit1,
                ctrl | shift | alt,
                input(Key::Char('1'), ctrl | shift | alt, None, Some('!'), None),
            ),
            named(
                "option+left",
                NamedKey::ArrowLeft,
                None,
                KeyCode::ArrowLeft,
                alt,
                plain(Key::Left, alt),
            ),
            named(
                "enter",
                NamedKey::Enter,
                Some("\r"),
                KeyCode::Enter,
                none,
                plain(Key::Enter, none),
            ),
            named(
                "shift+enter",
                NamedKey::Enter,
                Some("\r"),
                KeyCode::Enter,
                shift,
                plain(Key::Enter, shift),
            ),
            named(
                "tab",
                NamedKey::Tab,
                Some("\t"),
                KeyCode::Tab,
                none,
                plain(Key::Tab, none),
            ),
            named(
                "escape",
                NamedKey::Escape,
                Some("\u{1b}"),
                KeyCode::Escape,
                none,
                plain(Key::Escape, none),
            ),
            named(
                "backspace",
                NamedKey::Backspace,
                Some("\u{7f}"),
                KeyCode::Backspace,
                none,
                plain(Key::Backspace, none),
            ),
            named(
                "space",
                NamedKey::Space,
                Some(" "),
                KeyCode::Space,
                none,
                input(Key::Char(' '), none, Some(" "), None, None),
            ),
            named(
                "ctrl+space",
                NamedKey::Space,
                Some(" "),
                KeyCode::Space,
                ctrl,
                input(Key::Char(' '), ctrl, None, None, None),
            ),
            named(
                "up",
                NamedKey::ArrowUp,
                None,
                KeyCode::ArrowUp,
                none,
                plain(Key::Up, none),
            ),
            named(
                "down",
                NamedKey::ArrowDown,
                None,
                KeyCode::ArrowDown,
                none,
                plain(Key::Down, none),
            ),
            named(
                "left",
                NamedKey::ArrowLeft,
                None,
                KeyCode::ArrowLeft,
                none,
                plain(Key::Left, none),
            ),
            named(
                "right",
                NamedKey::ArrowRight,
                None,
                KeyCode::ArrowRight,
                none,
                plain(Key::Right, none),
            ),
            named(
                "home",
                NamedKey::Home,
                None,
                KeyCode::Home,
                none,
                plain(Key::Home, none),
            ),
            named(
                "page down",
                NamedKey::PageDown,
                None,
                KeyCode::PageDown,
                shift,
                plain(Key::PageDown, shift),
            ),
            named(
                "delete",
                NamedKey::Delete,
                None,
                KeyCode::Delete,
                none,
                plain(Key::Delete, none),
            ),
            named(
                "f1",
                NamedKey::F1,
                None,
                KeyCode::F1,
                none,
                plain(Key::F(1), none),
            ),
            named(
                "f35",
                NamedKey::F35,
                None,
                KeyCode::F35,
                none,
                plain(Key::F(35), none),
            ),
            named(
                "caps lock",
                NamedKey::CapsLock,
                None,
                KeyCode::CapsLock,
                none,
                plain(Key::CapsLock, none),
            ),
            // A + key that needs no Shift, as other keyboards have.
            typed(
                "cmd++",
                "+",
                "+",
                Some("+"),
                KeyCode::BracketRight,
                cmd,
                input(Key::Char('+'), cmd, None, None, Some(']')),
            ),
            typed(
                "cmd+shift+=",
                "+",
                "=",
                Some("+"),
                KeyCode::Equal,
                cmd | shift,
                input(Key::Char('='), cmd | shift, None, Some('+'), None),
            ),
            // A layout that has a on the key where a US keyboard has q.
            typed(
                "a where q is",
                "a",
                "a",
                Some("a"),
                KeyCode::KeyQ,
                none,
                input(Key::Char('a'), none, Some("a"), None, Some('q')),
            ),
            typed(
                "shift+1",
                "!",
                "1",
                Some("!"),
                KeyCode::Digit1,
                shift,
                input(Key::Char('1'), shift, Some("!"), Some('!'), None),
            ),
        ];

        // A key Shift changes nothing on: there is no shifted character.
        rows.push(typed(
            "shift on a key it changes nothing on",
            "·",
            "·",
            Some("·"),
            KeyCode::Backquote,
            shift,
            input(Key::Char('·'), shift, Some("·"), None, Some('`')),
        ));
        // Known only by what it typed: its character, in lower case.
        let mut unknown_unmodified = typed(
            "a key without an unmodified character",
            "Ä",
            "",
            Some("Ä"),
            KeyCode::Quote,
            shift,
            input(Key::Char('ä'), shift, Some("Ä"), Some('Ä'), Some('\'')),
        );
        unknown_unmodified.unmodified = Logical::Unidentified(NativeKey::Unidentified);
        rows.push(unknown_unmodified);

        // A layout of another alphabet: the key of c types с, with or without Ctrl.
        rows.push(typed(
            "ctrl+с on a Russian layout",
            "с",
            "с",
            Some("с"),
            KeyCode::KeyC,
            ctrl,
            input(Key::Char('с'), ctrl, None, None, Some('c')),
        ));
        rows.push(typed(
            "cmd+с on a Russian layout",
            "с",
            "с",
            Some("с"),
            KeyCode::KeyC,
            cmd,
            input(Key::Char('с'), cmd, None, None, Some('c')),
        ));

        // Option as Alt: winit typed the key as if Option were not held.
        let mut as_alt = typed(
            "option+g as alt",
            "g",
            "g",
            Some("g"),
            KeyCode::KeyG,
            alt,
            input(Key::Char('g'), alt, Some("g"), None, None),
        );
        as_alt.option_is_alt = true;
        rows.push(as_alt);
        let mut as_alt = typed(
            "shift+option+1 as alt",
            "!",
            "1",
            Some("!"),
            KeyCode::Digit1,
            shift | alt,
            input(Key::Char('1'), shift | alt, Some("!"), Some('!'), None),
        );
        as_alt.option_is_alt = true;
        rows.push(as_alt);

        // The keypad, by where the key is.
        let mut five = typed(
            "keypad 5",
            "5",
            "5",
            Some("5"),
            KeyCode::Numpad5,
            none,
            plain(Key::Keypad(Keypad::Digit(5)), none),
        );
        five.location = KeyLocation::Numpad;
        rows.push(five);
        let mut enter = named(
            "keypad enter",
            NamedKey::Enter,
            Some("\r"),
            KeyCode::NumpadEnter,
            none,
            plain(Key::Keypad(Keypad::Enter), none),
        );
        enter.location = KeyLocation::Numpad;
        rows.push(enter);

        // Modifiers alone, by side.
        for (name, location, code, key) in [
            (
                "left shift",
                KeyLocation::Left,
                KeyCode::ShiftLeft,
                ModKey::ShiftLeft,
            ),
            (
                "right shift",
                KeyLocation::Right,
                KeyCode::ShiftRight,
                ModKey::ShiftRight,
            ),
            (
                "right option",
                KeyLocation::Right,
                KeyCode::AltRight,
                ModKey::AltRight,
            ),
            (
                "left cmd",
                KeyLocation::Left,
                KeyCode::SuperLeft,
                ModKey::SuperLeft,
            ),
        ] {
            let named_key = match key {
                ModKey::ShiftLeft | ModKey::ShiftRight => NamedKey::Shift,
                ModKey::AltLeft | ModKey::AltRight => NamedKey::Alt,
                _ => NamedKey::Super,
            };
            let mods = match key {
                ModKey::ShiftLeft | ModKey::ShiftRight => shift,
                ModKey::AltLeft | ModKey::AltRight => alt,
                _ => cmd,
            };
            let mut row = named(
                name,
                named_key,
                None,
                code,
                mods,
                plain(Key::Modifier(key), mods),
            );
            row.location = location;
            rows.push(row);
        }

        // Nothing to send.
        let mut dead = typed(
            "option+e, a dead key",
            "e",
            "e",
            None,
            KeyCode::KeyE,
            alt,
            None,
        );
        dead.logical = Logical::Dead(Some('´'));
        rows.push(dead);
        let mut unknown = typed(
            "an unidentified key",
            "x",
            "x",
            None,
            KeyCode::KeyX,
            none,
            None,
        );
        unknown.logical = Logical::Unidentified(NativeKey::Unidentified);
        unknown.unmodified = Logical::Unidentified(NativeKey::Unidentified);
        unknown.physical = PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified);
        rows.push(unknown);

        // Held, and let go.
        let mut held = typed(
            "a held",
            "a",
            "a",
            Some("a"),
            KeyCode::KeyA,
            none,
            input(Key::Char('a'), none, Some("a"), None, None),
        );
        held.repeat = true;
        if let Some(expected) = &mut held.expected {
            expected.action = KeyAction::Repeat;
        }
        rows.push(held);
        let mut up = typed(
            "a let go",
            "a",
            "a",
            None,
            KeyCode::KeyA,
            none,
            input(Key::Char('a'), none, None, None, None),
        );
        up.pressed = false;
        if let Some(expected) = &mut up.expected {
            expected.action = KeyAction::Release;
        }
        rows.push(up);
        rows
    }

    #[test]
    fn keys_are_what_the_encoder_takes() {
        for row in table() {
            assert_eq!(
                key_input(&row.parts(), row.mods),
                row.expected,
                "{}",
                row.name
            );
        }
    }
}

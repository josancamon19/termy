//! Shortcut notation: `"cmd+shift+]"` to a modifier set and a key.

use super::Mods;
use super::keys::Key;

/// Parses a shortcut such as `"cmd+shift+]"`.
///
/// Names are separated by `+` and are case-insensitive. Modifiers: `cmd` (`command`,
/// `super`), `ctrl` (`control`), `alt` (`option`, `opt`) and `shift`. The key comes last:
/// a single character, or one of `enter`, `tab`, `backspace`, `esc`, `space`, `up`, `down`,
/// `left`, `right`, `home`, `end`, `pageup`, `pagedown`, `insert`, `delete`, `plus`,
/// `minus`, `f1`..`f35`.
pub fn parse_chord(spec: &str) -> Result<(Mods, Key), String> {
    let mut names: Vec<&str> = spec.split('+').map(str::trim).collect();
    let key_name = names.pop().unwrap_or("");

    let mut mods = Mods::empty();
    for name in names {
        match modifier(name) {
            Some(modifier) => mods |= modifier,
            None if name.is_empty() => {
                return Err(format!(
                    "shortcut \"{spec}\" has an empty name (write \"plus\" for the + key)"
                ));
            }
            None => {
                return Err(format!(
                    "unknown modifier \"{name}\" in shortcut \"{spec}\" (use cmd, ctrl, alt or shift)"
                ));
            }
        }
    }

    if key_name.is_empty() || modifier(key_name).is_some() {
        return Err(format!(
            "shortcut \"{spec}\" has no key (write \"plus\" for the + key)"
        ));
    }
    key(key_name)
        .map(|key| (mods, key))
        .ok_or_else(|| format!("unknown key \"{key_name}\" in shortcut \"{spec}\""))
}

/// Parses modifiers by themselves, such as `"ctrl+shift"`. An empty string is none.
pub fn parse_mods(spec: &str) -> Result<Mods, String> {
    let mut mods = Mods::empty();
    if spec.trim().is_empty() {
        return Ok(mods);
    }
    for name in spec.split('+').map(str::trim) {
        mods |= modifier(name).ok_or_else(|| {
            format!("unknown modifier \"{name}\" in \"{spec}\" (use cmd, ctrl, alt or shift)")
        })?;
    }
    Ok(mods)
}

fn modifier(name: &str) -> Option<Mods> {
    match name.to_ascii_lowercase().as_str() {
        "cmd" | "command" | "super" => Some(Mods::SUPER),
        "ctrl" | "control" => Some(Mods::CTRL),
        "alt" | "option" | "opt" => Some(Mods::ALT),
        "shift" => Some(Mods::SHIFT),
        _ => None,
    }
}

fn key(name: &str) -> Option<Key> {
    let mut chars = name.chars();
    if let (Some(only), None) = (chars.next(), chars.next()) {
        return Some(Key::Char(only.to_lowercase().next().unwrap_or(only)));
    }

    let name = name.to_ascii_lowercase();
    Some(match name.as_str() {
        "enter" | "return" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "esc" | "escape" => Key::Escape,
        "space" => Key::Char(' '),
        "plus" => Key::Char('+'),
        "minus" => Key::Char('-'),
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        _ => {
            let digits = name.strip_prefix('f')?;
            if !digits.bytes().all(|digit| digit.is_ascii_digit()) {
                return None;
            }
            let number: u8 = digits.parse().ok()?;
            if !(1..=35).contains(&number) {
                return None;
            }
            Key::F(number)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_keys() {
        use Key::*;
        let cases: &[(&str, Mods, Key)] = &[
            ("cmd+t", Mods::SUPER, Char('t')),
            ("Cmd+T", Mods::SUPER, Char('t')),
            ("command+t", Mods::SUPER, Char('t')),
            ("super+t", Mods::SUPER, Char('t')),
            ("ctrl+shift+c", Mods::CTRL | Mods::SHIFT, Char('c')),
            ("control+c", Mods::CTRL, Char('c')),
            ("alt+left", Mods::ALT, Left),
            ("option+left", Mods::ALT, Left),
            ("opt+left", Mods::ALT, Left),
            ("shift+enter", Mods::SHIFT, Enter),
            ("cmd+shift+]", Mods::SUPER | Mods::SHIFT, Char(']')),
            ("cmd+plus", Mods::SUPER, Char('+')),
            ("cmd+=", Mods::SUPER, Char('=')),
            ("cmd+minus", Mods::SUPER, Char('-')),
            ("cmd+1", Mods::SUPER, Char('1')),
            ("space", Mods::empty(), Char(' ')),
            ("f5", Mods::empty(), F(5)),
            ("esc", Mods::empty(), Escape),
            ("escape", Mods::empty(), Escape),
            ("tab", Mods::empty(), Tab),
            ("backspace", Mods::empty(), Backspace),
            ("delete", Mods::empty(), Delete),
            ("pageup", Mods::empty(), PageUp),
            ("pagedown", Mods::empty(), PageDown),
            ("home", Mods::empty(), Home),
            ("end", Mods::empty(), End),
            ("up", Mods::empty(), Up),
            ("a", Mods::empty(), Char('a')),
        ];
        for (spec, mods, key) in cases {
            assert_eq!(parse_chord(spec), Ok((*mods, *key)), "{spec}");
        }
    }

    #[test]
    fn parses_the_remaining_key_names() {
        use Key::*;
        let cases: &[(&str, Mods, Key)] = &[
            ("return", Mods::empty(), Enter),
            ("down", Mods::empty(), Down),
            ("right", Mods::empty(), Right),
            ("insert", Mods::empty(), Insert),
            ("f1", Mods::empty(), F(1)),
            ("F35", Mods::empty(), F(35)),
            ("ctrl+tab", Mods::CTRL, Tab),
            ("cmd+,", Mods::SUPER, Char(',')),
            ("cmd+ctrl+f", Mods::SUPER | Mods::CTRL, Char('f')),
            ("cmd + shift + [", Mods::SUPER | Mods::SHIFT, Char('[')),
            ("ctrl+\\", Mods::CTRL, Char('\\')),
            ("alt+é", Mods::ALT, Char('é')),
        ];
        for (spec, mods, key) in cases {
            assert_eq!(parse_chord(spec), Ok((*mods, *key)), "{spec}");
        }
    }

    #[test]
    fn parses_modifiers_by_themselves() {
        assert_eq!(parse_mods(""), Ok(Mods::empty()));
        assert_eq!(parse_mods("  "), Ok(Mods::empty()));
        assert_eq!(parse_mods("shift"), Ok(Mods::SHIFT));
        assert_eq!(parse_mods("Ctrl+Option"), Ok(Mods::CTRL | Mods::ALT));
        assert_eq!(
            parse_mods("cmd + shift + alt + ctrl"),
            Ok(Mods::SUPER | Mods::SHIFT | Mods::ALT | Mods::CTRL)
        );
        assert!(parse_mods("hyper").unwrap_err().contains("hyper"));
        assert!(parse_mods("shift+a").unwrap_err().contains("\"a\""));
        assert!(parse_mods("shift+").is_err());
    }

    #[test]
    fn rejects_bad_chords() {
        assert!(parse_chord("").is_err());
        assert!(parse_chord("cmd+").is_err());
        assert!(parse_chord("hyper+x").unwrap_err().contains("hyper"));
        assert!(parse_chord("cmd+enterr").unwrap_err().contains("enterr"));
        assert!(parse_chord("f99").is_err());
    }

    #[test]
    fn rejects_chords_without_a_key() {
        assert!(parse_chord("cmd").unwrap_err().contains("no key"));
        assert!(parse_chord("ctrl+shift").unwrap_err().contains("no key"));
        assert!(parse_chord("f0").is_err());
        assert!(parse_chord("cmd++").is_err());
    }
}

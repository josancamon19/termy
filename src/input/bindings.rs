//! Shortcuts: what the app does itself when a key is pressed, before the key goes to
//! the program.
//!
//! The defaults are the table of the design. The config adds to them, replaces them
//! and removes them.

use std::collections::HashMap;

use super::Mods;
use super::chord::parse_chord;
use super::keys::Key;
use crate::config::{Binding, KeysConfig};

/// What a shortcut does.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Action {
    NewWindow,
    NewTab,
    RenameTab,
    CloseTab,
    NextTab,
    NextAttention,
    PreviousTab,
    /// The tab at this place, counted from 1 to 9.
    GoToTab(u8),
    Copy,
    Paste,
    Find,
    /// Clears the screen and the scrollback.
    Clear,
    FontBigger,
    FontSmaller,
    FontReset,
    ToggleFullScreen,
    /// Opens the config file in the default editor.
    OpenConfig,
    ScrollPageUp,
    ScrollPageDown,
    ScrollToTop,
    ScrollToBottom,
    /// Sends these bytes to the program in place of the key.
    Send(Vec<u8>),
}

impl Action {
    /// The action a config calls `name`. `Send` has no name: it is written
    /// `{ send = "..." }`.
    pub fn named(name: &str) -> Option<Action> {
        Some(match name {
            "new_window" => Action::NewWindow,
            "new_tab" => Action::NewTab,
            "rename_tab" => Action::RenameTab,
            "close_tab" => Action::CloseTab,
            "next_tab" => Action::NextTab,
            "next_attention" => Action::NextAttention,
            "previous_tab" => Action::PreviousTab,
            "copy" => Action::Copy,
            "paste" => Action::Paste,
            "find" => Action::Find,
            "clear" => Action::Clear,
            "font_bigger" => Action::FontBigger,
            "font_smaller" => Action::FontSmaller,
            "font_reset" => Action::FontReset,
            "toggle_full_screen" => Action::ToggleFullScreen,
            "open_config" => Action::OpenConfig,
            "scroll_page_up" => Action::ScrollPageUp,
            "scroll_page_down" => Action::ScrollPageDown,
            "scroll_to_top" => Action::ScrollToTop,
            "scroll_to_bottom" => Action::ScrollToBottom,
            _ => match name.strip_prefix("go_to_tab_")?.as_bytes() {
                [tab @ b'1'..=b'9'] => Action::GoToTab(tab - b'0'),
                _ => return None,
            },
        })
    }

    /// The name of this action in a config; `send` for [`Action::Send`].
    pub fn name(&self) -> String {
        let name = match self {
            Action::NewWindow => "new_window",
            Action::NewTab => "new_tab",
            Action::RenameTab => "rename_tab",
            Action::CloseTab => "close_tab",
            Action::NextTab => "next_tab",
            Action::NextAttention => "next_attention",
            Action::PreviousTab => "previous_tab",
            Action::GoToTab(tab) => return format!("go_to_tab_{tab}"),
            Action::Copy => "copy",
            Action::Paste => "paste",
            Action::Find => "find",
            Action::Clear => "clear",
            Action::FontBigger => "font_bigger",
            Action::FontSmaller => "font_smaller",
            Action::FontReset => "font_reset",
            Action::ToggleFullScreen => "toggle_full_screen",
            Action::OpenConfig => "open_config",
            Action::ScrollPageUp => "scroll_page_up",
            Action::ScrollPageDown => "scroll_page_down",
            Action::ScrollToTop => "scroll_to_top",
            Action::ScrollToBottom => "scroll_to_bottom",
            Action::Send(_) => "send",
        };
        name.into()
    }
}

/// The shortcuts in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bindings {
    actions: HashMap<(Mods, Key), Action>,
}

impl Bindings {
    /// The defaults with the config's entries applied: a name sets or replaces a
    /// shortcut, `{ send = "..." }` has it send those bytes, and `"none"` removes it.
    ///
    /// The error is one sentence that names the shortcut.
    pub fn new(keys: &KeysConfig) -> Result<Bindings, String> {
        let mut actions = defaults();
        let mut written: HashMap<(Mods, Key), &str> = HashMap::new();
        for (shortcut, binding) in &keys.bindings {
            let chord = parse_chord(shortcut)?;
            // Two spellings of one shortcut: which would win is nothing to guess at.
            if let Some(other) = written.insert(chord, shortcut) {
                return Err(format!(
                    "the shortcuts \"{other}\" and \"{shortcut}\" are the same one"
                ));
            }
            match binding {
                Binding::Send { send } => {
                    actions.insert(chord, Action::Send(send.as_bytes().to_vec()));
                }
                Binding::Action(name) if name == "none" => {
                    actions.remove(&chord);
                }
                Binding::Action(name) => {
                    let action = Action::named(name).ok_or_else(|| {
                        format!("unknown action \"{name}\" for the shortcut \"{shortcut}\"")
                    })?;
                    actions.insert(chord, action);
                }
            }
        }
        Ok(Bindings { actions })
    }

    /// What the key does with exactly these modifiers held, if it is a shortcut.
    pub fn get(&self, mods: Mods, key: Key) -> Option<&Action> {
        self.actions.get(&(mods, key))
    }

    /// How many shortcuts there are.
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// Whether the config removed every shortcut.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

/// The table of the design (section 7). Shift+Enter is not here: it is a key for the
/// program, and the encoder's.
fn defaults() -> HashMap<(Mods, Key), Action> {
    use Action::*;
    const CMD: Mods = Mods::SUPER;
    const SHIFT: Mods = Mods::SHIFT;
    const CTRL: Mods = Mods::CTRL;
    const ALT: Mods = Mods::ALT;
    let cmd_shift = CMD | SHIFT;
    let send = |bytes: &[u8]| Send(bytes.to_vec());

    let mut actions = HashMap::from([
        ((CMD, Key::Char('n')), NewWindow),
        ((CMD, Key::Char('t')), NewTab),
        ((cmd_shift, Key::Char('r')), RenameTab),
        ((CMD, Key::Char('w')), CloseTab),
        ((cmd_shift, Key::Char(']')), NextTab),
        ((CTRL, Key::Tab), NextTab),
        ((cmd_shift, Key::Char('a')), NextAttention),
        ((cmd_shift, Key::Char('[')), PreviousTab),
        ((CTRL | SHIFT, Key::Tab), PreviousTab),
        ((CMD, Key::Char('c')), Copy),
        ((CMD, Key::Char('v')), Paste),
        ((CMD, Key::Char('f')), Find),
        ((CMD, Key::Char('k')), Clear),
        // Cmd with the key that has both = and +, with and without Shift, and with a
        // + key that needs no Shift, as other keyboards have.
        ((CMD, Key::Char('=')), FontBigger),
        ((cmd_shift, Key::Char('=')), FontBigger),
        ((CMD, Key::Char('+')), FontBigger),
        ((CMD, Key::Char('-')), FontSmaller),
        ((CMD, Key::Char('0')), FontReset),
        ((CMD, Key::Enter), ToggleFullScreen),
        ((CMD | CTRL, Key::Char('f')), ToggleFullScreen),
        ((CMD, Key::Char(',')), OpenConfig),
        ((SHIFT, Key::PageUp), ScrollPageUp),
        ((SHIFT, Key::PageDown), ScrollPageDown),
        ((CMD, Key::Home), ScrollToTop),
        ((CMD, Key::End), ScrollToBottom),
        // The editing keys of a Mac, in the terms of a shell's line editor.
        ((ALT, Key::Left), send(b"\x1bb")),
        ((ALT, Key::Right), send(b"\x1bf")),
        ((CMD, Key::Left), send(b"\x01")),
        ((CMD, Key::Right), send(b"\x05")),
        ((ALT, Key::Backspace), send(b"\x1b\x7f")),
        ((CMD, Key::Backspace), send(b"\x15")),
    ]);
    for tab in 1..=9u8 {
        actions.insert((CMD, Key::Char(char::from(b'0' + tab))), GoToTab(tab));
    }
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    fn defaults() -> Bindings {
        Bindings::new(&KeysConfig::default()).unwrap()
    }

    fn with(entries: &[(&str, Binding)]) -> Result<Bindings, String> {
        Bindings::new(&KeysConfig {
            bindings: entries
                .iter()
                .map(|(shortcut, binding)| (shortcut.to_string(), binding.clone()))
                .collect(),
            ..KeysConfig::default()
        })
    }

    fn named(name: &str) -> Binding {
        Binding::Action(name.into())
    }

    fn sends(text: &str) -> Binding {
        Binding::Send { send: text.into() }
    }

    fn get<'a>(bindings: &'a Bindings, shortcut: &str) -> Option<&'a Action> {
        let (mods, key) = parse_chord(shortcut).unwrap();
        bindings.get(mods, key)
    }

    fn send(bytes: &[u8]) -> Action {
        Action::Send(bytes.to_vec())
    }

    /// Every action that has a name.
    fn all_named() -> Vec<Action> {
        use Action::*;
        let mut all = vec![
            NewWindow,
            NewTab,
            RenameTab,
            CloseTab,
            NextTab,
            NextAttention,
            PreviousTab,
            Copy,
            Paste,
            Find,
            Clear,
            FontBigger,
            FontSmaller,
            FontReset,
            ToggleFullScreen,
            OpenConfig,
            ScrollPageUp,
            ScrollPageDown,
            ScrollToTop,
            ScrollToBottom,
        ];
        all.extend((1..=9).map(GoToTab));
        all
    }

    #[test]
    fn the_defaults_are_the_table_of_the_design() {
        use Action::*;
        let bindings = defaults();
        let table = [
            ("cmd+n", NewWindow),
            ("cmd+t", NewTab),
            ("cmd+shift+r", RenameTab),
            ("cmd+w", CloseTab),
            ("cmd+shift+]", NextTab),
            ("ctrl+tab", NextTab),
            ("cmd+shift+a", NextAttention),
            ("cmd+shift+[", PreviousTab),
            ("ctrl+shift+tab", PreviousTab),
            ("cmd+c", Copy),
            ("cmd+v", Paste),
            ("cmd+f", Find),
            ("cmd+k", Clear),
            ("cmd+=", FontBigger),
            ("cmd+shift+=", FontBigger),
            ("cmd+plus", FontBigger),
            ("cmd+minus", FontSmaller),
            ("cmd+0", FontReset),
            ("cmd+enter", ToggleFullScreen),
            ("cmd+ctrl+f", ToggleFullScreen),
            ("cmd+,", OpenConfig),
            ("shift+pageup", ScrollPageUp),
            ("shift+pagedown", ScrollPageDown),
            ("cmd+home", ScrollToTop),
            ("cmd+end", ScrollToBottom),
            ("alt+left", send(b"\x1bb")),
            ("alt+right", send(b"\x1bf")),
            ("cmd+left", send(b"\x01")),
            ("cmd+right", send(b"\x05")),
            ("alt+backspace", send(b"\x1b\x7f")),
            ("cmd+backspace", send(b"\x15")),
        ];
        for (shortcut, action) in &table {
            assert_eq!(get(&bindings, shortcut), Some(action), "{shortcut}");
        }
        for tab in 1..=9u8 {
            assert_eq!(
                get(&bindings, &format!("cmd+{tab}")),
                Some(&GoToTab(tab)),
                "cmd+{tab}"
            );
        }
        // And nothing else: these are the program's, or the system's.
        assert_eq!(bindings.len(), table.len() + 9);
        assert_eq!(bindings.len(), 40);
        for shortcut in [
            "shift+enter",
            "enter",
            "ctrl+c",
            "ctrl+v",
            "a",
            "cmd+q",
            "cmd+h",
            "alt+enter",
            "pageup",
            "left",
        ] {
            assert_eq!(get(&bindings, shortcut), None, "{shortcut}");
        }
    }

    #[test]
    fn the_default_config_file_binds_nothing_more() {
        let config = config::parse(config::DEFAULT_CONFIG_TOML).unwrap();
        assert_eq!(Bindings::new(&config.keys).unwrap().len(), defaults().len());
    }

    #[test]
    fn a_config_adds_replaces_and_removes() {
        let bindings = with(&[
            ("cmd+t", named("copy")),
            ("ctrl+shift+x", sends("\u{1b}[A")),
            ("cmd+k", named("none")),
            ("cmd+shift+k", named("clear")),
            ("alt+left", sends("")),
        ])
        .unwrap();
        assert_eq!(get(&bindings, "cmd+t"), Some(&Action::Copy));
        assert_eq!(get(&bindings, "cmd+c"), Some(&Action::Copy));
        assert_eq!(get(&bindings, "ctrl+shift+x"), Some(&send(b"\x1b[A")));
        assert_eq!(get(&bindings, "cmd+k"), None);
        assert_eq!(get(&bindings, "cmd+shift+k"), Some(&Action::Clear));
        // A shortcut that sends nothing swallows the key.
        assert_eq!(get(&bindings, "alt+left"), Some(&send(b"")));
        assert_eq!(bindings.len(), defaults().len() + 2 - 1);

        // Removing what is not there is not a mistake.
        let bindings = with(&[("cmd+shift+y", named("none"))]).unwrap();
        assert_eq!(bindings.len(), defaults().len());
        assert!(!bindings.is_empty());
    }

    #[test]
    fn a_shortcut_written_twice_is_an_error_naming_both() {
        // Which of the two would win is nothing a person could guess.
        let error = with(&[("Command+T", named("copy")), ("cmd+t", named("none"))])
            .err()
            .unwrap();
        assert_eq!(
            error,
            "the shortcuts \"Command+T\" and \"cmd+t\" are the same one"
        );
        // Also when both say the same.
        assert!(
            with(&[
                ("cmd+shift+x", named("copy")),
                ("shift+cmd+x", named("copy"))
            ])
            .is_err()
        );
    }

    #[test]
    fn names_go_both_ways() {
        for action in all_named() {
            let name = action.name();
            assert_eq!(Action::named(&name), Some(action.clone()), "{name}");
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
                "{name}"
            );
        }
        assert_eq!(Action::NewTab.name(), "new_tab");
        assert_eq!(Action::GoToTab(7).name(), "go_to_tab_7");
        assert_eq!(Action::ToggleFullScreen.name(), "toggle_full_screen");
        assert_eq!(send(b"x").name(), "send");
        for not_one in [
            "send",
            "none",
            "",
            "go_to_tab_0",
            "go_to_tab_10",
            "go_to_tab_",
            "go_to_tab_1 ",
            "New_Tab",
            "copy ",
        ] {
            assert_eq!(Action::named(not_one), None, "{not_one:?}");
        }
    }

    #[test]
    fn a_shortcut_or_action_that_is_not_one_is_an_error_naming_it() {
        let error = with(&[("cmd+t", named("explode"))]).err().unwrap();
        assert_eq!(
            error,
            "unknown action \"explode\" for the shortcut \"cmd+t\""
        );

        let error = with(&[("hyper+t", named("copy"))]).err().unwrap();
        assert_eq!(error, parse_chord("hyper+t").err().unwrap());
        assert!(error.contains("hyper"), "{error}");

        let error = with(&[("cmd+", named("copy"))]).err().unwrap();
        assert!(error.contains("\"cmd+\""), "{error}");
    }

    #[test]
    fn shortcuts_are_matched_with_exact_modifiers() {
        let bindings = defaults();
        assert_eq!(get(&bindings, "cmd+shift+c"), None);
        assert_eq!(get(&bindings, "cmd+alt+c"), None);
        assert_eq!(get(&bindings, "c"), None);
        assert_eq!(get(&bindings, "cmd+shift+left"), None);
        assert_eq!(get(&bindings, "shift+cmd+]"), Some(&Action::NextTab));
    }

    #[test]
    fn letters_match_whatever_their_case_in_the_config() {
        let bindings = with(&[("CMD+SHIFT+X", named("clear"))]).unwrap();
        assert_eq!(get(&bindings, "cmd+shift+x"), Some(&Action::Clear));
    }

    #[test]
    fn what_a_shortcut_sends_is_sent_as_written() {
        let bindings = with(&[("ctrl+shift+u", sends("caf\u{e9} \u{1b}[1;5A\r\n\0"))]).unwrap();
        assert_eq!(
            get(&bindings, "ctrl+shift+u"),
            Some(&send("caf\u{e9} \u{1b}[1;5A\r\n\0".as_bytes()))
        );
    }
}

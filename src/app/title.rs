//! The user owns a manual name. The shell keeps updating the automatic
//! name underneath it, including while the user is editing.
use std::path::Path;

use termy::input::{Key, Mods};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(super) const MAX_TITLE: usize = 256;

fn visible(c: char) -> bool {
    !c.is_control()
        && !matches!(c,
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' |
        '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{feff}' | '\u{061c}')
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|&c| visible(c))
        .take(MAX_TITLE)
        .collect()
}

pub(super) fn clean_title(tab: Option<&str>, window: Option<&str>) -> String {
    [tab, window]
        .into_iter()
        .flatten()
        .map(clean)
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| "termy".into())
}

fn agent(name: &str) -> Option<&'static str> {
    if name.eq_ignore_ascii_case("codex") || name.eq_ignore_ascii_case("openai codex") {
        Some("Codex")
    } else if name.eq_ignore_ascii_case("claude") || name.eq_ignore_ascii_case("claude code") {
        Some("Claude")
    } else {
        None
    }
}

/// macOS reports /var and /tmp as /private/var and /private/tmp. Avoid
/// resolving paths or checking files on the window thread.
fn folder_name(path: &Path) -> Option<String> {
    if let Some(home) = std::env::var_os("HOME") {
        let home = Path::new(&home);
        let private_alias = (home.starts_with("/var") || home.starts_with("/tmp"))
            && path.strip_prefix("/private").ok() == home.strip_prefix("/").ok();
        if path == home || private_alias {
            return Some("Home".into());
        }
    }
    if path == Path::new("/") {
        return Some("/".into());
    }
    let name = clean(path.file_name()?.to_str()?);
    (!name.trim().is_empty()).then_some(name)
}

#[derive(Default)]
pub(super) struct Title {
    pub window: Option<String>,
    pub tab: Option<String>,
    folder: Option<String>,
    agent: Option<&'static str>,
    pub custom: Option<String>,
}

impl Title {
    pub fn set_folder(&mut self, folder: &Path) {
        self.folder = folder_name(folder);
    }

    pub fn set_agent(&mut self, app: Option<&str>) -> bool {
        let next = app.and_then(agent);
        let changed = next != self.agent;
        self.agent = next;
        changed
    }

    pub fn name(&self) -> String {
        if let Some(name) = &self.custom {
            return name.clone();
        }
        let raw = clean_title(self.tab.as_deref(), self.window.as_deref());
        let label = raw.trim();
        let folder = self.folder.as_deref().unwrap_or("termy");
        let tool = agent(label);
        // Oh My Zsh cuts long paths from the left, sometimes inside the
        // final component. Expand only a suffix of the actual folder.
        let shortened = label.strip_prefix("..").is_some_and(|tail| {
            !tail.is_empty()
                && self
                    .folder
                    .as_deref()
                    .is_some_and(|name| name.ends_with(tail))
        });
        let generic =
            shortened || matches!(label, "termy" | "zsh" | "bash" | "fish" | "sh" | "nu" | "~");
        let is_path = label.starts_with("~/")
            || label.starts_with('/')
            || (label.starts_with("..") && label.contains('/'));
        if let Some(tool) = tool.or(self.agent.filter(|_| generic || is_path)) {
            return if self.folder.is_some() {
                clean(&format!("{folder} · {tool}"))
            } else {
                tool.to_owned()
            };
        }
        if generic {
            return folder.to_owned();
        }
        if is_path {
            return folder_name(Path::new(label)).unwrap_or(raw);
        }
        raw
    }
}

/// A selected name is replaced by the first keystroke. The cursor is a
/// byte offset, always on a character boundary.
pub(super) struct Editor {
    text: String,
    cursor: usize,
    selected: bool,
}

impl Editor {
    pub fn new(text: String) -> Self {
        Self {
            cursor: text.len(),
            selected: !text.is_empty(),
            text,
        }
    }

    pub fn finish(self) -> Option<String> {
        let name = self.text.trim();
        (!name.is_empty()).then(|| name.to_owned())
    }

    fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.selected = false;
    }

    pub fn insert(&mut self, text: &str) {
        let filtered = clean(text);
        if filtered.is_empty() {
            return;
        }
        if self.selected {
            self.clear();
        }
        let room = MAX_TITLE.saturating_sub(self.text.chars().count());
        let added: String = filtered.chars().take(room).collect();
        self.text.insert_str(self.cursor, &added);
        self.cursor += added.len();
    }

    pub fn edit(&mut self, key: Key, mods: Mods, text: Option<&str>) {
        let cmd = mods.contains(Mods::SUPER);
        match key {
            Key::Char('a') if cmd => {
                self.selected = !self.text.is_empty();
                self.cursor = self.text.len();
            }
            Key::Backspace | Key::Delete if self.selected || cmd => self.clear(),
            Key::Backspace if self.cursor > 0 => {
                self.cursor = self.previous();
                self.text.remove(self.cursor);
            }
            Key::Delete if self.cursor < self.text.len() => {
                self.text.remove(self.cursor);
            }
            Key::Home | Key::Left => {
                self.cursor = if cmd || self.selected || key == Key::Home {
                    0
                } else {
                    self.previous()
                };
                self.selected = false;
            }
            Key::End | Key::Right => {
                self.cursor = if cmd || self.selected || key == Key::End {
                    self.text.len()
                } else {
                    self.cursor
                        + self.text[self.cursor..]
                            .chars()
                            .next()
                            .map_or(0, char::len_utf8)
                };
                self.selected = false;
            }
            _ => {
                if let Some(text) = text {
                    self.insert(text);
                }
            }
        }
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    /// Keep the insertion point visible even in a narrow tab.
    pub fn line(&self, preedit: &str, cols: usize) -> (String, std::ops::Range<usize>) {
        let prefix = "Rename  ";
        let room = cols.saturating_sub(prefix.len() + 3);
        let (before, after) = self.text.split_at(self.cursor);
        let mut left = format!("{before}{preedit}");
        let mut width = left.width();
        if width > room {
            let mut start = 0;
            for c in left.chars() {
                if width < room {
                    break;
                }
                start += c.len_utf8();
                width = width.saturating_sub(c.width().unwrap_or(0));
            }
            left = format!("…{}", &left[start..]);
        }
        let hint = if self.text.trim().is_empty() {
            "Return for automatic name · Esc to cancel"
        } else if self.selected {
            "Type to replace · Delete for automatic name · Esc to cancel"
        } else {
            "Return to save · Esc to cancel"
        };
        let selected = if self.selected { left.width() } else { 0 };
        // The message painter adds a leading space.
        let start = 1 + prefix.len();
        (
            format!("{prefix}{left}▏{after}  {hint}"),
            start..start + selected,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_agent_and_shell_titles_use_the_project_without_command_arguments() {
        let mut title = Title::default();
        title.set_folder(Path::new("/Users/dev/projects/Backend"));
        title.window = Some("codex --some-argument".into());
        title.tab = Some("codex".into());
        assert_eq!(title.name(), "Backend · Codex");
        title.tab = Some("claude".into());
        assert_eq!(title.name(), "Backend · Claude");
        title.tab = Some("..jects/Backend".into());
        assert_eq!(title.name(), "Backend");
        title.tab = Some("zsh".into());
        assert_eq!(title.name(), "Backend");
        title.set_agent(Some("codex"));
        assert_eq!(title.name(), "Backend · Codex");
        title.tab = Some("Ship v1".into());
        assert_eq!(title.name(), "Ship v1");
    }

    #[test]
    fn a_shell_can_shorten_the_folder_name_itself() {
        let mut title = Title::default();
        title.set_folder(Path::new("/work/some-long-folder"));
        title.tab = Some("..e-long-folder".into());
        assert_eq!(title.name(), "some-long-folder");
        title.tab = Some("..different name".into());
        assert_eq!(title.name(), "..different name");
    }

    #[test]
    fn editor_keeps_long_unicode_names_bounded_and_the_caret_visible() {
        let mut editor = Editor::new("selected".into());
        editor.insert(&"名".repeat(500));
        editor.edit(Key::Left, Mods::empty(), None);
        editor.edit(Key::Backspace, Mods::empty(), None);
        editor.insert("🚀");
        let line = editor.line("", 20).0;
        assert!(line.split('▏').next().unwrap().width() < 18);
        let name = editor.finish().unwrap();
        assert_eq!(name.chars().count(), MAX_TITLE);
        assert!(name.ends_with("🚀名"));
    }
}

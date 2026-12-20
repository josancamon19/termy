//! Configuration: schema, defaults, and parsing with precise errors.
//!
//! The file is TOML. Every table and key is optional; whatever a file does not name keeps
//! its default. Unknown keys are errors, so a typo is reported instead of ignored.

pub mod watch;

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
pub use watch::Watcher;

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, Visitor};

/// The default configuration with comments, written to disk on first run.
pub const DEFAULT_CONFIG_TOML: &str = include_str!("default.toml");

/// An sRGB color, written `"#rrggbb"` in the config file. The default is black.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Rgb {
        Rgb { r, g, b }
    }

    /// Parses `#rrggbb`; hex digits may be in either case.
    pub fn from_hex(text: &str) -> Option<Rgb> {
        let digits = text.strip_prefix('#')?.as_bytes();
        if digits.len() != 6 {
            return None;
        }
        let nibble = |digit: u8| (digit as char).to_digit(16).map(|value| value as u8);
        let byte = |at: usize| Some((nibble(digits[at])? << 4) | nibble(digits[at + 1])?);
        Some(Rgb::new(byte(0)?, byte(2)?, byte(4)?))
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Rgb, D::Error> {
        struct RgbVisitor;

        impl Visitor<'_> for RgbVisitor {
            type Value = Rgb;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a color written as \"#rrggbb\"")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Rgb, E> {
                Rgb::from_hex(text).ok_or_else(|| {
                    E::custom(format!(
                        "invalid color \"{text}\": expected \"#rrggbb\", for example \"#0f1112\""
                    ))
                })
            }
        }

        deserializer.deserialize_str(RgbVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub font: FontConfig,
    pub window: WindowConfig,
    pub colors: Colors,
    pub cursor: CursorConfig,
    pub scrollback: ScrollbackConfig,
    pub shell: ShellConfig,
    pub mouse: MouseConfig,
    pub keys: KeysConfig,
    pub attention: AttentionConfig,
    pub files: FilesConfig,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FontConfig {
    pub family: String,
    /// The face within the family, for example "Light".
    pub style: String,
    /// In points.
    #[serde(deserialize_with = "font_size")]
    pub size: f32,
    /// Multiplier on the font's natural line height.
    #[serde(deserialize_with = "line_height")]
    pub line_height: f32,
    /// Families tried, in order, for characters the main font lacks.
    pub fallback: Vec<String>,
    /// Draw glyphs slightly bolder (macOS "font smoothing").
    pub thicken: Option<bool>,
}

impl Default for FontConfig {
    fn default() -> FontConfig {
        FontConfig {
            family: "Fira Code".into(),
            style: "Light".into(),
            size: 14.0,
            line_height: 1.0,
            fallback: vec!["FiraCode Nerd Font".into()],
            thicken: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowConfig {
    /// Space around the text in points: horizontal, vertical.
    #[serde(deserialize_with = "padding")]
    pub padding: [f32; 2],
    #[serde(deserialize_with = "columns")]
    pub columns: u16,
    #[serde(deserialize_with = "rows")]
    pub rows: u16,
}

impl Default for WindowConfig {
    fn default() -> WindowConfig {
        WindowConfig {
            padding: [12.0, 10.0],
            columns: 120,
            rows: 36,
        }
    }
}

/// The color scheme. The defaults are the "Termy Dark" palette.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    pub selection: Rgb,
    pub black: Rgb,
    pub red: Rgb,
    pub green: Rgb,
    pub yellow: Rgb,
    pub blue: Rgb,
    pub magenta: Rgb,
    pub cyan: Rgb,
    pub white: Rgb,
    pub bright_black: Rgb,
    pub bright_red: Rgb,
    pub bright_green: Rgb,
    pub bright_yellow: Rgb,
    pub bright_blue: Rgb,
    pub bright_magenta: Rgb,
    pub bright_cyan: Rgb,
    pub bright_white: Rgb,
}

impl Default for Colors {
    fn default() -> Colors {
        Colors {
            background: Rgb::new(0x0f, 0x11, 0x12),
            foreground: Rgb::new(0xd6, 0xd9, 0xde),
            cursor: Rgb::new(0xd6, 0xd9, 0xde),
            cursor_text: Rgb::new(0x0f, 0x11, 0x12),
            selection: Rgb::new(0x29, 0x36, 0x47),
            black: Rgb::new(0x5d, 0x61, 0x66),
            red: Rgb::new(0xef, 0x89, 0x87),
            green: Rgb::new(0x82, 0xcc, 0x8d),
            yellow: Rgb::new(0xe0, 0xc0, 0x71),
            blue: Rgb::new(0x73, 0xaf, 0xf1),
            magenta: Rgb::new(0xcc, 0x96, 0xdd),
            cyan: Rgb::new(0x6e, 0xcb, 0xd6),
            white: Rgb::new(0xbb, 0xbe, 0xc3),
            bright_black: Rgb::new(0x78, 0x7d, 0x84),
            bright_red: Rgb::new(0xfe, 0xa5, 0xa2),
            bright_green: Rgb::new(0x9b, 0xe2, 0xa5),
            bright_yellow: Rgb::new(0xf3, 0xd4, 0x89),
            bright_blue: Rgb::new(0x92, 0xc5, 0xff),
            bright_magenta: Rgb::new(0xe0, 0xb0, 0xee),
            bright_cyan: Rgb::new(0x90, 0xe1, 0xea),
            bright_white: Rgb::new(0xf2, 0xf3, 0xf6),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyle {
    #[default]
    Block,
    Beam,
    Underline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CursorConfig {
    pub style: CursorStyle,
    pub blink: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScrollbackConfig {
    #[serde(deserialize_with = "scrollback_lines")]
    pub lines: usize,
}

impl Default for ScrollbackConfig {
    fn default() -> ScrollbackConfig {
        ScrollbackConfig { lines: 10_000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NewTabDirectory {
    #[default]
    Home,
    Current,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ShellConfig {
    /// Empty means the user's login shell.
    pub program: String,
    pub args: Vec<String>,
    pub new_tab_directory: NewTabDirectory,
    /// Keep a spare shell started so a new tab shows its prompt at once.
    pub prewarm: bool,
}

impl Default for ShellConfig {
    fn default() -> ShellConfig {
        ShellConfig {
            program: String::new(),
            args: vec!["-l".into()],
            new_tab_directory: NewTabDirectory::Home,
            prewarm: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MouseConfig {
    pub copy_on_select: bool,
}

impl Default for MouseConfig {
    fn default() -> MouseConfig {
        MouseConfig {
            copy_on_select: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OptionAsAlt {
    #[default]
    None,
    Left,
    Right,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeysConfig {
    pub option_as_alt: OptionAsAlt,
    /// Shortcut (for example `"cmd+t"`) to what it does.
    pub bindings: BTreeMap<String, Binding>,
}

/// What a shortcut does: a named action, or text sent to the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    Action(String),
    Send { send: String },
}

impl<'de> Deserialize<'de> for Binding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Binding, D::Error> {
        struct BindingVisitor;

        impl<'de> Visitor<'de> for BindingVisitor {
            type Value = Binding;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an action name, or { send = \"text\" }")
            }

            fn visit_str<E: de::Error>(self, action: &str) -> Result<Binding, E> {
                Ok(Binding::Action(action.to_owned()))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Binding, A::Error> {
                let mut send = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key != "send" {
                        return Err(de::Error::unknown_field(&key, &["send"]));
                    }
                    send = Some(map.next_value::<String>()?);
                }
                match send {
                    Some(send) => Ok(Binding::Send { send }),
                    None => Err(de::Error::missing_field("send")),
                }
            }
        }

        deserializer.deserialize_any(BindingVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AttentionConfig {
    pub tab_marker: bool,
    pub dock_badge: bool,
}

impl Default for AttentionConfig {
    fn default() -> AttentionConfig {
        AttentionConfig {
            tab_marker: true,
            dock_badge: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FilesConfig {
    /// Empty means `zed` when it is installed, otherwise `open`.
    pub open_command: String,
}

/// Why a config file was rejected, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
    /// 1-based.
    pub line: Option<usize>,
    /// 1-based, in characters.
    pub column: Option<usize>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(column)) => {
                write!(f, "line {line}, column {column}: {}", self.message)
            }
            (Some(line), None) => write!(f, "line {line}: {}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Parses config text. Anything the text does not name keeps its default.
pub fn parse(text: &str) -> Result<Config, ConfigError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    toml::from_str(text).map_err(|error| {
        let position = error.span().map(|span| line_and_column(text, span.start));
        ConfigError {
            message: one_line(error.message()),
            line: position.map(|(line, _)| line),
            column: position.map(|(_, column)| column),
        }
    })
}

/// Reads and parses a config file. A file that does not exist is not an error: it means
/// "all defaults".
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(error) => Err(ConfigError {
            message: format!("cannot read {}: {error}", path.display()),
            line: None,
            column: None,
        }),
    }
}

/// Writes the commented defaults to `path` when nothing is there, and makes the
/// folders it needs. True when it wrote the file. Whatever is there already is left as
/// it is: a file, even an empty one, and a link, which is not followed.
pub fn write_default_if_missing(path: &Path) -> io::Result<bool> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path);
    let mut file = match made {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    };
    if let Err(error) = file.write_all(DEFAULT_CONFIG_TOML.as_bytes()) {
        // Half a file would be read as the config, and none is all defaults.
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(true)
}

/// Where the config file lives: `$TERMY_CONFIG`, else `$XDG_CONFIG_HOME/termy/config.toml`,
/// else `~/.config/termy/config.toml`.
pub fn default_path() -> PathBuf {
    let var = |name: &str| std::env::var(name).ok();
    default_path_from(
        var("TERMY_CONFIG").as_deref(),
        var("XDG_CONFIG_HOME").as_deref(),
        &var("HOME").unwrap_or_default(),
    )
}

/// [`default_path`] with the environment passed in. Empty values count as unset.
pub fn default_path_from(
    termy_config: Option<&str>,
    xdg_config_home: Option<&str>,
    home: &str,
) -> PathBuf {
    let set = |value: Option<&str>| value.filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(path) = set(termy_config) {
        return path;
    }
    set(xdg_config_home)
        .unwrap_or_else(|| Path::new(home).join(".config"))
        .join("termy")
        .join("config.toml")
}

/// Joins a multi-line parser message into one line; the message is shown in a single row.
fn one_line(message: &str) -> String {
    let parts: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("; ")
}

fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    (line, column)
}

/// Deserializes a number and rejects it, naming `key`, unless it is within `min..=max`.
fn in_range<'de, D, T>(deserializer: D, key: &str, min: T, max: T) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + PartialOrd + fmt::Display,
{
    let value = T::deserialize(deserializer)?;
    if value >= min && value <= max {
        Ok(value)
    } else {
        Err(de::Error::custom(format!(
            "{key} must be between {min} and {max}, got {value}"
        )))
    }
}

fn font_size<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    in_range(deserializer, "font.size", 4.0, 200.0)
}

fn line_height<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    in_range(deserializer, "font.line_height", 0.5, 3.0)
}

fn columns<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    in_range(deserializer, "window.columns", 2, 1000)
}

fn rows<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    in_range(deserializer, "window.rows", 1, 500)
}

fn scrollback_lines<'de, D: Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    in_range(deserializer, "scrollback.lines", 0, 1_000_000)
}

fn padding<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[f32; 2], D::Error> {
    // Read as a list first: a fixed-size array would silently drop extra values.
    let values = Vec::<f32>::deserialize(deserializer)?;
    match values[..] {
        [horizontal, vertical]
            if (0.0..=200.0).contains(&horizontal) && (0.0..=200.0).contains(&vertical) =>
        {
            Ok([horizontal, vertical])
        }
        [_, _] => Err(de::Error::custom(format!(
            "window.padding values must be between 0 and 200, got {values:?}"
        ))),
        _ => Err(de::Error::custom(format!(
            "window.padding needs two values (horizontal, vertical), got {}",
            values.len()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn default_file_matches_defaults() {
        assert_eq!(parse(DEFAULT_CONFIG_TOML).unwrap(), Config::default());
    }

    #[test]
    fn defaults_match_spec() {
        let c = Config::default();
        assert_eq!(
            (c.font.family.as_str(), c.font.style.as_str(), c.font.size),
            ("Fira Code", "Light", 14.0)
        );
        assert_eq!(c.font.fallback, vec!["FiraCode Nerd Font".to_string()]);
        assert_eq!((c.font.line_height, c.font.thicken), (1.0, None));
        assert_eq!(
            (c.window.padding, c.window.columns, c.window.rows),
            ([12.0, 10.0], 120, 36)
        );
        assert_eq!(c.colors.background, Rgb::new(0x0f, 0x11, 0x12));
        assert_eq!(c.colors.foreground, Rgb::new(0xd6, 0xd9, 0xde));
        assert_eq!(c.colors.selection, Rgb::new(0x29, 0x36, 0x47));
        assert_eq!(c.colors.red, Rgb::new(0xef, 0x89, 0x87));
        assert_eq!(c.colors.bright_black, Rgb::new(0x78, 0x7d, 0x84));
        assert_eq!(c.colors.bright_white, Rgb::new(0xf2, 0xf3, 0xf6));
        assert_eq!(
            (c.cursor.style, c.cursor.blink),
            (CursorStyle::Block, false)
        );
        assert_eq!(c.scrollback.lines, 10_000);
        assert_eq!(
            (c.shell.program.as_str(), c.shell.args.clone()),
            ("", vec!["-l".to_string()])
        );
        assert_eq!(
            (c.shell.new_tab_directory, c.shell.prewarm),
            (NewTabDirectory::Home, true)
        );
        assert!(c.mouse.copy_on_select && c.attention.tab_marker && c.attention.dock_badge);
        assert_eq!(c.keys.option_as_alt, OptionAsAlt::None);
        assert!(c.keys.bindings.is_empty() && c.files.open_command.is_empty());
    }

    #[test]
    fn partial_file_overrides_only_what_it_names() {
        let c = parse("[font]\nsize = 16.5\n").unwrap();
        assert_eq!((c.font.size, c.font.family.as_str()), (16.5, "Fira Code"));
    }

    #[test]
    fn unknown_key_reports_line_and_name() {
        let e = parse("[font]\nfamily = \"Menlo\"\nsiez = 12\n").unwrap_err();
        assert_eq!(e.line, Some(3));
        assert!(e.message.contains("siez"), "{e}");
    }

    #[test]
    fn bad_color_is_rejected_with_format_hint() {
        let e = parse("[colors]\nbackground = \"blue\"\n").unwrap_err();
        assert_eq!(e.line, Some(2));
        assert!(e.message.contains("#rrggbb"), "{e}");
    }

    #[test]
    fn bindings_accept_action_or_send() {
        let c = parse(
            "[keys.bindings]\n\"cmd+t\" = \"new_tab\"\n\"ctrl+shift+x\" = { send = \"\\u001b[A\" }\n",
        )
        .unwrap();
        assert_eq!(c.keys.bindings["cmd+t"], Binding::Action("new_tab".into()));
        assert_eq!(
            c.keys.bindings["ctrl+shift+x"],
            Binding::Send {
                send: "\u{1b}[A".into()
            }
        );
    }

    #[test]
    fn out_of_range_values_are_rejected() {
        for bad in [
            "[font]\nsize = 0\n",
            "[font]\nsize = 500\n",
            "[font]\nline_height = 9\n",
            "[window]\ncolumns = 1\n",
            "[window]\npadding = [-1, 0]\n",
            "[scrollback]\nlines = 10000000\n",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn load_missing_file_gives_defaults() {
        assert_eq!(
            load(&std::env::temp_dir().join("termy-no-such-config.toml")).unwrap(),
            Config::default()
        );
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        assert_eq!(
            parse("\u{feff}[font]\nsize = 15\n").unwrap().font.size,
            15.0
        );
    }

    #[test]
    fn config_path_precedence() {
        assert_eq!(
            default_path_from(Some("/x/c.toml"), Some("/xdg"), "/h"),
            PathBuf::from("/x/c.toml")
        );
        assert_eq!(
            default_path_from(None, Some("/xdg"), "/h"),
            PathBuf::from("/xdg/termy/config.toml")
        );
        assert_eq!(
            default_path_from(None, None, "/h"),
            PathBuf::from("/h/.config/termy/config.toml")
        );
        assert_eq!(
            default_path_from(Some(""), Some(""), "/h"),
            PathBuf::from("/h/.config/termy/config.toml")
        );
    }

    #[test]
    fn syntax_errors_are_reported_on_one_line() {
        let e = parse("[font\n").unwrap_err();
        assert_eq!(e.line, Some(1));
        assert!(!e.message.contains('\n'), "{:?}", e.message);
        assert!(e.message.contains("invalid table header"), "{e}");
    }

    #[test]
    fn padding_needs_exactly_two_values() {
        assert!(parse("[window]\npadding = [1, 2, 3]\n").is_err());
        assert!(parse("[window]\npadding = [1]\n").is_err());
        assert_eq!(
            parse("[window]\npadding = [0, 200]\n")
                .unwrap()
                .window
                .padding,
            [0.0, 200.0]
        );
    }

    #[test]
    fn range_errors_name_the_key_and_line() {
        let e = parse("[font]\nfamily = \"Menlo\"\nsize = 500\n").unwrap_err();
        assert_eq!((e.line, e.column), (Some(3), Some(8)));
        assert!(e.message.contains("font.size"), "{e}");
        assert_eq!(
            e.to_string(),
            "line 3, column 8: font.size must be between 4 and 200, got 500"
        );
    }

    #[test]
    fn a_missing_config_file_is_written_once() {
        let folder =
            std::env::temp_dir().join(format!("termy-test-default-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("deeper").join("termy").join("config.toml");
        assert!(write_default_if_missing(&path).unwrap());
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, DEFAULT_CONFIG_TOML);
        assert_eq!(parse(&written).unwrap(), Config::default());
        assert!(!write_default_if_missing(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG_TOML);

        // A file that is there is left as it is, even an empty one.
        for kept in ["", "[font]\nsize = 20\n", "not toml at all ["] {
            std::fs::write(&path, kept).unwrap();
            assert!(!write_default_if_missing(&path).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);
        }
        // So is a link, and nothing is written where it points.
        let link = folder.join("link.toml");
        let target = folder.join("nowhere.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!write_default_if_missing(&link).unwrap());
        assert!(!target.exists());
        // A folder that cannot be made is an error.
        let blocked = path.join("config.toml");
        assert!(write_default_if_missing(&blocked).is_err());

        std::fs::remove_dir_all(&folder).unwrap();
    }
}

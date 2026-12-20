//! Links in what a program printed: web addresses and files, found in one line of
//! cells; and the command that opens a file.

use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// The most cells of a word that are looked at.
const LONGEST: usize = 2048;

/// What a link leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// An address, as written, without what closes around it.
    Url(String),
    /// A file as written: absolute, in the home folder (`~/`), or relative to the
    /// program's folder; with the line and the column written after it.
    File {
        path: String,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// A link in a line, and the cells it takes: from `start` up to `end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub start: usize,
    pub end: usize,
    pub target: Target,
}

/// The address or the file under cell `col` of `line`, which has one character for
/// each cell (`'\0'` for a cell that holds none of its own, as the second half of a
/// wide one). Only the word under `col` is looked at.
pub fn find(line: &[char], col: usize) -> Option<Found> {
    if col >= line.len() || separates(line[col]) {
        return None;
    }
    let mut start = col;
    while start > 0 && !separates(line[start - 1]) {
        start -= 1;
    }
    let mut end = col;
    while end < line.len() && !separates(line[end]) && end - start < LONGEST {
        end += 1;
    }
    if col >= end {
        return None;
    }
    let word = &line[start..end];
    // A word with an address in it is that address or nothing.
    if let Some(from) = address_start(word) {
        let to = from + address_length(&word[from..]);
        // Punctuation after a scheme is not an address.
        if address_start(&word[from..to]) != Some(0) {
            return None;
        }
        let (from, to) = (start + from, start + to);
        return (from <= col && col < to).then(|| Found {
            start: from,
            end: to,
            target: Target::Url(line[from..to].iter().collect()),
        });
    }
    let (from, to) = file_span(word)?;
    let (from, to) = (start + from, start + to);
    let written: String = line[from..to].iter().collect();
    let (path, line_number, column, used) = place(&written);
    let to = from + used;
    if !(from <= col && col < to) {
        return None;
    }
    looks_like_a_file(&path).then_some(Found {
        start: from,
        end: to,
        target: Target::File {
            path,
            line: line_number,
            column,
        },
    })
}

/// Whether an address may be given to the system to open: web, mail and file
/// transfer addresses, and no other kind.
pub fn openable(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once(':') else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" | "ftp" => rest.len() > 2 && rest.starts_with("//"),
        "mailto" => !rest.is_empty(),
        _ => false,
    }
}

/// The path of a `file:` address, its `%` escapes read; any host is taken (a shell
/// says its own). `None` for another kind of address or a path that is not text.
pub fn file_url_path(url: &str) -> Option<String> {
    let scheme = url.get(..7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = &url[7..];
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut input = path.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = (input.next()? as char).to_digit(16)?;
            let low = (input.next()? as char).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// Whether `open` would run it rather than show it: an app, a program, an installer,
/// a script or a shortcut to one; judged by the path as written and by the one it
/// leads to (through links and `..`), as `open` follows them. A Finder alias counts:
/// `open` follows it too, to whatever it points at.
pub fn launches(path: &Path) -> bool {
    const KINDS: [&str; 14] = [
        ".app",
        ".command",
        ".tool",
        ".terminal",
        ".jar",
        ".pkg",
        ".mpkg",
        ".workflow",
        ".action",
        ".scpt",
        ".applescript",
        ".webloc",
        ".inetloc",
        ".fileloc",
    ];
    let named = |path: &Path| {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        KINDS.iter().any(|kind| name.ends_with(kind))
    };
    let resolved = std::fs::canonicalize(path).ok();
    named(path) || resolved.as_deref().is_some_and(named) || runnable(path) || alias(path)
}

/// Whether a file is a Finder alias: the bookmark such a file holds begins so.
fn alias(path: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 12];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| &start == b"book\0\0\0\0mark")
}

/// The command that opens a file at a line and column: `open_command`'s words with
/// `{path}`, `{line}` and `{column}` put in (the path last when no word asks for
/// it); else zed at the line and column; else `open`. What `open` would run is
/// shown in the Finder instead (`open -R` with the path it leads to), also when the
/// config's command is `open`.
pub fn file_command(
    open_command: &str,
    zed: Option<&Path>,
    path: &Path,
    line: Option<u32>,
    column: Option<u32>,
) -> Vec<OsString> {
    let reveal = || {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        vec![
            OsString::from("/usr/bin/open"),
            OsString::from("-R"),
            resolved.into_os_string(),
        ]
    };
    let words: Vec<&str> = open_command.split_whitespace().collect();
    if let Some(program) = words.first() {
        if Path::new(program).file_name() == Some(OsStr::new("open")) && launches(path) {
            return reveal();
        }
        let (line, column) = (
            line.unwrap_or(1).to_string(),
            column.unwrap_or(1).to_string(),
        );
        let shown = path.to_string_lossy();
        let mut command: Vec<OsString> = words
            .iter()
            .map(|word| match *word {
                "{path}" => path.as_os_str().to_owned(),
                word => word
                    .replace("{path}", &shown)
                    .replace("{line}", &line)
                    .replace("{column}", &column)
                    .into(),
            })
            .collect();
        if !words.iter().any(|word| word.contains("{path}")) {
            command.push(path.as_os_str().to_owned());
        }
        return command;
    }
    if let Some(zed) = zed {
        let mut at = path.as_os_str().to_owned();
        if let Some(line) = line {
            at.push(format!(":{line}"));
            if let Some(column) = column {
                at.push(format!(":{column}"));
            }
        }
        return vec![zed.as_os_str().to_owned(), at];
    }
    if launches(path) {
        return reveal();
    }
    vec![OsString::from("/usr/bin/open"), path.as_os_str().to_owned()]
}

/// Where the `zed` command is: on `path_var` (as the `PATH` variable), in the home
/// folder's `.local/bin`, where Homebrew puts it, or in Zed's own app.
pub fn find_zed(path_var: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = path_var
        .map(|var| {
            std::env::split_paths(var)
                .filter(|folder| !folder.as_os_str().is_empty())
                .map(|folder| folder.join("zed"))
                .collect()
        })
        .unwrap_or_default();
    if let Some(home) = home {
        places.push(home.join(".local/bin/zed"));
    }
    places.extend(
        [
            "/opt/homebrew/bin/zed",
            "/usr/local/bin/zed",
            "/Applications/Zed.app/Contents/MacOS/cli",
        ]
        .map(PathBuf::from),
    );
    places.into_iter().find(|place| runnable(place))
}

/// Folders the system mounts from the network when they are looked into: looking
/// would reach for a server named by what a program printed.
const NETWORK_MAPS: [&str; 3] = ["/net/", "/Network/", "/home/"];

/// Asks the file system questions without waiting long for the answers: each on a
/// thread of its own, given up on after a limit, and no more than a few left hanging
/// at once (on a server that went away, a question can hang for minutes).
#[derive(Debug)]
pub struct Checker {
    hanging: Arc<AtomicUsize>,
    most: usize,
    /// How a file is looked for: the file system's own way, but for tests.
    look: fn(&Path) -> bool,
}

impl Checker {
    /// A checker that leaves at most `most` questions hanging.
    pub fn new(most: usize) -> Checker {
        Checker::looking(most, |path| path.exists())
    }

    /// As [`Checker::new`], looking for files with `look`.
    pub fn looking(most: usize, look: fn(&Path) -> bool) -> Checker {
        Checker {
            hanging: Arc::new(AtomicUsize::new(0)),
            most,
            look,
        }
    }

    /// What `check` says, if it says it within `limit`. `None` when it takes longer,
    /// or when `most` earlier questions still hang: it is then not asked at all.
    pub fn check<F>(&self, check: F, limit: Duration) -> Option<bool>
    where
        F: FnOnce() -> bool + Send + 'static,
    {
        let (tell, told) = mpsc::channel();
        if !self.submit(check, move |answer| {
            let _ = tell.send(answer);
        }) {
            return None;
        }
        told.recv_timeout(limit).ok()
    }

    /// Schedule a file or directory check and return immediately. False means
    /// the worker limit was reached or the worker could not be started.
    pub fn inspect(
        &self,
        path: &Path,
        directory: bool,
        done: impl FnOnce(bool) + Send + 'static,
    ) -> bool {
        let (path, look) = (path.to_owned(), self.look);
        self.submit(
            move || {
                !on_network_map(&path)
                    && if directory {
                        path.is_dir()
                    } else {
                        look(&path)
                    }
            },
            done,
        )
    }

    fn submit(
        &self,
        check: impl FnOnce() -> bool + Send + 'static,
        done: impl FnOnce(bool) + Send + 'static,
    ) -> bool {
        if self.hanging.fetch_add(1, Ordering::AcqRel) >= self.most {
            self.hanging.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
        let hanging = Arc::clone(&self.hanging);
        let asked = std::thread::Builder::new()
            .name("termy-check".into())
            .spawn(move || {
                let answer = check();
                hanging.fetch_sub(1, Ordering::AcqRel);
                done(answer);
            });
        if asked.is_err() {
            self.hanging.fetch_sub(1, Ordering::AcqRel);
        }
        asked.is_ok()
    }

    /// Whether `path` is a folder, if that is known within `limit`; never under the
    /// folders the system mounts from the network, where nothing is looked at.
    pub fn folder(&self, path: &Path, limit: Duration) -> Option<bool> {
        if on_network_map(path) {
            return Some(false);
        }
        let path = path.to_owned();
        self.check(move || path.is_dir(), limit)
    }

    /// Whether a file or folder is at `path`, if that is known within `limit`. Under
    /// the folders the system mounts from the network, nothing is: the answer is no,
    /// without looking.
    pub fn exists(&self, path: &Path, limit: Duration) -> Option<bool> {
        if on_network_map(path) {
            return Some(false);
        }
        let (path, look) = (path.to_owned(), self.look);
        self.check(move || look(&path), limit)
    }
}

/// Whether a path is under a folder the system mounts from the network.
fn on_network_map(path: &Path) -> bool {
    let written = path.to_string_lossy();
    NETWORK_MAPS.iter().any(|map| written.starts_with(map))
}

/// A file, not a folder, that may be run.
fn runnable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// What ends a word.
fn separates(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\0' | '"' | '\'' | '`' | '<' | '>' | '|' | '{' | '}')
}

fn in_scheme(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')
}

/// Where an address begins in a word: a scheme and `://`, or `mailto:`.
fn address_start(word: &[char]) -> Option<usize> {
    (0..word.len()).find(|&at| {
        if !word[at].is_ascii_alphabetic() || (at > 0 && in_scheme(word[at - 1])) {
            return false;
        }
        if starts_with(&word[at..], "mailto:") {
            return word.len() > at + 7;
        }
        let mut end = at;
        while end < word.len() && in_scheme(word[end]) {
            end += 1;
        }
        starts_with(&word[end..], "://") && word.len() > end + 3
    })
}

fn starts_with(chars: &[char], text: &str) -> bool {
    chars.len() >= text.len()
        && chars
            .iter()
            .zip(text.chars())
            .all(|(a, b)| a.eq_ignore_ascii_case(&b))
}

/// How much of what follows the start of an address is the address: not the
/// punctuation after it, nor a bracket that closes something opened before it.
fn address_length(address: &[char]) -> usize {
    let mut length = address.len();
    while length > 0 {
        let part = &address[..length];
        let unopened = |open: char, close: char| {
            let count = |c: char| part.iter().filter(|&&each| each == c).count();
            count(close) > count(open)
        };
        let trailing = match part[length - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => unopened('(', ')'),
            ']' => unopened('[', ']'),
            _ => false,
        };
        if !trailing {
            break;
        }
        length -= 1;
    }
    length
}

/// The cells of a word that may be a file: without the brackets around it, the
/// punctuation after it and a last `:`.
fn file_span(word: &[char]) -> Option<(usize, usize)> {
    let (mut from, mut to) = (0, word.len());
    loop {
        if from < to && matches!(word[from], '(' | '[') {
            from += 1;
        } else if from < to && matches!(word[to - 1], ')' | ']' | '.' | ',' | ';' | '!' | '?') {
            to -= 1;
        } else {
            break;
        }
    }
    while from < to && word[to - 1] == ':' {
        to -= 1;
    }
    (from < to).then_some((from, to))
}

/// A file as written, the line and the column written after it, and how many of the
/// characters those take: `PATH`, `PATH:LINE` or `PATH:LINE:COLUMN`. What follows a
/// further `:` is text of its own, as grep -n and compilers print it.
fn place(written: &str) -> (String, Option<u32>, Option<u32>, usize) {
    let number = |text: &str| {
        (!text.is_empty() && text.len() <= 9 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };
    let mut parts = written.split(':');
    let path = parts.next().unwrap_or_default();
    let mut used = path.chars().count();
    let Some((line, text)) = parts.next().and_then(|text| Some((number(text)?, text))) else {
        return (path.to_string(), None, None, used);
    };
    used += 1 + text.len();
    let Some((column, text)) = parts.next().and_then(|text| Some((number(text)?, text))) else {
        return (path.to_string(), Some(line), None, used);
    };
    used += 1 + text.len();
    (path.to_string(), Some(line), Some(column), used)
}

/// Whether text is written as a file would be.
fn looks_like_a_file(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if ["/", "~/", "./", "../"]
        .iter()
        .any(|start| path.starts_with(start))
        || path.contains('/')
    {
        return true;
    }
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    (1..=10).contains(&extension.len())
        && extension.chars().all(|c| c.is_ascii_alphanumeric())
        && extension.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    fn cells(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    fn url(found: Option<Found>) -> Option<String> {
        match found?.target {
            Target::Url(url) => Some(url),
            Target::File { .. } => None,
        }
    }

    fn file(found: Option<Found>) -> Option<(String, Option<u32>, Option<u32>)> {
        match found?.target {
            Target::File { path, line, column } => Some((path, line, column)),
            Target::Url(_) => None,
        }
    }

    /// Where `part` begins in `text`, in cells.
    fn at(text: &str, part: &str) -> usize {
        text[..text.find(part).unwrap()].chars().count()
    }

    /// An empty folder of one test's own, gone again when the test is over.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let name = format!("termy-test-{}-{name}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn addresses_are_found_under_the_pointer() {
        let text = "see https://example.com/a?b=1#c, then";
        let line = cells(text);
        let (start, end) = (at(text, "https"), at(text, ","));
        for col in start..end {
            let found = find(&line, col).expect("an address");
            assert_eq!((found.start, found.end), (start, end), "at {col}");
            assert_eq!(
                url(Some(found)).as_deref(),
                Some("https://example.com/a?b=1#c")
            );
        }
        for col in [0, 2, end, at(text, "then"), line.len() - 1] {
            assert!(find(&line, col).is_none(), "at {col}");
        }
    }

    #[test]
    fn addresses_lose_what_closes_around_them() {
        for (text, address) in [
            ("(https://x.test/a_(b))", "https://x.test/a_(b)"),
            ("[docs](https://x.test/d).", "https://x.test/d"),
            ("\"https://x.test/q\"", "https://x.test/q"),
            ("<https://x.test/>", "https://x.test/"),
            ("https://x.test/a.", "https://x.test/a"),
        ] {
            let line = cells(text);
            let found = find(&line, at(text, "x.test")).expect(text);
            assert_eq!(found.start, at(text, "https"), "{text}");
            assert_eq!(found.end - found.start, address.chars().count(), "{text}");
            assert_eq!(url(Some(found)).as_deref(), Some(address), "{text}");
        }
    }

    #[test]
    fn any_scheme_is_found_and_few_are_opened() {
        let text = "x-man-page://ls";
        assert_eq!(url(find(&cells(text), 3)).as_deref(), Some(text));
        for yes in ["HTTPS://a", "http://a", "mailto:a@b.c", "ftp://f"] {
            assert!(openable(yes), "{yes}");
        }
        for no in [
            "x-man-page://ls",
            "file:///etc",
            "javascript:alert(1)",
            "https:",
            "",
        ] {
            assert!(!openable(no), "{no}");
        }
        for text in ["javascript:alert(1)", "https://.", "mailto:."] {
            assert!(find(&cells(text), 3).is_none(), "{text}");
        }
    }

    #[test]
    fn files_are_words_that_look_like_paths() {
        for path in ["/usr/bin/env", "~/notes.md", "./a", "../b/c.rs", ".zshrc"] {
            let text = format!("see {path} here");
            let col = at(&text, path) + 1;
            assert_eq!(
                file(find(&cells(&text), col)),
                Some((path.to_string(), None, None))
            );
        }
        let text = "error at src/app/tab.rs:487:9: here";
        let found = find(&cells(text), at(text, "tab.rs")).unwrap();
        assert_eq!(found.start, at(text, "src"));
        assert_eq!(found.end, at(text, ": here"));
        assert_eq!(
            file(Some(found)),
            Some(("src/app/tab.rs".to_string(), Some(487), Some(9)))
        );
        let text = "(Cargo.toml:12)";
        assert_eq!(
            file(find(&cells(text), 3)),
            Some(("Cargo.toml".to_string(), Some(12), None))
        );
        for text in ["v1.2", "hello", "12:30", "and", "~"] {
            assert!(find(&cells(text), 0).is_none(), "{text}");
        }
    }

    #[test]
    fn a_file_and_its_line_end_where_text_runs_on_after_them() {
        // As grep -n and compilers print them: what follows is glued to the place.
        for (text, path, line, column, place) in [
            (
                "src/links.rs:36:pub fn find",
                "src/links.rs",
                36,
                None,
                "src/links.rs:36",
            ),
            (
                "src/x.rs:12:5:error here",
                "src/x.rs",
                12,
                Some(5),
                "src/x.rs:12:5",
            ),
            ("./a.rs:7:x:9", "./a.rs", 7, None, "./a.rs:7"),
        ] {
            let found = find(&cells(text), 2).expect(text);
            assert_eq!(
                (found.start, found.end),
                (0, place.chars().count()),
                "{text}"
            );
            assert_eq!(
                file(Some(found)),
                Some((path.to_string(), Some(line), column)),
                "{text}"
            );
        }
        // The pointer on the text after the place is not on the file.
        let text = "src/links.rs:36:pub";
        assert!(find(&cells(text), 17).is_none());
    }

    #[test]
    fn wide_characters_keep_their_cells() {
        let mut line = vec!['日', '\0', '本', '\0', ' '];
        line.extend("https://x.test".chars());
        let found = find(&line, 8).unwrap();
        assert_eq!((found.start, found.end), (5, line.len()));
        assert!(find(&line, 1).is_none());
        assert!(find(&line, 3).is_none());
    }

    #[test]
    fn file_addresses_are_paths() {
        assert_eq!(
            file_url_path("file:///Users/a%20b/c.txt").as_deref(),
            Some("/Users/a b/c.txt")
        );
        assert_eq!(
            file_url_path("file://localhost/tmp/x").as_deref(),
            Some("/tmp/x")
        );
        assert_eq!(
            file_url_path("FILE://some.host/tmp/%C3%A9").as_deref(),
            Some("/tmp/é")
        );
        for no in [
            "https://x",
            "file:///bad%zz",
            "file://host",
            "file:///%ff",
            "/tmp/x",
        ] {
            assert_eq!(file_url_path(no), None, "{no}");
        }
    }

    #[test]
    fn what_open_would_run_is_revealed() {
        let scratch = Scratch::new("launches");
        let app = scratch.0.join("x.app");
        std::fs::create_dir(&app).unwrap();
        let command = scratch.0.join("run.command");
        let script = scratch.0.join("script.sh");
        let notes = scratch.0.join("notes.md");
        for file in [&command, &script, &notes] {
            std::fs::write(file, "echo\n").unwrap();
        }
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        for path in [&app, &command, &script] {
            assert!(launches(path), "{}", path.display());
        }
        assert!(!launches(&notes));
        assert!(launches(Path::new("/nowhere/Thing.APP")));
        assert_eq!(
            file_command("", None, &command, None, None),
            [
                OsString::from("/usr/bin/open"),
                "-R".into(),
                command.canonicalize().unwrap().into()
            ]
        );
        assert_eq!(
            file_command("  ", None, &notes, Some(3), None),
            [OsString::from("/usr/bin/open"), notes.clone().into()]
        );
    }

    #[test]
    fn what_open_would_run_is_found_behind_links_and_folders() {
        let scratch = Scratch::new("launches-behind");
        let app = scratch.0.join("x.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        let resolved = app.canonicalize().unwrap();
        // A link with a harmless name to an app, and a way back up out of one.
        let disguised = scratch.0.join("notes.md");
        std::os::unix::fs::symlink(&app, &disguised).unwrap();
        let upwards = app.join("Contents/..");
        // A Finder alias, which `open` follows as it would a link.
        let alias = scratch.0.join("alias");
        std::fs::write(&alias, b"book\0\0\0\0mark\0\0\0\0rest").unwrap();
        for path in [&disguised, &upwards, &alias] {
            assert!(launches(path), "{}", path.display());
        }
        for path in [&disguised, &upwards] {
            assert_eq!(
                file_command("", None, path, None, None),
                [
                    OsString::from("/usr/bin/open"),
                    "-R".into(),
                    resolved.clone().into()
                ],
                "{}",
                path.display()
            );
            // The config's own `open` keeps the rule.
            for command in ["open", "/usr/bin/open {path}"] {
                assert_eq!(
                    file_command(command, None, path, None, None),
                    [
                        OsString::from("/usr/bin/open"),
                        "-R".into(),
                        resolved.clone().into()
                    ],
                    "{command}"
                );
            }
        }
        // What runs nothing opens as it is, with the config's command too.
        let notes = scratch.0.join("real-notes.md");
        std::fs::write(&notes, "x").unwrap();
        assert_eq!(
            file_command("open", None, &notes, None, None),
            os(&["open", notes.to_str().unwrap()])
        );
    }

    #[test]
    fn a_slow_check_is_given_up_on_and_hanging_ones_are_bounded() {
        let checker = Checker::new(2);
        assert_eq!(checker.check(|| true, Duration::from_secs(1)), Some(true));
        assert_eq!(checker.check(|| false, Duration::from_secs(1)), Some(false));
        let asked = Instant::now();
        let slow = || {
            std::thread::sleep(Duration::from_secs(2));
            true
        };
        assert_eq!(checker.check(slow, Duration::from_millis(20)), None);
        assert!(
            asked.elapsed() < Duration::from_millis(200),
            "{:?}",
            asked.elapsed()
        );
        assert_eq!(checker.check(slow, Duration::from_millis(20)), None);
        // Two still hang: a third is not even started.
        let ran = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&ran);
        let asked = Instant::now();
        let third = move || {
            seen.store(true, Ordering::SeqCst);
            true
        };
        assert_eq!(checker.check(third, Duration::from_secs(1)), None);
        assert!(asked.elapsed() < Duration::from_millis(20));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn network_folders_are_not_looked_at() {
        let checker = Checker::new(4);
        for path in [
            "/net/termy-test-host/a.txt",
            "/Network/Servers/x/a.txt",
            "/home/a/b.txt",
        ] {
            let asked = Instant::now();
            assert_eq!(
                checker.exists(Path::new(path), Duration::from_secs(1)),
                Some(false)
            );
            assert!(asked.elapsed() < Duration::from_millis(20), "{path}");
        }
        assert_eq!(
            checker.exists(Path::new("/usr/bin/env"), Duration::from_secs(1)),
            Some(true)
        );
    }

    #[test]
    fn the_open_command_is_built_from_the_config() {
        let path = Path::new("/a/b.rs");
        assert_eq!(
            file_command(
                "myedit --goto {path}:{line}:{column}",
                None,
                path,
                Some(3),
                None
            ),
            os(&["myedit", "--goto", "/a/b.rs:3:1"])
        );
        assert_eq!(
            file_command("subl", None, path, Some(3), None),
            os(&["subl", "/a/b.rs"])
        );
        let zed = Path::new("/z/zed");
        assert_eq!(
            file_command("", Some(zed), path, Some(3), Some(9)),
            os(&["/z/zed", "/a/b.rs:3:9"])
        );
        assert_eq!(
            file_command("", Some(zed), path, Some(3), None),
            os(&["/z/zed", "/a/b.rs:3"])
        );
        assert_eq!(
            file_command("", Some(zed), path, None, None),
            os(&["/z/zed", "/a/b.rs"])
        );
        // The config's command wins over zed.
        assert_eq!(
            file_command("vi", Some(zed), path, None, None),
            os(&["vi", "/a/b.rs"])
        );
    }

    #[test]
    fn zed_is_found_where_it_is_installed() {
        let scratch = Scratch::new("zed");
        let (good, bad) = (scratch.0.join("good"), scratch.0.join("bad"));
        for (folder, mode) in [(&good, 0o755), (&bad, 0o644)] {
            std::fs::create_dir(folder).unwrap();
            let zed = folder.join("zed");
            std::fs::write(&zed, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&zed, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let path = std::env::join_paths([&bad, &good]).unwrap();
        assert_eq!(find_zed(Some(&path), None), Some(good.join("zed")));
        let path = std::env::join_paths([&bad]).unwrap();
        assert_ne!(find_zed(Some(&path), None), Some(bad.join("zed")));
        // In the home folder's own place for programs.
        let home = scratch.0.join("home");
        std::fs::create_dir_all(home.join(".local/bin")).unwrap();
        let own = home.join(".local/bin/zed");
        std::fs::write(&own, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_zed(Some(&path), Some(&home)), Some(own));
    }
}

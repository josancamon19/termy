//! The Program Status Protocol (OSC 7501, revision 0.4): what a program says it is
//! doing, and the records a terminal keeps of it.
//!
//! Coding agents report through it whether they are working, waiting for the user or
//! done. <https://www.superlogical.com/rex/docs/build/program-status> has the rules;
//! the comments here name the ones that are not obvious.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use memchr::memchr;

/// How many records a terminal keeps. One more pushes out the one updated longest ago.
pub const MAX_RECORDS: usize = 256;

/// The answer to [`Message::Query`]: this terminal keeps the records. Naming no
/// states and no kinds means the ones of the first revision, which never change.
pub const SUPPORTED: &str = "\x1b]7501;?\x1b\\";

/// A whole sequence may be 4096 bytes; `ESC ]`, `7501;` and the terminator are 9.
const MAX_BODY: usize = 4096 - 9;
const MAX_KEY: usize = 16;
const MAX_APP: usize = 32;
const MAX_ID: usize = 128;
const MAX_NAME: usize = 32;
const MAX_LEVELS: usize = 8;
/// The most bytes of text a title and a message may be. The protocol's limits on
/// their base64 (256 and 2732) are the same limits: base64 is four bytes for three.
const MAX_TITLE: usize = 192;
const MAX_MESSAGE: usize = 2048;

/// What a program says it is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    /// At rest, waiting for the user's next instruction.
    Idle,
    /// Running.
    Working,
    /// Finished, with a result the user has not seen yet.
    Done,
    /// Cannot go on until the user acts; on what, if the program said.
    Blocked(Option<BlockedOn>),
    /// Failed and stopped.
    Error,
}

/// What a blocked program needs from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedOn {
    /// Approval to do something.
    Permission,
    /// An answer to type.
    Question,
    /// A login, token or credential.
    Auth,
}

/// One record: the state a program reported, and what it said about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: ProgramState,
    /// How far along the work is, 0 to 100, when the program knows.
    pub progress: Option<u8>,
    /// The program's stable name for itself, such as `codex`. Not a label.
    pub app: Option<String>,
    /// A short label for what the record is about.
    pub title: Option<String>,
    /// One line on what is going on. To be shown, never to be interpreted.
    pub message: Option<String>,
}

/// One message of the protocol, as a program sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Does this terminal keep records? [`SUPPORTED`] is the answer.
    Query,
    /// Sets the record `id` names, the root record when `id` is empty.
    Report { id: String, status: ProgramStatus },
    /// Removes the record `id` names and every record beneath it; every record when
    /// `id` is empty.
    Clear { id: String },
}

/// Reads what follows `7501;` in an OSC. `None` is all a terminal has to ignore: what
/// is no report, a report it must not apply, and one that breaks a limit.
pub fn parse(body: &[u8]) -> Option<Message> {
    if body.len() > MAX_BODY {
        return None;
    }
    if trimmed(body) == b"?" {
        return Some(Message::Query);
    }
    let (mut state, mut id, mut kind, mut progress) = (None, None, None, None);
    let (mut app, mut title, mut message) = (None, None, None);
    for pair in body.split(|&byte| byte == b':') {
        let Some(equals) = memchr(b'=', pair) else {
            continue;
        };
        let (key, value) = (trimmed(&pair[..equals]), trimmed(&pair[equals + 1..]));
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            continue;
        }
        if key.len() > MAX_KEY {
            return None;
        }
        let slot = match key {
            b"state" => &mut state,
            b"id" => &mut id,
            b"kind" => &mut kind,
            b"progress" => &mut progress,
            b"app" => &mut app,
            b"title" => &mut title,
            b"msg" => &mut message,
            _ => continue,
        };
        if value.iter().all(|&byte| is_value_byte(byte)) {
            *slot = Some(value);
        } else if key == b"id" {
            // Skipping the pair would address the root record instead.
            return None;
        }
    }
    let id = match id {
        Some(id) => record_id(id)?,
        None => String::new(),
    };
    let app = match app {
        Some(app) if app.len() > MAX_APP => return None,
        Some(app) => is_name(app).then(|| ascii(app)),
        None => None,
    };
    let title = text(title, MAX_TITLE)?;
    let message = text(message, MAX_MESSAGE)?;
    let state = match state? {
        b"clear" => return Some(Message::Clear { id }),
        b"idle" => ProgramState::Idle,
        b"working" => ProgramState::Working,
        b"done" => ProgramState::Done,
        b"error" => ProgramState::Error,
        b"blocked" => ProgramState::Blocked(match kind {
            Some(b"permission") => Some(BlockedOn::Permission),
            Some(b"question") => Some(BlockedOn::Question),
            Some(b"auth") => Some(BlockedOn::Auth),
            _ => None,
        }),
        _ => return None,
    };
    let measurable = matches!(state, ProgramState::Working | ProgramState::Blocked(_));
    Some(Message::Report {
        id,
        status: ProgramStatus {
            state,
            progress: progress.filter(|_| measurable).and_then(percentage),
            app,
            title,
            message,
        },
    })
}

fn trimmed(bytes: &[u8]) -> &[u8] {
    let is_space = |byte: &u8| *byte == b' ';
    let start = bytes.iter().position(|byte| !is_space(byte));
    let end = bytes.iter().rposition(|byte| !is_space(byte));
    match (start, end) {
        (Some(start), Some(end)) => &bytes[start..=end],
        _ => &[],
    }
}

fn is_value_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte)
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte)
}

/// Whether these bytes can be an `app`, or one level of an `id`.
fn is_name(bytes: &[u8]) -> bool {
    (1..=MAX_NAME).contains(&bytes.len()) && bytes.iter().all(|&byte| is_name_byte(byte))
}

fn ascii(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// An `id` as the key of its record, or `None` if it is not one.
fn record_id(id: &[u8]) -> Option<String> {
    let mut levels = 0;
    for name in id.split(|&byte| byte == b'/') {
        levels += 1;
        if !is_name(name) {
            return None;
        }
    }
    (id.len() <= MAX_ID && levels <= MAX_LEVELS).then(|| ascii(id))
}

fn percentage(digits: &[u8]) -> Option<u8> {
    if !(1..=3).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = digits
        .iter()
        .fold(0u32, |sum, digit| sum * 10 + u32::from(digit - b'0'));
    u8::try_from(number).ok().filter(|&number| number <= 100)
}

/// The text a `title` or `msg` stands for: `Some(None)` when there is none to show,
/// `None` when the whole report has to be discarded for it.
fn text(encoded: Option<&[u8]>, most: usize) -> Option<Option<String>> {
    let Some(encoded) = encoded else {
        return Some(None);
    };
    let text = String::from_utf8(base64(encoded)?).ok()?;
    if text.len() > most || text.chars().any(char::is_control) {
        return None;
    }
    let text: String = text.chars().filter(|&c| !is_invisible(c)).collect();
    Some((!text.is_empty()).then_some(text))
}

/// Characters that change the direction of text or take no room: a label made of
/// them, or reordered by them, would not say what it seems to. The joiners that
/// scripts and emoji are written with are not among them.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{061c}'
            | '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// Standard base64, with or without its padding.
fn base64(encoded: &[u8]) -> Option<Vec<u8>> {
    let length = memchr(b'=', encoded).unwrap_or(encoded.len());
    let (digits, padding) = encoded.split_at(length);
    let filled_up = padding.is_empty() || (digits.len() + padding.len()) % 4 == 0;
    if padding.len() > 2 || padding.iter().any(|&byte| byte != b'=') || !filled_up {
        return None;
    }
    if digits.len() % 4 == 1 {
        return None;
    }
    let mut decoded = Vec::with_capacity(digits.len() * 3 / 4);
    let (mut bits, mut held) = (0u32, 0);
    for &digit in digits {
        let value = match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            decoded.push((bits >> held) as u8);
        }
    }
    Some(decoded)
}

/// The records of one terminal: what the programs in it last reported.
#[derive(Debug, Default)]
pub struct Records {
    /// By id; the root record's is empty.
    records: BTreeMap<String, Record>,
    /// How many reports were applied: tells which record was updated last.
    reports: u64,
}

#[derive(Debug)]
struct Record {
    status: ProgramStatus,
    updated: u64,
    /// Whoever was in the foreground of the terminal when the report arrived.
    owner: i32,
}

impl Records {
    /// Applies a message. `owner` says who sent it, for
    /// [`forget_running_except`](Records::forget_running_except).
    pub fn apply(&mut self, message: Message, owner: i32) {
        match message {
            Message::Query => {}
            Message::Clear { id } if id.is_empty() => self.records.clear(),
            Message::Clear { id } => self
                .records
                .retain(|other, _| !is_at_or_beneath(other, &id)),
            Message::Report { id, status } => {
                if self.records.len() >= MAX_RECORDS && !self.records.contains_key(&id) {
                    let oldest = self.records.iter().min_by_key(|(_, record)| record.updated);
                    if let Some(oldest) = oldest.map(|(id, _)| id.clone()) {
                        self.records.remove(&oldest);
                    }
                }
                self.reports += 1;
                let updated = self.reports;
                self.records.insert(
                    id,
                    Record {
                        status,
                        updated,
                        owner,
                    },
                );
            }
        }
    }

    /// The record that most needs the user: a blocked one before a failed one, then
    /// finished, working, idle; among equals the one reported last. Its `app` is
    /// its own or that of the nearest record above it that has one.
    pub fn most_urgent(&self) -> Option<ProgramStatus> {
        let (id, record) = self
            .records
            .iter()
            .min_by_key(|(_, record)| (urgency(record.status.state), Reverse(record.updated)))?;
        let mut status = record.status.clone();
        let mut above = id.as_str();
        while status.app.is_none() && !above.is_empty() {
            above = above.rfind('/').map_or("", |at| &above[..at]);
            status.app = self
                .records
                .get(above)
                .and_then(|record| record.status.app.clone());
        }
        Some(status)
    }

    /// Whether any record says a program is idle, working or blocked.
    pub fn has_running(&self) -> bool {
        self.records
            .values()
            .any(|record| is_running(record.status.state))
    }

    /// The program ended, or a new shell prompt began: nothing is idle, working or
    /// blocked any more. What was finished or failed stays until it is cleared.
    pub fn forget_running(&mut self) {
        self.records
            .retain(|_, record| !is_running(record.status.state));
    }

    /// Like [`forget_running`](Records::forget_running), for the records that were
    /// not reported while `owner` was in the foreground. Says whether there were any.
    pub fn forget_running_except(&mut self, owner: i32) -> bool {
        let before = self.records.len();
        self.records
            .retain(|_, record| record.owner == owner || !is_running(record.status.state));
        self.records.len() < before
    }

    /// The terminal was reset.
    pub fn forget_all(&mut self) {
        self.records.clear();
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

fn is_at_or_beneath(id: &str, top: &str) -> bool {
    id.strip_prefix(top)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn is_running(state: ProgramState) -> bool {
    matches!(
        state,
        ProgramState::Idle | ProgramState::Working | ProgramState::Blocked(_)
    )
}

fn urgency(state: ProgramState) -> u8 {
    match state {
        ProgramState::Blocked(_) => 0,
        ProgramState::Error => 1,
        ProgramState::Done => 2,
        ProgramState::Working => 3,
        ProgramState::Idle => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProgramState::{Blocked, Done, Error, Idle, Working};

    fn parsed(body: &str) -> Option<Message> {
        parse(body.as_bytes())
    }

    fn status(state: ProgramState) -> ProgramStatus {
        ProgramStatus {
            state,
            progress: None,
            app: None,
            title: None,
            message: None,
        }
    }

    /// The status a report sets, if it is one.
    fn set(body: &str) -> Option<ProgramStatus> {
        match parsed(body) {
            Some(Message::Report { status, .. }) => Some(status),
            _ => None,
        }
    }

    /// The record a report addresses, if it is one that sets or clears.
    fn addressed(body: &str) -> Option<String> {
        match parsed(body) {
            Some(Message::Report { id, .. } | Message::Clear { id }) => Some(id),
            _ => None,
        }
    }

    fn base64(text: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in text.chunks(3) {
            let bits = chunk.iter().enumerate().fold(0u32, |bits, (at, byte)| {
                bits | u32::from(*byte) << (16 - 8 * at)
            });
            for at in 0..=chunk.len() {
                out.push(ALPHABET[(bits >> (18 - 6 * at)) as usize & 63] as char);
            }
            out.push_str(&"=".repeat(3 - chunk.len()));
        }
        out
    }

    #[test]
    fn a_report_names_a_state() {
        for (name, state) in [
            ("idle", Idle),
            ("working", Working),
            ("done", Done),
            ("blocked", Blocked(None)),
            ("error", Error),
        ] {
            assert_eq!(
                parsed(&format!("state={name}")),
                Some(Message::Report {
                    id: String::new(),
                    status: status(state)
                }),
                "{name}"
            );
        }
    }

    #[test]
    fn what_codex_and_the_examples_send_is_understood() {
        assert_eq!(
            set("state=idle:app=codex"),
            Some(ProgramStatus {
                app: Some("codex".into()),
                ..status(Idle)
            })
        );
        assert_eq!(
            parsed("state=blocked:app=codex:kind=permission:id=startup/trust"),
            Some(Message::Report {
                id: "startup/trust".into(),
                status: ProgramStatus {
                    app: Some("codex".into()),
                    ..status(Blocked(Some(BlockedOn::Permission)))
                }
            })
        );
        assert_eq!(
            parsed("state=working:id=build:progress=50"),
            Some(Message::Report {
                id: "build".into(),
                status: ProgramStatus {
                    progress: Some(50),
                    ..status(Working)
                }
            })
        );
        assert_eq!(
            parsed("state=clear"),
            Some(Message::Clear { id: String::new() })
        );
        assert_eq!(
            parsed("state=clear:id=startup/trust"),
            Some(Message::Clear {
                id: "startup/trust".into()
            })
        );
    }

    #[test]
    fn the_query_is_a_question_mark_and_nothing_else() {
        assert_eq!(parsed("?"), Some(Message::Query));
        assert_eq!(parsed(" ? "), Some(Message::Query));
        for not_a_query in ["", "??", "?:states=idle", "? x", "state=?"] {
            assert_eq!(parsed(not_a_query), None, "{not_a_query:?}");
        }
    }

    #[test]
    fn a_report_without_a_state_it_knows_is_ignored() {
        // An unknown state must not turn into idle on a terminal older than the state.
        for ignored in [
            "id=a",
            "state=",
            "state=paused",
            "state=Working",
            "state=working2",
            "progress=5:app=x",
            "working",
            "state",
        ] {
            assert_eq!(parsed(ignored), None, "{ignored:?}");
        }
    }

    #[test]
    fn spaces_around_keys_and_values_do_not_count() {
        assert_eq!(
            parsed("  state = working : id = a/b : progress = 7  "),
            Some(Message::Report {
                id: "a/b".into(),
                status: ProgramStatus {
                    progress: Some(7),
                    ..status(Working)
                }
            })
        );
    }

    #[test]
    fn a_malformed_pair_is_skipped_and_the_rest_still_counts() {
        // No `=`, an empty key, a key that is not lower-case letters, a value with a
        // byte it may not have (a space inside, a `*`, a byte that is not ASCII).
        assert_eq!(
            set("junk:=x:state=done:K=1:k1=1:app=a b:app=a*b:app=caf\u{e9}"),
            Some(status(Done))
        );
        // A skipped pair does not take the place of an earlier one for the same key.
        assert_eq!(set("state=idle:state=wor king"), Some(status(Idle)));
        assert_eq!(
            set("state=idle:app=one:app=t w o").unwrap().app.as_deref(),
            Some("one")
        );
    }

    #[test]
    fn the_last_of_a_repeated_key_wins() {
        assert_eq!(set("state=idle:state=done"), Some(status(Done)));
        assert_eq!(parsed("state=idle:state=nonsense"), None);
        assert_eq!(addressed("id=a:state=idle:id=b"), Some("b".into()));
    }

    #[test]
    fn keys_from_later_revisions_are_ignored() {
        assert_eq!(
            set("state=done:future=1:pid=123:url=x/y"),
            Some(status(Done))
        );
    }

    #[test]
    fn ids_are_paths_of_short_names() {
        for id in ["a", "A.b_c+d-e", "build/test", "a/b/c/d/e/f/g/h", "0"] {
            assert_eq!(
                addressed(&format!("state=idle:id={id}")),
                Some(id.to_string()),
                "{id}"
            );
        }
        let longest = ["s".repeat(32).as_str(); 3].join("/");
        assert_eq!(
            addressed(&format!("state=idle:id={longest}")),
            Some(longest.clone())
        );
    }

    #[test]
    fn a_report_with_a_malformed_id_is_ignored() {
        // It must not fall back to the root record: that would let a malformed id
        // overwrite it. The same holds for an id skipped as a malformed pair.
        let too_long_a_name = "s".repeat(33);
        let too_long = ["s".repeat(31).as_str(); 5].join("/");
        for id in [
            "",
            "/",
            "/a",
            "a/",
            "a//b",
            "a,b",
            "a=b",
            "a b",
            "a*b",
            "caf\u{e9}",
            "a/b/c/d/e/f/g/h/i",
            too_long_a_name.as_str(),
            too_long.as_str(),
        ] {
            assert_eq!(parsed(&format!("state=working:id={id}")), None, "{id:?}");
            assert_eq!(parsed(&format!("state=clear:id={id}")), None, "{id:?}");
            assert_eq!(parsed(&format!("id={id}:state=working")), None, "{id:?}");
        }
        assert_eq!(parsed("id=fine:state=working:id=not fine"), None);
        assert_eq!(parsed("id=not fine:state=working:id=fine"), None);
    }

    #[test]
    fn what_a_blocked_program_waits_for() {
        for (kind, on) in [
            ("permission", BlockedOn::Permission),
            ("question", BlockedOn::Question),
            ("auth", BlockedOn::Auth),
        ] {
            assert_eq!(
                set(&format!("state=blocked:kind={kind}")),
                Some(status(Blocked(Some(on))))
            );
        }
        // A kind this revision does not know is as good as none.
        assert_eq!(
            set("state=blocked:kind=approval"),
            Some(status(Blocked(None)))
        );
        assert_eq!(set("state=blocked:kind="), Some(status(Blocked(None))));
        // It means something with `blocked` only.
        assert_eq!(set("state=working:kind=question"), Some(status(Working)));
    }

    #[test]
    fn progress_is_a_percentage_of_work_under_way() {
        let progress = |body: &str| set(body).unwrap().progress;
        assert_eq!(progress("state=working:progress=0"), Some(0));
        assert_eq!(progress("state=working:progress=100"), Some(100));
        assert_eq!(progress("state=blocked:progress=40"), Some(40));
        assert_eq!(progress("state=working:progress=007"), Some(7));
        for unusable in ["101", "256", "1000", "-1", "+5", "4.5", "half", "", "0100"] {
            assert_eq!(
                progress(&format!("state=working:progress={unusable}")),
                None,
                "{unusable:?}"
            );
        }
        for state in ["idle", "done", "error"] {
            assert_eq!(progress(&format!("state={state}:progress=50")), None);
        }
    }

    #[test]
    fn app_is_a_short_identifier() {
        let app = |body: &str| set(body).unwrap().app;
        assert_eq!(
            app("state=idle:app=claude-code"),
            Some("claude-code".into())
        );
        assert_eq!(
            app("state=idle:app=A.b_c+d-9"),
            Some("A.b_c+d-9".to_string())
        );
        assert_eq!(
            app(&format!("state=idle:app={}", "a".repeat(32)))
                .unwrap()
                .len(),
            32
        );
        // Characters a value may have but an app may not: it is as if it was not given.
        for unusable in ["", "a,b", "a/b", "a=b"] {
            assert_eq!(
                app(&format!("state=idle:app={unusable}")),
                None,
                "{unusable:?}"
            );
        }
    }

    #[test]
    fn title_and_message_are_base64_text() {
        let hello = base64(b"Hello");
        assert_eq!(hello, "SGVsbG8=");
        assert_eq!(
            set("state=blocked:title=SGVsbG8=:msg=d2FpdGluZyBmb3IgeW91"),
            Some(ProgramStatus {
                title: Some("Hello".into()),
                message: Some("waiting for you".into()),
                ..status(Blocked(None))
            })
        );
        // Padding is optional.
        assert_eq!(
            set("state=idle:title=SGVsbG8").unwrap().title.as_deref(),
            Some("Hello")
        );
        assert_eq!(
            set("state=idle:title=SGk").unwrap().title.as_deref(),
            Some("Hi")
        );
        assert_eq!(
            set("state=idle:title=SGk=").unwrap().title.as_deref(),
            Some("Hi")
        );
        let text = "Qué tal? 你好 🙂";
        assert_eq!(
            set(&format!("state=idle:msg={}", base64(text.as_bytes())))
                .unwrap()
                .message
                .as_deref(),
            Some(text)
        );
        // Nothing to show is the same as not given.
        assert_eq!(set("state=idle:title=:msg="), Some(status(Idle)));
    }

    #[test]
    fn a_report_whose_text_cannot_be_read_is_discarded_whole() {
        let encoded = |bytes: &[u8]| base64(bytes);
        for (what, value) in [
            ("one character too few to be base64", "SGVsb".to_string()),
            ("the other base64 alphabet", "SGk-_w".to_string()),
            ("padding in the middle", "SG=k".to_string()),
            ("too much padding", "SGk===".to_string()),
            ("padding that does not fill up", "SGVsbG8==".to_string()),
            ("a line break", encoded(b"a\nb")),
            ("an escape", encoded(b"a\x1b[31mb")),
            ("a tab", encoded(b"a\tb")),
            ("a delete", encoded(b"a\x7fb")),
            ("a C1 control", encoded("a\u{85}b".as_bytes())),
            ("a C1 string terminator", encoded("a\u{9c}b".as_bytes())),
            ("bytes that are not UTF-8", encoded(b"a\xffb")),
        ] {
            for key in ["title", "msg"] {
                assert_eq!(
                    parsed(&format!("state=done:{key}={value}")),
                    None,
                    "{key}: {what}"
                );
            }
        }
    }

    #[test]
    fn characters_that_change_text_direction_are_taken_out() {
        let spoofed = "safe\u{202e}txt.exe\u{2066}\u{200f}\u{feff}";
        assert_eq!(
            set(&format!("state=done:title={}", base64(spoofed.as_bytes())))
                .unwrap()
                .title
                .as_deref(),
            Some("safetxt.exe")
        );
        // Joiners that scripts and emoji need stay.
        let family = "👨\u{200d}👩\u{200d}👧 می\u{200c}خواهم";
        assert_eq!(
            set(&format!("state=done:msg={}", base64(family.as_bytes())))
                .unwrap()
                .message
                .as_deref(),
            Some(family)
        );
    }

    #[test]
    fn a_report_that_breaks_a_limit_is_discarded_whole() {
        let title = |length: usize| base64(&vec![b'a'; length]);
        // 192 bytes of title are 256 of base64; 2048 of message are 2732.
        assert_eq!(title(192).len(), 256);
        assert_eq!(base64(&vec![b'a'; 2048]).len(), 2732);
        assert_eq!(
            set(&format!("state=idle:title={}", title(192)))
                .unwrap()
                .title
                .unwrap()
                .len(),
            192
        );
        assert_eq!(parsed(&format!("state=idle:title={}", title(193))), None);
        assert_eq!(
            set(&format!("state=idle:msg={}", base64(&vec![b'a'; 2048])))
                .unwrap()
                .message
                .unwrap()
                .len(),
            2048
        );
        assert_eq!(
            parsed(&format!("state=idle:msg={}", base64(&vec![b'a'; 2049]))),
            None
        );
        // An app of 33 bytes, a key of 17.
        assert_eq!(parsed(&format!("state=idle:app={}", "a".repeat(33))), None);
        assert_eq!(
            set(&format!("state=idle:{}=1", "k".repeat(16))),
            Some(status(Idle))
        );
        assert_eq!(parsed(&format!("state=idle:{}=1", "k".repeat(17))), None);
        // The whole sequence may be 4096 bytes: 9 of them are not the body.
        let padded = |length: usize| format!("state=idle:x={}", "v".repeat(length - 13));
        assert_eq!(padded(4087).len(), 4087);
        assert_eq!(set(&padded(4087)), Some(status(Idle)));
        assert_eq!(parsed(&padded(4088)), None);
    }

    fn apply(records: &mut Records, body: &str) {
        records.apply(parsed(body).expect(body), 1);
    }

    fn shown(records: &Records) -> Option<ProgramState> {
        records.most_urgent().map(|status| status.state)
    }

    #[test]
    fn no_records_no_status() {
        let mut records = Records::default();
        assert_eq!(records.most_urgent(), None);
        records.apply(Message::Query, 1);
        assert_eq!(records.most_urgent(), None);
        assert_eq!(records.len(), 0);
    }

    #[test]
    fn the_most_urgent_record_is_the_status() {
        let mut records = Records::default();
        apply(&mut records, "state=idle");
        assert_eq!(shown(&records), Some(Idle));
        apply(&mut records, "state=working:id=a");
        assert_eq!(shown(&records), Some(Working));
        apply(&mut records, "state=done:id=b");
        assert_eq!(shown(&records), Some(Done));
        apply(&mut records, "state=error:id=c");
        assert_eq!(shown(&records), Some(Error));
        apply(&mut records, "state=blocked:kind=question:id=d");
        assert_eq!(shown(&records), Some(Blocked(Some(BlockedOn::Question))));
        // Less urgent reports after it change nothing.
        apply(&mut records, "state=working:id=e");
        apply(&mut records, "state=idle");
        assert_eq!(shown(&records), Some(Blocked(Some(BlockedOn::Question))));
        assert_eq!(records.len(), 6);
    }

    #[test]
    fn among_equally_urgent_records_the_latest_report_is_the_status() {
        let mut records = Records::default();
        apply(&mut records, "state=working:id=a:progress=10");
        apply(&mut records, "state=working:id=b:progress=20");
        assert_eq!(records.most_urgent().unwrap().progress, Some(20));
        apply(&mut records, "state=working:id=a:progress=30");
        assert_eq!(records.most_urgent().unwrap().progress, Some(30));
    }

    #[test]
    fn a_report_replaces_its_record_completely() {
        let mut records = Records::default();
        apply(
            &mut records,
            "state=working:app=agent:progress=10:title=SGk=:msg=SGk=",
        );
        apply(&mut records, "state=working");
        assert_eq!(records.most_urgent(), Some(status(Working)));
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn clear_removes_a_record_and_those_beneath_it() {
        let mut records = Records::default();
        for id in ["a", "a/b", "a/b/c", "ab", "b"] {
            apply(&mut records, &format!("state=working:id={id}"));
        }
        apply(&mut records, "state=done");
        apply(&mut records, "state=clear:id=a");
        assert_eq!(records.len(), 3);
        // `ab` is not beneath `a`.
        apply(&mut records, "state=clear:id=b");
        assert_eq!((records.len(), shown(&records)), (2, Some(Done)));
        apply(&mut records, "state=clear:id=ab");
        apply(&mut records, "state=clear:id=never/there");
        assert_eq!((records.len(), shown(&records)), (1, Some(Done)));
    }

    #[test]
    fn a_parent_does_not_have_to_exist_to_be_cleared() {
        let mut records = Records::default();
        apply(&mut records, "state=working:id=a/b");
        apply(&mut records, "state=clear:id=a");
        assert_eq!(records.len(), 0);
    }

    #[test]
    fn clear_without_an_id_removes_every_record() {
        let mut records = Records::default();
        for body in ["state=done", "state=working:id=a", "state=error:id=a/b"] {
            apply(&mut records, body);
        }
        apply(&mut records, "state=clear");
        assert_eq!((records.len(), records.most_urgent()), (0, None));
    }

    #[test]
    fn a_record_takes_its_app_from_the_nearest_ancestor_that_has_one() {
        let app = |records: &Records| records.most_urgent().unwrap().app;
        let mut records = Records::default();
        apply(&mut records, "state=idle:app=root-app");
        apply(&mut records, "state=blocked:id=a/b/c");
        assert_eq!(app(&records).as_deref(), Some("root-app"));
        apply(&mut records, "state=idle:id=a:app=a-app");
        assert_eq!(app(&records).as_deref(), Some("a-app"));
        apply(&mut records, "state=idle:id=a/b");
        assert_eq!(app(&records).as_deref(), Some("a-app"));
        apply(&mut records, "state=blocked:id=a/b/c:app=own");
        assert_eq!(app(&records).as_deref(), Some("own"));
        // A neighbour is not an ancestor.
        apply(&mut records, "state=clear");
        apply(&mut records, "state=idle:id=ab:app=neighbour");
        apply(&mut records, "state=blocked:id=a/b");
        assert_eq!(app(&records), None);
    }

    #[test]
    fn the_record_updated_longest_ago_makes_room_for_a_new_one() {
        let mut records = Records::default();
        for number in 0..MAX_RECORDS {
            apply(&mut records, &format!("state=idle:id=r{number}"));
        }
        assert_eq!(records.len(), MAX_RECORDS);
        // Updating one is not adding one, whichever it is.
        apply(&mut records, "state=done:id=r5");
        assert_eq!(records.len(), MAX_RECORDS);
        apply(&mut records, "state=done:id=r0");
        assert_eq!(records.len(), MAX_RECORDS);
        apply(&mut records, "state=blocked:id=new");
        assert_eq!(records.len(), MAX_RECORDS);
        // `r1` went, not the `r0` just updated: clearing `r1` removes nothing more.
        apply(&mut records, "state=clear:id=r1");
        assert_eq!(records.len(), MAX_RECORDS);
        apply(&mut records, "state=clear:id=r0");
        assert_eq!(records.len(), MAX_RECORDS - 1);
    }

    #[test]
    fn what_a_program_that_ended_was_doing_is_forgotten_but_not_what_it_finished() {
        let mut records = Records::default();
        for body in [
            "state=idle",
            "state=working:id=a",
            "state=blocked:id=b",
            "state=done:id=c",
            "state=error:id=d",
        ] {
            apply(&mut records, body);
        }
        assert!(records.has_running());
        records.forget_running();
        assert_eq!((records.len(), shown(&records)), (2, Some(Error)));
        assert!(!records.has_running());
        records.forget_running();
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn only_the_records_of_programs_that_left_the_foreground_are_forgotten() {
        let mut records = Records::default();
        records.apply(parsed("state=working:id=shell").unwrap(), 100);
        records.apply(parsed("state=blocked:id=agent").unwrap(), 200);
        records.apply(parsed("state=idle:id=agent/sub").unwrap(), 200);
        records.apply(parsed("state=done:id=agent/task").unwrap(), 200);
        // The agent's group is still in the foreground: its records stay, the others go.
        assert!(records.forget_running_except(200));
        assert_eq!((records.len(), shown(&records)), (3, Some(Blocked(None))));
        // Nothing has changed since: there is nothing to forget.
        assert!(!records.forget_running_except(200));
        assert_eq!(records.len(), 3);
        // The shell is back in the foreground: only what was finished is left.
        assert!(records.forget_running_except(100));
        assert_eq!((records.len(), shown(&records)), (1, Some(Done)));
        assert!(!records.forget_running_except(100));
    }

    #[test]
    fn a_report_belongs_to_whoever_sent_it_last() {
        let mut records = Records::default();
        records.apply(parsed("state=working").unwrap(), 100);
        records.apply(parsed("state=working").unwrap(), 200);
        records.forget_running_except(200);
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn a_reset_forgets_everything() {
        let mut records = Records::default();
        apply(&mut records, "state=done");
        apply(&mut records, "state=working:id=a");
        records.forget_all();
        assert_eq!((records.len(), records.most_urgent()), (0, None));
    }
}

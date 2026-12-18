//! Picks out of a program's output the few sequences the terminal engine ignores and
//! Termy needs: requests for attention, the tab title, the working directory, what a
//! program reports about its own state, and two questions the engine leaves unanswered.
//!
//! The tap reads the same bytes as the engine and has to agree with it on where a
//! sequence begins and ends, or it would report text the engine printed, or miss a
//! sequence the engine consumed. It follows `vte`'s parser for that and nothing else.
//!
//! It reads them first, and so is also where a window title is kept to a sensible
//! length: the engine holds a title at whatever length the program gave it, and up to
//! 4096 saved copies of it.

use std::borrow::Cow;

use memchr::memchr;

use super::status::{self, Message};

/// What the tap found in a program's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapEvent {
    /// OSC 9, OSC 777 `notify` or OSC 99: the program wants the user's attention. The
    /// message is `None` when there is none or it could not be read.
    Attention(Option<String>),
    /// OSC 1: a short title for the tab. Empty to take it back.
    TabTitle(String),
    /// OSC 7: the directory the shell is in.
    WorkingDirectory(String),
    /// OSC 7501: the program reports what it is doing, or asks whether the terminal
    /// keeps such reports.
    Status(Message),
    /// OSC 133 `A`: a shell is about to print its prompt, so no program is running.
    PromptStart,
    /// `CSI > q`: which terminal is this?
    VersionQuery,
    /// `CSI 16 t`: how many pixels is a character cell?
    CellSizeQuery,
    /// `ESC c`: the terminal is reset to its initial state.
    Reset,
    /// Not something the program asked for: the engine is not to be given the output
    /// from here up to this many bytes into the call. It is the rest of a window title
    /// longer than [`MAX_TITLE`].
    Withhold(usize),
}

/// Longer sequences than this are ignored. None of the tapped ones comes close.
const MAX_PAYLOAD: usize = 4096;

/// The most bytes of a window title (OSC 0 or 2) the engine is given; a few more when
/// the title would otherwise end inside a character.
pub const MAX_TITLE: usize = 1024;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Anything that only an ESC can interrupt: text, and every other kind of sequence.
    #[default]
    Ground,
    /// Just after an ESC.
    Escape,
    /// Inside an OSC, collecting its payload.
    Osc,
    /// Just after `ESC [`.
    Csi,
    /// In a CSI that is `>` and zeros so far: a `q` makes it the version query.
    CsiVersion,
    /// In a CSI that is zeros so far, the number 1, or the number 16: a `t` after
    /// the 16 makes it the cell size query.
    CsiZeros,
    CsiOne,
    CsiSixteen,
}

/// Scans output for the tapped sequences. Feed it everything the program writes, in
/// order; sequences may be split across calls at any byte.
#[derive(Debug, Default)]
pub struct OscTap {
    state: State,
    payload: Vec<u8>,
    /// The current OSC is longer than [`MAX_PAYLOAD`]: skip to its end.
    too_long: bool,
    /// The current OSC is a window title that has reached [`MAX_TITLE`]: the engine is
    /// given no more of it.
    withholding: bool,
}

impl OscTap {
    /// Scans `bytes`, appending what it finds to `out`, each with the number of
    /// `bytes` up to the end of its sequence: the engine has taken the sequence in
    /// once it was given that many. A [`TapEvent::Withhold`] comes with the number of
    /// `bytes` before the part to withhold.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<(usize, TapEvent)>) {
        let mut rest = bytes;
        while let Some((&byte, after)) = rest.split_first() {
            // Where the sequence ends, if this byte ends one.
            let end = bytes.len() - after.len();
            match self.state {
                State::Ground => match memchr(0x1b, rest) {
                    Some(escape) => {
                        rest = &rest[escape + 1..];
                        self.state = State::Escape;
                    }
                    None => return,
                },
                State::Escape => {
                    rest = after;
                    self.state = match byte {
                        b']' => State::Osc,
                        b'[' => State::Csi,
                        b'c' => {
                            out.push((end, TapEvent::Reset));
                            State::Ground
                        }
                        // The engine executes these controls, and skips DEL and
                        // everything above it, without leaving its escape state.
                        0x00..=0x17 | 0x19 | 0x1b..=0x1f | 0x7f..=0xff => State::Escape,
                        // CAN and SUB cancel the escape; any other byte belongs to a
                        // sequence that is not tapped.
                        _ => State::Ground,
                    };
                }
                State::Csi
                | State::CsiVersion
                | State::CsiZeros
                | State::CsiOne
                | State::CsiSixteen => {
                    rest = after;
                    self.state = match (self.state, byte) {
                        (_, 0x1b) => State::Escape,
                        // Executed or skipped by the engine; the sequence goes on.
                        (state, 0x00..=0x17 | 0x19 | 0x1c..=0x1f | 0x7f..=0xff) => state,
                        (State::Csi, b'>') | (State::CsiVersion, b'0') => State::CsiVersion,
                        (State::CsiVersion, b'q') => {
                            out.push((end, TapEvent::VersionQuery));
                            State::Ground
                        }
                        (State::Csi | State::CsiZeros, b'0') => State::CsiZeros,
                        (State::Csi | State::CsiZeros, b'1') => State::CsiOne,
                        (State::CsiOne, b'6') => State::CsiSixteen,
                        (State::CsiSixteen, b't') => {
                            out.push((end, TapEvent::CellSizeQuery));
                            State::Ground
                        }
                        // Cancelled, ended, or some other sequence: nothing in the
                        // rest of it can be mistaken for the start of a tapped one.
                        _ => State::Ground,
                    };
                }
                State::Osc => {
                    let start = bytes.len() - rest.len();
                    let end = rest
                        .iter()
                        .position(|byte| matches!(byte, 0x07 | 0x18 | 0x1a | 0x1b));
                    let body = end.unwrap_or(rest.len());
                    let given = self.collect(&rest[..body]);
                    if given < body {
                        out.push((start + given, TapEvent::Withhold(start + body)));
                    }
                    let Some(end) = end else { return };
                    if !self.too_long {
                        let at = start + end + 1;
                        out.extend(event(&self.payload).map(|event| (at, event)));
                    }
                    self.payload.clear();
                    self.too_long = false;
                    self.withholding = false;
                    // BEL, CAN and SUB end the OSC; so does an ESC, which then starts
                    // whatever comes next (usually the `\` of a string terminator).
                    self.state = match rest[end] {
                        0x1b => State::Escape,
                        _ => State::Ground,
                    };
                    rest = &rest[end + 1..];
                }
            }
        }
    }

    /// Bytes held of a sequence that has not ended yet. Never more than 4096.
    pub fn buffered(&self) -> usize {
        self.payload.len()
    }

    /// Adds to the payload, leaving out the control characters the engine leaves out.
    /// Returns how many of `bytes` the engine may be given: all of them, unless they
    /// belong to a window title that has reached its limit.
    fn collect(&mut self, bytes: &[u8]) -> usize {
        if self.withholding {
            return 0;
        }
        if self.too_long {
            return bytes.len();
        }
        for (index, &byte) in bytes.iter().enumerate() {
            if self.title_is_full(byte) {
                self.withholding = true;
                return index;
            }
            if byte < 0x20 {
                continue;
            }
            if self.payload.len() == MAX_PAYLOAD {
                self.payload.clear();
                self.too_long = true;
                break;
            }
            self.payload.push(byte);
        }
        bytes.len()
    }

    /// Whether the OSC being collected is a window title that may not grow by `next`:
    /// it has reached its limit, and `next` does not continue a character that began
    /// within the limit. A character has at most three such bytes.
    fn title_is_full(&self, next: u8) -> bool {
        // `0;` or `2;`, as the engine reads it.
        const NUMBER: usize = 2;
        let length = self.payload.len();
        length >= NUMBER + MAX_TITLE
            && matches!(&self.payload[..NUMBER], b"0;" | b"2;")
            && (!(0x80..0xc0).contains(&next) || length >= NUMBER + MAX_TITLE + 3)
    }
}

/// The event a complete OSC payload (`number;rest`) stands for, if it is a tapped one.
fn event(payload: &[u8]) -> Option<TapEvent> {
    let (number, rest) = split(payload);
    match number {
        b"1" => Some(TapEvent::TabTitle(text(rest?))),
        b"7" => working_directory(rest?).map(TapEvent::WorkingDirectory),
        b"9" => {
            let message = rest.unwrap_or_default();
            (!is_conemu_command(message)).then(|| attention(message))
        }
        b"99" => kitty_notification(rest.unwrap_or_default()),
        b"133" => (split(rest?).0 == b"A").then_some(TapEvent::PromptStart),
        b"7501" => status::parse(rest?).map(TapEvent::Status),
        b"777" => {
            let (command, parts) = split(rest?);
            (command == b"notify").then(|| {
                let (title, body) = split(parts.unwrap_or_default());
                match (title, body.unwrap_or_default()) {
                    (title, b"") => attention(title),
                    (b"", body) => attention(body),
                    (title, body) => attention(&[title, b": ", body].concat()),
                }
            })
        }
        _ => None,
    }
}

/// Splits at the first `;`. The second part is `None` when there is no `;`.
fn split(bytes: &[u8]) -> (&[u8], Option<&[u8]>) {
    match memchr(b';', bytes) {
        Some(at) => (&bytes[..at], Some(&bytes[at + 1..])),
        None => (bytes, None),
    }
}

fn attention(message: &[u8]) -> TapEvent {
    let message = text(message);
    TapEvent::Attention((!message.is_empty()).then_some(message))
}

/// The payload as text for a title or a message: never with control characters in it.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .filter(|character| !character.is_control())
        .collect()
}

/// ConEmu and Windows Terminal use `OSC 9 ; <number> ; ...` for other things (4 is the
/// progress bar, 9 the working directory). Their numbers run from 1 to 12.
fn is_conemu_command(message: &[u8]) -> bool {
    let (number, _) = split(message);
    matches!(number.len(), 1..=2)
        && number.iter().all(u8::is_ascii_digit)
        && (1..=12).contains(
            &number
                .iter()
                .fold(0, |sum, digit| sum * 10 + (digit - b'0')),
        )
}

/// OSC 99, kitty's notification protocol: `metadata ; payload`, where the metadata is a
/// `:`-separated list of `key=value`.
fn kitty_notification(rest: &[u8]) -> Option<TapEvent> {
    let (metadata, payload) = split(rest);
    let mut encoded = false;
    for (key, value) in metadata.split(|&byte| byte == b':').map(|pair| {
        let at = memchr(b'=', pair).unwrap_or(pair.len());
        (&pair[..at], pair.get(at + 1..).unwrap_or_default())
    }) {
        match (key, value) {
            // More of this notification follows; its last piece will do.
            (b"d", b"0") => return None,
            // Not text to show: a query, a close request, an icon, buttons...
            (b"p", kind) if kind != b"title" && kind != b"body" => return None,
            (b"e", b"1") => encoded = true,
            _ => {}
        }
    }
    Some(match encoded {
        true => TapEvent::Attention(None),
        false => attention(payload.unwrap_or_default()),
    })
}

/// The path of a `file://host/path` URL, with its percent-escapes resolved.
fn working_directory(url: &[u8]) -> Option<String> {
    let after_scheme = url.strip_prefix(b"file://")?;
    let path = &after_scheme[memchr(b'/', after_scheme)?..];
    Some(text(&percent_decoded(path)))
}

fn percent_decoded(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.contains(&b'%') {
        return Cow::Borrowed(bytes);
    }
    let hex = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&byte, after)) = rest.split_first() {
        match (byte, after) {
            (b'%', [high, low, ..]) if hex(*high).is_some() && hex(*low).is_some() => {
                decoded.push(hex(*high).unwrap_or(0) << 4 | hex(*low).unwrap_or(0));
                rest = &after[2..];
            }
            _ => {
                decoded.push(byte);
                rest = after;
            }
        }
    }
    Cow::Owned(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::status::{BlockedOn, ProgramState, ProgramStatus};

    fn feed_all(chunks: &[&[u8]]) -> Vec<TapEvent> {
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        for c in chunks {
            tap.feed(c, &mut out);
        }
        events(out)
    }

    /// What was found, without where.
    fn events(found: Vec<(usize, TapEvent)>) -> Vec<TapEvent> {
        found.into_iter().map(|(_, event)| event).collect()
    }

    fn report(id: &str, state: ProgramState) -> TapEvent {
        TapEvent::Status(Message::Report {
            id: id.into(),
            status: ProgramStatus {
                state,
                progress: None,
                app: None,
                title: None,
                message: None,
            },
        })
    }

    #[test]
    fn where_each_sequence_ended_is_reported() {
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        tap.feed(
            b"ab\x1b]1;t\x07cd\x1b]7501;?\x1b\\ef\x1b[>0qg\x1bc",
            &mut out,
        );
        assert_eq!(
            out,
            vec![
                // After the BEL that ends it.
                (8, TapEvent::TabTitle("t".into())),
                // After the ESC that ends it; the `\` of the terminator comes next.
                (19, TapEvent::Status(Message::Query)),
                (27, TapEvent::VersionQuery),
                (30, TapEvent::Reset),
            ]
        );
    }

    #[test]
    fn positions_count_from_the_start_of_the_call_a_sequence_ends_in() {
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        tap.feed(b"text\x1b]7501", &mut out);
        tap.feed(b";", &mut out);
        assert!(out.is_empty());
        tap.feed(b"?\x07x\x1b[", &mut out);
        tap.feed(b">", &mut out);
        tap.feed(b"q", &mut out);
        assert_eq!(
            out,
            vec![
                (2, TapEvent::Status(Message::Query)),
                (1, TapEvent::VersionQuery)
            ]
        );
    }

    #[test]
    fn program_status_reports_and_the_query() {
        assert_eq!(
            feed_all(&[b"\x1b]7501;state=working\x1b\\"]),
            vec![report("", ProgramState::Working)]
        );
        assert_eq!(
            feed_all(&[b"\x1b]7501;state=blocked:kind=permission:id=startup/trust\x07"]),
            vec![report(
                "startup/trust",
                ProgramState::Blocked(Some(BlockedOn::Permission))
            )]
        );
        assert_eq!(
            feed_all(&[
                b"\x1b]7501;state=clear:id=a\x1b\\",
                b"\x1b]7501;state=clear\x07"
            ]),
            vec![
                TapEvent::Status(Message::Clear { id: "a".into() }),
                TapEvent::Status(Message::Clear { id: String::new() })
            ]
        );
        assert_eq!(
            feed_all(&[b"\x1b]7501;?\x1b\\", b"\x1b]7501;?\x07"]),
            vec![
                TapEvent::Status(Message::Query),
                TapEvent::Status(Message::Query)
            ]
        );
        // Not reports, reports to ignore, and other numbers.
        assert!(
            feed_all(&[
                b"\x1b]7501\x07",
                b"\x1b]7501;\x07",
                b"\x1b]7501;state=paused\x07",
                b"\x1b]7501;id=a\x07",
                b"\x1b]75010;?\x07",
                b"\x1b]750;?\x07",
                b"\x1b]07501;?\x07",
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_program_status_split_at_every_byte() {
        let stream = b"\x1b]7501;state=done:id=build/test\x1b\\\x1b]7501;?\x07";
        let chunks: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(
            feed_all(&chunks),
            vec![
                report("build/test", ProgramState::Done),
                TapEvent::Status(Message::Query)
            ]
        );
    }

    #[test]
    fn the_question_which_terminal_this_is() {
        for query in [&b"\x1b[>q"[..], b"\x1b[>0q", b"\x1b[>000q"] {
            assert_eq!(
                feed_all(&[query]),
                vec![TapEvent::VersionQuery],
                "{query:?}"
            );
            let bytes: Vec<&[u8]> = query.chunks(1).collect();
            assert_eq!(feed_all(&bytes), vec![TapEvent::VersionQuery], "{query:?}");
        }
        // The engine executes controls inside a sequence and skips DEL and the bytes
        // above it, and carries on with the sequence.
        assert_eq!(
            feed_all(&[b"\x1b[\n>\r0\x7f\xc3\xa9q"]),
            vec![TapEvent::VersionQuery]
        );
        // An ESC inside starts over.
        assert_eq!(
            feed_all(&[b"\x1b[>\x1b[>0q", b"\x1b[>0\x1b]1;t\x07"]),
            vec![TapEvent::VersionQuery, TapEvent::TabTitle("t".into())]
        );
    }

    #[test]
    fn other_sequences_that_look_like_the_version_question() {
        for other in [
            &b"\x1b[q"[..],
            b"\x1b[0q",
            b"\x1b[>1q",
            b"\x1b[>10q",
            b"\x1b[>0;0q",
            b"\x1b[>0:0q",
            b"\x1b[>;q",
            b"\x1b[?0q",
            b"\x1b[=0q",
            b"\x1b[>0 q",
            b"\x1b[> q",
            b"\x1b[>0c",
            b"\x1b[>>0q",
            b"\x1b[0>q",
            b"\x1b[ >q",
            b"\x1b[>0?q",
            // CAN and SUB cancel the sequence: the rest is text.
            b"\x1b[>\x180q",
            b"\x1b[>0\x1aq",
            b">0q",
            b"\x1b>0q",
            b"\x1b]>0q\x07",
        ] {
            assert!(feed_all(&[other]).is_empty(), "{other:?}");
        }
        // What follows such a sequence is still seen.
        assert_eq!(
            feed_all(&[b"\x1b[>4;2m\x1b[>5u\x1b[>c\x1b[>0q"]),
            vec![TapEvent::VersionQuery]
        );
    }

    #[test]
    fn the_question_how_big_a_cell_is() {
        for query in [&b"\x1b[16t"[..], b"\x1b[016t", b"\x1b[00016t"] {
            assert_eq!(
                feed_all(&[query]),
                vec![TapEvent::CellSizeQuery],
                "{query:?}"
            );
            let bytes: Vec<&[u8]> = query.chunks(1).collect();
            assert_eq!(feed_all(&bytes), vec![TapEvent::CellSizeQuery], "{query:?}");
        }
        assert_eq!(
            feed_all(&[b"\x1b[\n1\x7f6\xc3\xa9t"]),
            vec![TapEvent::CellSizeQuery]
        );
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        tap.feed(b"ab\x1b[16tcd", &mut out);
        assert_eq!(out, vec![(7, TapEvent::CellSizeQuery)]);
    }

    #[test]
    fn other_sequences_that_look_like_the_cell_size_question() {
        for other in [
            &b"\x1b[14t"[..],
            b"\x1b[18t",
            b"\x1b[1t",
            b"\x1b[6t",
            b"\x1b[t",
            b"\x1b[160t",
            b"\x1b[116t",
            b"\x1b[106t",
            b"\x1b[16;0t",
            b"\x1b[16:0t",
            b"\x1b[1;6t",
            b"\x1b[16 t",
            b"\x1b[>16t",
            b"\x1b[?16t",
            b"\x1b[16m",
            b"\x1b[16\x18t",
            b"\x1b[1\x1a6t",
            b"\x1b[>016t",
            b"\x1b[0>q",
            b"16t",
            b"\x1b16t",
        ] {
            assert!(feed_all(&[other]).is_empty(), "{other:?}");
        }
        assert_eq!(
            feed_all(&[b"\x1b[1\x1b[16t", b"\x1b[1m\x1b[16t"]),
            vec![TapEvent::CellSizeQuery, TapEvent::CellSizeQuery]
        );
    }

    #[test]
    fn a_full_reset_is_reported() {
        assert_eq!(feed_all(&[b"\x1bc"]), vec![TapEvent::Reset]);
        assert_eq!(feed_all(&[b"\x1b", b"c"]), vec![TapEvent::Reset]);
        // Controls are executed without leaving the escape.
        assert_eq!(feed_all(&[b"\x1b\n\x7fc"]), vec![TapEvent::Reset]);
        assert_eq!(
            feed_all(&[b"\x1b]1;t\x1bc"]),
            vec![TapEvent::TabTitle("t".into()), TapEvent::Reset]
        );
        // A `c` that ends other sequences, or is text.
        assert!(
            feed_all(&[
                b"c",
                b"\x1b[c",
                b"\x1b[>c",
                b"\x1b(c",
                b"\x1b\x18c",
                b"\x1b[!p"
            ])
            .is_empty()
        );
    }

    #[test]
    fn the_start_of_a_shell_prompt_is_reported() {
        assert_eq!(feed_all(&[b"\x1b]133;A\x07"]), vec![TapEvent::PromptStart]);
        assert_eq!(
            feed_all(&[b"\x1b]133;A;cl=m;aid=12\x1b\\"]),
            vec![TapEvent::PromptStart]
        );
        // The other marks of the same family, and near misses.
        assert!(
            feed_all(&[
                b"\x1b]133;B\x07",
                b"\x1b]133;C\x07",
                b"\x1b]133;D;0\x07",
                b"\x1b]133\x07",
                b"\x1b]133;\x07",
                b"\x1b]133;AA\x07",
                b"\x1b]133;a\x07",
                b"\x1b]1330;A\x07",
            ])
            .is_empty()
        );
    }

    fn attn(s: &str) -> TapEvent {
        TapEvent::Attention(Some(s.to_string()))
    }

    #[test]
    fn osc9_message() {
        assert_eq!(
            feed_all(&[b"\x1b]9;Build done\x07"]),
            vec![attn("Build done")]
        );
    }

    #[test]
    fn osc9_conemu_subcommands_are_not_attention() {
        assert!(
            feed_all(&[
                b"\x1b]9;4;1;50\x07",
                b"\x1b]9;4;0\x1b\\",
                b"\x1b]9;9;/tmp\x07",
                b"\x1b]9;4\x07"
            ])
            .is_empty()
        );
        assert_eq!(
            feed_all(&[b"\x1b]9;3 tasks done\x07"]),
            vec![attn("3 tasks done")]
        );
    }

    #[test]
    fn osc9_conemu_numbers_end_at_twelve_and_two_digits() {
        assert!(feed_all(&[b"\x1b]9;12\x07", b"\x1b]9;1;x\x07", b"\x1b]9;05;x\x07"]).is_empty());
        assert_eq!(
            feed_all(&[
                b"\x1b]9;13\x07",
                b"\x1b]9;0;x\x07",
                b"\x1b]9;123\x07",
                b"\x1b]9;4abc\x07"
            ]),
            vec![attn("13"), attn("0;x"), attn("123"), attn("4abc")]
        );
    }

    #[test]
    fn osc777_notify() {
        assert_eq!(
            feed_all(&[b"\x1b]777;notify;Claude Code;Needs input\x1b\\"]),
            vec![attn("Claude Code: Needs input")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]777;notify;Only title\x07"]),
            vec![attn("Only title")]
        );
        assert!(feed_all(&[b"\x1b]777;precmd\x07"]).is_empty());
    }

    #[test]
    fn osc777_notify_with_missing_or_extra_parts() {
        assert_eq!(
            feed_all(&[b"\x1b]777;notify;;Body\x07"]),
            vec![attn("Body")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]777;notify;T;a;b\x07"]),
            vec![attn("T: a;b")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]777;notify\x07", b"\x1b]777;notify;;\x07"]),
            vec![TapEvent::Attention(None), TapEvent::Attention(None)]
        );
        assert!(feed_all(&[b"\x1b]777;notifyx;T;b\x07", b"\x1b]777\x07"]).is_empty());
    }

    #[test]
    fn osc99_kitty() {
        assert_eq!(feed_all(&[b"\x1b]99;;Hello\x1b\\"]), vec![attn("Hello")]);
        assert_eq!(
            feed_all(&[b"\x1b]99;i=1:d=1:p=body;Body\x1b\\"]),
            vec![attn("Body")]
        );
        assert!(feed_all(&[b"\x1b]99;i=1:d=0;Title part\x1b\\"]).is_empty());
        assert!(feed_all(&[b"\x1b]99;i=1:p=close;\x1b\\"]).is_empty());
        assert_eq!(
            feed_all(&[b"\x1b]99;i=1:e=1;SGVsbG8=\x1b\\"]),
            vec![TapEvent::Attention(None)]
        );
    }

    #[test]
    fn osc99_other_metadata() {
        assert_eq!(feed_all(&[b"\x1b]99;p=title;T\x1b\\"]), vec![attn("T")]);
        assert_eq!(
            feed_all(&[b"\x1b]99;i=7:a=focus;a;b\x1b\\"]),
            vec![attn("a;b")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]99;i=7:d=1;\x1b\\"]),
            vec![TapEvent::Attention(None)]
        );
        assert!(
            feed_all(&[
                b"\x1b]99;p=?;\x1b\\",
                b"\x1b]99;d=0:p=body;x\x1b\\",
                b"\x1b]99;p=icon;x\x1b\\"
            ])
            .is_empty()
        );
    }

    #[test]
    fn osc9_without_a_message_still_asks_for_attention() {
        assert_eq!(
            feed_all(&[b"\x1b]9;\x07", b"\x1b]9\x07"]),
            vec![TapEvent::Attention(None), TapEvent::Attention(None)]
        );
    }

    #[test]
    fn tab_title_and_working_directory() {
        assert_eq!(
            feed_all(&[b"\x1b]1;~/code\x07"]),
            vec![TapEvent::TabTitle("~/code".into())]
        );
        assert_eq!(
            feed_all(&[b"\x1b]7;file://host.local/Users/me/My%20Project\x07"]),
            vec![TapEvent::WorkingDirectory("/Users/me/My Project".into())]
        );
        assert!(feed_all(&[b"\x1b]7;notaurl\x07"]).is_empty());
    }

    #[test]
    fn tab_title_can_be_cleared_and_keeps_semicolons() {
        assert_eq!(
            feed_all(&[b"\x1b]1;\x07"]),
            vec![TapEvent::TabTitle(String::new())]
        );
        assert_eq!(
            feed_all(&[b"\x1b]1;a;b\x07"]),
            vec![TapEvent::TabTitle("a;b".into())]
        );
        assert!(feed_all(&[b"\x1b]1\x07"]).is_empty());
    }

    #[test]
    fn working_directory_urls() {
        let cwd = |path: &str| vec![TapEvent::WorkingDirectory(path.into())];
        assert_eq!(feed_all(&[b"\x1b]7;file:///tmp\x07"]), cwd("/tmp"));
        assert_eq!(
            feed_all(&[b"\x1b]7;file://h/caf%C3%A9/%E2%9C%93\x07"]),
            cwd("/caf\u{e9}/\u{2713}")
        );
        // A stray percent sign is kept as it is.
        assert_eq!(
            feed_all(&[b"\x1b]7;file://h/50%/a%zz/b%2\x07"]),
            cwd("/50%/a%zz/b%2")
        );
        assert_eq!(feed_all(&[b"\x1b]7;file://h/a%2Fb\x07"]), cwd("/a/b"));
        assert!(
            feed_all(&[
                b"\x1b]7;file://host\x07",
                b"\x1b]7;file:/tmp\x07",
                b"\x1b]7;/tmp\x07",
                b"\x1b]7;kitty-shell-cwd://h/tmp\x07",
                b"\x1b]7;\x07",
                b"\x1b]7\x07"
            ])
            .is_empty()
        );
    }

    #[test]
    fn split_across_reads_byte_by_byte() {
        let stream = b"abc\x1b]9;one\x07def\x1b]1;tab\x1b\\\x1b]777;notify;t;b\x1b\\";
        let chunks: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(
            feed_all(&chunks),
            vec![attn("one"), TapEvent::TabTitle("tab".into()), attn("t: b")]
        );
    }

    #[test]
    fn every_split_point_gives_the_same_events() {
        let stream =
            b"\x1b[1mhi\x1b]9;one\x07\x1b]7;file://h/a%20b\x1b\\x\x1b\x1b]99;p=body;two\x07";
        let whole = feed_all(&[stream]);
        assert_eq!(whole.len(), 3);
        for at in 0..=stream.len() {
            assert_eq!(
                feed_all(&[&stream[..at], &stream[at..]]),
                whole,
                "split at {at}"
            );
        }
    }

    #[test]
    fn other_sequences_are_ignored() {
        assert!(
            feed_all(&[
                b"\x1b]0;title\x07\x1b[31mred\x1b[0m\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\x1b]52;c;aGk=\x07\x1bPq\x1b\\"
            ])
            .is_empty()
        );
    }

    #[test]
    fn oversized_payload_is_dropped_and_tap_recovers() {
        let mut tap = OscTap::default();
        let mut out = Vec::new();
        tap.feed(b"\x1b]9;", &mut out);
        tap.feed(&vec![b'a'; 100_000], &mut out);
        assert!(tap.buffered() <= 4096);
        tap.feed(b"\x07\x1b]9;ok\x07", &mut out);
        assert_eq!(events(out), vec![attn("ok")]);
    }

    #[test]
    fn payload_limit_is_4096_bytes() {
        let osc9 = |text_len: usize| {
            let mut bytes = b"\x1b]9;".to_vec();
            bytes.extend(std::iter::repeat_n(b'a', text_len));
            bytes.push(0x07);
            bytes
        };
        assert_eq!(feed_all(&[&osc9(4094)]), vec![attn(&"a".repeat(4094))]);
        assert!(feed_all(&[&osc9(4095)]).is_empty());
    }

    #[test]
    fn buffered_counts_the_sequence_being_collected() {
        let mut tap = OscTap::default();
        let mut out = Vec::new();
        tap.feed(b"plain text\x1b", &mut out);
        assert_eq!(tap.buffered(), 0);
        tap.feed(b"]9;abc", &mut out);
        assert_eq!(tap.buffered(), 5);
        tap.feed(b"\x07", &mut out);
        assert_eq!((tap.buffered(), events(out)), (0, vec![attn("abc")]));
    }

    /// A window title as the program sends it: OSC `number`, ended by a BEL.
    fn title(number: &str, text: &[u8]) -> Vec<u8> {
        [b"\x1b]", number.as_bytes(), b";", text, b"\x07"].concat()
    }

    /// What the engine is given of `chunks`: everything the tap does not withhold.
    fn given(chunks: &[&[u8]]) -> Vec<u8> {
        let mut tap = OscTap::default();
        let mut given = Vec::new();
        for chunk in chunks {
            let mut out = Vec::new();
            tap.feed(chunk, &mut out);
            let mut from = 0;
            for (at, event) in out {
                if let TapEvent::Withhold(until) = event {
                    given.extend_from_slice(&chunk[from..at]);
                    from = until;
                }
            }
            given.extend_from_slice(&chunk[from..]);
        }
        given
    }

    #[test]
    fn the_engine_is_given_a_window_title_only_up_to_its_limit() {
        for number in ["0", "2"] {
            let stream = title(number, &[b'a'; 3000]);
            let (mut tap, mut out) = (OscTap::default(), Vec::new());
            tap.feed(&stream, &mut out);
            // `ESC ] 2 ;` and the bytes that stay; the BEL that ends the title stays too.
            assert_eq!(
                out,
                vec![(4 + MAX_TITLE, TapEvent::Withhold(stream.len() - 1))],
                "OSC {number}"
            );
        }
        // A title of exactly the limit is given whole, and so is any other sequence.
        assert!(feed_all(&[&title("2", &[b'a'; MAX_TITLE])]).is_empty());
        assert!(feed_all(&[&title("8", &[b'a'; 3000]), &title("52", &[b'a'; 9000])]).is_empty());
        assert!(feed_all(&[&title("20", &[b'a'; 3000]), &title("02", &[b'a'; 3000])]).is_empty());
    }

    #[test]
    fn a_long_window_title_is_withheld_across_calls_until_it_ends() {
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        tap.feed(b"\x1b]2;", &mut out);
        tap.feed(&[b'a'; 1000], &mut out);
        assert!(out.is_empty());
        // 24 more bytes make the limit.
        tap.feed(&[b'a'; 100], &mut out);
        assert_eq!(out, vec![(24, TapEvent::Withhold(100))]);
        out.clear();
        tap.feed(&[b'a'; 500], &mut out);
        assert_eq!(out, vec![(0, TapEvent::Withhold(500))]);
        out.clear();
        // Once it has begun, bytes that would continue a character are withheld too.
        tap.feed(&[0x80, 0x80, b'a'], &mut out);
        assert_eq!(out, vec![(0, TapEvent::Withhold(3))]);
        out.clear();
        // Up to the ESC that ends it. The next title is short and is left alone.
        tap.feed(b"aaa\x1b\\after\x1b]2;short\x07", &mut out);
        assert_eq!(out, vec![(0, TapEvent::Withhold(3))]);
        out.clear();
        // A title that ends with the very byte a call starts with: nothing to withhold.
        tap.feed(b"\x1b]2;", &mut out);
        tap.feed(&[b'a'; 2000], &mut out);
        out.clear();
        tap.feed(b"\x07text", &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn a_window_title_is_not_cut_inside_a_character() {
        // One byte short of the limit, then three-byte characters: the one that
        // straddles the limit stays whole.
        let mut text = vec![b'a'; MAX_TITLE - 1];
        text.extend("\u{4e2d}\u{4e2d}".as_bytes());
        let stream = title("2", &text);
        let mut out = Vec::new();
        OscTap::default().feed(&stream, &mut out);
        assert_eq!(
            out,
            vec![(4 + MAX_TITLE + 2, TapEvent::Withhold(stream.len() - 1))]
        );
        // Bytes that only ever continue a character do not put the cut off for ever.
        let stream = title("2", &[0x80; 3000]);
        let mut out = Vec::new();
        OscTap::default().feed(&stream, &mut out);
        assert_eq!(
            out,
            vec![(4 + MAX_TITLE + 3, TapEvent::Withhold(stream.len() - 1))]
        );
    }

    #[test]
    fn what_surrounds_a_long_window_title_reaches_the_engine_untouched() {
        let mut stream = b"before\x1b[1m".to_vec();
        stream.extend(title("2", &[b'a'; 1500]));
        stream.extend_from_slice(b"text\x1b]1;tab\x07\x1b]2;next\x07\x1b[16t");
        let mut expected = b"before\x1b[1m".to_vec();
        expected.extend(title("2", &[b'a'; MAX_TITLE]));
        expected.extend_from_slice(b"text\x1b]1;tab\x07\x1b]2;next\x07\x1b[16t");
        let whole = feed_all(&[&stream]);
        for at in 0..=stream.len() {
            let halves = [&stream[..at], &stream[at..]];
            assert_eq!(given(&halves), expected, "split at {at}");
            // The tapped sequences around it are found as ever.
            let found: Vec<TapEvent> = feed_all(&halves)
                .into_iter()
                .filter(|event| !matches!(event, TapEvent::Withhold(_)))
                .collect();
            assert_eq!(
                found,
                vec![TapEvent::TabTitle("tab".into()), TapEvent::CellSizeQuery],
                "split at {at}"
            );
        }
        assert_eq!(whole.len(), 3);
    }

    #[test]
    fn sequences_end_where_the_engine_ends_them() {
        // vte dispatches an OSC at BEL, at CAN/SUB, and at any ESC (not only ESC \).
        assert_eq!(
            feed_all(&[b"\x1b]9;abc\x18\x1b]9;ok\x07"]),
            vec![attn("abc"), attn("ok")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]9;abc\x1b[0m\x1b]9;ok\x07"]),
            vec![attn("abc"), attn("ok")]
        );
        assert_eq!(feed_all(&[b"\x1b]9;a\x01b\x07"]), vec![attn("ab")]);
    }

    #[test]
    fn sequences_start_where_the_engine_starts_them() {
        // After ESC the engine executes C0 controls and skips DEL and bytes above 0x7f
        // without leaving the escape state, so a `]` after them still starts an OSC.
        assert_eq!(feed_all(&[b"\x1b\n]9;x\x07"]), vec![attn("x")]);
        assert_eq!(feed_all(&[b"\x1b\x1b]9;x\x07"]), vec![attn("x")]);
        assert_eq!(feed_all(&[b"\x1b\x7f\xc3\xa9]9;x\x07"]), vec![attn("x")]);
        // An OSC inside a device control string ends that string and counts.
        assert_eq!(feed_all(&[b"\x1bPq\x1b]9;x\x07"]), vec![attn("x")]);
        // Here the `]` is something else: the end of another escape sequence, plain
        // text after a cancelled escape, data of a device control string.
        assert!(feed_all(&[b"\x1b(]9;x\x07", b"\x1b\x18]9;x\x07", b"\x1b\x1a]9;x\x07"]).is_empty());
        assert!(feed_all(&[b"\x1bP]9;x\x07", b"]9;x\x07", b"\x1b[]9;x\x07"]).is_empty());
    }

    /// What the engine's own parser makes of a stream: the tapped events of every OSC
    /// it dispatches.
    #[derive(Default)]
    struct Engine {
        events: Vec<TapEvent>,
        /// An OSC with more fields than the parser keeps was seen; it drops the rest.
        truncated: bool,
    }

    impl alacritty_terminal::vte::Perform for Engine {
        fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
            self.truncated |= params.len() >= 16;
            self.events.extend(event(&params.join(&b';')));
        }

        fn csi_dispatch(
            &mut self,
            params: &alacritty_terminal::vte::Params,
            intermediates: &[u8],
            ignore: bool,
            action: char,
        ) {
            let only = |number: u16| params.iter().eq([&[number][..]]) && !ignore;
            if action == 'q' && intermediates == b">" && only(0) {
                self.events.push(TapEvent::VersionQuery);
            }
            if action == 't' && intermediates.is_empty() && only(16) {
                self.events.push(TapEvent::CellSizeQuery);
            }
        }

        fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
            if byte == b'c' && intermediates.is_empty() {
                self.events.push(TapEvent::Reset);
            }
        }
    }

    #[test]
    fn agrees_with_the_engine_on_random_streams() {
        // Bytes that start, end and structure sequences, far more often than chance.
        const ALPHABET: &[u8] = b"\x1b\x1b\x1b\x1b]]]\x07\x07\x18\x1a\\;;;=:[[(P^_X\n\x00\x7f\xc3\xa9\x9d%00179nfile/otyp>>qqcc?A 1166tt";
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut compared, mut with_events) = (0, 0);
        const STARTS: [&[u8]; 15] = [
            b"\x1b]9;",
            b"\x1b]777;notify;",
            b"\x1b]99;",
            b"\x1b]1;",
            b"\x1b]7;file://h/",
            b"\x1b\\",
            b"d=0:p=body",
            b"\x1b]7501;",
            b"state=done",
            b"id=a/b",
            b"\x1b]133;",
            b"\x1b[>",
            b"\x1b[>0q",
            b"\x1b[1",
            b"\x1b[16t",
        ];
        for _ in 0..30_000 {
            let mut stream = Vec::new();
            for _ in 0..1 + random(24) {
                match random(6) {
                    0 => stream.extend_from_slice(STARTS[random(STARTS.len())]),
                    _ => stream.push(ALPHABET[random(ALPHABET.len())]),
                }
            }
            let cut = random(stream.len() + 1);
            let (mut tap, mut found) = (OscTap::default(), Vec::new());
            let mut parser = alacritty_terminal::vte::Parser::new();
            let mut engine = Engine::default();
            for chunk in [&stream[..cut], &stream[cut..]] {
                tap.feed(chunk, &mut found);
                parser.advance(&mut engine, chunk);
            }
            if engine.truncated {
                continue;
            }
            let found = events(found);
            assert_eq!(found, engine.events, "stream {stream:?} cut at {cut}");
            compared += 1;
            with_events += usize::from(!found.is_empty());
        }
        // The comparison must not be mostly of streams without any tapped sequence.
        assert!(
            compared > 29_000 && with_events > 1_000,
            "{compared} {with_events}"
        );
    }

    #[test]
    fn invalid_utf8_is_replaced_not_fatal() {
        assert_eq!(feed_all(&[b"\x1b]9;a\xffb\x07"]), vec![attn("a\u{fffd}b")]);
    }

    #[test]
    fn control_characters_do_not_reach_titles_or_messages() {
        // DEL and the C1 controls (here U+009B, a CSI in one character) pass the engine's
        // OSC parser as ordinary bytes.
        assert_eq!(
            feed_all(&["\x1b]1;a\x7fb\u{9b}c\x07".as_bytes()]),
            vec![TapEvent::TabTitle("abc".into())]
        );
        assert_eq!(
            feed_all(&["\x1b]9;a\u{85}b\x07".as_bytes()]),
            vec![attn("ab")]
        );
        assert_eq!(
            feed_all(&[b"\x1b]7;file://h/a%0Ab%1B%5Bc\x07"]),
            vec![TapEvent::WorkingDirectory("/ab[c".into())]
        );
    }

    #[test]
    fn megabyte_of_plain_text_is_cheap() {
        let t = std::time::Instant::now();
        assert!(feed_all(&[&vec![b'x'; 1 << 20]]).is_empty());
        assert!(t.elapsed() < std::time::Duration::from_millis(50));
    }
}

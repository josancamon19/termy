//! Picks out of a program's output the few OSC sequences the terminal engine ignores
//! and Termy needs: requests for attention, the tab title and the working directory.
//!
//! The tap reads the same bytes as the engine and has to agree with it on where an OSC
//! begins and ends, or it would report text the engine printed, or miss a sequence the
//! engine consumed. It follows `vte`'s parser for that and nothing else.

use std::borrow::Cow;

use memchr::memchr;

/// What a program asked for through one of the tapped sequences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TapEvent {
    /// OSC 9, OSC 777 `notify` or OSC 99: the program wants the user's attention. The
    /// message is `None` when there is none or it could not be read.
    Attention(Option<String>),
    /// OSC 1: a short title for the tab. Empty to take it back.
    TabTitle(String),
    /// OSC 7: the directory the shell is in.
    WorkingDirectory(String),
}

/// Longer sequences than this are ignored. None of the tapped ones comes close.
const MAX_PAYLOAD: usize = 4096;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Anything that only an ESC can interrupt: text, and every other kind of sequence.
    #[default]
    Ground,
    /// Just after an ESC.
    Escape,
    /// Inside an OSC, collecting its payload.
    Osc,
}

/// Scans output for the tapped sequences. Feed it everything the program writes, in
/// order; sequences may be split across calls at any byte.
#[derive(Debug, Default)]
pub struct OscTap {
    state: State,
    payload: Vec<u8>,
    /// The current OSC is longer than [`MAX_PAYLOAD`]: skip to its end.
    too_long: bool,
}

impl OscTap {
    /// Scans `bytes`, appending what it finds to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<TapEvent>) {
        let mut rest = bytes;
        while let Some((&byte, after)) = rest.split_first() {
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
                        // The engine executes these controls, and skips DEL and
                        // everything above it, without leaving its escape state.
                        0x00..=0x17 | 0x19 | 0x1b..=0x1f | 0x7f..=0xff => State::Escape,
                        // CAN and SUB cancel the escape; any other byte belongs to a
                        // sequence that is not an OSC.
                        _ => State::Ground,
                    };
                }
                State::Osc => {
                    let end = rest
                        .iter()
                        .position(|byte| matches!(byte, 0x07 | 0x18 | 0x1a | 0x1b));
                    self.collect(&rest[..end.unwrap_or(rest.len())]);
                    let Some(end) = end else { return };
                    if !self.too_long {
                        out.extend(event(&self.payload));
                    }
                    self.payload.clear();
                    self.too_long = false;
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
    fn collect(&mut self, bytes: &[u8]) {
        if self.too_long {
            return;
        }
        for &byte in bytes {
            if byte < 0x20 {
                continue;
            }
            if self.payload.len() == MAX_PAYLOAD {
                self.payload.clear();
                self.too_long = true;
                return;
            }
            self.payload.push(byte);
        }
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

    fn feed_all(chunks: &[&[u8]]) -> Vec<TapEvent> {
        let (mut tap, mut out) = (OscTap::default(), Vec::new());
        for c in chunks {
            tap.feed(c, &mut out);
        }
        out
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
        assert_eq!(out, vec![attn("ok")]);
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
        assert_eq!((tap.buffered(), out), (0, vec![attn("abc")]));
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
    }

    #[test]
    fn agrees_with_the_engine_on_random_streams() {
        // Bytes that start, end and structure sequences, far more often than chance.
        const ALPHABET: &[u8] = b"\x1b\x1b\x1b\x1b]]]\x07\x07\x18\x1a\\;;;=:[(P^_X\n\x00\x7f\xc3\xa9\x9d%0179nfile/otyp";
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut compared, mut with_events) = (0, 0);
        const STARTS: [&[u8]; 7] = [
            b"\x1b]9;",
            b"\x1b]777;notify;",
            b"\x1b]99;",
            b"\x1b]1;",
            b"\x1b]7;file://h/",
            b"\x1b\\",
            b"d=0:p=body",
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

//! Paste encoding and shell quoting of file paths.

/// Encodes pasted text for the program.
///
/// With bracketed paste the text is wrapped in `ESC [ 200 ~` .. `ESC [ 201 ~` and sent
/// as it is, except that ESC is removed so the text cannot end the paste early and run
/// what follows as typed input, and Ctrl+C (0x03) is removed because some shells abort
/// the paste when they see it. An empty bracketed paste is still sent: programs take it
/// as "the clipboard holds something that is not text".
///
/// Without bracketed paste the program cannot tell pasted text from typing, so line
/// breaks become carriage returns, which is what Enter sends.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.replace("\r\n", "\r").replace('\n', "\r").into_bytes();
    }
    let mut out = Vec::with_capacity(text.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend(text.bytes().filter(|&byte| byte != 0x1b && byte != 0x03));
    out.extend_from_slice(b"\x1b[201~");
    out
}

/// Quotes a file path so that a shell, or a program that accepts dropped files, reads it
/// back as one word. Uses backslashes like Terminal.app does; a path containing control
/// characters is wrapped in single quotes instead.
pub fn quote_path(path: &str) -> String {
    if path.is_empty() || path.chars().any(|c| c.is_ascii_control()) {
        return format!("'{}'", path.replace('\'', "'\\''"));
    }
    let mut quoted = String::with_capacity(path.len() + 8);
    for c in path.chars() {
        let plain = !c.is_ascii() || c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
        if !plain {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted
}

/// Quotes each path and joins them with spaces.
pub fn join_paths<S: AsRef<str>>(paths: &[S]) -> String {
    let quoted: Vec<String> = paths.iter().map(|path| quote_path(path.as_ref())).collect();
    quoted.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracketed_paste_wraps_text() {
        assert_eq!(encode_paste("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
    }

    #[test]
    fn plain_paste_turns_newlines_into_returns() {
        assert_eq!(encode_paste("a\r\nb\nc", false), b"a\rb\rc");
    }

    #[test]
    fn paste_cannot_break_out_of_brackets() {
        assert_eq!(
            encode_paste("x\x1b[201~rm -rf /\x03", true),
            b"\x1b[200~x[201~rm -rf /\x1b[201~"
        );
    }

    #[test]
    fn empty_paste() {
        assert_eq!(encode_paste("", true), b"\x1b[200~\x1b[201~"); // "image on clipboard" signal
        assert_eq!(encode_paste("", false), b"");
    }

    #[test]
    fn paths_are_backslash_quoted() {
        assert_eq!(quote_path("/a/b.png"), "/a/b.png");
        assert_eq!(
            quote_path("/Users/me/My File (1).png"),
            "/Users/me/My\\ File\\ \\(1\\).png"
        );
        assert_eq!(quote_path("/a/it's & co.png"), "/a/it\\'s\\ \\&\\ co.png");
        assert_eq!(quote_path("/a/ñandú.png"), "/a/ñandú.png");
        assert_eq!(quote_path("/a/b\nc"), "'/a/b\nc'");
        assert_eq!(join_paths(&["/a b", "/c"]), "/a\\ b /c");
    }

    // ---- beyond the plan's table ----

    #[test]
    fn bracketed_paste_keeps_everything_else_intact() {
        assert_eq!(
            encode_paste("ñ→\u{1b}é\ttab\r\n", true),
            "\x1b[200~ñ→é\ttab\r\n\x1b[201~".as_bytes()
        );
    }

    #[test]
    fn shell_metacharacters_in_paths_are_escaped() {
        assert_eq!(quote_path("~/a$b`c\"d"), "\\~/a\\$b\\`c\\\"d");
        assert_eq!(
            quote_path("a;b|c<d>e*f?g[h]{i}"),
            "a\\;b\\|c\\<d\\>e\\*f\\?g\\[h\\]\\{i\\}"
        );
        assert_eq!(quote_path("back\\slash#!"), "back\\\\slash\\#\\!");
        assert_eq!(quote_path("ok_@%+=:,./-"), "ok_@%+=:,./-");
    }

    #[test]
    fn paths_with_control_characters_use_single_quotes() {
        assert_eq!(quote_path("a\tb's"), "'a\tb'\\''s'");
        assert_eq!(quote_path(""), "''");
    }

    #[test]
    fn join_paths_handles_owned_strings_and_no_paths() {
        assert_eq!(
            join_paths(&[String::from("/x y"), String::from("/z")]),
            "/x\\ y /z"
        );
        assert_eq!(join_paths::<&str>(&[]), "");
    }
}

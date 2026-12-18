//! The pasteboard: the system's clipboard, and ones of our own for automation.

use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;

/// What every name of a pasteboard of our own begins with, so that none of them
/// can be one of the system's.
const OURS: &str = "termy.";

/// A place to copy to and paste from.
pub struct Pasteboard {
    board: Retained<NSPasteboard>,
    /// One of our own, to be freed when done with.
    ours: bool,
}

impl Pasteboard {
    /// The user's clipboard.
    pub fn general() -> Pasteboard {
        // SAFETY: the general pasteboard always exists.
        let board = unsafe { NSPasteboard::generalPasteboard() };
        Pasteboard { board, ours: false }
    }

    /// A pasteboard of our own, apart from the user's clipboard: the same one for
    /// the same name, in any process, until it is released. For automation and tests.
    pub fn named(name: &str) -> Pasteboard {
        let name = NSString::from_str(&format!("{OURS}{name}"));
        // SAFETY: makes the pasteboard of that name if there is none.
        let board = unsafe { NSPasteboard::pasteboardWithName(&name) };
        Pasteboard { board, ours: true }
    }

    /// The text on the pasteboard, if it holds text.
    pub fn text(&self) -> Option<String> {
        autoreleasepool(|_| {
            // SAFETY: asks for the string kind by the system's own name for it.
            let text = unsafe { self.board.stringForType(NSPasteboardTypeString) };
            text.map(|text| text.to_string())
        })
    }

    /// Replaces what is on the pasteboard with `text`. False when the system did
    /// not take it.
    pub fn set_text(&self, text: &str) -> bool {
        autoreleasepool(|_| {
            // SAFETY: clearing makes us the owner, as writing requires; then one
            // string is written under the system's name for strings.
            unsafe {
                self.board.clearContents();
                self.board
                    .setString_forType(&NSString::from_str(text), NSPasteboardTypeString)
            }
        })
    }

    /// Frees a pasteboard of our own for every process that uses it. Does nothing
    /// to the user's clipboard.
    pub fn release(self) {
        if self.ours {
            // SAFETY: `releaseGlobally` takes nothing and returns nothing; the
            // pasteboard is one that `named` made, never one of the system's.
            let _: () = unsafe { msg_send![&*self.board, releaseGlobally] };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A pasteboard no other test or program has, freed when the test ends.
    struct Scratch(Option<Pasteboard>);

    impl Scratch {
        fn new() -> Scratch {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            let name = format!(
                "termy-test-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            );
            Scratch(Some(Pasteboard::named(&name)))
        }

        fn board(&self) -> &Pasteboard {
            self.0.as_ref().unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Some(board) = self.0.take() {
                board.release();
            }
        }
    }

    #[test]
    fn a_pasteboard_of_our_own_holds_what_was_put_there() {
        let scratch = Scratch::new();
        let board = scratch.board();
        assert_eq!(board.text(), None, "nothing was put there yet");
        assert!(board.set_text("first"));
        assert_eq!(board.text().as_deref(), Some("first"));
        assert!(board.set_text("second"));
        assert_eq!(board.text().as_deref(), Some("second"));

        // Text of every kind comes back as it went in.
        let megabyte = "0123456789abcdef".repeat(65_536);
        for text in [
            "two\nlines\r\nand a tab\t",
            "\u{1b}[31mnot a color here\u{1b}[0m \u{1b}[201~",
            "caf\u{e9} \u{4e2d}\u{6587} \u{1f600} e\u{301}",
            "a\0b",
            megabyte.as_str(),
        ] {
            assert!(board.set_text(text));
            assert!(
                board.text().as_deref() == Some(text),
                "{:?}",
                &text[..text.len().min(40)]
            );
        }

        // Nothing at all is something too: text of no length.
        assert!(board.set_text(""));
        assert_eq!(board.text().as_deref(), Some(""));
    }

    #[test]
    fn two_named_pasteboards_are_apart() {
        let (one, other) = (Scratch::new(), Scratch::new());
        // Neither can be one of the system's, whatever name was asked for.
        for scratch in [&one, &other] {
            // SAFETY: reads the name of a live pasteboard.
            let name = unsafe { scratch.board().board.name() }.to_string();
            assert!(name.starts_with("termy.termy-test-"), "{name}");
        }
        assert!(one.board().set_text("one"));
        assert_eq!(other.board().text(), None);
        assert!(other.board().set_text("other"));
        assert_eq!(one.board().text().as_deref(), Some("one"));
        assert_eq!(other.board().text().as_deref(), Some("other"));
    }

    #[test]
    fn a_pasteboard_is_found_again_by_its_name_until_it_is_released() {
        let name = format!("termy-test-{}-again", std::process::id());
        let first = Pasteboard::named(&name);
        assert!(first.set_text("kept"));
        let again = Pasteboard::named(&name);
        assert_eq!(again.text().as_deref(), Some("kept"));
        again.release();
        assert_eq!(Pasteboard::named(&name).text(), None);
        first.release();
        Pasteboard::named(&name).release();
    }
}

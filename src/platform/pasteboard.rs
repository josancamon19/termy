//! The pasteboard: the system's clipboard, and ones of our own for automation.

use std::path::PathBuf;

use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG, NSPasteboardTypeString,
    NSPasteboardTypeTIFF, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString, NSURL};

/// What every name of a pasteboard of our own begins with, so that none of them
/// can be one of the system's.
const OURS: &str = "termy.";

/// What a paste would take from a pasteboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clip {
    /// Files, as Finder copies them: their paths, in order.
    Files(Vec<PathBuf>),
    Text(String),
    /// A picture and nothing a terminal can paste.
    Image,
    Empty,
}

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

    /// What a paste takes: the files there, even with text beside them (Finder puts
    /// their names there too); else the text; else whether a picture is there.
    pub fn contents(&self) -> Clip {
        let files = self.files();
        if !files.is_empty() {
            return Clip::Files(files);
        }
        if let Some(text) = self.text() {
            return Clip::Text(text);
        }
        if self.has_image() {
            return Clip::Image;
        }
        Clip::Empty
    }

    /// Replaces what is on the pasteboard with these files. False when the system did
    /// not take them.
    pub fn set_files(&self, paths: &[PathBuf]) -> bool {
        autoreleasepool(|_| {
            let urls: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = paths
                .iter()
                .map(|path| {
                    let path = NSString::from_str(&path.to_string_lossy());
                    // SAFETY: makes the address of a file from its path.
                    let url = unsafe { NSURL::fileURLWithPath(&path) };
                    ProtocolObject::from_retained(url)
                })
                .collect();
            let urls = NSArray::from_vec(urls);
            // SAFETY: clearing makes us the owner, as writing requires; addresses of
            // files are things a pasteboard holds.
            unsafe {
                self.board.clearContents();
                self.board.writeObjects(&urls)
            }
        })
    }

    /// Replaces what is on the pasteboard with a picture in PNG. False when the
    /// system did not take it.
    pub fn set_png(&self, png: &[u8]) -> bool {
        autoreleasepool(|_| {
            let data = NSData::with_bytes(png);
            // SAFETY: clearing makes us the owner, as writing requires; then bytes are
            // written under the system's name for PNG.
            unsafe {
                self.board.clearContents();
                self.board.setData_forType(Some(&data), NSPasteboardTypePNG)
            }
        })
    }

    /// The paths of the files on the pasteboard: one for each item that holds the
    /// address of a file.
    fn files(&self) -> Vec<PathBuf> {
        autoreleasepool(|_| {
            // SAFETY: reads what is on a pasteboard: its items, the address of a file
            // each may hold under the system's name for those, and the path of such
            // an address (one that names a file by its id gives its path).
            unsafe {
                let Some(items) = self.board.pasteboardItems() else {
                    return Vec::new();
                };
                items
                    .iter()
                    .filter_map(|item| item.stringForType(NSPasteboardTypeFileURL))
                    .filter_map(|address| NSURL::URLWithString(&address))
                    .filter_map(|url| url.filePathURL())
                    .filter_map(|url| url.path())
                    .map(|path| PathBuf::from(path.to_string()))
                    .collect()
            }
        })
    }

    /// Whether a picture is on the pasteboard, as PNG or TIFF.
    fn has_image(&self) -> bool {
        autoreleasepool(|_| {
            // SAFETY: asks what kinds a pasteboard holds, and compares them with the
            // system's names for the two kinds of picture.
            unsafe {
                let Some(kinds) = self.board.types() else {
                    return false;
                };
                kinds
                    .iter()
                    .any(|kind| *kind == *NSPasteboardTypePNG || *kind == *NSPasteboardTypeTIFF)
            }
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

/// What one item on a pasteboard holds: each kind it has, with its bytes.
#[cfg(feature = "automation")]
pub type Item = Vec<(String, Vec<u8>)>;

/// For tests that must borrow the user's clipboard and give it back as it was.
#[cfg(feature = "automation")]
impl Pasteboard {
    /// Every item on the pasteboard, with every kind each holds and its bytes, to be
    /// put back with [`Pasteboard::put_items`].
    pub fn items(&self) -> Vec<Item> {
        autoreleasepool(|_| {
            // SAFETY: reads a pasteboard's items, the kinds each holds and the bytes
            // of each kind; a kind whose bytes cannot be had is left out.
            unsafe {
                let Some(items) = self.board.pasteboardItems() else {
                    return Vec::new();
                };
                items
                    .iter()
                    .map(|item| {
                        item.types()
                            .iter()
                            .filter_map(|kind| {
                                let data = item.dataForType(&kind)?;
                                Some((kind.to_string(), data.bytes().to_vec()))
                            })
                            .collect()
                    })
                    .collect()
            }
        })
    }

    /// Replaces what is on the pasteboard with these items, each with its kinds and
    /// bytes. False when the system did not take them.
    pub fn put_items(&self, items: &[Item]) -> bool {
        use objc2_app_kit::NSPasteboardItem;
        autoreleasepool(|_| {
            // SAFETY: clearing makes us the owner, as writing requires; each item is
            // made new, given bytes under the names of their kinds, and written.
            unsafe {
                self.board.clearContents();
                if items.is_empty() {
                    return true;
                }
                let made: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
                    .iter()
                    .map(|item| {
                        let made = NSPasteboardItem::new();
                        for (kind, bytes) in item {
                            made.setData_forType(
                                &NSData::with_bytes(bytes),
                                &NSString::from_str(kind),
                            );
                        }
                        ProtocolObject::from_retained(made)
                    })
                    .collect();
                self.board.writeObjects(&NSArray::from_vec(made))
            }
        })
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

    #[cfg(feature = "automation")]
    #[test]
    fn what_was_on_a_pasteboard_can_be_put_back() {
        let scratch = Scratch::new();
        let board = scratch.board();
        assert_eq!(board.items(), Vec::<Item>::new(), "nothing there yet");
        // Two items, one with two kinds: as Finder puts a file and its name.
        let first = vec![
            ("public.utf8-plain-text".to_owned(), b"a name".to_vec()),
            ("com.example.termy-test".to_owned(), vec![0, 1, 2, 255]),
        ];
        let second = vec![("public.png".to_owned(), b"\x89PNG not really".to_vec())];
        let items = vec![first, second];
        assert!(board.put_items(&items));
        let mut saved = board.items();
        for item in &mut saved {
            item.sort();
        }
        let mut wanted = items.clone();
        for item in &mut wanted {
            item.sort();
        }
        assert_eq!(saved, wanted);
        // Something else, then what was saved, put back.
        assert!(board.set_text("something else"));
        assert!(board.put_items(&saved));
        assert_eq!(board.text().as_deref(), Some("a name"));
        let mut again = board.items();
        for item in &mut again {
            item.sort();
        }
        assert_eq!(again, wanted);
        // Nothing saved: an empty pasteboard again.
        assert!(board.put_items(&[]));
        assert_eq!(board.items(), Vec::<Item>::new());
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
    fn files_on_the_pasteboard_win_over_their_names() {
        let scratch = Scratch::new();
        let board = scratch.board();
        assert_eq!(board.contents(), Clip::Empty);
        let files = vec![PathBuf::from("/tmp/a b.txt"), PathBuf::from("/tmp/c")];
        assert!(board.set_files(&files));
        assert_eq!(board.contents(), Clip::Files(files.clone()));
        // Finder puts the names there as text too.
        // SAFETY: writes a string beside what is there, under the system's name for
        // strings.
        let added = unsafe {
            board
                .board
                .setString_forType(&NSString::from_str("a b.txt\nc"), NSPasteboardTypeString)
        };
        assert!(added);
        assert_eq!(board.contents(), Clip::Files(files));
        assert!(board.set_text("words"));
        assert_eq!(board.contents(), Clip::Text("words".into()));
        let png = std::env::temp_dir().join(format!("termy-test-{}-clip.png", std::process::id()));
        let image = crate::render::Image {
            width: 1,
            height: 1,
            bgra: vec![10, 20, 30, 255],
        };
        crate::render::write_png(&image, &png).unwrap();
        let bytes = std::fs::read(&png).unwrap();
        let _ = std::fs::remove_file(&png);
        assert!(board.set_png(&bytes));
        assert_eq!(board.contents(), Clip::Image);
        assert_eq!(board.text(), None);
        // SAFETY: clears a pasteboard of our own.
        unsafe { board.board.clearContents() };
        assert_eq!(board.contents(), Clip::Empty);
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

//! A session's reports, folded into what its owner still has to hear.
//!
//! A session reports from its own threads, and a program that prints fast reports
//! fast. The owner has one thread and other things to do. A mailbox stands between
//! them: it keeps the latest of each kind of news and wakes the owner once, however
//! much comes in before the owner looks.

use std::mem;
use std::sync::Mutex;

use super::{EventSink, ProgramStatus, SessionEvent, lock};

/// The largest text a program may ask to have put on the clipboard.
const MAX_CLIPBOARD: usize = 1 << 20;

/// What a session reported since its mail was last taken.
#[derive(Debug, Default, PartialEq)]
pub struct Mail {
    /// The screen changed.
    pub redraw: bool,
    /// The window title the program set last; `Some(None)` for "back to the default".
    pub title: Option<Option<String>>,
    /// The tab title set last; empty when the program took it back.
    pub tab_title: Option<String>,
    pub working_directory: Option<String>,
    pub bell: bool,
    /// The program asked for attention, with the message of the last time.
    pub attention: Option<Option<String>>,
    /// The text the program asked last to have on the clipboard.
    pub clipboard: Option<String>,
    /// The selected text that was asked for last.
    pub copied: Option<String>,
    pub blinking_changed: bool,
    /// What the programs say they are doing, as of the last change.
    pub status: Option<Option<ProgramStatus>>,
    /// The program exited with this code.
    pub exited: Option<i32>,
}

impl Mail {
    /// Takes an event in. False when it was nothing to tell the owner about.
    fn fold(&mut self, event: SessionEvent) -> bool {
        match event {
            SessionEvent::Wake => self.redraw = true,
            SessionEvent::Title(title) => self.title = Some(title),
            SessionEvent::TabTitle(title) => self.tab_title = Some(title),
            SessionEvent::WorkingDirectory(directory) => self.working_directory = Some(directory),
            SessionEvent::Bell => self.bell = true,
            SessionEvent::Attention(message) => self.attention = Some(message),
            // What a program prints is not to be trusted with any amount of memory.
            SessionEvent::ClipboardStore(text) if text.len() > MAX_CLIPBOARD => return false,
            SessionEvent::ClipboardStore(text) => self.clipboard = Some(text),
            SessionEvent::Copied(text) => self.copied = Some(text),
            SessionEvent::CursorBlinkingChange => self.blinking_changed = true,
            SessionEvent::Status(status) => self.status = Some(status),
            // The first word on how it ended is the one that counts.
            SessionEvent::Exited(code) => {
                self.exited.get_or_insert(code);
            }
        }
        true
    }
}

/// Where a session's reports wait for its owner: an [`EventSink`] that calls `wake`
/// when there is news, and gives the news out with [`Mailbox::take`].
pub struct Mailbox {
    inner: Mutex<Inner>,
    wake: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Inner {
    mail: Mail,
    /// The owner was woken for this mail and has not taken it yet.
    woken: bool,
    deferred: bool,
    /// Startup tracing needs the first redraw even if a resize already
    /// scheduled a frame before the program wrote anything.
    redraw_delivered: bool,
    /// Session redraws, including those covered by a scheduled frame.
    redraws: u64,
}

impl Mailbox {
    /// A frame already scheduled by the UI will read the latest screen.
    /// No need to wake the event loop on every read until then. The UI
    /// re-arms this *before* trying the engine so no update can be lost.
    /// Return the redraw count at that boundary for key timing.
    pub fn defer_redraw(&self, pending: bool) -> u64 {
        let mut inner = lock(&self.inner);
        inner.deferred = pending;
        inner.redraws
    }

    /// Sample the count at a key press without changing wakeup scheduling.
    pub fn redraws(&self) -> u64 {
        lock(&self.inner).redraws
    }

    /// Deliver a completed lookup even if the tab is covered.
    pub fn lookup_ready(&self) {
        self.post(SessionEvent::Wake, false);
    }

    /// `wake` tells the owner to come and take its mail. It is called from the
    /// session's threads, once for all that comes in until the mail is taken; it
    /// must return at once.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Mailbox {
        Mailbox {
            inner: Mutex::default(),
            wake: Box::new(wake),
        }
    }

    /// What came since the mail was last taken.
    pub fn take(&self) -> Mail {
        let mut inner = lock(&self.inner);
        inner.woken = false;
        inner.redraw_delivered |= inner.mail.redraw;
        mem::take(&mut inner.mail)
    }

    fn post(&self, event: SessionEvent, from_session: bool) {
        let mut inner = lock(&self.inner);
        if from_session && matches!(event, SessionEvent::Wake) {
            inner.redraws = inner.redraws.wrapping_add(1);
            if inner.deferred && inner.redraw_delivered {
                return;
            }
        }
        if !inner.mail.fold(event) || mem::replace(&mut inner.woken, true) {
            return;
        }
        // Not under the lock: the owner may take its mail from inside the wake.
        drop(inner);
        (self.wake)();
    }
}

impl EventSink for Mailbox {
    fn send(&self, event: SessionEvent) {
        self.post(event, true);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use super::*;
    use crate::session::{EventSink, ProgramState, ProgramStatus, SessionEvent};

    /// A mailbox and the count of its wakes.
    fn counted() -> (Arc<Mailbox>, Arc<AtomicUsize>) {
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        let mailbox = Mailbox::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        (Arc::new(mailbox), wakes)
    }

    #[test]
    fn first_output_is_reported_even_when_a_window_frame_is_pending() {
        let (mailbox, wakes) = counted();
        // A resize can schedule a frame before the program writes anything.
        mailbox.defer_redraw(true);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(mailbox.take().redraw);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        mailbox.defer_redraw(false);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn tracing_counts_deferred_session_redraws_without_extra_wakes() {
        let (mailbox, wakes) = counted();
        mailbox.send(SessionEvent::Wake);
        assert!(mailbox.take().redraw);
        mailbox.defer_redraw(true);
        mailbox.send(SessionEvent::Wake);
        let before = mailbox.redraws();
        mailbox.send(SessionEvent::Wake);
        assert_eq!(mailbox.defer_redraw(false), before + 1);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        mailbox.lookup_ready();
        assert_eq!(mailbox.redraws(), before + 1);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn lookup_repaints_links_even_when_pty_redraws_are_deferred() {
        let (mailbox, wakes) = counted();
        mailbox.defer_redraw(true);
        mailbox.lookup_ready();
        mailbox.lookup_ready();
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(mailbox.take().redraw);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_scheduled_frame_covers_floods_but_not_attention_or_exit() {
        let (mailbox, wakes) = counted();
        mailbox.send(SessionEvent::Wake);
        assert!(mailbox.take().redraw);
        mailbox.defer_redraw(true);
        for _ in 0..10_000 {
            mailbox.send(SessionEvent::Wake);
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        mailbox.send(SessionEvent::Bell);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert!(mailbox.take().bell);
        mailbox.send(SessionEvent::Wake);
        mailbox.send(SessionEvent::Exited(42));
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
        assert_eq!(mailbox.take().exited, Some(42));
        mailbox.defer_redraw(false);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 4);
        assert!(mailbox.take().redraw);
    }

    #[test]
    fn a_flood_wakes_once() {
        let (mailbox, wakes) = counted();
        let senders: Vec<_> = (0..4)
            .map(|_| {
                let mailbox = Arc::clone(&mailbox);
                std::thread::spawn(move || {
                    for _ in 0..25_000 {
                        mailbox.send(SessionEvent::Wake);
                    }
                })
            })
            .collect();
        for sender in senders {
            sender.join().unwrap();
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            mailbox.take(),
            Mail {
                redraw: true,
                ..Mail::default()
            }
        );
        // Taken: the next event wakes again, once.
        mailbox.send(SessionEvent::Bell);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        // Taking nothing does not arm a wake for nothing.
        let mail = mailbox.take();
        assert!(mail.bell && mail.redraw);
        assert_eq!(mailbox.take(), Mail::default());
        assert_eq!(mailbox.take(), Mail::default());
        mailbox.send(SessionEvent::Wake);
        assert_eq!(wakes.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn the_latest_of_each_kind_is_kept() {
        let (mailbox, wakes) = counted();
        let status = |title: &str| ProgramStatus {
            state: ProgramState::Working,
            progress: None,
            app: None,
            title: Some(title.into()),
            message: None,
        };
        for round in ["first", "second"] {
            mailbox.send(SessionEvent::Wake);
            mailbox.send(SessionEvent::Title(Some(format!("title {round}"))));
            mailbox.send(SessionEvent::TabTitle(format!("tab {round}")));
            mailbox.send(SessionEvent::WorkingDirectory(format!("/tmp/{round}")));
            mailbox.send(SessionEvent::Bell);
            mailbox.send(SessionEvent::Attention(Some(format!("look {round}"))));
            mailbox.send(SessionEvent::ClipboardStore(format!("clip {round}")));
            mailbox.send(SessionEvent::Copied(format!("copied {round}")));
            mailbox.send(SessionEvent::CursorBlinkingChange);
            mailbox.send(SessionEvent::Status(Some(status(round))));
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            mailbox.take(),
            Mail {
                redraw: true,
                title: Some(Some("title second".into())),
                tab_title: Some("tab second".into()),
                working_directory: Some("/tmp/second".into()),
                bell: true,
                attention: Some(Some("look second".into())),
                clipboard: Some("clip second".into()),
                copied: Some("copied second".into()),
                blinking_changed: true,
                status: Some(Some(status("second"))),
                exited: None,
            }
        );
        assert_eq!(mailbox.take(), Mail::default());

        // "Back to the default" and "nothing reported any more" are news too.
        mailbox.send(SessionEvent::Title(Some("x".into())));
        mailbox.send(SessionEvent::Title(None));
        mailbox.send(SessionEvent::Attention(None));
        mailbox.send(SessionEvent::Status(None));
        mailbox.send(SessionEvent::TabTitle(String::new()));
        let mail = mailbox.take();
        assert_eq!(mail.title, Some(None));
        assert_eq!(mail.attention, Some(None));
        assert_eq!(mail.status, Some(None));
        assert_eq!(mail.tab_title, Some(String::new()));
        assert!(!mail.redraw && !mail.bell);
    }

    #[test]
    fn a_clipboard_request_that_is_too_large_is_dropped() {
        let (mailbox, wakes) = counted();
        mailbox.send(SessionEvent::ClipboardStore("small".into()));
        mailbox.send(SessionEvent::ClipboardStore("x".repeat(MAX_CLIPBOARD + 1)));
        assert_eq!(mailbox.take().clipboard.as_deref(), Some("small"));
        // By itself it is no news at all, and nothing to wake anybody for; at the
        // limit it is taken.
        mailbox.send(SessionEvent::ClipboardStore("x".repeat(MAX_CLIPBOARD + 1)));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(mailbox.take(), Mail::default());
        mailbox.send(SessionEvent::ClipboardStore("x".repeat(MAX_CLIPBOARD)));
        assert_eq!(
            mailbox.take().clipboard.map(|text| text.len()),
            Some(MAX_CLIPBOARD)
        );
        assert_eq!(MAX_CLIPBOARD, 1 << 20);
    }

    #[test]
    fn mail_after_the_end_is_harmless() {
        let (mailbox, wakes) = counted();
        mailbox.send(SessionEvent::Exited(3));
        mailbox.send(SessionEvent::Wake);
        mailbox.send(SessionEvent::Exited(9));
        let mail = mailbox.take();
        assert_eq!(mail.exited, Some(3), "the first word on how it ended");
        assert!(mail.redraw);

        // Nobody takes any more: what keeps coming replaces what is there.
        for n in 0..10_000 {
            mailbox.send(SessionEvent::Title(Some(format!("{n:01024}"))));
            mailbox.send(SessionEvent::ClipboardStore(format!("{n:01024}")));
            mailbox.send(SessionEvent::Bell);
        }
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        let mail = mailbox.take();
        assert_eq!(mail.title, Some(Some(format!("{:01024}", 9_999))));
        assert_eq!(mail.clipboard, Some(format!("{:01024}", 9_999)));
        assert_eq!(mail.exited, None);
    }

    #[test]
    fn the_wake_may_take_from_the_mailbox() {
        let slot: Arc<OnceLock<Arc<Mailbox>>> = Arc::default();
        let taken = Arc::new(AtomicUsize::new(0));
        let (inner, count) = (Arc::clone(&slot), Arc::clone(&taken));
        let mailbox = Arc::new(Mailbox::new(move || {
            if let Some(mailbox) = inner.get() {
                if mailbox.take().redraw {
                    count.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
        slot.set(Arc::clone(&mailbox)).ok().unwrap();
        mailbox.send(SessionEvent::Wake);
        mailbox.send(SessionEvent::Wake);
        assert_eq!(taken.load(Ordering::SeqCst), 2);
        assert_eq!(mailbox.take(), Mail::default());
    }
}

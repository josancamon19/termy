//! One terminal session: a program on a pseudo-terminal and the screen it draws on.
//!
//! A session owns the terminal engine and two threads. The reader takes the program's
//! output, feeds the engine and the [`osc_tap`], answers the program's queries and reports
//! what happened as [`SessionEvent`]s. The writer ([`PtyWriter`]) delivers input. This is
//! the only module that names engine types in its API.
//!
//! Whoever draws the screen must not wait for the reader, which holds the engine while
//! it parses. [`Session::try_snapshot`] and [`Session::modes`] never wait, and what
//! changes the screen (scrolling, selecting, clearing, resizing) is done at once when
//! the engine is free and otherwise by the reader, right after the piece of output it
//! is parsing. A change made at once is not followed by a [`SessionEvent::Wake`]:
//! whoever asked for it knows. One made by the reader is.

mod guard;
pub mod mailbox;
mod ops;
pub mod osc_tap;
pub mod palette;
pub mod snapshot;
pub mod status;

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::panic::{self, AssertUnwindSafe};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener, VoidListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config as EngineConfig, Osc52, TermMode};
use alacritty_terminal::vte::ansi::{self, Processor};

use self::guard::Guard;
pub use self::mailbox::{Mail, Mailbox};
pub use self::ops::{Find, Scroll, SelectionKind, Side, ViewPoint};
use self::ops::{Op, Queue};
use self::osc_tap::{OscTap, TapEvent};
use self::palette::Palette;
pub use self::snapshot::{Cell, CellFlags, MAX_CLUSTER, ScreenCursor, Snapshot, Underline};
pub use self::status::{BlockedOn, ProgramState, ProgramStatus};
use self::status::{Message, Records};
use crate::config::{Config, CursorConfig, CursorStyle};
use crate::input::keys::{KeyMode, KittyFlags};
use crate::input::mouse::MouseMode;
use crate::pty::{self, Pty, PtySize, PtyWriter, SpawnOptions};

/// Output is read and parsed this much at a time. The engine is locked for one such
/// piece, so this bounds how long drawing can wait for parsing.
const BATCH: usize = 64 * 1024;

/// The engine allocates every cell of the screen, so sizes are kept within what a
/// display can show: the smallest type on the largest display is well inside this.
const MAX_COLS: u16 = 2000;
const MAX_ROWS: u16 = 1000;

/// How long dropping a session waits for its program to be gone.
const DROP_WAIT: Duration = Duration::from_millis(200);

/// How long a dropped session's program keeps its terminal after the hang-up.
const CLOSING_GRACE: Duration = Duration::from_secs(1);

/// What a session reports to its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// The screen changed and should be drawn again.
    Wake,
    /// The window title the program set; `None` for "back to the default".
    Title(Option<String>),
    /// A short title for the tab. Empty means the program took it back.
    TabTitle(String),
    /// The directory the shell says it is in.
    WorkingDirectory(String),
    /// The program rang the bell. A burst of bells is reported once.
    Bell,
    /// The program asked for the user's attention, with a message if it gave one.
    Attention(Option<String>),
    /// The program wants this text on the clipboard.
    ClipboardStore(String),
    /// The program changed whether the cursor blinks.
    CursorBlinkingChange,
    /// What the programs in the session say they are doing has changed. Of all they
    /// reported, this is what most needs the user; `None` when nothing is reported
    /// any more.
    Status(Option<ProgramStatus>),
    /// The selected text, asked for with [`Session::copy_selection`].
    Copied(String),
    /// The program has exited with this code. All of its output is on the screen. The
    /// code is -1 when the session ended because its reader failed; the program is
    /// then hung up on.
    Exited(i32),
}

/// Where a session sends its events.
///
/// `send` is called from the session's own threads, sometimes while the engine is
/// locked. It must hand the event over and return: never wait, never lock the engine.
pub trait EventSink: Send + Sync + 'static {
    fn send(&self, event: SessionEvent);
}

impl EventSink for mpsc::Sender<SessionEvent> {
    fn send(&self, event: SessionEvent) {
        // The receiver being gone only means nobody is listening any more.
        let _ = mpsc::Sender::send(self, event);
    }
}

/// How to start a session.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    pub spawn: SpawnOptions,
    /// Lines of scrollback to keep.
    pub scrollback: usize,
    pub palette: Palette,
    /// The cursor a program gets when it asks for the default one.
    pub cursor: CursorConfig,
    /// How many of the most recent output bytes to keep for [`Session::take_raw`];
    /// 0 keeps none.
    pub capture_raw: usize,
}

impl SessionOptions {
    /// What a window runs: `program` with its arguments when one is given, else the
    /// config's shell, else the user's login shell, each with the config's shell
    /// arguments; at `size`, in `cwd`, with the config's scrollback, colors and
    /// cursor. A window keeps none of the output for [`Session::take_raw`].
    pub fn for_window(
        config: &Config,
        size: PtySize,
        cwd: Option<std::path::PathBuf>,
        program: Option<(String, Vec<String>)>,
    ) -> SessionOptions {
        let (program, args) = program.unwrap_or_else(|| {
            let shell = config.shell.program.trim();
            let shell = match shell {
                "" => pty::login_shell(),
                shell => shell.to_owned(),
            };
            (shell, config.shell.args.clone())
        });
        SessionOptions {
            spawn: SpawnOptions {
                program,
                args,
                cwd,
                env: Vec::new(),
                unset: Vec::new(),
                size,
            },
            scrollback: config.scrollback.lines,
            palette: Palette::from_config(&config.colors),
            cursor: config.cursor,
            capture_raw: 0,
        }
    }
}

/// The modes the running program has set, as the input encoders need them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    /// On the alternate screen, the scroll wheel sends arrow keys.
    pub alternate_scroll: bool,
    pub show_cursor: bool,
    pub keys: KeyMode,
    pub mouse: MouseMode,
}

/// Where the cursor is on the screen, counted from the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub col: usize,
    pub visible: bool,
}

/// The engine, shared between the session's reader and whoever draws the screen.
pub type SharedTerm = Arc<FairMutex<Term<Listener>>>;

/// Receives what the engine reports while it parses output. It is part of the API
/// only because [`SharedTerm`] has to name it.
pub struct Listener {
    sink: Arc<dyn EventSink>,
    outbox: Arc<Outbox>,
}

/// What parsing left for the reader to act on once a piece of output is parsed.
#[derive(Default)]
struct Outbox {
    /// Answers to the program's queries, in the order the queries arrived. Programs
    /// send a color query followed by a device query and take "the device answered
    /// first" to mean that colors are not supported.
    replies: Mutex<Vec<Reply>>,
    bell: AtomicBool,
}

enum Reply {
    Text(String),
    Color(usize, Arc<dyn Fn(ansi::Rgb) -> String + Sync + Send>),
    PixelSize(Arc<dyn Fn(WindowSize) -> String + Sync + Send>),
    CellSize,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let reply = |reply| lock(&self.outbox.replies).push(reply);
        match event {
            Event::PtyWrite(text) => reply(Reply::Text(text)),
            Event::ColorRequest(index, format) => reply(Reply::Color(index, format)),
            Event::TextAreaSizeRequest(format) => reply(Reply::PixelSize(format)),
            Event::Title(title) => {
                let title = clean(&title);
                let title = (!title.is_empty()).then_some(title);
                self.sink.send(SessionEvent::Title(title));
            }
            Event::ResetTitle => self.sink.send(SessionEvent::Title(None)),
            // Random bytes ring the bell every few hundred bytes. The reader reports
            // it once per piece of output.
            Event::Bell => self.outbox.bell.store(true, Ordering::Relaxed),
            // The Mac has one clipboard; a program that addresses the "primary
            // selection" of other systems means it.
            Event::ClipboardStore(_, text) => self.sink.send(SessionEvent::ClipboardStore(text)),
            Event::CursorBlinkingChange => self.sink.send(SessionEvent::CursorBlinkingChange),
            // Reading the clipboard is refused by the engine's configuration; the rest
            // is about the engine's own event loop, which Termy does not use.
            Event::ClipboardLoad(..)
            | Event::MouseCursorDirty
            | Event::Wakeup
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}

/// A single window's retained screen. The session only reuses rows if this
/// exact window consumed its last damage report. UI overlays must be undone
/// before the next refresh.
#[derive(Default)]
pub struct WindowSnapshot {
    pub screen: Snapshot,
    pub damage: Vec<bool>,
    token: u64,
}

/// State the session's owner and its reader thread both use.
struct Shared {
    size: Mutex<PtySize>,
    palette: Mutex<Palette>,
    /// A clear or palette replacement bypasses engine damage. Zero means
    /// the next window needs a fresh screen.
    last_window: AtomicU64,
    capture: Mutex<Capture>,
    /// The program's exit code, once it has exited and has been collected. The program
    /// is only collected with this locked, so whoever holds the lock and finds `None`
    /// knows the process still exists under its number.
    exit: Mutex<Option<i32>>,
    /// The session is being dropped.
    closing: AtomicBool,
    /// A pipe that wakes the reader: the end it watches, and the end written to.
    wake: (OwnedFd, OwnedFd),
    /// A byte is in that pipe, or about to be.
    woken: AtomicBool,
    /// Changes asked for while the engine was busy. The reader makes them.
    queue: Mutex<Queue>,
    /// The modes as the last piece of output left them.
    modes: Mutex<Modes>,
    /// A snapshot was asked for while the engine was busy.
    asked: AtomicBool,
    /// The snapshot the reader left for whoever asked.
    left: Mutex<Left>,
}

/// A snapshot the reader took after a piece of output, for an owner that found the
/// engine busy.
#[derive(Default)]
struct Left {
    snapshot: Snapshot,
    /// Nobody has taken it, and none has been taken from the engine since.
    fresh: bool,
}

impl Shared {
    fn apply(&self, engine: &mut Term<Listener>, op: Op) -> Option<String> {
        if matches!(op, Op::Clear) {
            self.last_window.store(0, Ordering::Relaxed);
        }
        ops::apply(engine, op)
    }

    fn new(
        size: PtySize,
        palette: Palette,
        capture_raw: usize,
        modes: Modes,
    ) -> io::Result<Shared> {
        Ok(Shared {
            size: Mutex::new(size),
            palette: Mutex::new(palette),
            last_window: AtomicU64::new(0),
            capture: Mutex::new(Capture::new(capture_raw)),
            exit: Mutex::new(None),
            closing: AtomicBool::new(false),
            wake: pty::pipe()?,
            woken: AtomicBool::new(false),
            queue: Mutex::default(),
            modes: Mutex::new(modes),
            asked: AtomicBool::new(false),
            left: Mutex::default(),
        })
    }

    /// Has the reader look at what is asked of it: the queue, a snapshot, the end of
    /// the session. Never waits: at most one byte is in the pipe.
    fn wake_reader(&self) {
        if self.woken.swap(true, Ordering::AcqRel) {
            return;
        }
        loop {
            // SAFETY: the descriptor is this session's own and stays open as long as
            // `self` does; the byte is read from an array that lives through the call.
            let written = unsafe { libc::write(self.wake.1.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
            if written == 1 {
                return;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                log::error!("cannot wake a session's reader: {error}");
                // The next one to ask tries again.
                self.woken.store(false, Ordering::Release);
                return;
            }
        }
    }
}

/// Set by the reader thread when it ends, however it ends.
#[derive(Default)]
struct Finished {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Finished {
    /// Waits for the reader to end; `false` if it has not within `limit`.
    fn wait(&self, limit: Duration) -> bool {
        let done = lock(&self.done);
        let (done, _) = self
            .changed
            .wait_timeout_while(done, limit, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

struct MarkFinished(Arc<Finished>);

impl Drop for MarkFinished {
    fn drop(&mut self) {
        *lock(&self.0.done) = true;
        self.0.changed.notify_all();
    }
}

/// A program running on a terminal of its own.
pub struct Session {
    term: SharedTerm,
    shared: Arc<Shared>,
    sink: Arc<dyn EventSink>,
    master: Arc<OwnedFd>,
    writer: PtyWriter,
    pid: u32,
    reader: Option<JoinHandle<()>>,
    finished: Arc<Finished>,
}

impl Session {
    /// Starts the program. Events go to `sink` from then on, ending with
    /// [`SessionEvent::Exited`].
    pub fn spawn(mut opts: SessionOptions, sink: Arc<dyn EventSink>) -> io::Result<Session> {
        opts.spawn.size = clamped(opts.spawn.size);
        let size = opts.spawn.size;

        let outbox = Arc::new(Outbox::default());
        let listener = Listener {
            sink: Arc::clone(&sink),
            outbox: Arc::clone(&outbox),
        };
        let engine = Term::new(
            engine_config(opts.scrollback, opts.cursor),
            &GridSize::of(size),
            listener,
        );
        let modes = modes_of(*engine.mode());
        let term: SharedTerm = Arc::new(FairMutex::new(engine));
        let shared = Arc::new(Shared::new(size, opts.palette, opts.capture_raw, modes)?);

        // The reader thread exists before the program does: if either cannot be
        // started, nothing is left running without the other.
        let finished = Arc::new(Finished::default());
        let mark = MarkFinished(Arc::clone(&finished));
        let (hand_over, handed) = mpsc::channel::<Reader>();
        let reader = thread::Builder::new()
            .name("termy-reader".into())
            .spawn(move || {
                let _mark = mark;
                if let Ok(reader) = handed.recv() {
                    pty::interactive_io();
                    reader.live();
                }
            })?;

        let Pty { master, child } = Pty::spawn(&opts.spawn)?;
        let pid = child.id();
        let writer = PtyWriter::new(Arc::clone(&master));
        let _ = hand_over.send(Reader {
            term: Arc::clone(&term),
            shared: Arc::clone(&shared),
            outbox,
            sink: Arc::clone(&sink),
            master: Arc::clone(&master),
            writer: writer.clone(),
            child,
            parser: Processor::new(),
            tap: OscTap::default(),
            records: Records::default(),
            reported: None,
            spare: Snapshot::default(),
        });

        Ok(Session {
            term,
            shared,
            sink,
            master,
            writer,
            pid,
            reader: Some(reader),
            finished,
        })
    }

    /// Sends input to the program. Returns at once; does nothing once it has exited.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        self.writer.write(bytes);
    }

    /// Changes the size of the screen and tells the program. The size is kept between
    /// 2x1 and 2000x1000 cells; a size equal to the current one does nothing.
    ///
    /// Never waits. With the engine free the size has changed when this returns;
    /// with the engine busy it changes right after the piece of output being parsed,
    /// to the size asked for last, and [`Session::size`] says so once it has.
    pub fn resize(&self, size: PtySize) {
        self.request_size(size, false);
    }

    /// A window may be dragged through many widths before a single reflow
    /// finishes. Leave history to the reader, which keeps only the latest size.
    pub fn resize_window(&self, size: PtySize) {
        self.request_size(size, true);
    }

    fn request_size(&self, size: PtySize, window: bool) {
        let size = clamped(size);
        let mut queue = lock(&self.shared.queue);
        if queue.unattended {
            drop(queue);
            let mut engine = self.term.lock();
            resize_engine(&mut engine, &self.shared, self.master.as_fd(), size);
            return;
        }
        if queue.is_empty() {
            if let Some(mut engine) = self.term.try_lock_unfair() {
                // The primary grid is reflowed even behind an alternate screen.
                let reflows = engine.columns() != usize::from(size.cols)
                    && (engine.history_size() != 0 || engine.mode().contains(TermMode::ALT_SCREEN));
                if !window || !reflows {
                    drop(queue);
                    resize_engine(&mut engine, &self.shared, self.master.as_fd(), size);
                    return;
                }
            }
        }
        queue.resize(size);
        drop(queue);
        self.shared.wake_reader();
    }

    /// Changes how many lines of history are kept and the cursor of a program that
    /// chooses none. Never waits: with the engine free the change is made when this
    /// returns, else right after the piece of output being parsed; options still
    /// waiting are replaced.
    pub fn reconfigure(&self, scrollback: usize, cursor: CursorConfig) {
        let options = engine_config(scrollback, cursor);
        let mut queue = lock(&self.shared.queue);
        if queue.unattended {
            drop(queue);
            self.term.lock().set_options(options);
            return;
        }
        if queue.is_empty() {
            if let Some(mut engine) = self.term.try_lock_unfair() {
                drop(queue);
                engine.set_options(options);
                return;
            }
        }
        queue.reconfigure(scrollback, cursor);
        drop(queue);
        self.shared.wake_reader();
    }

    /// The size the screen has now.
    pub fn size(&self) -> PtySize {
        *lock(&self.shared.size)
    }

    /// The modes as the program's output left them, up to the last piece of it that
    /// was parsed. Never waits.
    pub fn modes(&self) -> Modes {
        *lock(&self.shared.modes)
    }

    /// Moves the view over the scrollback. Output does not move a view that is
    /// scrolled back. Never waits; see [`Session::resize`] for when it happens.
    pub fn scroll(&self, scroll: Scroll) {
        self.change(Op::Scroll(scroll));
    }

    /// Starts a selection at a cell of the view, dropping the one there was. Of
    /// `Cells` nothing is selected until [`Session::select_to`] moves the end; a
    /// point outside the view counts as the nearest cell. Never waits.
    pub fn select(&self, kind: SelectionKind, at: ViewPoint, side: Side) {
        self.change(Op::Select(kind, at, side));
    }

    /// Moves the end of the selection; does nothing when there is none. Never waits.
    pub fn select_to(&self, at: ViewPoint, side: Side) {
        self.change(Op::SelectTo(at, side));
    }

    /// Never waits.
    pub fn clear_selection(&self) {
        self.change(Op::ClearSelection);
    }

    /// Reports the selected text as [`SessionEvent::Copied`]: rows end with `\n`
    /// unless they wrap, and have no trailing spaces. Nothing is reported when nothing
    /// is selected, nothing but blanks, or more than 16 MiB. Never waits.
    pub fn copy_selection(&self) {
        self.change(Op::CopySelection);
    }

    /// Removes the scrollback and what is above the line the cursor is on, which
    /// becomes the first line of the screen. The program is told nothing. Does nothing
    /// while a full-screen program has the alternate screen. Never waits.
    pub fn clear(&self) {
        self.change(Op::Clear);
    }

    /// Waits until everything asked of the screen so far has been done; `false` when
    /// it has not within `limit`. Not for a thread that must not wait.
    pub fn settle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if lock(&self.shared.queue).is_empty() {
                // What the reader has taken from the queue it finishes before it lets
                // go of the engine.
                drop(self.term.lock());
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Search on the reader, coalescing consecutive edits to the same query.
    pub fn find(&self, query: &str, direction: Find) {
        self.change(Op::Find(query.chars().take(256).collect(), direction));
    }

    /// Makes a change to the screen: here if the engine is free and nothing is
    /// waiting, else through the queue.
    fn change(&self, op: Op) {
        let mut queue = lock(&self.shared.queue);
        if queue.unattended {
            drop(queue);
            // The reader has ended: nobody holds the engine for long any more.
            let copied = self.shared.apply(&mut self.term.lock(), op);
            self.report(copied);
            return;
        }
        if queue.is_empty() && !matches!(op, Op::Find(..)) {
            if let Some(mut engine) = self.term.try_lock_unfair() {
                drop(queue);
                let copied = self.shared.apply(&mut engine, op);
                drop(engine);
                self.report(copied);
                return;
            }
        }
        queue.push(op);
        drop(queue);
        self.shared.wake_reader();
    }

    fn report(&self, copied: Option<String>) {
        if let Some(text) = copied {
            self.sink.send(SessionEvent::Copied(text));
        }
    }

    pub fn cursor(&self) -> Cursor {
        let engine = self.term.lock();
        let point = engine.grid().cursor.point;
        Cursor {
            row: usize::try_from(point.line.0).unwrap_or(0),
            col: point.column.0,
            visible: engine.mode().contains(TermMode::SHOW_CURSOR),
        }
    }

    /// The screen as text: its rows joined by `\n`, each without trailing spaces. Rows
    /// that are empty at the bottom are kept, a tab shows as the columns it spans, and
    /// scrolling back does not change the answer.
    pub fn screen_text(&self) -> String {
        rows_text(&self.term.lock(), false)
    }

    /// The scrollback followed by the screen, as [`Session::screen_text`] gives it.
    pub fn history_text(&self) -> String {
        rows_text(&self.term.lock(), true)
    }

    /// Fills `into` with what the screen shows now, reusing what `into` has allocated.
    /// Waits while the reader is handling a batch of output.
    pub fn snapshot(&self, into: &mut Snapshot) {
        // In the reader's order: the engine, then the palette.
        let engine = self.term.lock();
        let palette = lock(&self.shared.palette);
        snapshot::fill(&engine, &palette, into);
    }

    /// As [`Session::snapshot`], without ever waiting. `false` means that the engine
    /// is busy and `into` is as it was: the reader then takes a snapshot right after
    /// the piece of output it is parsing, and the next call after its
    /// [`SessionEvent::Wake`] gets that one, even from a busy engine.
    pub fn try_snapshot(&self, into: &mut Snapshot) -> bool {
        self.snapshot_now(into, None, None)
    }

    /// Also collect engine damage for the window. Empty means a full rebuild,
    /// including when the reader supplied the snapshot while busy.
    pub fn try_snapshot_window(&self, into: &mut Snapshot, damage: &mut Vec<bool>) -> bool {
        damage.clear();
        self.snapshot_now(into, Some(damage), None)
    }

    /// Take the next picture for a window, retaining undamaged rows.
    pub fn update_window(&self, window: &mut WindowSnapshot) -> bool {
        window.damage.clear();
        self.snapshot_now(
            &mut window.screen,
            Some(&mut window.damage),
            Some(&mut window.token),
        )
    }

    fn snapshot_now(
        &self,
        into: &mut Snapshot,
        damage: Option<&mut Vec<bool>>,
        token: Option<&mut u64>,
    ) -> bool {
        if let Some(mut engine) = self.term.try_lock_unfair() {
            let mut damage = damage;
            if let Some(damage) = &mut damage {
                let rows = engine.screen_lines();
                if let alacritty_terminal::term::TermDamage::Partial(lines) = engine.damage() {
                    damage.resize(rows, false);
                    for line in lines {
                        damage[line.line] = true;
                    }
                }
                engine.reset_damage();
            }
            let palette = lock(&self.shared.palette);
            // Selection changes need not produce engine damage. Refresh all
            // rows both while selected and once more when the selection ends.
            // A token identifies the exact snapshot, even if its window
            // has visited another session since the last draw.
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let (previous, next) = match token {
                Some(token) if engine.selection.is_none() => {
                    let next = NEXT.fetch_add(1, Ordering::Relaxed);
                    (std::mem::replace(token, next), next)
                }
                Some(token) => (std::mem::take(token), 0),
                None => (0, 0),
            };
            let last = self.shared.last_window.swap(next, Ordering::Relaxed);
            let reuse = if previous != 0 && last == previous {
                damage.map_or(&[][..], |v| v.as_slice())
            } else {
                &[]
            };
            snapshot::fill_window(&engine, &palette, into, reuse);
            // This one is newer than what the reader left, or is about to be asked for.
            self.shared.asked.store(false, Ordering::Release);
            lock(&self.shared.left).fresh = false;
            return true;
        }
        let mut left = lock(&self.shared.left);
        if left.fresh {
            left.fresh = false;
            self.shared.last_window.store(0, Ordering::Relaxed);
            if let Some(token) = token {
                *token = 0;
            }
            std::mem::swap(&mut left.snapshot, into);
            return true;
        }
        drop(left);
        self.shared.asked.store(true, Ordering::Release);
        self.shared.wake_reader();
        false
    }

    /// Replaces the colors reported to programs that ask. Colors a program has set
    /// for itself stay as it set them.
    pub fn set_palette(&self, palette: Palette) {
        let mut current = lock(&self.shared.palette);
        *current = palette;
        self.shared.last_window.store(0, Ordering::Relaxed);
    }

    /// Takes the captured output: the most recent bytes since the last call, as many
    /// as [`SessionOptions::capture_raw`] allows.
    pub fn take_raw(&self) -> Vec<u8> {
        lock(&self.shared.capture).take()
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Hangs up on the program, as closing its window does, and returns at once: a
    /// program that is still running is sent the hang-up signal, with its group.
    /// Dropping the session does the same, and then waits a moment for the program.
    pub fn hang_up(&self) {
        // With the lock held the program cannot be collected, so a process number
        // found uncollected here cannot have passed to some other process.
        let exit = lock(&self.shared.exit);
        if exit.is_none() {
            pty::hangup(self.pid);
        }
    }

    /// The program's exit code, once it has exited.
    pub fn exit_code(&self) -> Option<i32> {
        *lock(&self.shared.exit)
    }

    pub fn term(&self) -> &SharedTerm {
        &self.term
    }
}

impl Drop for Session {
    /// Hangs up on the program, as closing a terminal window does, and waits up to
    /// 200 ms for it to go. A program that takes longer, or ignores the hang-up, is
    /// seen out in the background: after a second its terminal is taken away.
    ///
    /// Events already under way still arrive while this runs; the program's exit can
    /// be among them.
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        self.hang_up();
        self.shared.wake_reader();

        if self.finished.wait(DROP_WAIT) {
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }
}

/// The session's reader thread: everything that happens to the program's output.
struct Reader {
    term: SharedTerm,
    shared: Arc<Shared>,
    outbox: Arc<Outbox>,
    sink: Arc<dyn EventSink>,
    master: Arc<OwnedFd>,
    writer: PtyWriter,
    child: Child,
    parser: Processor,
    tap: OscTap,
    /// What the programs reported about themselves.
    records: Records,
    /// The status the sink was last told.
    reported: Option<ProgramStatus>,
    /// A snapshot to fill for an owner that found the engine busy.
    spare: Snapshot,
}

enum Waited {
    /// The program wrote something, or closed its side of the terminal.
    Output,
    /// The time ran out, or the wait was interrupted.
    Nothing,
    /// The owner asks for something: a change, a snapshot, the end of the session.
    Look,
}

/// Why the reader stopped reading.
enum Ending {
    /// The program closed its side of the terminal.
    Exited,
    /// The session is being dropped.
    Dropped,
}

impl Reader {
    /// Everything the reader thread does, to its end.
    fn live(mut self) {
        let mut buffer = vec![0u8; BATCH];
        let lived = panic::catch_unwind(AssertUnwindSafe(|| {
            let ending = self.run(&mut buffer);
            if let Ending::Exited = ending {
                self.finish();
            }
            ending
        }));
        match lived {
            Ok(Ending::Exited) => {}
            Ok(Ending::Dropped) => self.close(&mut buffer),
            Err(_) => self.fail(&mut buffer),
        }
    }

    fn run(&mut self, buffer: &mut [u8]) -> Ending {
        loop {
            if self.shared.closing.load(Ordering::Acquire) {
                return Ending::Dropped;
            }
            // A synchronized update that has run out of time is shown as it stands,
            // also when the program is still writing.
            let deadline = self.parser.sync_timeout().sync_timeout();
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                self.end_synchronized_update();
                continue;
            }
            let timeout =
                deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            match self.wait(timeout) {
                Waited::Look => {
                    self.take_wake();
                    if !self.shared.closing.load(Ordering::Acquire) {
                        self.look();
                    }
                }
                Waited::Nothing => {}
                Waited::Output => {
                    // Nothing is locked while reading: a read can find the output it
                    // was promised gone (the program flushed it) and wait for more.
                    let (filled, ended) = read_available(self.master.as_raw_fd(), buffer);
                    self.process(&buffer[..filled]);
                    if ended {
                        return Ending::Exited;
                    }
                }
            }
        }
    }

    /// Empties the wake pipe. Whoever asks from here on writes to it again.
    fn take_wake(&self) {
        let mut byte = [0u8; 8];
        // SAFETY: the descriptor is this session's own, and the buffer is as long
        // as said. The pipe was found readable, so this does not wait.
        unsafe {
            libc::read(
                self.shared.wake.0.as_raw_fd(),
                byte.as_mut_ptr().cast(),
                byte.len(),
            )
        };
        self.shared.woken.store(false, Ordering::Release);
    }

    /// Does what the owner asked for between two pieces of output.
    fn look(&mut self) {
        let term = Arc::clone(&self.term);
        let attended = self.attend(&mut term.lock());
        if attended {
            self.sink.send(SessionEvent::Wake);
        }
    }

    /// Makes the changes that wait in the queue, keeps the copy of the modes up to
    /// date and takes the snapshot that was asked for. Called with the engine
    /// locked, after each piece of output. `true` when the owner has something new
    /// to look at.
    fn attend(&mut self, engine: &mut Term<Listener>) -> bool {
        let waiting = lock(&self.shared.queue).take();
        let mut attended =
            waiting.resize.is_some() || waiting.options.is_some() || !waiting.ops.is_empty();
        if let Some(size) = waiting.resize {
            resize_engine(engine, &self.shared, self.master.as_fd(), size);
        }
        if let Some((scrollback, cursor)) = waiting.options {
            engine.set_options(engine_config(scrollback, cursor));
        }
        for op in waiting.ops {
            if let Some(text) = self.shared.apply(engine, op) {
                self.sink.send(SessionEvent::Copied(text));
            }
        }
        *lock(&self.shared.modes) = modes_of(*engine.mode());
        if self.shared.asked.swap(false, Ordering::AcqRel) {
            let palette = lock(&self.shared.palette);
            snapshot::fill(engine, &palette, &mut self.spare);
            let mut left = lock(&self.shared.left);
            std::mem::swap(&mut left.snapshot, &mut self.spare);
            left.fresh = true;
            attended = true;
        }
        attended
    }

    fn wait(&self, timeout: Option<Duration>) -> Waited {
        let watch = |fd: RawFd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [
            watch(self.master.as_raw_fd()),
            watch(self.shared.wake.0.as_raw_fd()),
        ];
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.map_or(-1, millis)) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                // Nothing to wait with. Reading still works; it waits by itself.
                log::error!("cannot wait for the program's output: {error}");
                return Waited::Output;
            }
            return Waited::Nothing;
        }
        if fds[1].revents != 0 {
            Waited::Look
        } else if fds[0].revents != 0 {
            Waited::Output
        } else {
            Waited::Nothing
        }
    }

    /// Runs one piece of output through the tap and the engine, answers the queries
    /// in it and reports what it caused.
    fn process(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut found = Vec::new();
        self.tap.feed(bytes, &mut found);
        lock(&self.shared.capture).push(bytes);
        let attended = {
            let term = Arc::clone(&self.term);
            let mut engine = term.lock();
            let outbox = &self.outbox;
            give(&mut self.parser, &mut engine, bytes, &found, |event| {
                // The questions the tap answers: the engine has been given the output
                // up to each, so that its own answers to what came before go first.
                let answer = match event {
                    TapEvent::Status(Message::Query) => Reply::Text(status::SUPPORTED.into()),
                    TapEvent::VersionQuery => Reply::Text(version()),
                    TapEvent::CellSizeQuery => Reply::CellSize,
                    _ => return,
                };
                lock(&outbox.replies).push(answer);
            });
            // Still locked: an answer must describe the engine as the query found it.
            self.answer(&engine);
            // And the owner's changes before more output can hold them up.
            self.attend(&mut engine)
        };
        // Whether what the programs reported may have changed.
        let mut reported = false;
        for (_, event) in found {
            self.sink.send(match event {
                TapEvent::Attention(message) => SessionEvent::Attention(message),
                TapEvent::TabTitle(title) => SessionEvent::TabTitle(title),
                TapEvent::WorkingDirectory(path) => SessionEvent::WorkingDirectory(path),
                TapEvent::Status(message) => {
                    self.records.apply(message, self.foreground());
                    reported = true;
                    continue;
                }
                TapEvent::PromptStart => {
                    self.records.forget_running();
                    reported = true;
                    continue;
                }
                TapEvent::Reset => {
                    self.records.forget_all();
                    reported = true;
                    continue;
                }
                TapEvent::VersionQuery | TapEvent::CellSizeQuery | TapEvent::Withhold(_) => {
                    continue;
                }
            });
        }
        // A program that left the foreground of the terminal, as one does that ended
        // without a word, is no longer doing what it last said.
        if self.records.has_running() {
            let foreground = self.foreground();
            if foreground > 0 {
                reported |= self.records.forget_running_except(foreground);
            }
        }
        if reported {
            self.report_status();
        }
        self.ring();
        // Nothing to draw when all of it went into a synchronized update still open
        // and the owner changed nothing.
        if attended || bytes.len() > self.parser.sync_bytes_count() {
            self.sink.send(SessionEvent::Wake);
        }
    }

    fn end_synchronized_update(&mut self) {
        {
            let term = Arc::clone(&self.term);
            let mut engine = term.lock();
            self.parser.stop_sync(&mut Guard::new(&mut engine));
            self.answer(&engine);
            self.attend(&mut engine);
        }
        self.ring();
        self.sink.send(SessionEvent::Wake);
    }

    fn ring(&self) {
        if self.outbox.bell.swap(false, Ordering::Relaxed) {
            self.sink.send(SessionEvent::Bell);
        }
    }

    /// The process group in the foreground of the terminal: the shell at its prompt,
    /// or the command it is running. Not a positive number when there is none.
    fn foreground(&self) -> libc::pid_t {
        unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) }
    }

    /// Tells the sink what the programs are doing, if that has changed.
    fn report_status(&mut self) {
        let status = self.records.most_urgent();
        if status != self.reported {
            self.reported.clone_from(&status);
            self.sink.send(SessionEvent::Status(status));
        }
    }

    /// Sends the answers that parsing queued, in order and in one piece.
    fn answer(&self, engine: &Term<Listener>) {
        let replies = std::mem::take(&mut *lock(&self.outbox.replies));
        if replies.is_empty() {
            return;
        }
        let mut answer = String::new();
        for reply in replies {
            match reply {
                Reply::Text(text) => answer.push_str(&text),
                Reply::Color(index, format) => {
                    // A color the program set for itself, else the configured one.
                    let set = (index < palette::COUNT).then(|| engine.colors()[index]);
                    let color = set.flatten().unwrap_or_else(|| {
                        let color = lock(&self.shared.palette).get(index);
                        ansi::Rgb {
                            r: color.r,
                            g: color.g,
                            b: color.b,
                        }
                    });
                    answer.push_str(&format(color));
                }
                Reply::PixelSize(format) => {
                    answer.push_str(&format(window_size(*lock(&self.shared.size))));
                }
                Reply::CellSize => {
                    let size = *lock(&self.shared.size);
                    // Height before width, as in the answer for the whole text area.
                    answer.push_str(&format!("\x1b[6;{};{}t", size.cell_height, size.cell_width));
                }
            }
        }
        log::debug!("answered {answer:?}");
        self.writer.answer(answer.into_bytes());
    }

    /// The program closed its side of the terminal: it has exited or is about to.
    fn finish(&mut self) {
        if self.parser.sync_timeout().sync_timeout().is_some() {
            self.end_synchronized_update();
        }
        let code = collect(&mut self.child, &self.shared);
        // With the program gone nothing is under way any more; what it finished or
        // failed at is still worth knowing.
        self.records.forget_running();
        self.report_status();
        self.leave();
        self.sink.send(SessionEvent::Exited(code));
    }

    /// The last look. What waits in the queue is done; from here on the owner makes
    /// its changes itself, for there is nobody else to hold the engine.
    fn leave(&mut self) {
        let term = Arc::clone(&self.term);
        let mut engine = term.lock();
        let mut attended = false;
        loop {
            attended |= self.attend(&mut engine);
            let mut queue = lock(&self.shared.queue);
            if queue.is_empty() {
                queue.unattended = true;
                break;
            }
        }
        drop(engine);
        if attended {
            self.sink.send(SessionEvent::Wake);
        }
    }

    /// Something in the reader panicked: parsing, or the sink it reports to. A session
    /// that nobody reads would look alive and never change again, so it is ended as a
    /// dropped one is. The panic itself has said on stderr what went wrong.
    fn fail(self, buffer: &mut [u8]) {
        log::error!("a session's reader failed; the session is ended");
        lock(&self.shared.queue).abandon();
        {
            // As in `Session::drop`: with the lock held the program's number is its own.
            let exit = lock(&self.shared.exit);
            if exit.is_none() {
                pty::hangup(self.child.id());
            }
        }
        // Said at once: the program may take its time, or ignore the hang-up. The
        // sink may be what failed, and may fail again.
        let sink = Arc::clone(&self.sink);
        let _ = panic::catch_unwind(AssertUnwindSafe(|| sink.send(SessionEvent::Exited(-1))));
        self.close(buffer);
    }

    /// The session is being dropped and has hung up on the program: see it out
    /// without showing or reporting anything more.
    fn close(self, buffer: &mut [u8]) {
        let Reader {
            term,
            shared,
            outbox,
            sink,
            master,
            writer,
            mut child,
            parser,
            tap,
            records,
            reported,
            spare,
        } = self;
        // The writer's thread ends, and lets go of the terminal, once nobody can
        // write any more.
        drop((
            term, outbox, sink, writer, parser, tap, records, reported, spare,
        ));

        // Keep reading while the program winds down: it cannot finish exiting while
        // its terminal holds output nobody has read. A program that ignores the
        // hang-up loses its terminal when the time is up, which ends it the next
        // time it reads from it.
        let deadline = Instant::now() + CLOSING_GRACE;
        let fd = master.as_raw_fd();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !is_readable(fd, left) {
                break;
            }
            let (_, ended) = read_available(fd, buffer);
            if ended {
                break;
            }
        }
        drop(master);
        collect(&mut child, &shared);
    }
}

/// Waits for the program to exit and returns its exit code, leaving it in `shared`.
///
/// Call this only when the terminal has been read to its end or closed: a program
/// cannot finish exiting while its terminal holds output nobody has read.
fn collect(child: &mut Child, shared: &Shared) -> i32 {
    // Wait without collecting, then collect with the lock held: see `Shared::exit`.
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    let options = libc::WEXITED | libc::WNOWAIT;
    while unsafe { libc::waitid(libc::P_PID, child.id(), info.as_mut_ptr(), options) } == -1
        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
    {}
    let mut exit = lock(&shared.exit);
    let code = match child.wait() {
        Ok(status) => pty::exit_code(status),
        Err(error) => {
            log::error!("cannot collect the program's exit status: {error}");
            -1
        }
    };
    *exit = Some(code);
    code
}

/// Reads what the terminal has ready, up to a buffer full. The flag says that the
/// program's side is closed: there will never be more.
fn read_available(fd: RawFd, buffer: &mut [u8]) -> (usize, bool) {
    let mut filled = 0;
    loop {
        let space = &mut buffer[filled..];
        let read = unsafe { libc::read(fd, space.as_mut_ptr().cast(), space.len()) };
        match read {
            1.. => filled += read as usize,
            0 => return (filled, true),
            _ => match io::Error::last_os_error().kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => return (filled, false),
                // Usually EIO: nothing holds the program's side any more.
                _ => return (filled, true),
            },
        }
        if filled == buffer.len() || !is_readable(fd, Duration::ZERO) {
            return (filled, false);
        }
    }
}

/// Whether `fd` has something to read, or has been closed at the other end, within
/// `limit`.
fn is_readable(fd: RawFd, limit: Duration) -> bool {
    let mut fds = [libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }];
    unsafe { libc::poll(fds.as_mut_ptr(), 1, millis(limit)) > 0 }
}

/// A duration as `poll` takes it: whole milliseconds, rounded up so that a wait never
/// ends before the time it was given.
fn millis(duration: Duration) -> libc::c_int {
    libc::c_int::try_from(duration.as_micros().div_ceil(1000)).unwrap_or(libc::c_int::MAX)
}

/// Locks a mutex whose holders never leave it half-updated, so a panic elsewhere is
/// no reason to stop using it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The most recent bytes of output, for saving a session to replay it later.
struct Capture {
    limit: usize,
    bytes: VecDeque<u8>,
}

impl Capture {
    fn new(limit: usize) -> Capture {
        Capture {
            limit,
            bytes: VecDeque::new(),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let bytes = &bytes[bytes.len().saturating_sub(self.limit)..];
        let excess = (self.bytes.len() + bytes.len()).saturating_sub(self.limit);
        self.bytes.drain(..excess);
        self.bytes.extend(bytes);
    }

    fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes).into()
    }
}

/// The engine's idea of a size: just columns and rows.
struct GridSize {
    cols: usize,
    rows: usize,
}

impl GridSize {
    fn of(size: PtySize) -> GridSize {
        GridSize {
            cols: size.cols.into(),
            rows: size.rows.into(),
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Gives the engine and the program a new size; a size equal to the current one does
/// nothing. The engine first, and the program only while the engine is still locked:
/// what the program draws for the new size must find the engine at that size.
fn resize_engine(
    engine: &mut Term<Listener>,
    shared: &Shared,
    master: BorrowedFd<'_>,
    size: PtySize,
) {
    // Not held while the engine reflows its history, which can take a while: the
    // owner asks for the size without waiting. Resizes keep their order by the
    // engine's lock, which the caller holds.
    if *lock(&shared.size) == size {
        return;
    }
    engine.resize(GridSize::of(size));
    *lock(&shared.size) = size;
    if let Err(error) = pty::resize(master, size) {
        // Expected once the program has exited.
        log::debug!("cannot tell the program its new size: {error}");
    }
}

fn clamped(size: PtySize) -> PtySize {
    PtySize {
        cols: size.cols.clamp(2, MAX_COLS),
        rows: size.rows.clamp(1, MAX_ROWS),
        ..size
    }
}

/// The size as the engine's reply formatter takes it. The formatter multiplies cells
/// by pixels in 16 bits, so the pixels are held to what fits.
fn window_size(size: PtySize) -> WindowSize {
    WindowSize {
        num_lines: size.rows,
        num_cols: size.cols,
        cell_width: size.cell_width.min(u16::MAX / size.cols.max(1)),
        cell_height: size.cell_height.min(u16::MAX / size.rows.max(1)),
    }
}

fn engine_config(scrollback: usize, cursor: CursorConfig) -> EngineConfig {
    EngineConfig {
        scrolling_history: scrollback,
        default_cursor_style: ansi::CursorStyle {
            shape: match cursor.style {
                CursorStyle::Block => ansi::CursorShape::Block,
                CursorStyle::Beam => ansi::CursorShape::Beam,
                CursorStyle::Underline => ansi::CursorShape::Underline,
            },
            blinking: cursor.blink,
        },
        kitty_keyboard: true,
        // Programs may put text on the clipboard but never read it.
        osc52: Osc52::OnlyCopy,
        ..EngineConfig::default()
    }
}

fn modes_of(mode: TermMode) -> Modes {
    let has = |flag| mode.contains(flag);
    let mut kitty = KittyFlags::empty();
    kitty.set(
        KittyFlags::DISAMBIGUATE,
        has(TermMode::DISAMBIGUATE_ESC_CODES),
    );
    kitty.set(KittyFlags::REPORT_EVENTS, has(TermMode::REPORT_EVENT_TYPES));
    kitty.set(
        KittyFlags::REPORT_ALTERNATES,
        has(TermMode::REPORT_ALTERNATE_KEYS),
    );
    kitty.set(
        KittyFlags::REPORT_ALL,
        has(TermMode::REPORT_ALL_KEYS_AS_ESC),
    );
    kitty.set(
        KittyFlags::REPORT_TEXT,
        has(TermMode::REPORT_ASSOCIATED_TEXT),
    );
    Modes {
        alt_screen: has(TermMode::ALT_SCREEN),
        bracketed_paste: has(TermMode::BRACKETED_PASTE),
        focus_events: has(TermMode::FOCUS_IN_OUT),
        alternate_scroll: has(TermMode::ALTERNATE_SCROLL),
        show_cursor: has(TermMode::SHOW_CURSOR),
        keys: KeyMode {
            app_cursor: has(TermMode::APP_CURSOR),
            app_keypad: has(TermMode::APP_KEYPAD),
            kitty,
        },
        // The engine keeps one of its three mouse modes at a time; each of the
        // stronger ones includes what the weaker ones report.
        mouse: MouseMode {
            click: mode.intersects(TermMode::MOUSE_MODE),
            drag: mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
            motion: has(TermMode::MOUSE_MOTION),
            sgr: has(TermMode::SGR_MOUSE),
            utf8: has(TermMode::UTF8_MOUSE),
        },
    }
}

/// The answer to "which terminal is this?" (`CSI > q`): a name and a version.
fn version() -> String {
    format!("\x1bP>|termy {}\x1b\\", env!("CARGO_PKG_VERSION"))
}

/// A title without control characters: it is shown outside the terminal.
fn clean(title: &str) -> String {
    title
        .chars()
        .filter(|character| !character.is_control())
        .collect()
}

/// The rows of the screen, and of the scrollback above it if asked, as text.
fn rows_text<T>(engine: &Term<T>, with_history: bool) -> String {
    let grid = engine.grid();
    let first = if with_history {
        grid.topmost_line().0
    } else {
        0
    };
    let mut text = String::new();
    for line in first..=grid.bottommost_line().0 {
        if line != first {
            text.push('\n');
        }
        let row_start = text.len();
        let row = &grid[Line(line)];
        for column in 0..grid.columns() {
            let cell = &row[Column(column)];
            // The second half of a wide character, and the gap left before one that
            // did not fit at the end of a row, hold no text of their own.
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            // The engine remembers a tab in the cell where it started; on the
            // screen it is the blank columns up to the next stop.
            text.push(if cell.c == '\t' { ' ' } else { cell.c });
            text.extend(cell.zerowidth().into_iter().flatten());
        }
        text.truncate(row_start + text[row_start..].trim_end_matches(' ').len());
    }
    text
}

/// Gives the engine the output in `bytes`, less what the tap withholds from it. `found`
/// is what the tap found in `bytes`; `reached` is called with each of the other finds
/// once the engine has been given the output up to it.
fn give<T: EventListener>(
    parser: &mut Processor,
    engine: &mut Term<T>,
    bytes: &[u8],
    found: &[(usize, TapEvent)],
    mut reached: impl FnMut(&TapEvent),
) {
    let mut given = 0;
    for (at, event) in found {
        guard::advance(parser, engine, &bytes[given..*at]);
        given = *at;
        match event {
            TapEvent::Withhold(until) => given = *until,
            event => reached(event),
        }
    }
    guard::advance(parser, engine, &bytes[given..]);
}

/// An engine that has been given `bytes` as a session's reader gives a program's
/// output, without a program or a pseudo-terminal.
fn replayed(
    bytes: &[u8],
    cols: u16,
    rows: u16,
    scrollback: usize,
    cursor: CursorConfig,
) -> Term<VoidListener> {
    let size = clamped(PtySize {
        cols,
        rows,
        cell_width: 0,
        cell_height: 0,
    });
    let config = engine_config(scrollback, cursor);
    let mut engine = Term::new(config, &GridSize::of(size), VoidListener);
    let mut parser: Processor = Processor::new();
    let mut found = Vec::new();
    OscTap::default().feed(bytes, &mut found);
    give(&mut parser, &mut engine, bytes, &found, |_| {});
    // What a synchronized update still holds would be shown when its time ran out.
    parser.stop_sync(&mut Guard::new(&mut engine));
    engine
}

/// What the screen and scrollback hold after `bytes`, without a program or a
/// pseudo-terminal: for checking recorded output against the engine.
pub fn replay(bytes: &[u8], cols: u16, rows: u16, scrollback: usize) -> String {
    let engine = replayed(bytes, cols, rows, scrollback, CursorConfig::default());
    rows_text(&engine, true)
}

/// What the screen shows after `bytes`, as [`Session::snapshot`] gives it, without a
/// program or a pseudo-terminal.
pub fn replay_snapshot(
    bytes: &[u8],
    cols: u16,
    rows: u16,
    scrollback: usize,
    palette: &Palette,
    cursor: CursorConfig,
) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let engine = replayed(bytes, cols, rows, scrollback, cursor);
    snapshot::fill(&engine, palette, &mut snapshot);
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_plain_and_wrapped_text() {
        assert_eq!(replay(b"hi\r\nthere", 10, 3, 0), "hi\nthere\n");
        assert_eq!(replay(b"abcdefgh", 4, 2, 0), "abcd\nefgh");
    }

    #[test]
    fn replay_scrollback_and_wide_chars() {
        assert_eq!(replay(b"1\r\n2\r\n3\r\n4", 5, 2, 100), "1\n2\n3\n4");
        assert_eq!(replay("a\u{4e2d}b".as_bytes(), 10, 1, 0), "a\u{4e2d}b");
        assert_eq!(replay("e\u{301}x".as_bytes(), 10, 1, 0), "e\u{301}x");
    }

    #[test]
    fn replay_alt_screen_is_what_is_visible() {
        assert_eq!(replay(b"main\x1b[?1049h\x1b[Halt", 10, 1, 0), "alt");
    }

    #[test]
    fn replay_keeps_only_as_much_scrollback_as_asked() {
        assert_eq!(replay(b"1\r\n2\r\n3\r\n4", 5, 2, 1), "2\n3\n4");
        assert_eq!(replay(b"1\r\n2\r\n3\r\n4", 5, 2, 0), "3\n4");
    }

    #[test]
    fn replay_shows_tabs_as_the_columns_they_span() {
        assert_eq!(replay(b"a\tb", 20, 1, 0), "a       b");
        assert_eq!(replay(b"\tx\t", 20, 1, 0), "        x");
    }

    #[test]
    fn replay_shows_what_an_unfinished_synchronized_update_holds() {
        assert_eq!(replay(b"a\x1b[?2026hb", 10, 1, 0), "ab");
    }

    #[test]
    fn replay_keeps_inner_and_leading_spaces() {
        assert_eq!(replay(b"  a  b  \r\n\r\n c", 10, 3, 0), "  a  b\n\n c");
    }

    #[test]
    fn replay_wide_character_that_does_not_fit_wraps_whole() {
        // The last column cannot hold half of a wide character; it stays empty.
        assert_eq!(replay("abc\u{4e2d}".as_bytes(), 4, 2, 0), "abc\n\u{4e2d}");
    }

    #[test]
    fn sizes_are_clamped_to_what_the_engine_can_hold() {
        let size = |cols, rows| PtySize {
            cols,
            rows,
            cell_width: 9,
            cell_height: 18,
        };
        assert_eq!(clamped(size(0, 0)), size(2, 1));
        assert_eq!(clamped(size(80, 24)), size(80, 24));
        assert_eq!(clamped(size(u16::MAX, u16::MAX)), size(MAX_COLS, MAX_ROWS));
        assert_eq!(replay(b"abc", 0, 0, 0), "c");
    }

    #[test]
    fn mouse_modes_imply_the_weaker_ones() {
        let mouse = |mode| modes_of(mode).mouse;
        let click = mouse(TermMode::MOUSE_REPORT_CLICK);
        assert!(click.click && !click.drag && !click.motion);
        let drag = mouse(TermMode::MOUSE_DRAG);
        assert!(drag.click && drag.drag && !drag.motion);
        let motion = mouse(TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE);
        assert!(motion.click && motion.drag && motion.motion && motion.sgr && !motion.utf8);
        assert!(mouse(TermMode::UTF8_MOUSE).utf8);
        assert!(!mouse(TermMode::SGR_MOUSE).any());
    }

    #[test]
    fn modes_are_read_from_the_engine() {
        assert_eq!(modes_of(TermMode::empty()), Modes::default());
        let all = modes_of(
            TermMode::ALT_SCREEN
                | TermMode::BRACKETED_PASTE
                | TermMode::FOCUS_IN_OUT
                | TermMode::ALTERNATE_SCROLL
                | TermMode::SHOW_CURSOR
                | TermMode::APP_CURSOR
                | TermMode::APP_KEYPAD,
        );
        assert!(all.alt_screen && all.bracketed_paste && all.focus_events);
        assert!(all.alternate_scroll && all.show_cursor);
        assert!(all.keys.app_cursor && all.keys.app_keypad);
        assert_eq!(all.keys.kitty, KittyFlags::empty());
        // A fresh terminal shows its cursor, wraps lines and scrolls the alternate screen.
        let fresh = modes_of(TermMode::default());
        assert!(fresh.show_cursor && fresh.alternate_scroll && !fresh.alt_screen);
    }

    #[test]
    fn keyboard_flags_are_carried_over_one_by_one() {
        let kitty = |mode| modes_of(mode).keys.kitty;
        assert_eq!(
            kitty(TermMode::DISAMBIGUATE_ESC_CODES),
            KittyFlags::DISAMBIGUATE
        );
        assert_eq!(
            kitty(TermMode::REPORT_EVENT_TYPES),
            KittyFlags::REPORT_EVENTS
        );
        assert_eq!(
            kitty(TermMode::REPORT_ALTERNATE_KEYS),
            KittyFlags::REPORT_ALTERNATES
        );
        assert_eq!(
            kitty(TermMode::REPORT_ALL_KEYS_AS_ESC),
            KittyFlags::REPORT_ALL
        );
        assert_eq!(
            kitty(TermMode::REPORT_ASSOCIATED_TEXT),
            KittyFlags::REPORT_TEXT
        );
        assert_eq!(kitty(TermMode::KITTY_KEYBOARD_PROTOCOL), KittyFlags::all());
    }

    #[test]
    fn capture_keeps_the_most_recent_bytes() {
        let mut capture = Capture::new(10);
        capture.push(b"abcdefgh");
        capture.push(b"ijklmnop");
        assert_eq!(capture.take(), b"ghijklmnop");
        assert!(capture.take().is_empty());
        capture.push(b"0123456789abcdefghij");
        capture.push(b"k");
        assert_eq!(capture.take(), b"bcdefghijk");

        let mut off = Capture::new(0);
        off.push(b"abc");
        assert!(off.take().is_empty());
    }

    fn write(end: &OwnedFd, bytes: &[u8]) {
        let written = unsafe { libc::write(end.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        assert_eq!(written, bytes.len() as isize);
    }

    /// Waits until nothing holds the other end of a pipe any more. Dropping it is
    /// not always enough: a program being started anywhere in this process holds a
    /// copy of every descriptor until it has become that program.
    fn wait_for_the_end(end: &OwnedFd) {
        let mut fds = [libc::pollfd {
            fd: end.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        let started = Instant::now();
        loop {
            // SAFETY: `fds` is one descriptor to ask about, as the count says.
            unsafe { libc::poll(fds.as_mut_ptr(), 1, 10) };
            if fds[0].revents & libc::POLLHUP != 0 {
                return;
            }
            let waited = started.elapsed();
            assert!(
                waited < Duration::from_secs(10),
                "the other end is still held"
            );
            std::thread::yield_now();
        }
    }

    /// A reader that takes its output from a pipe in place of a terminal, to set up
    /// moments that a real terminal only produces by chance.
    struct Rig {
        reader: Reader,
        term: SharedTerm,
        events: mpsc::Receiver<SessionEvent>,
    }

    /// `output` is the end of the pipe to read from; the program is a shell running
    /// `script`, which the reader collects when the pipe ends.
    fn rig(output: OwnedFd, script: &str) -> Rig {
        let size = PtySize {
            cols: 20,
            rows: 2,
            cell_width: 9,
            cell_height: 18,
        };
        let (sender, events) = mpsc::channel();
        let sink: Arc<dyn EventSink> = Arc::new(sender);
        let outbox = Arc::new(Outbox::default());
        let listener = Listener {
            sink: Arc::clone(&sink),
            outbox: Arc::clone(&outbox),
        };
        let config = engine_config(10, CursorConfig::default());
        let engine = Term::new(config, &GridSize::of(size), listener);
        let modes = modes_of(*engine.mode());
        let term: SharedTerm = Arc::new(FairMutex::new(engine));
        let colors = crate::config::Config::default().colors;
        let palette = Palette::from_config(&colors);
        let shared = Arc::new(Shared::new(size, palette, 0, modes).unwrap());
        let (_answers, answer_end) = pty::pipe().unwrap();
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .spawn()
            .unwrap();
        let reader = Reader {
            term: Arc::clone(&term),
            shared,
            outbox,
            sink,
            master: Arc::new(output),
            writer: PtyWriter::new(Arc::new(answer_end)),
            child,
            parser: Processor::new(),
            tap: OscTap::default(),
            records: Records::default(),
            reported: None,
            spare: Snapshot::default(),
        };
        Rig {
            reader,
            term,
            events,
        }
    }

    #[test]
    fn output_that_comes_together_with_the_end_is_shown_before_the_exit_is_reported() {
        let (output, program_end) = pty::pipe().unwrap();
        write(&program_end, b"last words");
        drop(program_end);
        let rig = rig(output, "exit 7");
        rig.reader.live();
        assert_eq!(rows_text(&rig.term.lock(), false), "last words\n");
        assert_eq!(
            rig.events.try_iter().collect::<Vec<_>>(),
            [SessionEvent::Wake, SessionEvent::Exited(7)]
        );
    }

    #[test]
    fn a_synchronized_update_left_open_at_the_end_is_shown() {
        let (output, program_end) = pty::pipe().unwrap();
        write(&program_end, b"\x1b[?2026hheld back");
        drop(program_end);
        let rig = rig(output, "exit 0");
        rig.reader.live();
        assert_eq!(rows_text(&rig.term.lock(), false), "held back\n");
        let events: Vec<_> = rig.events.try_iter().collect();
        assert_eq!(events.last(), Some(&SessionEvent::Exited(0)), "{events:?}");
        assert_eq!(events[events.len() - 2], SessionEvent::Wake, "{events:?}");
    }

    #[test]
    fn nothing_is_redrawn_for_output_a_synchronized_update_holds_back() {
        let (output, program_end) = pty::pipe().unwrap();
        let mut rig = rig(output, "exit 0");
        rig.reader.process(b"\x1b[?2026h");
        let _ = rig.events.try_iter().count();
        rig.reader.process(b"held back");
        assert_eq!(rig.events.try_iter().next(), None);
        assert_eq!(rows_text(&rig.term.lock(), false), "\n");
        rig.reader.process(b"\x1b[?2026l");
        assert_eq!(
            rig.events.try_iter().collect::<Vec<_>>(),
            [SessionEvent::Wake]
        );
        assert_eq!(rows_text(&rig.term.lock(), false), "held back\n");
        drop(program_end);
        rig.reader.live();
    }

    #[test]
    fn reading_returns_what_is_ready_without_waiting_for_more() {
        let (read_end, write_end) = pty::pipe().unwrap();
        let mut buffer = [0u8; 8];
        write(&write_end, b"abc");
        assert_eq!(
            read_available(read_end.as_raw_fd(), &mut buffer),
            (3, false)
        );
        assert_eq!(&buffer[..3], b"abc");
        // More than fits is left for the next call.
        write(&write_end, b"0123456789");
        assert_eq!(
            read_available(read_end.as_raw_fd(), &mut buffer),
            (8, false)
        );
        assert_eq!(&buffer, b"01234567");
        assert_eq!(
            read_available(read_end.as_raw_fd(), &mut buffer),
            (2, false)
        );
    }

    #[test]
    fn reading_reports_the_end_together_with_the_last_bytes() {
        let (read_end, write_end) = pty::pipe().unwrap();
        let mut buffer = [0u8; 8];
        write(&write_end, b"last");
        drop(write_end);
        wait_for_the_end(&read_end);
        assert_eq!(read_available(read_end.as_raw_fd(), &mut buffer), (4, true));
        assert_eq!(&buffer[..4], b"last");
        assert_eq!(read_available(read_end.as_raw_fd(), &mut buffer), (0, true));
    }

    #[test]
    fn readiness_is_checked_within_the_time_given() {
        let (read_end, write_end) = pty::pipe().unwrap();
        let fd = read_end.as_raw_fd();
        assert!(!is_readable(fd, Duration::ZERO));
        let started = Instant::now();
        assert!(!is_readable(fd, Duration::from_millis(30)));
        assert!(started.elapsed() >= Duration::from_millis(30));
        write(&write_end, b"x");
        assert!(is_readable(fd, Duration::ZERO));
        // The other end going away counts: there is an end to read.
        let (read_end, write_end) = pty::pipe().unwrap();
        drop(write_end);
        assert!(is_readable(read_end.as_raw_fd(), Duration::from_secs(5)));
    }

    #[test]
    fn waits_are_rounded_up_to_whole_milliseconds() {
        assert_eq!(millis(Duration::ZERO), 0);
        assert_eq!(millis(Duration::from_micros(1)), 1);
        assert_eq!(millis(Duration::from_micros(1000)), 1);
        assert_eq!(millis(Duration::from_micros(1001)), 2);
        assert_eq!(millis(Duration::from_secs(u64::MAX)), libc::c_int::MAX);
    }

    #[test]
    fn titles_lose_control_characters() {
        assert_eq!(clean("a\u{9b}b\u{7f}c\u{1b}d"), "abcd");
        assert_eq!(clean("caf\u{e9} \u{2713}"), "caf\u{e9} \u{2713}");
    }

    #[test]
    fn pixel_sizes_never_overflow_what_the_engine_multiplies() {
        let size = PtySize {
            cols: 2000,
            rows: 1000,
            cell_width: 500,
            cell_height: 900,
        };
        let window = window_size(size);
        assert_eq!((window.num_cols, window.num_lines), (2000, 1000));
        assert!(window.num_cols.checked_mul(window.cell_width).is_some());
        assert!(window.num_lines.checked_mul(window.cell_height).is_some());
        let usual = window_size(PtySize {
            cols: 80,
            rows: 24,
            cell_width: 9,
            cell_height: 18,
        });
        assert_eq!((usual.cell_width, usual.cell_height), (9, 18));
    }

    #[test]
    fn a_window_runs_the_shell_of_the_config_or_the_program_given() {
        let size = PtySize {
            cols: 100,
            rows: 30,
            cell_width: 9,
            cell_height: 18,
        };
        let mut config = crate::config::Config::default();
        config.scrollback.lines = 1234;
        config.colors.foreground = crate::config::Rgb::new(1, 2, 3);
        config.cursor = CursorConfig {
            style: CursorStyle::Beam,
            blink: true,
        };
        let cwd = Some(std::path::PathBuf::from("/usr"));

        // The login shell, with the config's arguments.
        let login = SessionOptions::for_window(&config, size, cwd.clone(), None);
        assert_eq!(login.spawn.program, pty::login_shell());
        assert_eq!(login.spawn.args, ["-l"]);
        assert_eq!((login.spawn.size, &login.spawn.cwd), (size, &cwd));
        assert!(login.spawn.env.is_empty() && login.spawn.unset.is_empty());
        assert_eq!(login.scrollback, 1234);
        assert_eq!(login.palette, Palette::from_config(&config.colors));
        assert_eq!(login.cursor, config.cursor);
        // A window keeps none of the output for itself.
        assert_eq!(login.capture_raw, 0);
        // A program of nothing but spaces is no program.
        config.shell.program = "  ".into();
        let blank = SessionOptions::for_window(&config, size, None, None);
        assert_eq!(blank.spawn.program, pty::login_shell());

        // The config's shell, with its arguments.
        config.shell.program = "/bin/sh".into();
        config.shell.args = vec!["-c".into(), "echo hi".into()];
        let configured = SessionOptions::for_window(&config, size, None, None);
        assert_eq!(configured.spawn.program, "/bin/sh");
        assert_eq!(configured.spawn.args, ["-c", "echo hi"]);
        assert_eq!(configured.spawn.cwd, None);

        // A program given wins, and takes none of the shell's arguments.
        let given = Some(("/usr/bin/env".to_string(), vec!["A=1".to_string()]));
        let given = SessionOptions::for_window(&config, size, None, given);
        assert_eq!(given.spawn.program, "/usr/bin/env");
        assert_eq!(given.spawn.args, ["A=1"]);
        let bare = Some(("/bin/cat".to_string(), Vec::new()));
        let bare = SessionOptions::for_window(&config, size, None, bare);
        assert_eq!(bare.spawn.program, "/bin/cat");
        assert!(bare.spawn.args.is_empty());
        assert_eq!(bare.scrollback, 1234);
    }
}

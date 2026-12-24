//! One window's terminal: its session, what it is drawn with, and when it is drawn.
//! No winit type is named here, so all of it can be tested without a window.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use termy::config::{Colors, Config};
use termy::input::{
    Action, Bindings, Clicks, Key, KeyAction, KeyInput, Mods, MouseButton, MouseInput, MouseKind,
    Wheel, WheelDelta, encode_key, encode_mouse, encode_paste, join_paths,
};
use termy::links::{self, Target};
use termy::platform;
use termy::platform::Layer;
use termy::pty::PtySize;
use termy::render::{Geometry, Image, Renderer, View};
use termy::session::palette::Palette;
use termy::session::snapshot::{Cell, CellFlags, Underline};
use termy::session::{
    Find, Mailbox, ProgramState, ProgramStatus, Scroll, SelectionKind, Session, Side, Snapshot,
    ViewPoint,
};
use unicode_width::UnicodeWidthChar;

use super::renderers::Renderers;
use super::title::{Editor, Title};
use super::trace;

/// The time between frames when the display's is not known: 60 a second.
pub const REFRESH: Duration = Duration::from_micros(16_667);

/// How far, in points each way, the presses of a double or triple click may be
/// from each other.
const CLICK_SLACK: f64 = 4.0;

/// How often a selection dragged past the top or the bottom scrolls another line.
const DRAG_SCROLL: Duration = Duration::from_millis(50);

/// How long a blinking cursor shows, and how long it hides.
const BLINK: Duration = Duration::from_millis(600);

/// The smallest and the largest font a tab is zoomed to.
const FONT_SIZES: (f32, f32) = (6.0, 72.0);

/// Maximum age of a file answer or outstanding click.
const KNOWN_FOR: Duration = Duration::from_secs(2);

/// How many answers about files are kept at most.
const MOST_KNOWN: usize = 64;

/// The shape the pointer has over the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pointer {
    /// An I-beam: the mouse selects text.
    Text,
    /// An arrow: the program takes the mouse.
    Arrow,
    /// A hand: Cmd is held over a link, which a click opens.
    Hand,
}

/// What a link opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// An address the system opens: web, mail, file transfer.
    Url(String),
    /// A file that is there, at a line and column when they were written after it.
    File {
        path: PathBuf,
        line: Option<u32>,
        column: Option<u32>,
    },
}

/// The link the pointer is over while Cmd is held.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hovered {
    cells: Underlined,
    opening: Opening,
}

/// The cells of a hovered link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Underlined {
    /// Every cell of the OSC 8 link with this index.
    Link(u32),
    /// The cells from the first, as the snapshot holds them, up to the second.
    Cells(usize, usize),
}

/// What [`Tab::frame`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// A frame was drawn and presented.
    Drawn,
    /// There is something new, and the frame for it is due then.
    NotBefore(Instant),
    /// Nothing to draw now: nothing new, or the window shows nothing, or the frame
    /// waits for the session to hand over its screen.
    Nothing,
}

/// What the window has to do about the news a tab took.
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    /// The window's new title.
    pub title: Option<String>,
    /// The program has exited: the window closes.
    pub close: bool,
    /// The selected text that was asked for.
    pub copied: Option<String>,
    /// What the program wants on the clipboard.
    pub clipboard: Option<String>,
    /// The program wrote something.
    pub redraw: bool,
    /// The program asked for the user: it rang, asked for attention, or said it is
    /// blocked on the user, done or failed.
    pub attention: bool,
}

type Lookup = (PathBuf, bool); // path and whether it has to be a directory
type Answer = (Lookup, bool);

/// One window's terminal.
pub struct Tab {
    session: Arc<Session>,
    mailbox: Arc<Mailbox>,
    renderers: Rc<Renderers>,
    renderer: Rc<RefCell<Renderer>>,
    bindings: Rc<Bindings>,
    config: Rc<Config>,
    layer: Layer,
    /// The screen as it was last drawn.
    retained: termy::session::WindowSnapshot,
    /// The drawing area in pixels, and the pixels a point of its display.
    size: (u32, u32),
    scale: f64,
    font_size: f32,
    focused: bool,
    shown: bool,
    /// There is something to draw that is not drawn yet.
    wanted: bool,
    refresh: Duration,
    /// Permit one low-latency redraw after typing, even during a flood.
    input_pending: bool,
    /// When the last frame was drawn.
    last: Option<Instant>,
    frames: u64,
    #[cfg(feature = "automation")]
    pub(super) submitted_row: String,
    #[cfg(feature = "automation")]
    pub(super) submitted_screen: Option<String>,
    title: Title,
    rename: Option<Editor>,
    /// One check after submitting a command for shells without OSC 7.
    check_folder: Option<Instant>,
    /// The folder the shell said it is in (OSC 7), as it said it.
    directory: Option<PathBuf>,
    /// The message on the bottom row, which the grid gives up while it is there.
    message: Option<String>,
    search: Option<String>,
    /// The program asked for the user while the tab did not have the keyboard.
    marked: bool,
    /// The link under the pointer while Cmd is held, and where the pointer was and
    /// whether Cmd was held when it was found.
    hovered: Option<Hovered>,
    hovered_at: Option<(ViewPoint, bool)>,
    /// A link Cmd+clicked, for the app to open.
    opening: Option<Opening>,
    /// The left button went down on a link: its letting go is the link's too.
    swallowed: bool,
    checker: links::Checker,
    // None means a worker is already looking. Only the UI touches the map.
    known: RefCell<HashMap<Lookup, Option<(bool, Instant)>>>,
    answers: (mpsc::Sender<Answer>, mpsc::Receiver<Answer>),
    pending_click: Option<(ViewPoint, Hovered, Instant)>,
    /// What an input method is putting together.
    composing: Option<String>,
    /// Keys held down that a shortcut took: their letting go is the shortcut's too.
    taken: HashSet<Key>,
    /// What the pointer is doing.
    pointing: Pointing,
    /// The cursor shows: off half the time while it blinks.
    cursor_on: bool,
    /// When a blinking cursor shows or hides next.
    blink_at: Option<Instant>,
    /// The key press and the session redraw count at that instant.
    traced_key: Option<(Instant, u64)>,
}

/// The pointer and its buttons.
struct Pointing {
    /// Where the pointer is, in pixels of the drawing area.
    at: (f64, f64),
    /// The cell it was last over: movement is told when the cell changes.
    cell: Option<ViewPoint>,
    /// The button held that the program was told of.
    reported: Option<MouseButton>,
    /// The left button is down selecting.
    selecting: Option<Press>,
    clicks: Clicks,
    wheel: Wheel,
    /// When a selection dragged past an edge scrolls next.
    tick: Option<Instant>,
}

/// Where a selection began.
#[derive(Clone, Copy)]
struct Press {
    at: ViewPoint,
    count: u8,
    shift: bool,
}

impl Tab {
    /// A tab of `size` pixels at `scale` pixels a point, drawing into `layer`. The
    /// program is told the grid that fits, should it be another than it has.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: Arc<Session>,
        mailbox: Arc<Mailbox>,
        renderers: Rc<Renderers>,
        bindings: Rc<Bindings>,
        config: Rc<Config>,
        layer: Layer,
        size: (u32, u32),
        scale: f64,
    ) -> Result<Tab, String> {
        let font_size = config.font.size;
        let renderer = renderers.get(font_size, scale)?;
        let mut tab = Tab {
            session,
            mailbox,
            renderers,
            renderer,
            bindings,
            config,
            layer,
            retained: termy::session::WindowSnapshot::default(),
            size,
            scale,
            font_size,
            focused: false,
            shown: true,
            wanted: true,
            refresh: REFRESH,
            input_pending: false,
            last: None,
            frames: 0,
            #[cfg(feature = "automation")]
            submitted_row: String::new(),
            #[cfg(feature = "automation")]
            submitted_screen: std::env::var_os("TERMY_TRACE_SCREEN")
                .filter(|value| value == "1")
                .map(|_| String::new()),
            title: Title::default(),
            rename: None,
            check_folder: None,
            directory: None,
            message: None,
            search: None,
            marked: false,
            hovered: None,
            hovered_at: None,
            opening: None,
            swallowed: false,
            checker: links::Checker::new(4),
            known: RefCell::new(HashMap::new()),
            answers: mpsc::channel(),
            pending_click: None,
            composing: None,
            taken: HashSet::new(),
            pointing: Pointing {
                at: (0.0, 0.0),
                cell: None,
                reported: None,
                selecting: None,
                clicks: Clicks::new(platform::double_click_interval()),
                wheel: Wheel::default(),
                tick: None,
            },
            cursor_on: true,
            blink_at: None,
            traced_key: None,
        };
        tab.refresh_folder();
        tab.fit();
        Ok(tab)
    }

    /// Takes the session's news: marks the window for a frame when the screen
    /// changed, and says what the window has to do.
    pub fn mail(&mut self) -> Changes {
        let mail = self.mailbox.take();
        if mail.redraw || mail.blinking_changed {
            self.wanted = true;
        }
        let mut retitled = false;
        if let Some(title) = mail.title {
            self.title.window = title;
            retitled = true;
        }
        if let Some(tab_title) = mail.tab_title {
            self.title.tab = Some(tab_title).filter(|title| !title.is_empty());
            retitled = true;
        }
        if let Some(directory) = mail.working_directory {
            self.directory = links::file_url_path(&directory)
                .or_else(|| directory.starts_with('/').then_some(directory))
                .map(PathBuf::from);
            if let Some(folder) = &self.directory {
                // Start the asynchronous check for opening files and new tabs.
                // Displaying just the folder name need not wait for the result.
                self.lookup(folder, true);
                self.check_folder = None;
            }
            retitled = true;
        }
        if let Some(status) = &mail.status {
            retitled |= self
                .title
                .set_agent(status.as_ref().and_then(|s| s.app.as_deref()));
        }
        if retitled && self.title.custom.is_none() {
            self.refresh_folder();
        }
        let mut changed = false;
        while let Ok((key, exists)) = self.answers.1.try_recv() {
            self.known
                .get_mut()
                .insert(key, Some((exists, Instant::now())));
            changed = true;
        }
        if changed {
            self.rehover();
            if let Some((cell, expected, when)) = self.pending_click.take() {
                if when.elapsed() < KNOWN_FOR && self.candidate(cell).as_ref() == Some(&expected) {
                    match self.available(&expected) {
                        Some(true) => self.opening = Some(expected.opening),
                        None => self.pending_click = Some((cell, expected, when)),
                        _ => (),
                    }
                }
            }
        }
        let wants_the_user = |status: &Option<ProgramStatus>| {
            status.as_ref().is_some_and(|status| {
                matches!(
                    status.state,
                    ProgramState::Blocked(_) | ProgramState::Done | ProgramState::Error
                )
            })
        };
        Changes {
            title: (retitled && self.title.custom.is_none()).then(|| self.title()),
            close: mail.exited.is_some(),
            copied: mail.copied,
            clipboard: mail.clipboard,
            redraw: mail.redraw,
            attention: mail.bell
                || mail.attention.is_some()
                || mail.status.as_ref().is_some_and(wants_the_user),
        }
    }

    /// Draw at the display rate while streaming. A key gets one earlier
    /// opportunity, bounded to avoid a busy loop under key repeat.
    pub fn frame(&mut self, now: Instant) -> Frame {
        if !self.wanted {
            return Frame::Nothing;
        }
        if !self.shown || self.size.0 == 0 || self.size.1 == 0 {
            self.mailbox.defer_redraw(true);
            return Frame::Nothing;
        }
        let spacing = if self.input_pending {
            self.refresh.min(Duration::from_millis(4))
        } else {
            self.refresh
        };
        if let Some(next) = self.last.map(|last| last + spacing) {
            if now < next {
                self.mailbox.defer_redraw(true);
                return Frame::NotBefore(next);
            }
        }
        // Acquire first. If Metal blocks, take the newest screen after the
        // wait so output that arrived meanwhile can make this presentation.
        // None to be had: the system is behind. The frame comes a little later.
        let asked = Instant::now();
        let Some(drawable) = self.layer.next() else {
            return Frame::NotBefore(now + self.refresh);
        };
        let waited = asked.elapsed();
        // A pending frame can cover an echo without a second trip through mail().
        let redraws = self.mailbox.defer_redraw(false);
        if !self.session.update_window(&mut self.retained) {
            // The session hands its screen over after the output it is parsing, and
            // says so: the frame is drawn then.
            self.wanted = false;
            return Frame::Nothing;
        }
        self.rehover();
        let view = self.view();
        let shared = Rc::clone(&self.renderer);
        let mut renderer = shared.borrow_mut();
        let commands = {
            let shown = self.shown();
            renderer.draw_window(&shown, view, &drawable.texture(), shown.damage)
        };
        let Some(commands) = commands else {
            drop(renderer);
            self.wanted = false;
            return Frame::Nothing;
        };
        drawable.present(&commands);
        // Test instrumentation only. A newer snapshot can exist without
        // having made it to a drawable yet.
        #[cfg(feature = "automation")]
        if trace::keys() && !renderer.unfinished() {
            self.submitted_row.clear();
            self.submitted_row.extend(
                self.retained
                    .screen
                    .cells
                    .iter()
                    .take(self.retained.screen.cols)
                    .map(|cell| cell.c),
            );
        }
        #[cfg(feature = "automation")]
        if let Some(text) = self
            .submitted_screen
            .as_mut()
            .filter(|_| !renderer.unfinished())
        {
            text.clear();
            for line in self
                .retained
                .screen
                .cells
                .chunks(self.retained.screen.cols.max(1))
            {
                for cell in line {
                    if cell.flags.contains(CellFlags::WIDE_SPACER) {
                        continue;
                    }
                    if let Some(cluster) = self.retained.screen.cluster(cell) {
                        text.push_str(cluster);
                    } else {
                        text.push(cell.c);
                    }
                }
                text.truncate(text.trim_end_matches(' ').len());
                text.push('\n');
            }
        }
        if let Some((pressed, _)) = self.traced_key.filter(|(_, before)| *before != redraws) {
            trace::key_shown(pressed.elapsed(), waited);
            self.traced_key = None;
        }
        // Characters drawn for the first time can be left out for want of time: the
        // next frame draws them.
        let unfinished = renderer.unfinished();
        drop(renderer);
        self.wanted = unfinished;
        self.input_pending = false;
        // A late drawable means the compositor is still consuming the
        // previous frame. Do not immediately block the event loop again.
        self.last = Some(
            if self.last.is_some() && waited > Duration::from_millis(1) {
                now + waited
            } else {
                now
            },
        );
        self.frames += 1;
        Frame::Drawn
    }

    /// The window has another size or is on a display of another scale: the layer,
    /// the grid and the program follow, with a renderer for the new scale.
    pub fn resized(&mut self, size: (u32, u32), scale: f64) {
        if scale != self.scale && scale.is_finite() && scale > 0.0 {
            match self.renderers.get(self.font_size, scale) {
                Ok(renderer) => {
                    self.renderer = renderer;
                    self.scale = scale;
                }
                // Drawn as before, at the scale there is a renderer for.
                Err(error) => eprintln!("termy: {error}"),
            }
        }
        self.size = size;
        self.layer.resize(size, self.scale);
        self.fit();
    }

    /// Whether the window has the keyboard: the cursor is full when it has, hollow
    /// when it has not.
    pub fn set_focused(&mut self, focused: bool) {
        if focused != self.focused {
            self.focused = focused;
            self.wanted = true;
            if self.session.modes().focus_events {
                let report: &'static [u8] = if focused { b"\x1b[I" } else { b"\x1b[O" };
                self.session.write(report);
            }
        }
    }

    /// Does what a shortcut's action asks of the tab; false when it is not the
    /// tab's to do.
    pub fn perform(&mut self, action: &Action) -> bool {
        match action {
            Action::ScrollPageUp => self.scroll(Scroll::PageUp),
            Action::ScrollPageDown => self.scroll(Scroll::PageDown),
            Action::ScrollToTop => self.scroll(Scroll::Top),
            Action::ScrollToBottom => self.scroll(Scroll::Bottom),
            Action::RenameTab => {
                if self.rename.is_none() {
                    self.rename = Some(Editor::new(self.title.name()));
                    self.composing = None;
                    self.wanted = true;
                }
            }
            Action::Find => {
                self.search = Some(String::new());
                self.session.clear_selection();
                self.fit();
            }
            Action::Clear => {
                self.session.clear();
                self.wanted = true;
            }
            Action::FontBigger => {
                let size = (self.font_size + 1.0).min(FONT_SIZES.1);
                self.zoom(size.max(self.font_size));
            }
            Action::FontSmaller => {
                let size = (self.font_size - 1.0).max(FONT_SIZES.0);
                self.zoom(size.min(self.font_size));
            }
            Action::FontReset => self.zoom(self.config.font.size),
            Action::Copy => self.copy(),
            _ => return false,
        }
        true
    }

    fn scroll(&mut self, scroll: Scroll) {
        self.session.scroll(scroll);
        self.wanted = true;
    }

    /// Draws with another font size. The window keeps its size: the grid follows
    /// the cell.
    fn zoom(&mut self, size: f32) {
        if size == self.font_size {
            return;
        }
        match self.renderers.get(size, self.scale) {
            Ok(renderer) => {
                self.renderer = renderer;
                self.font_size = size;
                self.fit();
            }
            // Drawn as before.
            Err(error) => eprintln!("termy: {error}"),
        }
    }

    /// Shows and hides a blinking cursor, each for [`BLINK`], while the window has
    /// the keyboard; a frame for each change and none between. When to call again:
    /// `None` while the cursor does not blink.
    pub fn blink(&mut self, now: Instant) -> Option<Instant> {
        let blinks = self.shown
            && self.focused
            && self
                .retained
                .screen
                .cursor
                .is_some_and(|cursor| cursor.blinking);
        if !blinks {
            if !self.cursor_on {
                self.cursor_on = true;
                self.wanted = true;
            }
            self.blink_at = None;
            return None;
        }
        let at = *self.blink_at.get_or_insert(now + BLINK);
        if now >= at {
            self.cursor_on = !self.cursor_on;
            self.wanted = true;
            self.blink_at = Some(now + BLINK);
        }
        self.blink_at
    }

    /// Whether anything of the window can be seen: nothing is drawn while it cannot
    /// (it is covered or minimized), and what is new is drawn when it can again.
    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    /// The time between two frames: that of the window's display.
    pub fn set_refresh(&mut self, interval: Duration) {
        self.refresh = interval;
    }

    fn edit_search(&mut self, text: &str) {
        let Some(query) = &mut self.search else {
            return;
        };
        let room = 256usize.saturating_sub(query.chars().count());
        query.extend(text.chars().filter(|c| !c.is_control()).take(room));
        self.session.find(query, Find::Latest);
        self.wanted = true;
    }

    fn search_key(&mut self, input: KeyInput) -> Option<Action> {
        if input.action == KeyAction::Release {
            self.taken.remove(&input.key);
            return None;
        }
        self.taken.insert(input.key);
        match input.key {
            Key::Escape => {
                self.search = None;
                self.composing = None;
                self.session.clear_selection();
                self.fit();
            }
            Key::Backspace => {
                self.search.as_mut()?.pop();
                self.edit_search("");
            }
            Key::Enter | Key::Char('g')
                if input.key == Key::Enter || input.mods.contains(Mods::SUPER) =>
            {
                let direction = if input.mods.contains(Mods::SHIFT) {
                    Find::Newer
                } else {
                    Find::Older
                };
                self.session.find(self.search.as_deref()?, direction);
            }
            _ => {
                if let Some(action) = self.shortcut(&input) {
                    if !matches!(action, Action::Send(_)) {
                        return Some(action);
                    }
                } else if let Some(text) = input.text {
                    self.edit_search(&text);
                }
            }
        }
        None
    }

    pub fn renaming(&self) -> bool {
        self.rename.is_some()
    }

    fn rename_key(&mut self, input: KeyInput) -> Option<Action> {
        if input.action == KeyAction::Release {
            self.taken.remove(&input.key);
            return None;
        }
        self.taken.insert(input.key);
        self.wanted = true;
        match input.key {
            Key::Enter | Key::Keypad(termy::input::Keypad::Enter) => {
                self.title.custom = self.rename.take()?.finish();
                if self.title.custom.is_none() {
                    self.refresh_folder();
                }
                self.composing = None;
            }
            Key::Escape => {
                self.rename = None;
                self.composing = None;
            }
            _ => {
                if let Some(action) = self.shortcut(&input) {
                    match action {
                        Action::Send(_) => {}
                        Action::Paste
                        | Action::NextTab
                        | Action::PreviousTab
                        | Action::GoToTab(_)
                        | Action::NewTab
                        | Action::NewWindow
                        | Action::CloseTab => return Some(action),
                        _ => return None,
                    }
                }
                self.rename
                    .as_mut()?
                    .edit(input.key, input.mods, input.text.as_deref());
            }
        }
        None
    }

    /// A key: a shortcut wins, and what it sends is written here; a shortcut's
    /// action that is not the tab's to do is given back. Any other key goes to the
    /// program as the program asked for keys, and the view goes back to the bottom.
    pub fn key(&mut self, input: KeyInput) -> Option<Action> {
        if self.rename.is_some() {
            return self.rename_key(input);
        }
        if self.search.is_some() {
            return self.search_key(input);
        }
        if trace::keys() && input.action != KeyAction::Release && self.traced_key.is_none() {
            self.traced_key = Some((Instant::now(), self.mailbox.redraws()));
        }
        if input.action == KeyAction::Release {
            if self.taken.remove(&input.key) {
                return None;
            }
        } else if let Some(action) = self.shortcut(&input) {
            self.taken.insert(input.key);
            return match action {
                Action::Send(bytes) => {
                    self.type_in(bytes);
                    None
                }
                action => Some(action),
            };
        }
        let bytes = encode_key(&input, self.session.modes().keys)?;
        self.type_in(bytes);
        None
    }

    /// The shortcut a key is: by its character, or, for a character outside ASCII
    /// that has none (a letter of another alphabet), by the US key at its place, so
    /// that Cmd+C copies on a Russian layout and Cmd+0 resets the font on a French one.
    fn shortcut(&self, input: &KeyInput) -> Option<Action> {
        let own = self.bindings.get(input.mods, input.key);
        let at_its_place = || match (input.key, input.base) {
            (Key::Char(c), Some(base)) if !c.is_ascii() => {
                self.bindings.get(input.mods, Key::Char(base))
            }
            _ => None,
        };
        own.or_else(at_its_place).cloned()
    }

    /// Writes what was typed, and goes back to the bottom to show what it does. A
    /// blinking cursor shows, and starts over.
    fn type_in(&mut self, bytes: Vec<u8>) {
        self.input_pending = true;
        if self.directory.is_none()
            && self.title.custom.is_none()
            && (bytes.contains(&b'\r') || bytes.contains(&b'\n'))
        {
            self.check_folder = Some(Instant::now() + Duration::from_millis(150));
        }
        self.session.write(bytes);
        self.session.scroll(Scroll::Bottom);
        if self.retained.screen.scrolled_back > 0 || !self.cursor_on {
            self.wanted = true;
        }
        self.cursor_on = true;
        self.blink_at = None;
    }

    /// Asks the session for the selected text: it comes back as `Changes::copied`.
    /// Nothing selected, nothing comes.
    pub fn copy(&mut self) {
        self.session.copy_selection();
    }

    /// Pastes `text`: bracketed when the program asked for that, so that it cannot
    /// be taken for typing; otherwise with its line breaks as Enter sends them.
    pub fn paste(&mut self, text: &str) {
        if self.rename.is_some() || self.search.is_some() {
            return self.text_typed(text);
        }
        let bracketed = self.session.modes().bracketed_paste;
        self.type_in(encode_paste(text, bracketed));
    }

    /// Pastes files: their paths quoted, joined by spaces, with a space after the
    /// last, as Terminal does for a drop.
    pub fn paste_paths(&mut self, paths: &[PathBuf]) {
        let paths: Vec<String> = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        self.paste(&format!("{} ", join_paths(&paths)));
    }

    /// Pastes nothing, which an agent takes for "read the picture on the clipboard":
    /// an empty bracketed paste. Without bracketed paste, nothing at all.
    pub fn paste_empty(&mut self) {
        if self.rename.is_some() || self.search.is_some() {
            return;
        }
        if self.session.modes().bracketed_paste {
            self.type_in(encode_paste("", true));
        }
    }

    /// Text an input method put together: it goes to the program as it is.
    pub fn text_typed(&mut self, text: &str) {
        if let Some(edit) = &mut self.rename {
            edit.insert(text);
            self.wanted = true;
            return;
        }
        if self.search.is_some() {
            return self.edit_search(text);
        }
        self.type_in(text.as_bytes().to_vec());
    }

    /// What an input method is putting together: it is shown at the cursor,
    /// underlined, and typed when it is done. Empty ends it.
    pub fn composing(&mut self, text: &str) {
        self.composing = Some(text.to_owned()).filter(|text| !text.is_empty());
        self.wanted = true;
    }

    /// The pointer moved to `x`, `y`, in pixels of the drawing area.
    pub fn pointer_moved(&mut self, x: f64, y: f64, mods: Mods, now: Instant) {
        self.pointing.at = (x, y);
        let (cell, side) = self.cell_at_pointer();
        let moved = self.pointing.cell != Some(cell);
        self.pointing.cell = Some(cell);
        if self.pointing.selecting.is_some() {
            self.session.select_to(cell, side);
            self.wanted = true;
            if self.edge() == 0 {
                self.pointing.tick = None;
            } else if self.pointing.tick.is_none() {
                self.scroll_towards_edge();
                self.pointing.tick = Some(now + DRAG_SCROLL);
            }
        } else if moved && self.reporting(mods) {
            let button = self.pointing.reported.unwrap_or(MouseButton::None);
            self.report(button, MouseKind::Motion, mods, cell);
        }
        self.hover(mods.contains(Mods::SUPER));
    }

    /// A button went down or up where the pointer is.
    pub fn button(&mut self, button: MouseButton, pressed: bool, mods: Mods, now: Instant) {
        // A press with Cmd on a link opens it, and it and its letting go are the
        // link's alone.
        if button == MouseButton::Left {
            if pressed && mods.contains(Mods::SUPER) {
                self.pending_click = None;
                let cell = self.cell_at_pointer().0;
                if let Some(candidate) = self.candidate(cell) {
                    match self.available(&candidate) {
                        Some(true) => self.opening = Some(candidate.opening),
                        None => self.pending_click = Some((cell, candidate, now)),
                        Some(false) => (),
                    }
                    if self.opening.is_some() || self.pending_click.is_some() {
                        self.swallowed = true;
                        return;
                    }
                }
            } else if !pressed && std::mem::take(&mut self.swallowed) {
                return;
            }
        }
        let (cell, side) = self.cell_at_pointer();
        // The program hears a button it was told of let go, whatever the modifiers
        // are by then: it would otherwise drag with it held from then on.
        if !pressed && self.pointing.reported == Some(button) {
            self.report(button, MouseKind::Release, mods, cell);
            self.pointing.reported = None;
            return;
        }
        // A selection under way keeps the button until it is let go.
        if self.pointing.selecting.is_none() && self.reporting(mods) {
            let kind = if pressed {
                MouseKind::Press
            } else {
                MouseKind::Release
            };
            self.report(button, kind, mods, cell);
            self.pointing.reported = pressed.then_some(button);
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        if pressed {
            let count = self
                .pointing
                .clicks
                .press(self.pointing.at, CLICK_SLACK * self.scale, now);
            // Shift moves the end of the selection there is; where the program takes
            // the mouse, Shift is what selects at all, and starts a selection.
            let shift = mods.contains(Mods::SHIFT) && !self.session.modes().mouse.any();
            match count {
                1 if shift => self.session.select_to(cell, side),
                1 => self.session.select(SelectionKind::Cells, cell, side),
                2 => self.session.select(SelectionKind::Words, cell, side),
                _ => self.session.select(SelectionKind::Lines, cell, side),
            }
            self.pointing.selecting = Some(Press {
                at: cell,
                count,
                shift,
            });
        } else if let Some(press) = self.pointing.selecting.take() {
            self.pointing.tick = None;
            if press.count == 1 && !press.shift && press.at == cell {
                // A click selects nothing.
                self.session.clear_selection();
            } else if self.config.mouse.copy_on_select {
                self.session.copy_selection();
            }
        }
        self.wanted = true;
    }

    /// The wheel turned, or a trackpad was swept, over the pointer's cell.
    pub fn wheel(&mut self, delta: WheelDelta, mods: Mods) {
        let lines = self.pointing.wheel.lines(delta, self.geometry().cell.1);
        if lines == 0 {
            return;
        }
        let (cell, _) = self.cell_at_pointer();
        let modes = self.session.modes();
        let times = lines.unsigned_abs() as usize;
        if self.reporting(mods) {
            let button = if lines > 0 {
                MouseButton::WheelUp
            } else {
                MouseButton::WheelDown
            };
            let input = MouseInput {
                button,
                kind: MouseKind::Press,
                mods,
                col: cell.col,
                row: cell.row,
            };
            if let Some(report) = encode_mouse(&input, modes.mouse) {
                self.session.write(report.repeat(times));
            }
        } else if modes.alt_screen && modes.alternate_scroll {
            // A program of the whole screen has no history: it gets the arrow keys.
            let key = if lines > 0 { Key::Up } else { Key::Down };
            if let Some(bytes) = encode_key(&KeyInput::press(key, Mods::empty()), modes.keys) {
                self.session.write(bytes.repeat(times));
            }
        } else {
            self.session.scroll(Scroll::Lines(lines));
            self.wanted = true;
        }
    }

    /// The shape the pointer should have.
    pub fn pointer(&self) -> Pointer {
        if self.hovered.is_some() {
            Pointer::Hand
        } else if self.session.modes().mouse.any() {
            Pointer::Arrow
        } else {
            Pointer::Text
        }
    }

    /// While a selection is dragged past the top or the bottom, scrolls a line
    /// towards that side when it is time; when to call again.
    pub fn drag_tick(&mut self, now: Instant) -> Option<Instant> {
        let tick = self.pointing.tick?;
        if self.pointing.selecting.is_none() || self.edge() == 0 {
            self.pointing.tick = None;
            return None;
        }
        if now < tick {
            return Some(tick);
        }
        self.scroll_towards_edge();
        let (cell, side) = self.cell_at_pointer();
        self.session.select_to(cell, side);
        self.wanted = true;
        let next = now + DRAG_SCROLL;
        self.pointing.tick = Some(next);
        Some(next)
    }

    /// The cell under the pointer, the nearest when it is outside the grid, and the
    /// half of it.
    fn cell_at_pointer(&self) -> (ViewPoint, Side) {
        let (cols, rows) = self.grid();
        let (x, y) = self.pointing.at;
        self.geometry().cell_at(x, y, cols.into(), rows.into())
    }

    /// Whether the pointer is above the grid (-1), below it (1), or neither.
    fn edge(&self) -> i32 {
        let rows = self.grid().1;
        self.geometry()
            .above_or_below(self.pointing.at.1, rows.into())
    }

    /// Scrolls a line towards the edge the pointer is past: back into the history
    /// above the grid, forward below it.
    fn scroll_towards_edge(&mut self) {
        let edge = self.edge();
        if edge != 0 {
            self.session.scroll(Scroll::Lines(-edge));
            self.wanted = true;
        }
    }

    /// Whether the program is told about the mouse: it asked, and neither Shift nor
    /// Option keeps the mouse for selecting.
    fn reporting(&self, mods: Mods) -> bool {
        self.session.modes().mouse.any() && !mods.intersects(Mods::SHIFT | Mods::ALT)
    }

    /// Tells the program of the mouse, as it asked to be told.
    fn report(&mut self, button: MouseButton, kind: MouseKind, mods: Mods, at: ViewPoint) {
        let input = MouseInput {
            button,
            kind,
            mods,
            col: at.col,
            row: at.row,
        };
        if let Some(report) = encode_mouse(&input, self.session.modes().mouse) {
            self.session.write(report);
        }
    }

    /// Where the input method's window goes: the cursor's cell, in pixels from the
    /// top left of the drawing area (left, top, width, height).
    pub fn cursor_rect(&mut self) -> (u32, u32, u32, u32) {
        let at = self
            .shown()
            .cursor
            .map_or(ViewPoint { row: 0, col: 0 }, |cursor| ViewPoint {
                row: cursor.row,
                col: cursor.col,
            });
        self.geometry().cell_rect(at)
    }

    /// The screen as the window shows it: the snapshot, with what is being composed
    /// over it.
    fn shown(&mut self) -> Shown<'_> {
        let screen = &mut self.retained.screen;
        let mut shown = Shown {
            original_cursor: screen.cursor,
            original_rows: screen.rows,
            original_cells: screen.cells.len(),
            original_wrapped: screen.wrapped.len(),
            screen,
            damage: &self.retained.damage,
            undo: Vec::new(),
        };
        if let Some(hovered) = &self.hovered {
            underline(shown.screen, hovered.cells, &mut shown.undo);
        }
        if let Some(edit) = &self.rename {
            // Temporarily cover the last row. Resizing the PTY would reflow
            // output and force full-screen programs to repaint.
            shown.screen.cursor = None;
            shown.damage = &[];
            let cols = shown.screen.cols;
            let (line, selected) = edit.line(self.composing.as_deref().unwrap_or(""), cols);
            if self.message.is_some() || self.search.is_some() {
                add_message(shown.screen, &line, &self.config.colors);
            } else if cols > 0 && shown.screen.rows > 0 {
                let start = shown.screen.cells.len() - cols;
                shown.undo.extend(
                    shown.screen.cells[start..]
                        .iter()
                        .copied()
                        .enumerate()
                        .map(|(offset, cell)| (start + offset, cell)),
                );
                paint_message(&mut shown.screen.cells[start..], &line, &self.config.colors);
            }
            let start = shown.screen.cells.len().saturating_sub(cols);
            for cell in shown.screen.cells[start..]
                .iter_mut()
                .skip(selected.start)
                .take(selected.len())
            {
                std::mem::swap(&mut cell.bg, &mut cell.fg);
            }
        } else if let Some(query) = &self.search {
            shown.screen.cursor = None;
            let preedit = self.composing.as_deref().unwrap_or("");
            let status = if query.is_empty() {
                "Return older · Shift Return newer · Esc close"
            } else if shown
                .screen
                .cells
                .iter()
                .any(|c| c.flags.contains(CellFlags::SELECTED))
            {
                ""
            } else {
                "No match"
            };
            let line = format!("Find  {query}{preedit}▏  {status}");
            add_message(shown.screen, &line, &self.config.colors);
        } else {
            if let Some(text) = &self.composing {
                compose(shown.screen, text, &mut shown.undo);
            }
            if let Some(message) = &self.message {
                add_message(shown.screen, message, &self.config.colors);
            }
        }
        shown
    }

    /// How the screen is drawn: the cursor full while the window has the keyboard.
    fn view(&self) -> View {
        View {
            cursor_shown: self.cursor_on,
            focused: self.focused,
        }
    }

    /// Tells the program the grid that fits the drawing area, and the size of its
    /// cells; a grid it has already changes nothing.
    fn fit(&mut self) {
        let geometry = self.geometry();
        let (cols, rows) = geometry.grid_for(self.size.0, self.size.1);
        // A message takes the bottom row.
        let rows = if self.message.is_some() || self.search.is_some() {
            rows.saturating_sub(1).max(1)
        } else {
            rows
        };
        let pixels = |size: u32| u16::try_from(size).unwrap_or(u16::MAX);
        self.session.resize_window(PtySize {
            cols,
            rows,
            cell_width: pixels(geometry.cell.0),
            cell_height: pixels(geometry.cell.1),
        });
        self.wanted = true;
    }
}

// What only the automation socket reads in this version.
#[cfg_attr(not(feature = "automation"), allow(dead_code))]
impl Tab {
    /// A picture of what the window shows now, all of it drawn.
    pub fn picture(&mut self) -> Result<Image, String> {
        if self.session.try_snapshot(&mut self.retained.screen) {
            // Newer than what the window shows, which then shows it too.
            self.wanted = true;
            self.rehover();
        }
        let view = self.view();
        Rc::clone(&self.renderer)
            .borrow_mut()
            .image(&self.shown(), view)
    }

    /// The program's grid: columns and rows.
    pub fn grid(&self) -> (u16, u16) {
        let size = self.session.size();
        (size.cols, size.rows)
    }

    /// Whether the window still needs another frame.
    pub fn unfinished(&self) -> bool {
        self.wanted || self.renderer.borrow().unfinished()
    }

    /// How many frames were presented.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// Finds the link under the pointer while `cmd` is held: anew only when the
    /// pointer's cell or Cmd changed.
    pub fn hover(&mut self, cmd: bool) {
        let (cell, _) = self.cell_at_pointer();
        if self.hovered_at == Some((cell, cmd)) {
            return;
        }
        self.hovered_at = Some((cell, cmd));
        let hovered = if cmd { self.link_at(cell) } else { None };
        if hovered != self.hovered {
            self.hovered = hovered;
            self.wanted = true;
        }
    }

    /// Finds the link under the pointer again, while Cmd is held: the screen changed
    /// under it.
    fn rehover(&mut self) {
        if let Some((_, true)) = self.hovered_at {
            let (cell, _) = self.cell_at_pointer();
            self.hovered = self.link_at(cell);
            self.hovered_at = Some((cell, true));
        }
    }

    /// What the link under the pointer opens, while Cmd is held over one.
    pub fn link_at_pointer(&self) -> Option<Opening> {
        self.hovered.as_ref().map(|hovered| hovered.opening.clone())
    }

    /// The link Cmd+clicked last, for the app to open; taken once.
    pub fn take_opening(&mut self) -> Option<Opening> {
        self.opening.take()
    }

    /// The link under the pointer, as `window` says it: its address, or its file
    /// with the line and column.
    #[cfg_attr(not(feature = "automation"), allow(dead_code))]
    pub fn hovered_link(&self) -> Option<String> {
        self.link_at_pointer().map(|opening| match opening {
            Opening::Url(url) => url,
            Opening::File { path, line, column } => {
                let mut said = path.display().to_string();
                for part in [line, column].into_iter().map_while(|part| part) {
                    said.push_str(&format!(":{part}"));
                }
                said
            }
        })
    }

    /// The link at a cell: the OSC 8 link the cell is part of, else an address or a
    /// file that exists found in its line.
    fn link_at(&self, at: ViewPoint) -> Option<Hovered> {
        self.candidate(at)
            .filter(|link| self.available(link) == Some(true))
    }

    fn available(&self, link: &Hovered) -> Option<bool> {
        match &link.opening {
            Opening::Url(_) => Some(true),
            Opening::File { path, .. } => self.lookup(path, false),
        }
    }

    fn candidate(&self, at: ViewPoint) -> Option<Hovered> {
        let screen = &self.retained.screen;
        if at.row >= screen.rows || at.col >= screen.cols {
            return None;
        }
        let cell = screen.cell(at.row, at.col);
        if let Some(address) = screen.link(cell) {
            return Some(Hovered {
                cells: Underlined::Link(cell.link),
                opening: self.address(address)?,
            });
        }
        let (first, line) = screen.line(at.row);
        let found = links::find(&line, (at.row - first) * screen.cols + at.col)?;
        let opening = match found.target {
            Target::Url(url) => self.address(&url)?,
            Target::File { path, line, column } => self.file(&path, line, column)?,
        };
        let start = first * screen.cols;
        Some(Hovered {
            cells: Underlined::Cells(start + found.start, start + found.end),
            opening,
        })
    }

    /// What an address opens: a `file:` one is a file, a web or mail one goes to the
    /// system, any other is nothing.
    fn address(&self, address: &str) -> Option<Opening> {
        match links::file_url_path(address) {
            Some(path) => self.file(&path, None, None),
            None => links::openable(address).then(|| Opening::Url(address.to_owned())),
        }
    }

    /// A file that is there: `~/` is the home folder, and a relative path is taken
    /// from the program's folder.
    fn file(&self, path: &str, line: Option<u32>, column: Option<u32>) -> Option<Opening> {
        let path = match path.strip_prefix("~/") {
            Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
            None if path.starts_with('/') => PathBuf::from(path),
            None => self.working_directory()?.join(path),
        };
        Some(Opening::File { path, line, column })
    }

    fn lookup(&self, path: &Path, directory: bool) -> Option<bool> {
        let key = (path.to_owned(), directory);
        let mut known = self.known.borrow_mut();
        match known.get(&key) {
            Some(Some((answer, when))) if when.elapsed() < KNOWN_FOR => return Some(*answer),
            Some(None) => return None,
            _ => (),
        }
        if known.len() >= MOST_KNOWN {
            known.retain(|_, value| value.is_none());
        }
        let (tx, mailbox, reply) = (self.answers.0.clone(), self.mailbox.clone(), key.clone());
        if self.checker.inspect(path, directory, move |exists| {
            if tx.send((reply, exists)).is_ok() {
                mailbox.lookup_ready();
            }
        }) {
            known.insert(key, None);
            None
        } else {
            Some(false)
        }
    }

    fn refresh_folder(&mut self) {
        if let Some(folder) = &self.directory {
            self.title.set_folder(folder);
        } else if let Some(folder) = platform::process_directory(self.session.pid()) {
            self.title.set_folder(&folder);
        }
    }

    pub fn folder_deadline(&self) -> Option<Instant> {
        self.check_folder
    }

    pub fn check_folder(&mut self) -> Option<String> {
        self.check_folder = None;
        let previous = self.title();
        self.refresh_folder();
        let current = self.title();
        (current != previous).then_some(current)
    }

    /// The window's title: the user's name or the automatic one, with `●` before it while the tab is marked
    /// (when the config has the marker).
    pub fn title(&self) -> String {
        let title = self.title.name();
        if self.marked && self.config.attention.tab_marker {
            format!("● {title}")
        } else {
            title
        }
    }

    /// Marks the tab, or not: the program asked for the user while it was not the
    /// one the user is in. The window's new title, when that changes.
    pub fn set_marked(&mut self, marked: bool) -> Option<String> {
        let before = self.title();
        self.marked = marked;
        let after = self.title();
        (after != before).then_some(after)
    }

    pub fn marked(&self) -> bool {
        self.marked
    }

    /// Shows `message` on the bottom row, which the grid gives up while it is
    /// there; `None` gives the row back.
    pub fn set_message(&mut self, message: Option<&str>) {
        if self.message.as_deref() == message {
            return;
        }
        self.message = message.map(str::to_owned);
        self.fit();
    }

    /// The message on the bottom row.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Takes a new config: its colors for the program, its history and cursor, its
    /// shortcuts, and what draws. With `font_changed` the tab goes back to the
    /// config's font size; else it keeps its own.
    pub fn reconfigure(
        &mut self,
        config: Rc<Config>,
        renderers: Rc<Renderers>,
        bindings: Rc<Bindings>,
        font_changed: bool,
    ) -> Result<(), String> {
        let font_size = if font_changed {
            config.font.size
        } else {
            self.font_size
        };
        self.renderer = renderers.get(font_size, self.scale)?;
        self.font_size = font_size;
        self.renderers = renderers;
        self.session
            .set_palette(Palette::from_config(&config.colors));
        self.session
            .reconfigure(config.scrollback.lines, config.cursor);
        self.bindings = bindings;
        self.config = config;
        self.fit();
        Ok(())
    }

    /// The folder the program is in: where the shell said it is (OSC 7), else the
    /// folder of its process.
    pub fn working_directory(&self) -> Option<PathBuf> {
        self.directory
            .as_ref()
            .filter(|folder| self.lookup(folder, true) == Some(true))
            .cloned()
            .or_else(|| platform::process_directory(self.session.pid()))
    }

    /// The drawing area in pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The pixels a point of the window's display.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The cells and the space around them, in pixels.
    pub fn geometry(&self) -> Geometry {
        self.renderer.borrow().geometry()
    }

    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    /// How many lines the view is scrolled back, as last drawn.
    pub fn scrolled_back(&self) -> usize {
        self.retained.screen.scrolled_back
    }
}

/// A temporary view. Remember only overwritten cells and undo overlapping
/// changes in reverse order, even if the drawable or encoder fails.
struct Shown<'a> {
    screen: &'a mut Snapshot,
    damage: &'a [bool],
    original_cursor: Option<termy::session::ScreenCursor>,
    original_rows: usize,
    original_cells: usize,
    original_wrapped: usize,
    undo: Vec<(usize, Cell)>,
}

impl Deref for Shown<'_> {
    type Target = Snapshot;
    fn deref(&self) -> &Snapshot {
        self.screen
    }
}

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        self.screen.cursor = self.original_cursor;
        self.screen.rows = self.original_rows;
        self.screen.cells.truncate(self.original_cells);
        self.screen.wrapped.truncate(self.original_wrapped);
        for &(at, cell) in self.undo.iter().rev() {
            self.screen.cells[at] = cell;
        }
    }
}

/// Writes `text` into the cells from the cursor, underlined, in the colors of the
/// screen, and puts the cursor after it. What does not fit the line is left out; with
/// no cursor shown there is nowhere to put it.
fn compose(screen: &mut Snapshot, text: &str, undo: &mut Vec<(usize, Cell)>) {
    let Some(mut cursor) = screen.cursor else {
        return;
    };
    let mut col = cursor.col;
    for c in text.chars() {
        let width = c.width().unwrap_or(0);
        let at = cursor.row * screen.cols + col;
        if width == 0 || col + width > screen.cols || at + width > screen.cells.len() {
            continue;
        }
        let cell = Cell {
            c,
            fg: screen.foreground,
            bg: screen.background,
            flags: if width == 2 {
                CellFlags::WIDE
            } else {
                CellFlags::empty()
            },
            underline: Underline::Single,
            underline_color: None,
            cluster: 0,
            link: 0,
        };
        for index in at..at + width {
            undo.push((index, screen.cells[index]));
        }
        screen.cells[at] = cell;
        if width == 2 {
            screen.cells[at + 1] = Cell {
                c: ' ',
                flags: CellFlags::WIDE_SPACER,
                ..cell
            };
        }
        col += width;
    }
    cursor.col = col.min(screen.cols.saturating_sub(1));
    screen.cursor = Some(cursor);
}

/// Underlines the cells of a hovered link.
fn underline(screen: &mut Snapshot, cells: Underlined, undo: &mut Vec<(usize, Cell)>) {
    let mut mark = |index: usize, cell: &mut Cell| {
        undo.push((index, *cell));
        cell.underline = Underline::Single;
    };
    match cells {
        Underlined::Link(link) => {
            for (index, cell) in screen.cells.iter_mut().enumerate() {
                if cell.link == link {
                    mark(index, cell);
                }
            }
        }
        Underlined::Cells(start, end) => {
            for index in start..end.min(screen.cells.len()) {
                mark(index, &mut screen.cells[index]);
            }
        }
    }
}

/// Puts `message` on a row of its own under the screen, after a space and without
/// control characters, cut to the columns with `…` last when it is cut: in the
/// theme's background color on its yellow.
fn add_message(screen: &mut Snapshot, message: &str, colors: &Colors) {
    let cols = screen.cols;
    if cols == 0 {
        return;
    }
    let start = screen.cells.len();
    screen.cells.resize(start + cols, message_cell(colors));
    paint_message(&mut screen.cells[start..], message, colors);
    screen.rows += 1;
    screen.wrapped.push(false);
}

fn message_cell(colors: &Colors) -> Cell {
    Cell {
        c: ' ',
        fg: colors.background,
        bg: colors.yellow,
        flags: CellFlags::empty(),
        underline: Underline::None,
        underline_color: None,
        cluster: 0,
        link: 0,
    }
}

fn paint_message(row: &mut [Cell], message: &str, colors: &Colors) {
    let cols = row.len();
    let blank = message_cell(colors);
    row.fill(blank);
    let mut col = 0;
    let mut cut = false;
    for c in std::iter::once(' ').chain(message.chars().filter(|c| !c.is_control())) {
        let width = c.width().unwrap_or(0);
        if width == 0 {
            continue;
        }
        if col + width > cols {
            cut = true;
            break;
        }
        row[col] = Cell {
            c,
            flags: if width == 2 {
                CellFlags::WIDE
            } else {
                CellFlags::empty()
            },
            ..blank
        };
        if width == 2 {
            row[col + 1] = Cell {
                flags: CellFlags::WIDE_SPACER,
                ..blank
            };
        }
        col += width;
    }
    if cut {
        let last = cols - 1;
        if row[last].flags.contains(CellFlags::WIDE_SPACER) && last > 0 {
            row[last - 1] = blank;
        }
        row[last] = Cell { c: '…', ..blank };
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use termy::session::{EventSink, SessionOptions};

    use super::*;
    use crate::app::title::{MAX_TITLE, clean_title};

    /// A drawing area of 80 by 24 cells of Menlo at 1 pixel a point, or nearly.
    const SIZE: (u32, u32) = (740, 430);

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// A config with a font every Mac has, and no others.
    fn config() -> Config {
        let mut config = Config::default();
        config.font.family = "Menlo".into();
        config.font.style = "Regular".into();
        config.font.fallback.clear();
        config
    }

    /// A tab, and word from its mailbox when there is news.
    struct Rig {
        tab: Tab,
        woken: Receiver<()>,
    }

    /// A tab of `size` pixels on a layer in no window, running `/bin/sh -c script`.
    fn rig(script: &str, size: (u32, u32)) -> Rig {
        rig_with(script, size, config())
    }

    /// As [`rig`], with another config.
    fn rig_with(script: &str, size: (u32, u32), config: Config) -> Rig {
        let config = Rc::new(config);
        let (renderer, _) = Renderer::new(&config, 1.0).unwrap();
        let layer = Layer::new(renderer.device(), size, 1.0);
        let renderers = Rc::new(Renderers::new(Rc::clone(&config), renderer, 1.0));
        let (wake, woken) = mpsc::channel();
        let mailbox = Arc::new(Mailbox::new(move || {
            let _ = wake.send(());
        }));
        let grid = PtySize {
            cols: 80,
            rows: 24,
            cell_width: 7,
            cell_height: 15,
        };
        let program = ("/bin/sh".to_string(), vec!["-c".to_string(), script.into()]);
        let options = SessionOptions::for_window(&config, grid, None, Some(program));
        let sink: Arc<dyn EventSink> = Arc::clone(&mailbox) as Arc<dyn EventSink>;
        let session = Arc::new(Session::spawn(options, sink).unwrap());
        let bindings = Rc::new(Bindings::new(&config.keys).unwrap());
        let tab = Tab::new(
            session, mailbox, renderers, bindings, config, layer, size, 1.0,
        )
        .unwrap();
        Rig { tab, woken }
    }

    impl Rig {
        /// Waits for news from the session, and takes it.
        fn news(&mut self) -> Changes {
            self.woken
                .recv_timeout(Duration::from_secs(5))
                .expect("no news from the session");
            self.tab.mail()
        }

        /// Waits until the screen shows `text`, taking the news meanwhile.
        fn shows(&mut self, text: &str) {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                self.tab.mail();
                if self.tab.session().screen_text().contains(text) {
                    return;
                }
                assert!(Instant::now() < deadline, "never showed {text:?}");
                let _ = self.woken.recv_timeout(ms(20));
            }
        }

        fn type_in(&self, text: &'static str) {
            self.tab.session().write(text.as_bytes());
        }
    }

    #[test]
    fn nothing_new_draws_nothing() {
        let mut rig = rig("echo hello; exec sleep 30", SIZE);
        rig.shows("hello");
        let now = Instant::now();
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        assert_eq!(rig.tab.frame(now + Duration::from_secs(1)), Frame::Nothing);
        assert_eq!(rig.tab.frames(), 1);
    }

    #[test]
    fn typed_echo_can_use_an_earlier_frame_during_a_stream() {
        let mut rig = rig("exec cat", SIZE);
        rig.tab.set_refresh(ms(20));
        rig.type_in("stream");
        rig.shows("stream");
        let now = Instant::now();
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        rig.type_in("ing");
        rig.shows("streaming");
        assert_eq!(rig.tab.frame(now + ms(1)), Frame::NotBefore(now + ms(20)));
        rig.tab.type_in(b"!".to_vec());
        rig.shows("streaming!");
        assert_eq!(rig.tab.frame(now + ms(6)), Frame::Drawn);
        rig.type_in("more");
        rig.shows("!more");
        let last = rig.tab.last.unwrap();
        assert_eq!(rig.tab.frame(now + ms(7)), Frame::NotBefore(last + ms(20)));
    }

    #[test]
    fn a_key_echo_covered_by_a_pending_frame_finishes_its_trace() {
        let mut rig = rig("exec sleep 30", SIZE);
        rig.tab.set_refresh(ms(20));
        let now = Instant::now();
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        rig.tab.mailbox.send(termy::session::SessionEvent::Wake);
        assert!(rig.tab.mail().redraw);
        assert_eq!(rig.tab.frame(now + ms(1)), Frame::NotBefore(now + ms(20)));

        // The echo arrives after the key but before the scheduled frame.
        rig.tab.traced_key = Some((now, rig.tab.mailbox.redraws()));
        rig.tab.mailbox.send(termy::session::SessionEvent::Wake);
        assert!(!rig.tab.mail().redraw, "the pending frame covers the echo");
        assert_eq!(rig.tab.frame(now + ms(20)), Frame::Drawn);
        assert!(
            rig.tab.traced_key.is_none(),
            "the submitted echo was missed"
        );
    }

    #[test]
    fn frames_keep_their_distance() {
        let mut rig = rig("exec cat", SIZE);
        rig.tab.set_refresh(ms(10));
        rig.type_in("a");
        rig.shows("a");
        let first = Instant::now();
        assert_eq!(rig.tab.frame(first), Frame::Drawn);
        rig.type_in("b");
        rig.shows("ab");
        assert_eq!(
            rig.tab.frame(first + ms(1)),
            Frame::NotBefore(first + ms(10))
        );
        assert_eq!(rig.tab.frame(first + ms(10)), Frame::Drawn);
        assert_eq!(rig.tab.frames(), 2);
    }

    #[test]
    fn a_hidden_window_draws_when_it_is_shown_again() {
        let mut rig = rig("exec cat", SIZE);
        let now = Instant::now();
        rig.tab.frame(now);
        rig.tab.set_shown(false);
        rig.type_in("x");
        rig.shows("x");
        let later = now + Duration::from_secs(1);
        assert_eq!(rig.tab.frame(later), Frame::Nothing);
        rig.tab.set_shown(true);
        assert_eq!(rig.tab.frame(later), Frame::Drawn);
    }

    #[test]
    fn a_window_that_gains_or_loses_the_keyboard_is_drawn_again() {
        let mut rig = rig("exec cat", SIZE);
        let mut now = Instant::now();
        rig.tab.frame(now);
        for focused in [true, false] {
            now += Duration::from_secs(1);
            rig.tab.set_focused(focused);
            assert_eq!(rig.tab.focused(), focused);
            assert_eq!(rig.tab.frame(now), Frame::Drawn);
            // Told again what it is already: nothing to draw.
            rig.tab.set_focused(focused);
            assert_eq!(
                rig.tab.frame(now + Duration::from_millis(500)),
                Frame::Nothing
            );
        }
    }

    #[test]
    fn a_window_of_no_size_draws_nothing_and_survives() {
        let mut rig = rig("exec cat", SIZE);
        let mut now = Instant::now();
        for size in [(0, 0), (5, 5), (0, 300), (1, 1)] {
            rig.tab.resized(size, 1.0);
            let grid = rig.tab.grid();
            assert!(grid.0 >= 2 && grid.1 >= 1, "{size:?}: {grid:?}");
            now += Duration::from_secs(1);
            let frame = rig.tab.frame(now);
            if size.0 == 0 || size.1 == 0 {
                assert_eq!(frame, Frame::Nothing, "{size:?}");
            }
        }
        rig.tab.resized(SIZE, 1.0);
        now += Duration::from_secs(1);
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        assert_eq!(rig.tab.size(), SIZE);
        assert_eq!(rig.tab.grid(), rig.tab.geometry().grid_for(SIZE.0, SIZE.1));
    }

    #[test]
    fn window_width_changes_leave_reflow_to_the_reader() {
        for alt in ["", r"printf '\033[?1049h';"] {
            let script = format!("yes row | head -n 200; {alt} printf ready; exec sleep 30");
            let mut rig = rig(&script, SIZE);
            rig.shows("ready");
            let session = Arc::clone(rig.tab.session());
            let before = session.size();
            // Reserve the reader's turn while leaving the engine itself free.
            let lease = session.term().lease();
            for width in [510, 570, 430] {
                rig.tab.resized((width, SIZE.1), 1.0);
                assert_eq!(
                    session.size(),
                    before,
                    "window reflowed history on the UI thread"
                );
            }
            drop(lease);
            assert!(session.settle(Duration::from_secs(3)));
            assert_eq!(rig.tab.grid(), rig.tab.geometry().grid_for(430, SIZE.1));
            assert!(session.screen_text().contains("ready"));
        }
    }

    #[test]
    fn a_display_of_another_scale_gets_its_own_cells() {
        let mut rig = rig("echo hello; exec sleep 30", SIZE);
        rig.shows("hello");
        rig.tab.resized(SIZE, 2.0);
        let (mut retina, _) = Renderer::new(&config(), 2.0).unwrap();
        let geometry = retina.geometry();
        assert_eq!(rig.tab.geometry(), geometry);
        assert_eq!(rig.tab.scale(), 2.0);
        assert_eq!(rig.tab.grid(), geometry.grid_for(SIZE.0, SIZE.1));
        let cell = rig.tab.session().size();
        assert_eq!(
            (u32::from(cell.cell_width), u32::from(cell.cell_height)),
            geometry.cell
        );
        let picture = rig.tab.picture().unwrap();
        let mut screen = Snapshot::default();
        rig.tab.session().snapshot(&mut screen);
        let unfocused = View {
            cursor_shown: true,
            focused: false,
        };
        let expected = retina.image(&screen, unfocused).unwrap();
        assert_eq!(
            (picture.width, picture.height),
            (expected.width, expected.height)
        );
        assert!(picture.bgra == expected.bgra, "not the picture at scale 2");
    }

    #[test]
    fn a_frame_that_left_characters_out_is_followed_by_another() {
        // 2,000 characters no font has: finding that out takes some 250 ms.
        let text: String = (0xE8000..0xE8000 + 2000)
            .filter_map(char::from_u32)
            .collect();
        let file =
            std::env::temp_dir().join(format!("termy-test-no-font-{}.txt", std::process::id()));
        std::fs::write(&file, &text).unwrap();
        let script = format!("cat '{}'; echo; echo done; exec sleep 30", file.display());
        let mut rig = rig(&script, (1200, 700));
        rig.shows("done");
        std::fs::remove_file(&file).unwrap();
        rig.tab.set_refresh(ms(10));
        let mut at = Instant::now();
        let mut drawn = 0;
        loop {
            let asked = Instant::now();
            let frame = rig.tab.frame(at);
            assert!(
                asked.elapsed() < ms(250),
                "a frame took {:?}",
                asked.elapsed()
            );
            match frame {
                Frame::Drawn => {
                    drawn += 1;
                    at += ms(10);
                }
                Frame::NotBefore(next) => at = next,
                Frame::Nothing => break,
            }
            assert!(drawn < 1000, "frames without end");
        }
        assert!(drawn > 2, "{drawn} frames");
    }

    #[test]
    fn titles_and_the_end_of_the_program_are_news() {
        let mut rig = rig(
            r"printf '\033]2;build\007'; read line; printf '\033]1;tab\007'; read line; exit 3",
            SIZE,
        );
        let mut title = None;
        while title.is_none() {
            title = rig.news().title;
        }
        assert_eq!(title.as_deref(), Some("build"));
        rig.type_in("\n");
        let mut title = None;
        while title.is_none() {
            title = rig.news().title;
        }
        assert_eq!(title.as_deref(), Some("tab"));
        rig.type_in("\n");
        let mut changes = rig.news();
        while !changes.close {
            changes = rig.news();
        }
    }

    /// A file that a program writes what it reads into.
    fn record_file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("termy-test-{name}-{}", std::process::id()))
    }

    /// Waits until `file` holds `bytes` bytes, and a moment more for any that would
    /// follow, and says what it holds.
    fn recorded(file: &std::path::Path, bytes: usize) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read(file).unwrap_or_default().len() < bytes && Instant::now() < deadline {
            std::thread::sleep(ms(10));
        }
        std::thread::sleep(ms(100));
        std::fs::read(file).unwrap_or_default()
    }

    #[test]
    fn no_key_is_sent_twice_or_lost() {
        let file = record_file("keys");
        let script = format!(
            "stty raw -echo; printf ready; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("ready");
        let bindings = Bindings::new(&config().keys).unwrap();
        let mode = rig.tab.session().modes().keys;
        let mut expected = Vec::new();
        for row in super::super::keymap::tests::table() {
            let Some(input) = row.expected else {
                continue;
            };
            // A shortcut by the key's character, or for a character outside ASCII by
            // the US key at its place.
            let by_place = |input: &KeyInput| match (input.key, input.base) {
                (Key::Char(c), Some(base)) if !c.is_ascii() => {
                    bindings.get(input.mods, Key::Char(base))
                }
                _ => None,
            };
            let shortcut = Some(&input)
                .filter(|input| input.action != termy::input::KeyAction::Release)
                .and_then(|input| {
                    bindings
                        .get(input.mods, input.key)
                        .or_else(|| by_place(input))
                });
            let (sends, returned) = match shortcut {
                Some(Action::Send(bytes)) => (Some(bytes.clone()), None),
                Some(action) => (None, Some(action.clone())),
                None => (termy::input::encode_key(&input, mode), None),
            };
            expected.extend(sends.unwrap_or_default());
            assert_eq!(rig.tab.key(input), returned, "{}", row.name);
        }
        assert!(!expected.is_empty());
        let held = recorded(&file, expected.len());
        let _ = std::fs::remove_file(&file);
        assert_eq!(
            String::from_utf8_lossy(&held),
            String::from_utf8_lossy(&expected)
        );
    }

    #[test]
    fn composed_text_is_typed_once() {
        let file = record_file("composed");
        let script = format!(
            "stty raw -echo; printf ready; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("ready");
        let (cols, rows) = rig.tab.grid();
        let config = config();
        let (mut renderer, _) = Renderer::new(&config, 1.0).unwrap();
        let unfocused = View {
            cursor_shown: true,
            focused: false,
        };
        let mut picture_of = |bytes: &str| {
            let palette = termy::session::palette::Palette::from_config(&config.colors);
            let screen = termy::session::replay_snapshot(
                bytes.as_bytes(),
                cols,
                rows,
                0,
                &palette,
                config.cursor,
            );
            renderer.image(&screen, unfocused).unwrap().bgra
        };

        // The accent waits, underlined, where it will be typed.
        rig.tab.composing("´");
        let shown = rig.tab.picture().unwrap().bgra;
        assert!(
            shown == picture_of("ready\u{1b}[4m´\u{1b}[24m"),
            "not shown at the cursor"
        );
        let (left, top, width, height) = rig.tab.cursor_rect();
        let geometry = rig.tab.geometry();
        assert_eq!(
            (left, top, width, height),
            (
                geometry.padding.0 + 6 * geometry.cell.0,
                geometry.padding.1,
                geometry.cell.0,
                geometry.cell.1
            )
        );
        // Done: typed once, and no longer shown.
        rig.tab.text_typed("é");
        rig.tab.composing("");
        assert!(
            rig.tab.picture().unwrap().bgra == picture_of("ready"),
            "still shown"
        );
        let held = recorded(&file, "é".len());
        let _ = std::fs::remove_file(&file);
        assert_eq!(String::from_utf8_lossy(&held), "é");
    }

    #[test]
    fn a_shortcut_takes_its_key_up_too() {
        // Key releases are reported (keyboard protocol flags 1 and 2).
        let file = record_file("key-up");
        let script = format!(
            r"printf '\033[>3u'; stty raw -echo; printf ready; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("ready");
        let cmd_v = |action| KeyInput {
            action,
            ..KeyInput::press(Key::Char('v'), termy::input::Mods::SUPER)
        };
        assert_eq!(rig.tab.key(cmd_v(KeyAction::Press)), Some(Action::Paste));
        assert_eq!(rig.tab.key(cmd_v(KeyAction::Release)), None);
        // A key no shortcut took is let go as the protocol says.
        let a = |action| KeyInput {
            action,
            ..KeyInput::press(Key::Char('a'), termy::input::Mods::empty())
        };
        rig.tab.key(a(KeyAction::Press));
        rig.tab.key(a(KeyAction::Release));
        let held = recorded(&file, "a\u{1b}[97;1:3u".len());
        let _ = std::fs::remove_file(&file);
        assert_eq!(String::from_utf8_lossy(&held), "a\u{1b}[97;1:3u");
    }

    #[test]
    fn shortcuts_work_on_a_layout_of_another_alphabet() {
        let mut rig = rig("exec sleep 30", SIZE);
        let typed = |key: char, base: char| KeyInput {
            base: Some(base),
            ..KeyInput::press(Key::Char(key), Mods::SUPER)
        };
        // Russian: Cmd and the key of c, which types с.
        assert_eq!(rig.tab.key(typed('с', 'c')), Some(Action::Copy));
        // French: Cmd and the key of 0, which types à.
        assert_eq!(rig.tab.key(typed('à', '0')), Some(Action::FontReset));
        // A shortcut for the layout's own character wins over the US key's.
        let plus = KeyInput {
            base: Some(']'),
            ..KeyInput::press(Key::Char('+'), Mods::SUPER)
        };
        assert_eq!(rig.tab.key(plus), Some(Action::FontBigger));
    }

    #[test]
    fn find_keeps_paste_composition_and_key_releases_out_of_the_pty() {
        let mut rig = rig("printf 'needle'; stty raw -echo; exec cat", SIZE);
        rig.shows("needle");
        let original = rig.tab.grid();
        assert!(rig.tab.perform(&Action::Find));
        rig.tab.paste("ne");
        rig.tab.text_typed("ed");
        for c in ['l', 'e'] {
            let key = KeyInput::press(Key::Char(c), none());
            rig.tab.key(key.clone());
            rig.tab.key(KeyInput {
                action: KeyAction::Release,
                ..key
            });
        }
        assert!(rig.tab.session.settle(Duration::from_secs(3)));
        assert_eq!(selected(&rig.tab), "needle\n");
        rig.tab.key(KeyInput::press(Key::Escape, none()));
        assert!(rig.tab.session.settle(Duration::from_secs(3)));
        assert_eq!(rig.tab.grid(), original);
        rig.tab.text_typed("sentinel");
        rig.shows("sentinel");
        assert_eq!(rig.tab.session.screen_text().trim(), "needlesentinel");
    }

    #[test]
    fn rename_overlay_preserves_the_last_row_and_composed_input_stays_local() {
        let mut rig = rig(
            "stty raw -echo; printf 'ready\\033[999;1Hlast'; exec cat",
            SIZE,
        );
        rig.shows("last");
        rig.tab.picture().unwrap();
        let screen = rig.tab.retained.screen.clone();
        let size = rig.tab.grid();
        assert!(rig.tab.perform(&Action::RenameTab));
        rig.tab.text_typed("日本");
        rig.tab.composing("語");
        {
            let shown = rig.tab.shown();
            assert_eq!(shown.rows, screen.rows);
            assert_eq!(shown.cell(shown.rows - 1, 1).c, 'R');
            assert_eq!(shown.cell(shown.rows - 1, 13).c, '語');
            assert!(shown.cursor.is_none());
        }
        assert_eq!(screen, rig.tab.retained.screen);
        rig.tab.composing("");
        rig.tab.text_typed("語");
        rig.tab.key(KeyInput::press(Key::Enter, none()));
        assert_eq!(rig.tab.title(), "日本語");
        assert_eq!(size, rig.tab.grid());
        rig.tab.text_typed("sentinel");
        rig.shows("sentinel");
        assert!(rig.tab.session.screen_text().contains("lastsentinel"));
    }

    #[test]
    fn overlays_reuse_the_grid_and_restore_every_cell() {
        let mut rig = rig("printf 'https://x.test/foo\\r'; exec sleep 30", SIZE);
        rig.shows("x.test");
        rig.tab.set_message(Some("message"));
        rig.tab.picture().unwrap();
        hover_over(&mut rig, 3, true);
        rig.tab.composing("日本");
        let original = rig.tab.retained.screen.clone();
        rig.tab.retained.screen.cells.reserve(original.cols);
        let storage = rig.tab.retained.screen.cells.as_ptr();
        let shown = rig.tab.shown();
        assert_eq!(shown.cell(0, 0).c, '日');
        assert_eq!(shown.rows, original.rows + 1);
        assert_eq!(shown.cell(0, 9).underline, Underline::Single);
        assert_eq!(shown.cells.as_ptr(), storage);
        drop(shown);
        assert_eq!(original, rig.tab.retained.screen);
    }

    #[test]
    fn the_message_takes_the_bottom_row() {
        let mut rig = rig("printf ready; exec sleep 30", SIZE);
        rig.shows("ready");
        let (cols, rows) = rig.tab.grid();
        rig.tab.set_message(Some("bad\u{1b}line"));
        assert_eq!(rig.tab.grid(), (cols, rows - 1));
        rig.tab.picture().unwrap();
        let shown = rig.tab.shown();
        assert_eq!(shown.rows, usize::from(rows));
        let last = shown.rows - 1;
        let text: String = (0..shown.cols).map(|col| shown.cell(last, col).c).collect();
        assert_eq!(text.trim_end(), " badline");
        let colors = termy::config::Colors::default();
        let cell = shown.cell(last, 1);
        assert_eq!((cell.fg, cell.bg), (colors.background, colors.yellow));
        drop(shown);
        // Wider than the window: cut, and it says so.
        rig.tab.set_message(Some(&"x".repeat(500)));
        let shown = rig.tab.shown();
        assert_eq!(shown.cell(shown.rows - 1, shown.cols - 1).c, '…');
        drop(shown);
        assert_eq!(rig.tab.message(), Some("x".repeat(500).as_str()));
        rig.tab.set_message(None);
        assert_eq!(rig.tab.grid(), (cols, rows));
        rig.tab.picture().unwrap();
        assert_eq!(rig.tab.shown().rows, usize::from(rows));
    }

    /// Whether what `script` prints asks for the user's attention, as the news of
    /// the tab says.
    fn asks_for_attention(script: &str) -> bool {
        let mut rig = rig(&format!("{script}; printf ready; exec sleep 30"), SIZE);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut asked = false;
        loop {
            asked |= rig.tab.mail().attention;
            if rig.tab.session().screen_text().contains("ready") {
                std::thread::sleep(ms(100));
                return asked | rig.tab.mail().attention;
            }
            assert!(Instant::now() < deadline, "never ready: {script}");
            std::thread::sleep(ms(10));
        }
    }

    #[test]
    fn attention_is_asked_for_by_bells_and_some_states() {
        let record = |state: &str| format!(r"printf '\033]7501;state={state}\033\\'");
        for script in [
            r"printf '\a'".to_string(),
            r"printf '\033]9;done here\033\\'".to_string(),
            r"printf '\033]777;notify;title;body\033\\'".to_string(),
            record("done"),
            record("blocked"),
            record("error"),
        ] {
            assert!(asks_for_attention(&script), "{script}");
        }
        for script in ["true".to_string(), record("working"), record("idle")] {
            assert!(!asks_for_attention(&script), "{script}");
        }
    }

    #[test]
    fn a_marked_tab_wears_the_marker() {
        let mut rig = rig("exec sleep 30", SIZE);
        assert!(!rig.tab.marked());
        assert_eq!(rig.tab.set_marked(true).as_deref(), Some("● termy"));
        assert!(rig.tab.marked());
        assert_eq!(rig.tab.set_marked(true), None);
        assert_eq!(rig.tab.set_marked(false).as_deref(), Some("termy"));
        // Without the marker in the title, a tab is still marked, for the badge.
        let mut quiet = config();
        quiet.attention.tab_marker = false;
        let mut rig = rig_with("exec sleep 30", SIZE, quiet);
        assert_eq!(rig.tab.set_marked(true), None);
        assert!(rig.tab.marked());
    }

    #[test]
    fn titles_lose_invisible_characters() {
        assert_eq!(
            clean_title(None, Some("a\u{2028}b\u{200b}c\u{feff}d\u{2060}e\u{2029}")),
            "abcde"
        );
    }

    /// The tab with its screen taken, and the pointer over cell (0, `col`), with or
    /// without Cmd.
    fn hover_over(rig: &mut Rig, col: usize, cmd: bool) {
        rig.tab.picture().unwrap();
        let mods = if cmd { Mods::SUPER } else { none() };
        to(rig, 0, col, Left, mods, Instant::now());
    }

    fn underlined(tab: &mut Tab) -> Vec<usize> {
        let shown = tab.shown();
        (0..shown.cols)
            .filter(|&col| shown.cell(0, col).underline != Underline::None)
            .collect()
    }

    #[test]
    fn cmd_hover_underlines_an_address_and_nothing_else() {
        let mut rig = rig("printf 'see https://example.com/a.'; exec sleep 30", SIZE);
        rig.shows("example");
        hover_over(&mut rig, 13, true);
        assert_eq!(underlined(&mut rig.tab), (4..25).collect::<Vec<_>>());
        assert_eq!(rig.tab.pointer(), Pointer::Hand);
        assert_eq!(
            rig.tab.link_at_pointer(),
            Some(Opening::Url("https://example.com/a".into()))
        );
        hover_over(&mut rig, 13, false);
        assert!(underlined(&mut rig.tab).is_empty());
        assert_eq!(rig.tab.pointer(), Pointer::Text);
        assert_eq!(rig.tab.link_at_pointer(), None);
        // Cmd pressed with the pointer still.
        rig.tab.hover(true);
        assert_eq!(underlined(&mut rig.tab), (4..25).collect::<Vec<_>>());
    }

    #[test]
    fn an_osc8_link_opens_its_address_not_its_text() {
        let mut rig = rig(
            r"printf '\033]8;;https://x.test/\033\\https://y.test\033]8;;\033\\'; exec sleep 30",
            SIZE,
        );
        rig.shows("y.test");
        hover_over(&mut rig, 2, true);
        assert_eq!(
            rig.tab.link_at_pointer(),
            Some(Opening::Url("https://x.test/".into()))
        );
        assert_eq!(underlined(&mut rig.tab), (0..14).collect::<Vec<_>>());
    }

    #[test]
    fn a_file_is_a_link_only_where_it_exists() {
        let folder = std::env::temp_dir().join(format!("termy-test-{}-links", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Cargo.toml"), "").unwrap();
        let script = format!(
            "cd '{}' && printf 'Cargo.toml:3 missing.rs:3'; exec sleep 30",
            folder.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("missing");
        hover_over(&mut rig, 2, true);
        let deadline = Instant::now() + Duration::from_secs(3);
        while rig.tab.link_at_pointer().is_none() {
            assert!(Instant::now() < deadline, "file never became a link");
            let _ = rig.woken.recv_timeout(ms(20));
            rig.tab.mail();
        }
        let found = rig.tab.link_at_pointer();
        let canonical = folder.canonicalize().unwrap();
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(
            found,
            Some(Opening::File {
                path: canonical.join("Cargo.toml"),
                line: Some(3),
                column: None,
            })
        );
        hover_over(&mut rig, 15, true);
        assert_eq!(rig.tab.link_at_pointer(), None);
    }

    #[test]
    fn schemes_that_are_not_for_opening_are_no_links() {
        let mut rig = rig(
            r"printf 'x-test://a \033]8;;javascript:alert(1)\033\\js\033]8;;\033\\'; exec sleep 30",
            SIZE,
        );
        rig.shows("js");
        for col in [3, 12] {
            hover_over(&mut rig, col, true);
            assert_eq!(rig.tab.link_at_pointer(), None, "at {col}");
            assert!(underlined(&mut rig.tab).is_empty(), "at {col}");
        }
    }

    #[test]
    fn a_slow_file_check_does_not_hold_the_window() {
        let mut rig = rig("printf 'slow/a.txt'; exec sleep 30", SIZE);
        rig.shows("slow");
        fn slow(_: &std::path::Path) -> bool {
            std::thread::sleep(Duration::from_secs(2));
            true
        }
        rig.tab.checker = links::Checker::looking(4, slow);
        let asked = Instant::now();
        hover_over(&mut rig, 2, true);
        let elapsed = asked.elapsed();
        eprintln!("slow filesystem hover returned in {elapsed:?}");
        assert!(elapsed < ms(100), "{elapsed:?}");
        assert!(rig.tab.known.borrow().values().any(Option::is_none));
        assert_eq!(rig.tab.link_at_pointer(), None);
        assert_ne!(rig.tab.pointer(), Pointer::Hand);
    }

    #[test]
    fn the_link_under_the_pointer_follows_the_screen() {
        let script = r"printf '\033]8;;https://a.test/\033\\AAAA\033]8;;\033\\'; read line; printf '\033[H\033[2J\033]8;;https://b.test/\033\\BBBB\033]8;;\033\\'; exec sleep 30";
        let mut replaced = rig(script, SIZE);
        replaced.shows("AAAA");
        hover_over(&mut replaced, 1, true);
        assert_eq!(
            replaced.tab.link_at_pointer(),
            Some(Opening::Url("https://a.test/".into()))
        );
        // Another link where it was, the pointer still: the next frame finds it.
        replaced.tab.session().write(b"\n".to_vec());
        replaced.shows("BBBB");
        let later = Instant::now() + Duration::from_secs(1);
        assert_eq!(replaced.tab.frame(later), Frame::Drawn);
        assert_eq!(
            replaced.tab.link_at_pointer(),
            Some(Opening::Url("https://b.test/".into()))
        );
        let now = Instant::now();
        replaced
            .tab
            .button(MouseButton::Left, true, Mods::SUPER, now);
        replaced
            .tab
            .button(MouseButton::Left, false, Mods::SUPER, now);
        assert_eq!(
            replaced.tab.take_opening(),
            Some(Opening::Url("https://b.test/".into()))
        );

        // An address that scrolls away from under the pointer takes its underline.
        let script =
            r"printf '\n\nsee https://c.test/x'; read line; printf '\033[S moved'; exec sleep 30";
        let mut scrolled = rig(script, SIZE);
        scrolled.shows("c.test");
        scrolled.tab.picture().unwrap();
        to(&mut scrolled, 2, 8, Left, Mods::SUPER, Instant::now());
        assert!(scrolled.tab.link_at_pointer().is_some());
        scrolled.tab.session().write(b"\n".to_vec());
        scrolled.shows("moved");
        scrolled.tab.picture().unwrap();
        assert_eq!(scrolled.tab.link_at_pointer(), None);
        let shown = scrolled.tab.shown();
        assert!(
            shown
                .cells
                .iter()
                .all(|cell| cell.underline == Underline::None)
        );
    }

    #[test]
    fn typing_returns_to_the_bottom() {
        let mut rig = rig("seq 1 200; stty raw -echo; exec cat > /dev/null", SIZE);
        rig.shows("200");
        rig.tab.session().scroll(termy::session::Scroll::Lines(10));
        let mut now = Instant::now();
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        assert_eq!(rig.tab.scrolled_back(), 10);
        let key = |c| KeyInput::press(termy::input::Key::Char(c), termy::input::Mods::empty());
        assert_eq!(rig.tab.key(key('a')), None);
        now += Duration::from_secs(1);
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        assert_eq!(rig.tab.scrolled_back(), 0);
        // At the bottom already, a key that the program shows nothing for asks for
        // no frame.
        rig.tab.key(key('b'));
        now += Duration::from_secs(1);
        assert_eq!(rig.tab.frame(now), Frame::Nothing);
    }

    /// The middle of a half of a cell, in pixels.
    fn point(tab: &Tab, row: usize, col: usize, side: termy::session::Side) -> (f64, f64) {
        let (left, top, width, height) = tab.geometry().cell_rect(ViewPoint { row, col });
        let quarter = f64::from(width) / 4.0;
        let x = f64::from(left)
            + match side {
                termy::session::Side::Left => quarter,
                termy::session::Side::Right => 3.0 * quarter,
            };
        (x, f64::from(top) + f64::from(height) / 2.0)
    }

    /// The text of the selected cells, row by row.
    fn selected(tab: &Tab) -> String {
        let mut screen = Snapshot::default();
        tab.session().snapshot(&mut screen);
        let mut text = String::new();
        for row in screen.cells.chunks(screen.cols) {
            let chosen: String = row
                .iter()
                .filter(|cell| cell.flags.contains(CellFlags::SELECTED))
                .map(|cell| cell.c)
                .collect();
            if !chosen.is_empty() {
                text.push_str(chosen.trim_end());
                text.push('\n');
            }
        }
        text
    }

    use termy::session::Side::{Left, Right};

    fn none() -> Mods {
        Mods::empty()
    }

    /// Moves the pointer to a half of a cell.
    fn to(
        rig: &mut Rig,
        row: usize,
        col: usize,
        side: termy::session::Side,
        mods: Mods,
        now: Instant,
    ) {
        let (x, y) = point(&rig.tab, row, col, side);
        rig.tab.pointer_moved(x, y, mods, now);
    }

    #[test]
    fn a_drag_selects_from_press_to_pointer() {
        let mut rig = rig("printf 'hello world'; exec sleep 30", SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        to(&mut rig, 0, 0, Left, none(), now);
        rig.tab.button(MouseButton::Left, true, none(), now);
        to(&mut rig, 0, 4, Right, none(), now + ms(100));
        assert_eq!(selected(&rig.tab), "hello\n");
        rig.tab
            .button(MouseButton::Left, false, none(), now + ms(200));
        assert_eq!(selected(&rig.tab), "hello\n");
        // Copied on the release, as the config has it by default.
        let mut copied = None;
        while copied.is_none() {
            copied = rig.news().copied;
        }
        assert_eq!(copied.as_deref(), Some("hello"));
    }

    #[test]
    fn two_presses_select_a_word_and_three_a_line() {
        let mut rig = rig("printf 'hello world'; exec sleep 30", SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        to(&mut rig, 0, 1, Left, none(), now);
        for (press, expected) in [(0, ""), (1, "hello\n"), (2, "hello world\n")] {
            let at = now + ms(50 * press);
            rig.tab.button(MouseButton::Left, true, none(), at);
            rig.tab
                .button(MouseButton::Left, false, none(), at + ms(10));
            assert_eq!(selected(&rig.tab), expected, "press {}", press + 1);
        }
    }

    #[test]
    fn shift_moves_the_end() {
        let mut rig = rig("printf 'hello world'; exec sleep 30", SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        to(&mut rig, 0, 0, Left, none(), now);
        rig.tab.button(MouseButton::Left, true, none(), now);
        to(&mut rig, 0, 4, Right, none(), now);
        rig.tab.button(MouseButton::Left, false, none(), now);
        to(
            &mut rig,
            0,
            10,
            Right,
            Mods::SHIFT,
            now + Duration::from_secs(5),
        );
        rig.tab.button(
            MouseButton::Left,
            true,
            Mods::SHIFT,
            now + Duration::from_secs(5),
        );
        rig.tab.button(
            MouseButton::Left,
            false,
            Mods::SHIFT,
            now + Duration::from_secs(5),
        );
        assert_eq!(selected(&rig.tab), "hello world\n");
    }

    #[test]
    fn a_click_selects_nothing() {
        let mut rig = rig("printf 'hello world'; exec sleep 30", SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        to(&mut rig, 0, 0, Left, none(), now);
        rig.tab.button(MouseButton::Left, true, none(), now);
        to(&mut rig, 0, 4, Right, none(), now);
        rig.tab.button(MouseButton::Left, false, none(), now);
        assert_eq!(selected(&rig.tab), "hello\n");
        // A click somewhere: what was selected no longer is, and nothing else is.
        let later = now + Duration::from_secs(5);
        to(&mut rig, 0, 8, Left, none(), later);
        rig.tab.button(MouseButton::Left, true, none(), later);
        to(&mut rig, 0, 8, Right, none(), later);
        rig.tab.button(MouseButton::Left, false, none(), later);
        assert_eq!(selected(&rig.tab), "");
    }

    #[test]
    fn dragging_past_an_edge_scrolls() {
        let mut rig = rig("seq 1 100; exec sleep 30", SIZE);
        rig.shows("100");
        let now = Instant::now();
        to(&mut rig, 5, 0, Left, none(), now);
        rig.tab.button(MouseButton::Left, true, none(), now);
        let scrolled = |rig: &Rig| {
            let mut screen = Snapshot::default();
            rig.tab.session().snapshot(&mut screen);
            screen.scrolled_back
        };
        // Above the grid: a line back at once, and another each 50 ms.
        rig.tab.pointer_moved(1.0, 0.0, none(), now);
        assert_eq!(scrolled(&rig), 1);
        assert_eq!(rig.tab.drag_tick(now + ms(10)), Some(now + ms(50)));
        assert_eq!(scrolled(&rig), 1);
        assert_eq!(rig.tab.drag_tick(now + ms(50)), Some(now + ms(100)));
        assert_eq!(scrolled(&rig), 2);
        // Let go: no more.
        rig.tab
            .button(MouseButton::Left, false, none(), now + ms(60));
        assert_eq!(rig.tab.drag_tick(now + ms(200)), None);
        assert_eq!(scrolled(&rig), 2);
        // The selection reaches the top of the view, scrolled as it is.
        let mut screen = Snapshot::default();
        rig.tab.session().snapshot(&mut screen);
        assert!(screen.cells[0].flags.contains(CellFlags::SELECTED));
        let first: String = screen.cells[..screen.cols]
            .iter()
            .map(|cell| cell.c)
            .collect();
        assert!(
            selected(&rig.tab).starts_with(first.trim_end()),
            "{}",
            selected(&rig.tab)
        );
    }

    #[test]
    fn a_program_that_asked_gets_the_mouse() {
        let file = record_file("mouse");
        let script = format!(
            r"printf '\033[?1002h\033[?1006h'; stty raw -echo; printf ready; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("ready");
        let now = Instant::now();
        to(&mut rig, 2, 3, Left, none(), now);
        rig.tab.button(MouseButton::Left, true, none(), now);
        // Within the cell: nothing to say.
        to(&mut rig, 2, 3, Right, none(), now);
        to(&mut rig, 2, 5, Left, none(), now);
        rig.tab.button(MouseButton::Left, false, none(), now);
        // No button held: nothing to tell a program that asked for drags only.
        to(&mut rig, 2, 7, Left, none(), now);
        // A line a report.
        let line = f64::from(rig.tab.geometry().cell.1);
        rig.tab.wheel(WheelDelta::Pixels(2.0 * line), none());
        let wheel = "\u{1b}[<64;8;3M";
        let expected = format!("\u{1b}[<0;4;3M\u{1b}[<32;6;3M\u{1b}[<0;6;3m{wheel}{wheel}");
        let held = recorded(&file, expected.len());
        let _ = std::fs::remove_file(&file);
        assert_eq!(String::from_utf8_lossy(&held), expected);
        assert_eq!(selected(&rig.tab), "");
    }

    #[test]
    fn shift_or_option_keeps_the_mouse_for_selecting() {
        let file = record_file("mouse-kept");
        let script = format!(
            r"printf '\033[?1002h\033[?1006hhello world'; stty raw -echo; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        for mods in [Mods::SHIFT, Mods::ALT] {
            to(&mut rig, 0, 0, Left, mods, now);
            rig.tab.button(MouseButton::Left, true, mods, now);
            to(&mut rig, 0, 4, Right, mods, now);
            rig.tab.button(MouseButton::Left, false, mods, now);
            assert_eq!(selected(&rig.tab), "hello\n", "{mods:?}");
        }
        // A moment for anything sent to arrive.
        std::thread::sleep(ms(200));
        let held = std::fs::read(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        assert_eq!(String::from_utf8_lossy(&held), "", "the program was told");
    }

    #[test]
    fn a_button_the_program_was_told_of_is_let_go_whatever_the_modifiers() {
        let file = record_file("mouse-let-go");
        let script = format!(
            r"printf '\033[?1002h\033[?1006hhello world'; stty raw -echo; exec cat > '{}'",
            file.display()
        );
        let mut rig = rig(&script, SIZE);
        rig.shows("hello world");
        let now = Instant::now();
        for mods in [Mods::SHIFT, Mods::ALT] {
            to(&mut rig, 0, 0, Left, none(), now);
            rig.tab.button(MouseButton::Left, true, none(), now);
            // Shift or Option is pressed before the button is let go.
            rig.tab.button(MouseButton::Left, false, mods, now);
            // No button is held now: moving drags nothing.
            to(&mut rig, 0, 4, Right, none(), now);
        }
        // A moment for anything sent to arrive.
        std::thread::sleep(ms(200));
        let told = std::fs::read(&file).unwrap_or_default();
        let _ = std::fs::remove_file(&file);
        assert_eq!(
            String::from_utf8_lossy(&told),
            "\x1b[<0;1;1M\x1b[<4;1;1m\x1b[<0;1;1M\x1b[<8;1;1m",
            "each press is let go, with the modifiers held then, and nothing is dragged"
        );
    }

    #[test]
    fn a_double_click_that_slips_over_the_edge_of_a_cell_selects_a_word() {
        let mut rig = rig("printf 'hello world'; exec sleep 30", SIZE);
        rig.shows("hello world");
        let (left, top, width, height) = rig.tab.geometry().cell_rect(ViewPoint { row: 0, col: 2 });
        let (edge, y) = (f64::from(left), f64::from(top) + f64::from(height) / 2.0);
        let now = Instant::now();
        let click = |rig: &mut Rig, x: f64, at: Instant| {
            rig.tab.pointer_moved(x, y, none(), at);
            rig.tab.button(MouseButton::Left, true, none(), at);
            rig.tab.button(MouseButton::Left, false, none(), at);
        };
        // The second press a pixel past the edge of the first one's cell, as a hand
        // may slip.
        click(&mut rig, edge - 1.0, now);
        click(&mut rig, edge + 1.0, now + ms(100));
        assert_eq!(selected(&rig.tab), "hello\n");
        // A press a cell and more away is a click of its own, which selects nothing.
        click(&mut rig, edge + 1.0 + 1.5 * f64::from(width), now + ms(200));
        assert_eq!(selected(&rig.tab), "");
    }

    #[test]
    fn the_wheel_scrolls_history_or_sends_arrows() {
        let mut main = rig("seq 1 100; exec sleep 30", SIZE);
        main.shows("100");
        let line = f64::from(main.tab.geometry().cell.1);
        main.tab.wheel(WheelDelta::Pixels(3.0 * line), none());
        let mut screen = Snapshot::default();
        main.tab.session().snapshot(&mut screen);
        assert_eq!(screen.scrolled_back, 3);

        // On the alternate screen, the wheel is the arrow keys.
        let file = record_file("wheel-arrows");
        let script = format!(
            r"printf '\033[?1049h\033[?1007hready'; stty raw -echo; exec cat > '{}'",
            file.display()
        );
        let mut alternate = rig(&script, SIZE);
        alternate.shows("ready");
        alternate.tab.wheel(WheelDelta::Pixels(2.0 * line), none());
        alternate.tab.wheel(WheelDelta::Pixels(-line), none());
        let held = recorded(&file, 9);
        let _ = std::fs::remove_file(&file);
        assert_eq!(String::from_utf8_lossy(&held), "\u{1b}[A\u{1b}[A\u{1b}[B");
    }

    #[test]
    fn the_pointer_is_a_beam_over_text_and_an_arrow_for_programs() {
        let mut rig = rig(
            r"printf ready; read line; printf '\033[?1000h'; read line",
            SIZE,
        );
        rig.shows("ready");
        assert_eq!(rig.tab.pointer(), Pointer::Text);
        rig.type_in("\n");
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.tab.pointer() != Pointer::Arrow {
            assert!(
                Instant::now() < deadline,
                "the program's mouse mode never came"
            );
            std::thread::sleep(ms(10));
        }
    }

    #[test]
    fn a_cursor_blinks_while_the_window_has_the_keyboard_and_typing_shows_it() {
        let mut blinking = config();
        blinking.cursor.blink = true;
        let mut rig = rig_with("printf ready; exec cat > /dev/null", SIZE, blinking);
        rig.shows("ready");
        let now = Instant::now();
        assert_eq!(rig.tab.frame(now), Frame::Drawn);
        // Without the keyboard, it does not blink.
        assert_eq!(rig.tab.blink(now), None);
        rig.tab.set_focused(true);
        assert_eq!(rig.tab.blink(now), Some(now + BLINK));
        assert!(rig.tab.cursor_on);
        assert_eq!(rig.tab.blink(now + BLINK), Some(now + 2 * BLINK));
        assert!(!rig.tab.cursor_on);
        // A frame for the change, and none between.
        assert_eq!(rig.tab.frame(now + BLINK), Frame::Drawn);
        assert_eq!(rig.tab.frame(now + BLINK + ms(300)), Frame::Nothing);
        // Typing shows it at once, and the blink starts over.
        rig.tab.key(KeyInput::press(Key::Char('x'), Mods::empty()));
        assert!(rig.tab.cursor_on);
        let typed = now + BLINK + ms(400);
        assert_eq!(rig.tab.blink(typed), Some(typed + BLINK));
        // Without the keyboard again: shown, and still.
        assert_eq!(rig.tab.blink(typed + BLINK), Some(typed + 2 * BLINK));
        rig.tab.set_focused(false);
        assert_eq!(rig.tab.blink(typed + 2 * BLINK), None);
        assert!(rig.tab.cursor_on);
    }

    #[test]
    fn a_tab_keeps_its_own_font_size() {
        // Two tabs drawn by the same renderers.
        let config = Rc::new(config());
        let (renderer, _) = Renderer::new(&config, 1.0).unwrap();
        let layers = [
            Layer::new(renderer.device(), SIZE, 1.0),
            Layer::new(renderer.device(), SIZE, 1.0),
        ];
        let renderers = Rc::new(Renderers::new(Rc::clone(&config), renderer, 1.0));
        let tab = |layer: Layer| {
            let mailbox = Arc::new(Mailbox::new(|| {}));
            let grid = PtySize {
                cols: 80,
                rows: 24,
                cell_width: 7,
                cell_height: 15,
            };
            let program = (
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "sleep 30".into()],
            );
            let options = SessionOptions::for_window(&config, grid, None, Some(program));
            let sink: Arc<dyn EventSink> = Arc::clone(&mailbox) as Arc<dyn EventSink>;
            let session = Arc::new(Session::spawn(options, sink).unwrap());
            let bindings = Rc::new(Bindings::new(&config.keys).unwrap());
            let renderers = Rc::clone(&renderers);
            Tab::new(
                session,
                mailbox,
                renderers,
                bindings,
                Rc::clone(&config),
                layer,
                SIZE,
                1.0,
            )
            .unwrap()
        };
        let [first, second] = layers;
        let (mut zoomed, other) = (tab(first), tab(second));
        let before = other.geometry();
        assert!(zoomed.perform(&Action::FontBigger));
        assert_eq!((zoomed.font_size(), other.font_size()), (15.0, 14.0));
        assert!(zoomed.geometry().cell.1 > before.cell.1);
        assert_eq!(other.geometry(), before);
        // The window keeps its size; the grid follows the cell.
        assert_eq!(zoomed.size(), SIZE);
        assert_eq!(zoomed.grid(), zoomed.geometry().grid_for(SIZE.0, SIZE.1));
        assert!(zoomed.perform(&Action::FontReset));
        assert_eq!(zoomed.geometry(), before);
        // Within 6 to 72 points.
        for _ in 0..100 {
            zoomed.perform(&Action::FontSmaller);
        }
        assert_eq!(zoomed.font_size(), 6.0);
        for _ in 0..100 {
            zoomed.perform(&Action::FontBigger);
        }
        assert_eq!(zoomed.font_size(), 72.0);
        // What is not the tab's to do.
        assert!(!zoomed.perform(&Action::Paste));
        assert!(!zoomed.perform(&Action::NewTab));
    }

    #[test]
    fn titles_are_cleaned_and_capped() {
        assert_eq!(clean_title(None, None), "termy");
        assert_eq!(clean_title(Some(""), Some("")), "termy");
        assert_eq!(clean_title(None, Some("build")), "build");
        assert_eq!(clean_title(Some("tab"), Some("build")), "tab");
        assert_eq!(clean_title(Some(""), Some("build")), "build");
        assert_eq!(
            clean_title(
                None,
                Some("a\u{1b}[31mb\u{7}c\nd\re\u{202e}f\u{9b}g\u{2066}h")
            ),
            "a[31mbcdefgh"
        );
        // Nothing left but blanks: as if there were none.
        assert_eq!(clean_title(Some("\u{1b}\u{7} \n"), None), "termy");
        assert_eq!(
            clean_title(None, Some(&"x".repeat(10_000))),
            "x".repeat(MAX_TITLE)
        );
        assert_eq!(
            clean_title(None, Some(&"中".repeat(300))),
            "中".repeat(MAX_TITLE)
        );
    }
}

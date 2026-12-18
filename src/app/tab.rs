//! One window's terminal: its session, what it is drawn with, and when it is drawn.
//! No winit type is named here, so all of it can be tested without a window.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use termy::config::Config;
use termy::input::{Action, Bindings, Key, KeyAction, KeyInput, encode_key};
use termy::platform::Layer;
use termy::pty::PtySize;
use termy::render::{Geometry, Image, Renderer, View};
use termy::session::snapshot::{Cell, CellFlags, Underline};
use termy::session::{Mailbox, Scroll, Session, Snapshot, ViewPoint};
use unicode_width::UnicodeWidthChar;

use super::renderers::Renderers;

/// The time between frames when the display's is not known: 60 a second.
pub const REFRESH: Duration = Duration::from_micros(16_667);

/// The longest window title, in characters.
const MAX_TITLE: usize = 256;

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
}

/// One window's terminal.
pub struct Tab {
    session: Arc<Session>,
    mailbox: Arc<Mailbox>,
    renderers: Rc<Renderers>,
    renderer: Rc<RefCell<Renderer>>,
    bindings: Rc<Bindings>,
    _config: Rc<Config>,
    layer: Layer,
    /// The screen as it was last drawn.
    snapshot: Snapshot,
    /// The drawing area in pixels, and the pixels a point of its display.
    size: (u32, u32),
    scale: f64,
    font_size: f32,
    focused: bool,
    shown: bool,
    /// There is something to draw that is not drawn yet.
    wanted: bool,
    refresh: Duration,
    /// When the last frame was drawn.
    last: Option<Instant>,
    frames: u64,
    /// The titles the program set: the window's, and the tab's.
    title: Option<String>,
    tab_title: Option<String>,
    /// What an input method is putting together.
    composing: Option<String>,
    /// Keys held down that a shortcut took: their letting go is the shortcut's too.
    taken: HashSet<Key>,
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
            _config: config,
            layer,
            snapshot: Snapshot::default(),
            size,
            scale,
            font_size,
            focused: false,
            shown: true,
            wanted: true,
            refresh: REFRESH,
            last: None,
            frames: 0,
            title: None,
            tab_title: None,
            composing: None,
            taken: HashSet::new(),
        };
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
            self.title = title;
            retitled = true;
        }
        if let Some(tab_title) = mail.tab_title {
            self.tab_title = Some(tab_title).filter(|title| !title.is_empty());
            retitled = true;
        }
        Changes {
            title: retitled.then(|| clean_title(self.tab_title.as_deref(), self.title.as_deref())),
            close: mail.exited.is_some(),
            copied: mail.copied,
            clipboard: mail.clipboard,
            redraw: mail.redraw,
        }
    }

    /// Draws a frame if there is something new and it is time: at most one each
    /// refresh interval. Never waits for the session.
    pub fn frame(&mut self, now: Instant) -> Frame {
        if !self.wanted || !self.shown || self.size.0 == 0 || self.size.1 == 0 {
            return Frame::Nothing;
        }
        if let Some(next) = self.last.map(|last| last + self.refresh) {
            if now < next {
                return Frame::NotBefore(next);
            }
        }
        if !self.session.try_snapshot(&mut self.snapshot) {
            // The session hands its screen over after the output it is parsing, and
            // says so: the frame is drawn then.
            self.wanted = false;
            return Frame::Nothing;
        }
        // None to be had: the system is behind. The frame comes a little later.
        let Some(drawable) = self.layer.next() else {
            return Frame::NotBefore(now + self.refresh);
        };
        let view = self.view();
        let mut renderer = self.renderer.borrow_mut();
        let Some(commands) = renderer.draw(&self.shown(), view, &drawable.texture()) else {
            drop(renderer);
            self.wanted = false;
            return Frame::Nothing;
        };
        drawable.present(&commands);
        // Characters drawn for the first time can be left out for want of time: the
        // next frame draws them.
        let unfinished = renderer.unfinished();
        drop(renderer);
        self.wanted = unfinished;
        self.last = Some(now);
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
        }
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

    /// A key: a shortcut wins, and what it sends is written here; a shortcut's
    /// action that is not the tab's to do is given back. Any other key goes to the
    /// program as the program asked for keys, and the view goes back to the bottom.
    pub fn key(&mut self, input: KeyInput) -> Option<Action> {
        if input.action == KeyAction::Release {
            if self.taken.remove(&input.key) {
                return None;
            }
        } else if let Some(action) = self.bindings.get(input.mods, input.key).cloned() {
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

    /// Writes what was typed, and goes back to the bottom to show what it does.
    fn type_in(&mut self, bytes: Vec<u8>) {
        self.session.write(bytes);
        self.session.scroll(Scroll::Bottom);
        if self.snapshot.scrolled_back > 0 {
            self.wanted = true;
        }
    }

    /// Text an input method put together: it goes to the program as it is.
    pub fn text_typed(&mut self, text: &str) {
        self.type_in(text.as_bytes().to_vec());
    }

    /// What an input method is putting together: it is shown at the cursor,
    /// underlined, and typed when it is done. Empty ends it.
    pub fn composing(&mut self, text: &str) {
        self.composing = Some(text.to_owned()).filter(|text| !text.is_empty());
        self.wanted = true;
    }

    /// Where the input method's window goes: the cursor's cell, in pixels from the
    /// top left of the drawing area (left, top, width, height).
    pub fn cursor_rect(&self) -> (u32, u32, u32, u32) {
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
    fn shown(&self) -> Cow<'_, Snapshot> {
        match &self.composing {
            Some(text) => {
                let mut shown = self.snapshot.clone();
                compose(&mut shown, text);
                Cow::Owned(shown)
            }
            None => Cow::Borrowed(&self.snapshot),
        }
    }

    /// How the screen is drawn: the cursor full while the window has the keyboard.
    fn view(&self) -> View {
        View {
            cursor_shown: true,
            focused: self.focused,
        }
    }

    /// Tells the program the grid that fits the drawing area, and the size of its
    /// cells; a grid it has already changes nothing.
    fn fit(&mut self) {
        let geometry = self.geometry();
        let (cols, rows) = geometry.grid_for(self.size.0, self.size.1);
        let pixels = |size: u32| u16::try_from(size).unwrap_or(u16::MAX);
        self.session.resize(PtySize {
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
        if self.session.try_snapshot(&mut self.snapshot) {
            // Newer than what the window shows, which then shows it too.
            self.wanted = true;
        }
        let view = self.view();
        self.renderer.borrow_mut().image(&self.shown(), view)
    }

    /// The program's grid: columns and rows.
    pub fn grid(&self) -> (u16, u16) {
        let size = self.session.size();
        (size.cols, size.rows)
    }

    /// How many frames were presented.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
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
        self.snapshot.scrolled_back
    }
}

/// The window's title: the tab title the program set, else its window title, else
/// `termy`. What could act on a terminal or turn text around is taken out, and the
/// title is cut to [`MAX_TITLE`] characters.
pub fn clean_title(tab_title: Option<&str>, title: Option<&str>) -> String {
    let clean = |title: &str| -> String {
        title
            .chars()
            .filter(|c| !c.is_control() && !turns_text(*c))
            .take(MAX_TITLE)
            .collect()
    };
    [tab_title, title]
        .into_iter()
        .flatten()
        .map(clean)
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| "termy".into())
}

/// Writes `text` into the cells from the cursor, underlined, in the colors of the
/// screen, and puts the cursor after it. What does not fit the line is left out; with
/// no cursor shown there is nowhere to put it.
fn compose(screen: &mut Snapshot, text: &str) {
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
        };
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

/// Whether `c` sets the direction text is laid out in: a title could show other
/// text than it holds.
fn turns_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use termy::session::{EventSink, SessionOptions};

    use super::*;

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
        let config = Rc::new(config());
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
            let shortcut = Some(&input)
                .filter(|input| input.action != termy::input::KeyAction::Release)
                .and_then(|input| bindings.get(input.mods, input.key));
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

//! One window's terminal: its session, what it is drawn with, and when it is drawn.
//! No winit type is named here, so all of it can be tested without a window.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use termy::config::Config;
use termy::input::bindings::Bindings;
use termy::platform::Layer;
use termy::pty::PtySize;
use termy::render::{Geometry, Image, Renderer, View};
use termy::session::{Mailbox, Session, Snapshot};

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
    _bindings: Rc<Bindings>,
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
            _bindings: bindings,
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
        let Some(commands) = renderer.draw(&self.snapshot, view, &drawable.texture()) else {
            self.wanted = false;
            return Frame::Nothing;
        };
        drawable.present(&commands);
        // Characters drawn for the first time can be left out for want of time: the
        // next frame draws them.
        self.wanted = renderer.unfinished();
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
        self.renderer.borrow_mut().image(&self.snapshot, view)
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

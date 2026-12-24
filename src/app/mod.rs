//! The termy app: a window that runs a program on a terminal and draws it with the
//! renderer. winit's types stay in this module and the ones below it.

#[cfg(feature = "automation")]
mod automation;
mod keymap;
mod renderers;
mod spare;
mod start;
mod tab;
mod tabs;
mod title;
mod trace;

use std::ffi::{OsString, c_void};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use termy::config::{self, Config, ConfigError, KeysConfig, NewTabDirectory, OptionAsAlt, Watcher};
use termy::input::{Action, Bindings, Mods, MouseButton, WheelDelta};
use termy::links;
use termy::platform::tabs as groups;
use termy::platform::{self, Clip, Layer, Pasteboard};
use termy::pty::PtySize;
use termy::render::Renderer;
use termy::session::{EventSink, Mailbox, Session, SessionOptions};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, Modifiers, MouseButton as Button, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersKeyState;
use winit::platform::macos::{
    ActivationPolicy, ActiveEventLoopExtMacOS, EventLoopBuilderExtMacOS, OptionAsAlt as AltKeys,
    WindowAttributesExtMacOS, WindowExtMacOS,
};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use self::keymap::{KeyParts, key_input};
use self::renderers::Renderers;
use self::start::{Command, Started};
use self::tab::{Frame, Opening, Pointer, REFRESH, Tab};
use self::tabs::Tabs;

/// The number of the first tab, which its mailbox wakes the app with.
const FIRST: u64 = 1;

/// The smallest grid a window can be made, in columns and rows.
pub const MIN_GRID: (u16, u16) = (20, 5);

/// What groups the app's windows as tabs: one name for all, so that a tab may be
/// dragged from any window to any other.
const TABBING: &str = "termy";

/// How far right and down a new window is put from the one it was opened from, in
/// points.
const CASCADE: f64 = 22.0;

/// Where a new tab goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// The last tab of the window the user is in.
    Tab,
    /// A window of its own.
    Window,
}

/// What wakes the event loop besides the system.
pub enum UserEvent {
    /// The user chose Rename Tab in the Window menu.
    RenameTab,
    /// The session of the tab with this number has news.
    Mail(u64),
    /// A request that came on the automation socket.
    #[cfg(feature = "automation")]
    Automation(automation::Call),
    /// `kill` was answered on the automation socket: the app ends.
    #[cfg(feature = "automation")]
    Quit,
    /// The config file was saved: what it holds now, or why it holds nothing usable.
    Config(Result<Config, ConfigError>),
}

/// Runs the app, and gives what it exits with.
pub fn run() -> ExitCode {
    trace::start();
    trace::step("main");
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let Ok(args) = args else {
        eprintln!("termy: the arguments must be text");
        return ExitCode::from(2);
    };
    let args = match start::parse(&args) {
        Ok(Command::Run(args)) => args,
        Ok(Command::Help) => {
            print!("{}", usage());
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("termy {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("termy: {error} (termy --help says what there is)");
            return ExitCode::from(2);
        }
    };
    let (config, config_path, mut message) = read_config(args.config.as_deref());
    trace::step("config");
    let bindings = Bindings::new(&config.keys).unwrap_or_else(|error| {
        let said = format!(
            "{}: {error} (the default shortcuts are in use)",
            file_name(&config_path)
        );
        eprintln!("termy: {said}");
        message.get_or_insert(said);
        Bindings::new(&KeysConfig::default()).expect("the default shortcuts")
    });
    platform::keys_repeat_when_held();

    // Bound before any program is started, which would otherwise get a copy of it.
    #[cfg(feature = "automation")]
    let listener = match &args.automation.socket {
        Some(socket) => match termy::control::Listener::bind(socket) {
            Ok(listener) => Some(listener),
            Err(error) => {
                eprintln!("termy: cannot answer on {}: {error}", socket.display());
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let proxy: Arc<OnceLock<EventLoopProxy<UserEvent>>> = Arc::default();
    let mailbox = Arc::new(Mailbox::new(wake(&proxy, FIRST)));
    let mut sink: Arc<dyn EventSink> = Arc::clone(&mailbox) as Arc<dyn EventSink>;
    let mut capture = 0;
    #[cfg(feature = "automation")]
    let log = Arc::new(termy::control::EventLog::default());
    // Driven over the socket, the session reports to the socket's log as well, and
    // keeps its output for `raw`.
    #[cfg(feature = "automation")]
    if listener.is_some() {
        sink = Arc::new(automation::Both {
            mailbox: Arc::clone(&mailbox),
            log: Arc::clone(&log),
        });
        capture = automation::CAPTURE;
    }
    #[cfg(not(feature = "automation"))]
    let _ = (&mut sink, &mut capture);
    let cwd = args.cwd.clone().or_else(home);
    let started = start::start(config.clone(), cwd, args.program.clone(), sink, capture);

    #[cfg(feature = "automation")]
    let (hidden, inactive) = (args.automation.hidden, args.automation.inactive);
    #[cfg(not(feature = "automation"))]
    let (hidden, inactive) = (false, false);
    let event_loop = match event_loop(hidden || inactive) {
        Ok(event_loop) => event_loop,
        Err(error) => {
            eprintln!("termy: {error}");
            return ExitCode::from(1);
        }
    };
    trace::step("event loop");
    let _ = proxy.set(event_loop.create_proxy());
    #[cfg(feature = "automation")]
    if let Some(listener) = listener {
        automation::serve(listener, event_loop.create_proxy());
    }

    #[cfg(feature = "automation")]
    let pasteboard = match &args.automation.pasteboard {
        Some(name) => Pasteboard::named(name),
        None => Pasteboard::general(),
    };
    #[cfg(not(feature = "automation"))]
    let pasteboard = Pasteboard::general();
    let mut app = App {
        config: Rc::new(config),
        config_path,
        bindings: Rc::new(bindings),
        first: Some(First {
            mailbox,
            started,
            #[cfg(feature = "automation")]
            log,
        }),
        tabs: Tabs::default(),
        spare: None,
        shell_requested: args.program.is_none(),
        renderers: None,
        proxy,
        message,
        badge: 0,
        zed: zed(),
        #[cfg(feature = "automation")]
        opened: Arc::default(),
        watcher: None,
        hidden,
        inactive,
        pasteboard,
        first_frame: false,
        wrote: false,
        first_output: false,
        mods: Mods::empty(),
        option_held: (false, false),
        code: 0,
        #[cfg(feature = "automation")]
        socket: args.automation.socket.clone(),
    };
    if let Err(error) = event_loop.run_app(&mut app) {
        eprintln!("termy: {error}");
        app.code = 1;
    }
    app.end()
}

/// The app's state on the main thread.
struct App {
    config: Rc<Config>,
    /// Where the config was read from.
    config_path: PathBuf,
    bindings: Rc<Bindings>,
    /// What the first tab is made of, until its window is open.
    first: Option<First>,
    tabs: Tabs<WindowId, Open>,
    spare: Option<Receiver<spare::Shell>>,
    shell_requested: bool,
    /// What draws, made with the first window and shared by every tab.
    renderers: Option<Rc<Renderers>>,
    /// What wakes the event loop for a tab's news.
    proxy: Arc<OnceLock<EventLoopProxy<UserEvent>>>,
    /// What every window says on its bottom row: what is wrong with the config.
    message: Option<String>,
    /// The number on the Dock badge: the marked tabs.
    badge: usize,
    /// Where the `zed` command is, if it is anywhere: files open there.
    zed: Option<PathBuf>,
    /// What links the app would have opened, said and not run by a build that
    /// answers the automation socket.
    #[cfg(feature = "automation")]
    opened: Arc<std::sync::Mutex<Vec<String>>>,
    /// Watches the config file for saves, once the first window is open.
    watcher: Option<Watcher>,
    /// The window is never shown: for tests.
    hidden: bool,
    /// The window is shown, and the app is not made the active one.
    inactive: bool,
    /// Where copied text goes, and pasted text comes from.
    pasteboard: Pasteboard,
    /// The steps of the start that were said.
    first_frame: bool,
    first_output: bool,
    /// The program wrote something.
    wrote: bool,
    /// The modifiers held, and whether the left and the right Option are.
    mods: Mods,
    option_held: (bool, bool),
    /// What the app exits with.
    code: u8,
    /// The automation socket, removed when the app ends.
    #[cfg(feature = "automation")]
    socket: Option<PathBuf>,
}

/// What the first tab is made of: its mailbox, what the starter thread hands over,
/// and the log the automation socket reads.
struct First {
    mailbox: Arc<Mailbox>,
    started: Receiver<Started>,
    #[cfg(feature = "automation")]
    log: Arc<termy::control::EventLog>,
}

/// A window and the tab in it.
struct Open {
    window: Window,
    tab: Tab,
    /// The window as AppKit has it: what its tab group is asked about.
    ns_window: Retained<NSWindow>,
    /// The shape the pointer was given last.
    shape: Option<Pointer>,
    /// When the action that made the tab came, until its first frame is drawn.
    made: Option<Instant>,
    /// Files dropped on the window, one event each, pasted together once the
    /// events of the drop are over.
    dropped: Vec<PathBuf>,
    /// What the tab's session reported, for the automation socket.
    #[cfg(feature = "automation")]
    log: Arc<termy::control::EventLog>,
}

impl Open {
    fn key(&mut self, input: termy::input::KeyInput) -> Option<Action> {
        let renaming = self.tab.renaming();
        let action = self.tab.key(input);
        if renaming && !self.tab.renaming() {
            self.window.set_title(&self.tab.title());
        }
        action
    }
}

impl App {
    fn update_menu(&self) {
        platform::menu::rename_shortcut(
            self.bindings
                .get(Mods::SUPER | Mods::SHIFT, termy::input::Key::Char('r'))
                == Some(&Action::RenameTab),
        );
    }

    /// Opens the first window, once the starter thread has handed over the program
    /// and what draws: the window is shown with its first frame drawn.
    fn open(&mut self, event_loop: &ActiveEventLoop, first: First) -> Result<(), String> {
        let session = match first.started.recv() {
            Ok(Started::Session(session)) => session,
            Ok(Started::Failed(error)) => return Err(error),
            _ => return Err("the program was not started".into()),
        };
        let (renderer, scale, warning) = match first.started.recv() {
            Ok(Started::Renderer(renderer, scale, warning)) => (renderer, scale, warning),
            Ok(Started::Failed(error)) => return Err(error),
            _ => return Err("there is nothing to draw with".into()),
        };
        if let Some(warning) = warning {
            eprintln!("termy: {warning}");
            self.message.get_or_insert(warning);
        }
        let config = Rc::clone(&self.config);
        let (width, height) =
            renderer.size_for(config.window.columns.into(), config.window.rows.into());
        let (window, ns_window, layer) = self.window_for(
            event_loop,
            &renderer,
            PhysicalSize::new(width, height),
            None,
        )?;
        trace::step("window");
        let renderers = Rc::new(Renderers::new(Rc::clone(&config), *renderer, scale));
        self.renderers = Some(Rc::clone(&renderers));
        let inner = window.inner_size();
        let mut tab = Tab::new(
            session,
            first.mailbox,
            renderers,
            Rc::clone(&self.bindings),
            config,
            layer,
            (inner.width, inner.height),
            window.scale_factor(),
        )?;
        tab.set_refresh(refresh(&window));
        tab.set_message(self.message.as_deref());
        // What the session said before there was a window to say it to.
        let changes = tab.mail();
        window.set_title(&tab.title());
        self.clipboard(&changes, tab.focused());
        self.wrote |= changes.redraw;
        if tab.frame(Instant::now()) == Frame::Drawn {
            self.said_drawn();
        }
        if !self.hidden {
            window.set_visible(true);
        }
        let id = window.id();
        let number = self.tabs.insert(
            id,
            Open {
                window,
                tab,
                ns_window,
                shape: None,
                made: None,
                dropped: Vec::new(),
                #[cfg(feature = "automation")]
                log: first.log,
            },
        );
        debug_assert_eq!(number, FIRST);
        self.tabs.set_current(id);
        if changes.attention {
            self.attend(id);
        }
        self.watch();
        if !changes.close && (self.shell_requested || !self.config.shell.program.is_empty()) {
            self.replenish();
        }
        if changes.close {
            self.close(event_loop, id);
        }
        Ok(())
    }

    /// Watches the config file: each save comes to the main thread as
    /// [`UserEvent::Config`].
    fn watch(&mut self) {
        let proxy = Arc::clone(&self.proxy);
        let tell = move |saved| {
            if let Some(proxy) = proxy.get() {
                let _ = proxy.send_event(UserEvent::Config(saved));
            }
        };
        match Watcher::start(&self.config_path, tell) {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(error) => eprintln!(
                "termy: {} is not watched for changes: {error}",
                self.config_path.display()
            ),
        }
    }

    /// Takes in what a save left in the config file: applied when it can be, else
    /// said in every window while the config before it stays in use.
    fn reload(&mut self, saved: Result<Config, ConfigError>) {
        let name = file_name(&self.config_path);
        let checked = saved.map_err(|error| error.to_string()).and_then(|config| {
            let bindings = Bindings::new(&config.keys)?;
            Ok((config, bindings))
        });
        let message = match checked {
            Ok((config, bindings)) => self.apply(config, bindings),
            Err(error) => Some(format!("{name}: {error} (the config before it is in use)")),
        };
        if let Some(message) = &message {
            eprintln!("termy: {message}");
        }
        self.show_message(message);
    }

    /// Applies a config to every tab: its colors, font and padding, history,
    /// cursor and shortcuts at once; its window size and shell to what is opened
    /// next. Says what the user should know: a font that is not there.
    fn apply(&mut self, config: Config, bindings: Bindings) -> Option<String> {
        let config = Rc::new(config);
        let font_changed =
            config.font != self.config.font || config.window.padding != self.config.window.padding;
        let mut warning = None;
        let renderers = match (&self.renderers, font_changed) {
            (Some(renderers), false) => {
                renderers.set_config(Rc::clone(&config));
                Rc::clone(renderers)
            }
            _ => {
                let scale = self
                    .tabs
                    .current()
                    .and_then(|id| self.tabs.get(&id))
                    .map_or_else(platform::main_display_scale, |open| {
                        open.window.scale_factor()
                    });
                match Renderer::new(&config, scale as f32) {
                    Ok((renderer, said)) => {
                        warning = said;
                        Rc::new(Renderers::new(Rc::clone(&config), renderer, scale))
                    }
                    Err(error) => return Some(error),
                }
            }
        };
        self.renderers = Some(Rc::clone(&renderers));
        self.bindings = Rc::new(bindings);
        self.update_menu();
        let restart = self.config.shell != config.shell
            || font_changed
            || self.config.colors != config.colors
            || self.config.cursor != config.cursor
            || self.config.scrollback != config.scrollback;
        if restart {
            self.discard_spare();
        }
        self.config = Rc::clone(&config);
        for id in self.tabs.keys() {
            let Some(open) = self.tabs.get_mut(&id) else {
                continue;
            };
            let reconfigured = open.tab.reconfigure(
                Rc::clone(&config),
                Rc::clone(&renderers),
                Rc::clone(&self.bindings),
                font_changed,
            );
            if let Err(error) = reconfigured {
                warning.get_or_insert(error);
            }
            let geometry = open.tab.geometry();
            open.window
                .set_resize_increments(Some(PhysicalSize::new(geometry.cell.0, geometry.cell.1)));
            let (least_width, least_height) =
                geometry.size_for(MIN_GRID.0.into(), MIN_GRID.1.into());
            open.window
                .set_min_inner_size(Some(PhysicalSize::new(least_width, least_height)));
            open.window
                .set_option_as_alt(alt_keys(config.keys.option_as_alt));
            if let Some(view) = view_of(&open.window) {
                // SAFETY: the view of a window that is open, on the main thread.
                unsafe { platform::set_window_background(view, config.colors.background) };
            }
            // The marker may have been turned on or off.
            open.window.set_title(&open.tab.title());
        }
        self.count_marked();
        if restart && (self.shell_requested || !self.config.shell.program.is_empty()) {
            self.replenish();
        }
        warning
    }

    /// Shows `message` on the bottom row of every window; `None` takes it away.
    fn show_message(&mut self, message: Option<String>) {
        self.message = message;
        for id in self.tabs.keys() {
            if let Some(open) = self.tabs.get_mut(&id) {
                open.tab.set_message(self.message.as_deref());
            }
        }
    }

    /// A window for a tab, not shown yet, of `size` pixels (inside), with the layer
    /// it shows: at `position` (its top left on the screen) when given.
    fn window_for(
        &self,
        event_loop: &ActiveEventLoop,
        renderer: &Renderer,
        size: PhysicalSize<u32>,
        position: Option<PhysicalPosition<i32>>,
    ) -> Result<(Window, Retained<NSWindow>, Layer), String> {
        let cell = renderer.geometry().cell;
        let (least_width, least_height) = renderer.size_for(MIN_GRID.0.into(), MIN_GRID.1.into());
        let mut attributes = Window::default_attributes()
            .with_title("termy")
            .with_inner_size(size)
            .with_min_inner_size(PhysicalSize::new(least_width, least_height))
            .with_resize_increments(PhysicalSize::new(cell.0, cell.1))
            .with_visible(false)
            .with_option_as_alt(alt_keys(self.config.keys.option_as_alt))
            .with_tabbing_identifier(TABBING);
        if let Some(position) = position {
            attributes = attributes.with_position(position);
        }
        if self.hidden || self.inactive {
            attributes = attributes.with_active(false);
        }
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot open a window: {error}"))?;
        window.set_ime_allowed(true);
        let view = view_of(&window).ok_or("the window has no view")?;
        let inner = window.inner_size();
        let layer = Layer::new(
            renderer.device(),
            (inner.width, inner.height),
            window.scale_factor(),
        );
        // SAFETY: the view of a window that is open, on the main thread.
        let ns_window = unsafe {
            layer.attach(view);
            platform::set_window_background(view, self.config.colors.background);
            groups::window_of(view)
        };
        let ns_window = ns_window.ok_or("the window's view is in no window")?;
        Ok((window, ns_window, layer))
    }

    /// Opens a tab running the config's shell: the last tab of the window the user
    /// is in, or a window of its own. It becomes the tab the user is in.
    fn open_tab(&mut self, event_loop: &ActiveEventLoop, place: Place) -> Result<WindowId, String> {
        let asked = Instant::now();
        let renderers = self.renderers.clone().ok_or("there is no window yet")?;
        let config = Rc::clone(&self.config);
        let from = self.tabs.current().and_then(|id| self.tabs.get(&id));
        let scale = from.map_or_else(platform::main_display_scale, |open| {
            open.window.scale_factor()
        });
        let group = from.map(|open| Retained::clone(&open.ns_window));
        let renderer = renderers.get(config.font.size, scale)?;
        let size = match (place, from) {
            (Place::Tab, Some(open)) => open.window.inner_size(),
            _ => {
                let (width, height) = renderer
                    .borrow()
                    .size_for(config.window.columns.into(), config.window.rows.into());
                PhysicalSize::new(width, height)
            }
        };
        let position = match (place, from) {
            (Place::Window, Some(open)) => open.window.outer_position().ok().map(|at| {
                let step = (CASCADE * scale).round() as i32;
                PhysicalPosition::new(at.x + step, at.y + step)
            }),
            _ => None,
        };
        let folder = match config.shell.new_tab_directory {
            NewTabDirectory::Home => home(),
            NewTabDirectory::Current => from
                .and_then(|open| open.tab.working_directory())
                .or_else(home),
        };
        let (window, ns_window, layer) =
            self.window_for(event_loop, &renderer.borrow(), size, position)?;
        drop(renderer);

        // The program, told the grid of the window.
        let inner = window.inner_size();
        let geometry = renderers
            .get(config.font.size, window.scale_factor())?
            .borrow()
            .geometry();
        let (cols, rows) = geometry.grid_for(inner.width, inner.height);
        let pixels = |size: u32| u16::try_from(size).unwrap_or(u16::MAX);
        let grid = PtySize {
            cols,
            rows,
            cell_width: pixels(geometry.cell.0),
            cell_height: pixels(geometry.cell.1),
        };
        let spare::Shell {
            session,
            mailbox,
            #[cfg(feature = "automation")]
            log,
            ..
        } = self.next_shell(grid, folder)?;

        let mut tab = Tab::new(
            session,
            mailbox,
            renderers,
            Rc::clone(&self.bindings),
            config,
            layer,
            (inner.width, inner.height),
            window.scale_factor(),
        )?;
        tab.set_refresh(refresh(&window));
        tab.set_message(self.message.as_deref());
        let changes = tab.mail();
        window.set_title(&tab.title());
        let drawn = tab.frame(Instant::now()) == Frame::Drawn;
        if let (Place::Tab, Some(group)) = (place, &group) {
            groups::add_tab(group, &ns_window);
        }
        groups::select_tab(&ns_window);
        if !self.hidden {
            window.set_visible(true);
            groups::show(&ns_window);
        }
        let id = window.id();
        let made = (!drawn).then_some(asked);
        let number = self.tabs.insert(
            id,
            Open {
                window,
                tab,
                ns_window,
                shape: None,
                made,
                dropped: Vec::new(),
                #[cfg(feature = "automation")]
                log,
            },
        );
        if drawn {
            trace::tab_drawn(number, asked.elapsed());
            self.said_drawn();
        }
        self.tabs.set_current(id);
        if changes.attention {
            self.attend(id);
        }
        if changes.close {
            self.close(event_loop, id);
        }
        self.shell_requested = true;
        self.replenish();
        Ok(id)
    }

    /// Makes tab `id` the one the user is in, shown in its window, which gets the
    /// keyboard when the app shows windows.
    fn select(&mut self, id: WindowId) {
        let Some(open) = self.tabs.get(&id) else {
            return;
        };
        groups::select_tab(&open.ns_window);
        if !self.hidden {
            groups::show(&open.ns_window);
        }
        self.tabs.set_current(id);
    }

    /// The tabs of the window that holds tab `id`, as its tab bar orders them.
    fn group_of(&self, id: WindowId) -> Vec<WindowId> {
        let Some(open) = self.tabs.get(&id) else {
            return Vec::new();
        };
        groups::tabs_of(&open.ns_window)
            .iter()
            .filter_map(|window| self.id_of(window))
            .collect()
    }

    /// The tab whose window AppKit has as `window`.
    fn id_of(&self, window: &NSWindow) -> Option<WindowId> {
        self.tabs.keys().into_iter().find(|id| {
            self.tabs
                .get(id)
                .is_some_and(|open| std::ptr::eq(&*open.ns_window, window))
        })
    }

    /// Selects the tab `by` places after tab `from` in its window, going round.
    fn step(&mut self, from: WindowId, by: isize) {
        let group = self.group_of(from);
        let Some(at) = group.iter().position(|id| *id == from) else {
            return;
        };
        let count = group.len() as isize;
        let to = (at as isize + by).rem_euclid(count) as usize;
        self.select(group[to]);
    }

    /// Selects the `nth` tab (from 1) of tab `from`'s window, if it has one.
    fn go_to(&mut self, from: WindowId, nth: u8) {
        let group = self.group_of(from);
        if let Some(id) = usize::from(nth).checked_sub(1).and_then(|at| group.get(at)) {
            self.select(*id);
        }
    }

    /// Takes a tab's news.
    fn mail(&mut self, event_loop: &ActiveEventLoop, number: u64) {
        // News for a tab that is gone is dropped.
        let Some(id) = self.tabs.find(number) else {
            return;
        };
        let Some(open) = self.tabs.get_mut(&id) else {
            return;
        };
        let changes = open.tab.mail();
        if let Some(title) = &changes.title {
            open.window.set_title(title);
        }
        let focused = open.tab.focused();
        show_pointer(open);
        if let Some(opening) = open.tab.take_opening() {
            self.open_link(opening);
        }
        self.clipboard(&changes, focused);
        self.wrote |= changes.redraw;
        if changes.attention {
            self.attend(id);
        }
        if changes.close {
            self.close(event_loop, id);
        }
    }

    /// The program of tab `id` asked for the user: the tab is marked unless it has
    /// the keyboard, or the config wants neither the marker nor the badge.
    fn attend(&mut self, id: WindowId) {
        let attention = &self.config.attention;
        let wanted = attention.tab_marker || attention.dock_badge;
        let focused = self.tabs.get(&id).is_some_and(|open| open.tab.focused());
        if wanted && !focused {
            self.mark(id, true);
        }
    }

    /// Marks tab `id`, or not, and puts the count of marked tabs on the Dock.
    fn mark(&mut self, id: WindowId, marked: bool) {
        if let Some(open) = self.tabs.get_mut(&id) {
            if let Some(title) = open.tab.set_marked(marked) {
                open.window.set_title(&title);
            }
        }
        self.count_marked();
    }

    /// Puts the number of marked tabs on the Dock, when the config asks for it and
    /// the number changed.
    fn count_marked(&mut self) {
        let count = if self.config.attention.dock_badge {
            self.tabs.values().filter(|open| open.tab.marked()).count()
        } else {
            0
        };
        if count != self.badge {
            self.badge = count;
            platform::set_badge(count);
        }
    }

    /// Tab `id` gets the keyboard, or loses it. A tab that gets it is the one the
    /// user is in, and is no longer marked.
    fn focus(&mut self, id: WindowId, focused: bool) {
        if let Some(open) = self.tabs.get_mut(&id) {
            open.tab.set_focused(focused);
        }
        if focused {
            self.tabs.set_current(id);
            self.mark(id, false);
        }
    }

    /// Closes a window, and hangs up on its program; with no window left the app
    /// ends. Closing a window that is gone is nothing.
    fn close(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
        let Some(open) = self.tabs.get(&id) else {
            return;
        };
        let was_current = self.tabs.current() == Some(id);
        // The other tabs of its window: AppKit shows one of them once it is gone.
        let others: Vec<Retained<NSWindow>> = groups::tabs_of(&open.ns_window)
            .into_iter()
            .filter(|window| !std::ptr::eq(&**window, &*open.ns_window))
            .collect();
        let Some(open) = self.tabs.remove(&id) else {
            return;
        };
        let session = Arc::clone(open.tab.session());
        session.hang_up();
        drop(open);
        // Dropping a session waits a moment for its program: not on this thread.
        let _ = thread::Builder::new()
            .name("termy-closing".into())
            .spawn(move || drop(session));
        if self.tabs.is_empty() {
            event_loop.exit();
            return;
        }
        self.count_marked();
        if was_current {
            let shown = others
                .first()
                .map(|window| groups::selected_tab(window))
                .and_then(|window| self.id_of(&window));
            if let Some(next) = shown.or_else(|| self.tabs.keys().last().copied()) {
                self.tabs.set_current(next);
            }
        }
    }

    #[cfg(feature = "automation")]
    fn close_all(&mut self, event_loop: &ActiveEventLoop) {
        for id in self.tabs.keys() {
            self.close(event_loop, id);
        }
        event_loop.exit();
    }

    /// Puts on the pasteboard what was copied, and what a program asked to have
    /// there, if its window is the one the user is in.
    fn clipboard(&self, changes: &tab::Changes, focused: bool) {
        if let Some(copied) = &changes.copied {
            self.pasteboard.set_text(copied);
        }
        if let Some(wanted) = changes.clipboard.as_ref().filter(|_| focused) {
            self.pasteboard.set_text(wanted);
        }
    }

    /// Does what a shortcut's action asks, for the tab of window `id`: the tab's
    /// actions in the tab, the rest here.
    fn perform(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        action: Action,
    ) -> Result<(), String> {
        let hidden = self.hidden;
        let Some(open) = self.tabs.get_mut(&id) else {
            return Err("there is no such window".into());
        };
        if open.tab.perform(&action) {
            // A new font size: the window grows and shrinks by its cells, and is
            // never smaller than its smallest grid.
            let geometry = open.tab.geometry();
            let (width, height) = geometry.cell;
            open.window
                .set_resize_increments(Some(PhysicalSize::new(width, height)));
            let (least_width, least_height) =
                geometry.size_for(MIN_GRID.0.into(), MIN_GRID.1.into());
            open.window
                .set_min_inner_size(Some(PhysicalSize::new(least_width, least_height)));
            return Ok(());
        }
        match action {
            Action::Paste => match self.pasteboard.contents() {
                Clip::Files(paths) => open.tab.paste_paths(&paths),
                Clip::Text(text) => open.tab.paste(&text),
                Clip::Image => open.tab.paste_empty(),
                Clip::Empty => {}
            },
            // A window never shown stays as it is.
            Action::ToggleFullScreen if hidden => {}
            Action::ToggleFullScreen => {
                let full = open.window.fullscreen().is_some();
                open.window
                    .set_fullscreen((!full).then_some(Fullscreen::Borderless(None)));
            }
            Action::OpenConfig => self.open_config()?,
            Action::CloseTab => self.close(event_loop, id),
            Action::NewTab | Action::NewWindow => {
                let place = match action {
                    Action::NewTab => Place::Tab,
                    _ => Place::Window,
                };
                self.tabs.set_current(id);
                self.open_tab(event_loop, place)?;
            }
            Action::NextTab => self.step(id, 1),
            Action::NextAttention => {
                // Include other windows, in stable creation order. The regular
                // focus event clears the marker once the tab actually gets focus.
                let tabs = self.tabs.keys();
                if let Some(i) = tabs.iter().position(|&key| key == id) {
                    if let Some(&next) = tabs[i + 1..]
                        .iter()
                        .chain(&tabs[..i])
                        .find(|key| self.tabs.get(key).is_some_and(|open| open.tab.marked()))
                    {
                        self.select(next);
                    }
                }
            }
            Action::PreviousTab => self.step(id, -1),
            Action::GoToTab(nth) => self.go_to(id, nth),
            action => return Err(format!("\"{}\" is not done here", action.name())),
        }
        Ok(())
    }

    /// Opens what a link leads to: an address with `open`, a file with the config's
    /// command, else zed, else `open` (which shows a file it would run). All of it on
    /// a thread of its own: the file is looked at (where it leads, what it is), and a
    /// file system can take long to answer. A build that answers the automation
    /// socket only says what it would run.
    fn open_link(&mut self, opening: Opening) {
        let open_command = self.config.files.open_command.clone();
        let zed = self.zed.clone();
        #[cfg(feature = "automation")]
        let record = self.socket.is_some().then(|| Arc::clone(&self.opened));
        let opened = thread::Builder::new()
            .name("termy-open".into())
            .spawn(move || {
                let command: Vec<OsString> = match &opening {
                    Opening::Url(url) => vec!["/usr/bin/open".into(), url.into()],
                    Opening::File { path, line, column } => {
                        links::file_command(&open_command, zed.as_deref(), path, *line, *column)
                    }
                };
                #[cfg(feature = "automation")]
                if let Some(record) = record {
                    let words: Vec<String> = command
                        .iter()
                        .map(|word| word.to_string_lossy().into_owned())
                        .collect();
                    if let Ok(mut record) = record.lock() {
                        record.push(words.join(" "));
                    }
                    return;
                }
                let Some((program, args)) = command.split_first() else {
                    return;
                };
                let started = Process::new(program)
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                match started {
                    Ok(mut child) => {
                        let _ = child.wait();
                    }
                    Err(error) => {
                        eprintln!("termy: cannot run {}: {error}", program.to_string_lossy())
                    }
                }
            });
        if let Err(error) = opened {
            eprintln!("termy: cannot open a link: {error}");
        }
    }

    /// Opens the config file in the user's text editor, writing the commented
    /// defaults first when there is none.
    fn open_config(&self) -> Result<(), String> {
        let path = &self.config_path;
        config::write_default_if_missing(path)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        let mut child = editor(path)
            .spawn()
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        // `open` ends at once; it is collected off this thread.
        let _ = thread::Builder::new()
            .name("termy-open".into())
            .spawn(move || child.wait());
        Ok(())
    }

    /// Whether Option acts as Alt for the Option key held, as the config says.
    fn option_is_alt(&self) -> bool {
        let (left, right) = self.option_held;
        match self.config.keys.option_as_alt {
            OptionAsAlt::None => false,
            OptionAsAlt::Left => left,
            OptionAsAlt::Right => right,
            // As winit has it: either Option, whichever side it is reported on.
            OptionAsAlt::Both => self.mods.contains(Mods::ALT) || left || right,
        }
    }

    /// Keeps the modifiers held.
    fn modifiers(&mut self, modifiers: &Modifiers) {
        let state = modifiers.state();
        let mut mods = Mods::empty();
        mods.set(Mods::SHIFT, state.shift_key());
        mods.set(Mods::CTRL, state.control_key());
        mods.set(Mods::ALT, state.alt_key());
        mods.set(Mods::SUPER, state.super_key());
        self.mods = mods;
        let held = |side| side == ModifiersKeyState::Pressed;
        self.option_held = (held(modifiers.lalt_state()), held(modifiers.ralt_state()));
    }

    /// Says the steps of the start a frame completes.
    fn said_drawn(&mut self) {
        if !self.first_frame {
            self.first_frame = true;
            trace::step("first frame");
        }
        if self.wrote && !self.first_output {
            self.first_output = true;
            trace::step("first output");
        }
    }

    /// Answers a request from the automation socket.
    #[cfg(feature = "automation")]
    fn automate(&mut self, event_loop: &ActiveEventLoop, call: automation::Call) {
        use termy::control::Request;
        let reply = match &call.request {
            Request::Key { chords } => automation::Reply::Done(self.press(event_loop, chords)),
            Request::Clipboard { set } => {
                if let Some(text) = set {
                    self.pasteboard.set_text(text);
                }
                automation::Reply::Done(Ok(self.pasteboard.text().unwrap_or_default()))
            }
            Request::Paste { text } => match self.tabs.current_mut() {
                Some(open) => {
                    open.tab.paste(text);
                    automation::Reply::Done(Ok(String::new()))
                }
                None => automation::Reply::Done(Err("there is no window yet".into())),
            },
            Request::Action { name } => {
                let action = Action::named(name).ok_or(format!("there is no action \"{name}\""));
                let current = self
                    .tabs
                    .current()
                    .ok_or("there is no window yet".to_string());
                let done = action.and_then(|action| self.perform(event_loop, current?, action));
                automation::Reply::Done(done.map(|()| String::new()))
            }
            Request::Tabs => automation::Reply::Done(Ok(self.tabs_json().to_string())),
            // As a drop's events come: one a file, pasted together once they are over.
            Request::Drop { paths } => match self.tabs.current_mut() {
                Some(open) => {
                    open.dropped.extend(paths.iter().map(PathBuf::from));
                    automation::Reply::Done(Ok(String::new()))
                }
                None => automation::Reply::Done(Err("there is no window yet".into())),
            },
            Request::Opened => {
                let opened = match self.opened.lock() {
                    Ok(mut opened) => std::mem::take(&mut *opened),
                    Err(_) => Vec::new(),
                };
                automation::Reply::Done(Ok(opened.join("\n")))
            }
            Request::Focus { focused } => match self.tabs.current() {
                Some(id) => {
                    self.focus(id, *focused);
                    automation::Reply::Done(Ok(String::new()))
                }
                None => automation::Reply::Done(Err("there is no window yet".into())),
            },
            Request::Select { tab } => match self.tabs.find(*tab) {
                Some(id) => {
                    self.select(id);
                    automation::Reply::Done(Ok(String::new()))
                }
                None => automation::Reply::Done(Err(format!("there is no tab {tab}"))),
            },
            request => {
                let current = self.tabs.current();
                let number = current.and_then(|id| self.tabs.number(&id));
                match (current.and_then(|id| self.tabs.get_mut(&id)), number) {
                    (Some(open), Some(number)) => {
                        // SAFETY: the view of a window that is open, on the main thread.
                        let background = view_of(&open.window)
                            .and_then(|view| unsafe { platform::window_background(view) });
                        let asked = automation::Asked {
                            window: &open.window,
                            tab: &mut open.tab,
                            number,
                            log: &open.log,
                        };
                        let reply = automation::answer(asked, background, request);
                        if let Some(opening) = open.tab.take_opening() {
                            self.open_link(opening);
                        }
                        reply
                    }
                    _ => automation::Reply::Done(Err("there is no window yet".into())),
                }
            }
        };
        let _ = call.reply.send(reply);
    }

    /// Presses keys named like shortcuts, as a US keyboard would, so that shortcuts
    /// apply.
    #[cfg(feature = "automation")]
    fn press(&mut self, event_loop: &ActiveEventLoop, chords: &[String]) -> Result<String, String> {
        for chord in chords {
            let (mods, key) = termy::input::parse_chord(chord)?;
            let input = termy::input::KeyInput::press(key, mods);
            let id = self.tabs.current().ok_or("there is no window yet")?;
            let open = self.tabs.get_mut(&id).ok_or("there is no window yet")?;
            if let Some(action) = open.key(input) {
                self.perform(event_loop, id, action)?;
            }
        }
        Ok(String::new())
    }

    /// The tabs window by window, as their tab bars order them, and the Dock badge.
    #[cfg(feature = "automation")]
    fn tabs_json(&self) -> serde_json::Value {
        let current = self.tabs.current();
        let mut listed = Vec::new();
        let mut seen: Vec<WindowId> = Vec::new();
        let mut windows = 0;
        for id in self.tabs.keys() {
            if seen.contains(&id) {
                continue;
            }
            windows += 1;
            for member in self.group_of(id) {
                seen.push(member);
                let (Some(open), Some(number)) =
                    (self.tabs.get(&member), self.tabs.number(&member))
                else {
                    continue;
                };
                let shown = groups::selected_tab(&open.ns_window);
                listed.push(serde_json::json!({
                    "tab": number,
                    "window": windows,
                    "title": open.window.title(),
                    "selected": std::ptr::eq(&*shown, &*open.ns_window),
                    "focused": open.tab.focused(),
                    "current": current == Some(member),
                    "marked": open.tab.marked(),
                }));
            }
        }
        serde_json::json!({ "tabs": listed, "badge": platform::badge() })
    }

    /// After the event loop: every program left is hung up, and nothing is waited
    /// for, neither programs nor windows.
    fn end(mut self) -> ExitCode {
        if let Some(rx) = self.spare.take() {
            if let Ok(shell) = rx.try_recv() {
                shell.session.hang_up();
            }
        }
        for open in self.tabs.values() {
            open.tab.session().hang_up();
        }
        #[cfg(feature = "automation")]
        if let Some(socket) = &self.socket {
            let _ = std::fs::remove_file(socket);
        }
        let code = self.code;
        std::mem::forget(self);
        ExitCode::from(code)
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(first) = self.first.take() else {
            return;
        };
        trace::step("resumed");
        // Tabs are made by the app alone: a window shown is not made a tab of another.
        event_loop.set_allows_automatic_window_tabbing(false);
        let proxy = self.proxy.clone();
        platform::install_window_menu(move || {
            if let Some(proxy) = proxy.get() {
                let _ = proxy.send_event(UserEvent::RenameTab);
            }
        });
        self.update_menu();
        if let Err(error) = self.open(event_loop, first) {
            eprintln!("termy: {error}");
            self.code = 1;
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Mail(number) => self.mail(event_loop, number),
            UserEvent::RenameTab => {
                if let Some(open) = self.tabs.current_mut() {
                    open.tab.perform(&Action::RenameTab);
                }
            }
            #[cfg(feature = "automation")]
            UserEvent::Automation(call) => self.automate(event_loop, call),
            #[cfg(feature = "automation")]
            UserEvent::Quit => self.close_all(event_loop),
            UserEvent::Config(saved) => self.reload(saved),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let WindowEvent::CloseRequested = event {
            self.close(event_loop, id);
            return;
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.modifiers(modifiers);
            // Cmd pressed or let go with the pointer still shows a link or not.
            let cmd = self.mods.contains(Mods::SUPER);
            if let Some(open) = self.tabs.get_mut(&id) {
                open.tab.hover(cmd);
                show_pointer(open);
            }
            return;
        }
        if let WindowEvent::Focused(focused) = event {
            self.focus(id, focused);
            return;
        }
        let hidden = self.hidden;
        let (mods, option_is_alt) = (self.mods, self.option_is_alt());
        let Some(open) = self.tabs.get_mut(&id) else {
            return;
        };
        match event {
            // Keys held down when the window got the keyboard were not pressed here.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => {
                let unmodified = event.key_without_modifiers();
                let parts = KeyParts {
                    logical: &event.logical_key,
                    unmodified: &unmodified,
                    text: event.text.as_deref(),
                    location: event.location,
                    physical: event.physical_key,
                    pressed: event.state == ElementState::Pressed,
                    repeat: event.repeat,
                    option_is_alt,
                };
                let action = key_input(&parts, mods).and_then(|input| open.key(input));
                if let Some(action) = action {
                    if let Err(error) = self.perform(event_loop, id, action) {
                        eprintln!("termy: {error}");
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                open.tab
                    .pointer_moved(position.x, position.y, mods, Instant::now());
                show_pointer(open);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    Button::Left => MouseButton::Left,
                    Button::Middle => MouseButton::Middle,
                    Button::Right => MouseButton::Right,
                    _ => return,
                };
                let pressed = state == ElementState::Pressed;
                open.tab.button(button, pressed, mods, Instant::now());
                if let Some(opening) = open.tab.take_opening() {
                    self.open_link(opening);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(_, lines) => WheelDelta::Lines(lines),
                    MouseScrollDelta::PixelDelta(pixels) => WheelDelta::Pixels(pixels.y),
                };
                open.tab.wheel(delta, mods);
            }
            WindowEvent::DroppedFile(path) => open.dropped.push(path),
            WindowEvent::Ime(Ime::Commit(text)) => open.tab.text_typed(&text),
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                open.tab.composing(&text);
                let (left, top, width, height) = open.tab.cursor_rect();
                open.window.set_ime_cursor_area(
                    PhysicalPosition::new(left, top),
                    PhysicalSize::new(width, height),
                );
            }
            WindowEvent::Resized(size) => {
                let scale = open.window.scale_factor();
                open.tab.resized((size.width, size.height), scale);
                // Drawn at once: a window being dragged larger is not left empty.
                if open.tab.frame(Instant::now()) == Frame::Drawn {
                    self.said_drawn();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let size = open.window.inner_size();
                open.tab.resized((size.width, size.height), scale_factor);
                open.tab.set_refresh(refresh(&open.window));
            }
            WindowEvent::Moved(_) => open.tab.set_refresh(refresh(&open.window)),
            // A hidden window draws all the same: tests read its pictures.
            WindowEvent::Occluded(occluded) if !hidden => open.tab.set_shown(!occluded),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut drawn = false;
        for (number, open) in self.tabs.numbered_mut() {
            if !open.dropped.is_empty() {
                let dropped = std::mem::take(&mut open.dropped);
                open.tab.paste_paths(&dropped);
            }
            if let Some(at) = open.tab.folder_deadline() {
                if at > now {
                    next = Some(next.map_or(at, |other| other.min(at)));
                } else if let Some(title) = open.tab.check_folder() {
                    open.window.set_title(&title);
                }
            }
            // A selection dragged past an edge scrolls on its own; a blinking cursor
            // blinks.
            for at in [open.tab.drag_tick(now), open.tab.blink(now)]
                .into_iter()
                .flatten()
            {
                next = Some(next.map_or(at, |next| next.min(at)));
            }
            let mut frame = open.tab.frame(now);
            if frame == Frame::Drawn {
                drawn = true;
                if let Some(made) = open.made.take() {
                    trace::tab_drawn(number, made.elapsed());
                }
                // And when the next is due, if this one left something out.
                frame = open.tab.frame(now);
            }
            if let Frame::NotBefore(at) = frame {
                next = Some(next.map_or(at, |next| next.min(at)));
            }
        }
        if drawn {
            self.said_drawn();
        }
        event_loop.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// Where the `zed` command is: where it is installed. A build with automation takes
/// `TERMY_ZED` first, when it is set: a path, or nothing for no zed, so that tests
/// do not depend on what this Mac has.
fn zed() -> Option<PathBuf> {
    #[cfg(feature = "automation")]
    if let Some(zed) = std::env::var_os("TERMY_ZED") {
        return (!zed.is_empty()).then(|| PathBuf::from(zed));
    }
    links::find_zed(std::env::var_os("PATH").as_deref(), home().as_deref())
}

/// Gives the pointer over a window the shape its tab wants, if it changed.
fn show_pointer(open: &mut Open) {
    let shape = open.tab.pointer();
    if open.shape != Some(shape) {
        open.shape = Some(shape);
        open.window.set_cursor(match shape {
            Pointer::Text => CursorIcon::Text,
            Pointer::Arrow => CursorIcon::Default,
            Pointer::Hand => CursorIcon::Pointer,
        });
    }
}

/// What a mailbox calls when its tab has news: a user event with the tab's number,
/// once there is an event loop to take it. News before that waits in the mailbox,
/// which is emptied when the tab is made.
fn wake(
    proxy: &Arc<OnceLock<EventLoopProxy<UserEvent>>>,
    number: u64,
) -> impl Fn() + Send + Sync + 'static {
    let proxy = Arc::clone(proxy);
    move || {
        if let Some(proxy) = proxy.get() {
            let _ = proxy.send_event(UserEvent::Mail(number));
        }
    }
}

/// The event loop. A quiet app is an accessory that is not made active: no icon in
/// the Dock, and the keyboard stays where it is.
fn event_loop(quiet: bool) -> Result<EventLoop<UserEvent>, String> {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    builder.with_default_menu(true);
    if quiet {
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false);
    }
    builder
        .build()
        .map_err(|error| format!("cannot start: {error}"))
}

/// The config, where it is, and what is wrong with it: the file asked for, else
/// the one at the usual place, where the commented defaults are written at the first
/// start. A file that cannot be used is said, and the defaults are used.
fn read_config(asked: Option<&Path>) -> (Config, PathBuf, Option<String>) {
    let path = match asked {
        Some(path) if !path.exists() => {
            eprintln!(
                "termy: {} is not there; the defaults are used",
                path.display()
            );
            return (Config::default(), path.to_owned(), None);
        }
        Some(path) => path.to_owned(),
        None => {
            let path = config::default_path();
            if let Err(error) = config::write_default_if_missing(&path) {
                eprintln!(
                    "termy: cannot write the default config to {}: {error}",
                    path.display()
                );
            }
            path
        }
    };
    match config::load(&path) {
        Ok(config) => (config, path, None),
        Err(error) => {
            let message = format!("{}: {error} (the defaults are in use)", file_name(&path));
            eprintln!("termy: {message}");
            (Config::default(), path, Some(message))
        }
    }
}

/// The name of a file, without its folders, as messages name the config.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// What opens a file in the user's text editor.
fn editor(path: &Path) -> Process {
    let mut command = Process::new("/usr/bin/open");
    command.arg("-t").arg(path);
    command
}

fn usage() -> String {
    #[cfg(feature = "automation")]
    return format!("{}{}", start::USAGE, start::AUTOMATION_USAGE);
    #[cfg(not(feature = "automation"))]
    start::USAGE.to_string()
}

/// Where a program starts when the command line does not say.
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_dir())
}

/// The time between two frames on the display a window is on.
fn refresh(window: &Window) -> Duration {
    window
        .current_monitor()
        .and_then(|monitor| monitor.refresh_rate_millihertz())
        .filter(|millihertz| *millihertz >= 1000)
        .map_or(REFRESH, |millihertz| {
            Duration::from_micros(1_000_000_000 / u64::from(millihertz))
        })
}

/// The `NSView` of a window.
fn view_of(window: &Window) -> Option<NonNull<c_void>> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view),
        _ => None,
    }
}

fn alt_keys(option: OptionAsAlt) -> AltKeys {
    match option {
        OptionAsAlt::None => AltKeys::None,
        OptionAsAlt::Left => AltKeys::OnlyLeft,
        OptionAsAlt::Right => AltKeys::OnlyRight,
        OptionAsAlt::Both => AltKeys::Both,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_opens_in_an_editor() {
        let command = editor(Path::new("/somewhere/termy/config.toml"));
        assert_eq!(command.get_program(), "/usr/bin/open");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-t", "/somewhere/termy/config.toml"]);
    }
}

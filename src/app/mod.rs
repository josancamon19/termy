//! The termy app: a window that runs a program on a terminal and draws it with the
//! renderer. winit's types stay in this module and the ones below it.

#[cfg(feature = "automation")]
mod automation;
mod keymap;
mod renderers;
mod start;
mod tab;
mod trace;

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use termy::config::{self, Config, KeysConfig, OptionAsAlt};
use termy::input::{Action, Bindings, Mods, MouseButton, WheelDelta};
use termy::platform::{self, Layer, Pasteboard};
use termy::session::{EventSink, Mailbox};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    ElementState, Ime, Modifiers, MouseButton as Button, MouseScrollDelta, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersKeyState;
use winit::platform::macos::{
    ActivationPolicy, EventLoopBuilderExtMacOS, OptionAsAlt as AltKeys, WindowAttributesExtMacOS,
};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};

use self::keymap::{KeyParts, key_input};
use self::renderers::Renderers;
use self::start::{Command, Started};
use self::tab::{Frame, Pointer, REFRESH, Tab};

/// The number of the first tab, which its mailbox wakes the app with.
const FIRST: u64 = 1;

/// What wakes the event loop besides the system.
pub enum UserEvent {
    /// The session of the tab with this number has news.
    Mail(u64),
    /// A request that came on the automation socket.
    #[cfg(feature = "automation")]
    Automation(automation::Call),
    /// `kill` was answered on the automation socket: the app ends.
    #[cfg(feature = "automation")]
    Quit,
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
    let (config, config_path) = read_config(args.config.as_deref());
    trace::step("config");
    let bindings = Bindings::new(&config.keys).unwrap_or_else(|error| {
        eprintln!("termy: {error}; the default shortcuts are used");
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
        automation::serve(listener, log, event_loop.create_proxy());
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
        first: Some((mailbox, started)),
        tabs: Tabs::default(),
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
    /// The first tab's mailbox, and what the starter thread hands over, until the
    /// first window is open.
    first: Option<(Arc<Mailbox>, Receiver<Started>)>,
    tabs: Tabs<WindowId, Open>,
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

/// A window and the tab in it.
struct Open {
    window: Window,
    tab: Tab,
    /// The shape the pointer was given last.
    shape: Option<Pointer>,
}

impl App {
    /// Opens the first window, once the starter thread has handed over the program
    /// and what draws: the window is shown with its first frame drawn.
    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        mailbox: Arc<Mailbox>,
        started: Receiver<Started>,
    ) -> Result<(), String> {
        let session = match started.recv() {
            Ok(Started::Session(session)) => session,
            Ok(Started::Failed(error)) => return Err(error),
            _ => return Err("the program was not started".into()),
        };
        let (renderer, scale, warning) = match started.recv() {
            Ok(Started::Renderer(renderer, scale, warning)) => (renderer, scale, warning),
            Ok(Started::Failed(error)) => return Err(error),
            _ => return Err("there is nothing to draw with".into()),
        };
        if let Some(warning) = warning {
            eprintln!("termy: {warning}");
        }
        let config = Rc::clone(&self.config);
        let (width, height) =
            renderer.size_for(config.window.columns.into(), config.window.rows.into());
        let cell = renderer.geometry().cell;
        let mut attributes = Window::default_attributes()
            .with_title("termy")
            .with_inner_size(PhysicalSize::new(width, height))
            .with_resize_increments(PhysicalSize::new(cell.0, cell.1))
            .with_visible(false)
            .with_option_as_alt(alt_keys(config.keys.option_as_alt));
        if self.hidden || self.inactive {
            attributes = attributes.with_active(false);
        }
        let window = event_loop
            .create_window(attributes)
            .map_err(|error| format!("cannot open a window: {error}"))?;
        trace::step("window");
        window.set_ime_allowed(true);
        let view = view_of(&window).ok_or("the window has no view")?;
        let window_scale = window.scale_factor();
        let inner = window.inner_size();
        let size = (inner.width, inner.height);
        let layer = Layer::new(renderer.device(), size, window_scale);
        // SAFETY: the view of a window that is open, on the main thread.
        unsafe {
            layer.attach(view);
            platform::set_window_background(view, config.colors.background);
        }
        let renderers = Rc::new(Renderers::new(Rc::clone(&config), *renderer, scale));
        let bindings = Rc::clone(&self.bindings);
        let mut tab = Tab::new(
            session,
            mailbox,
            renderers,
            bindings,
            config,
            layer,
            size,
            window_scale,
        )?;
        tab.set_refresh(refresh(&window));
        // What the session said before there was a window to say it to.
        let changes = tab.mail();
        if let Some(title) = &changes.title {
            window.set_title(title);
        }
        self.clipboard(&changes, tab.focused());
        self.wrote |= changes.redraw;
        if tab.frame(Instant::now()) == Frame::Drawn {
            self.said_drawn();
        }
        if !self.hidden {
            window.set_visible(true);
        }
        let id = window.id();
        self.tabs.insert(
            FIRST,
            id,
            Open {
                window,
                tab,
                shape: None,
            },
        );
        if changes.close {
            self.close(event_loop, id);
        }
        Ok(())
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
        self.clipboard(&changes, focused);
        self.wrote |= changes.redraw;
        if changes.close {
            self.close(event_loop, id);
        }
    }

    /// Closes a window, and hangs up on its program; with no window left the app
    /// ends. Closing a window that is gone is nothing.
    fn close(&mut self, event_loop: &ActiveEventLoop, id: WindowId) {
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

    /// Does what a shortcut's action asks: the tab's actions in the tab, the rest
    /// here. Tabs and windows of their own are for the next version: those actions
    /// do nothing.
    fn perform(&mut self, event_loop: &ActiveEventLoop, action: Action) -> Result<(), String> {
        let hidden = self.hidden;
        let Some(open) = self.tabs.first_mut() else {
            return Err("there is no window".into());
        };
        if open.tab.perform(&action) {
            // A new font size: the window grows and shrinks by its cells.
            let (width, height) = open.tab.geometry().cell;
            open.window
                .set_resize_increments(Some(PhysicalSize::new(width, height)));
            return Ok(());
        }
        match action {
            Action::Paste => {
                if let Some(text) = self.pasteboard.text() {
                    open.tab.paste(&text);
                }
            }
            // A window never shown stays as it is.
            Action::ToggleFullScreen if hidden => {}
            Action::ToggleFullScreen => {
                let full = open.window.fullscreen().is_some();
                open.window
                    .set_fullscreen((!full).then_some(Fullscreen::Borderless(None)));
            }
            Action::OpenConfig => self.open_config()?,
            Action::CloseTab => {
                let id = open.window.id();
                self.close(event_loop, id);
            }
            Action::NewWindow
            | Action::NewTab
            | Action::NextTab
            | Action::PreviousTab
            | Action::GoToTab(_) => {}
            action => return Err(format!("\"{}\" is not done here", action.name())),
        }
        Ok(())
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
            Request::Paste { text } => match self.tabs.first_mut() {
                Some(open) => {
                    open.tab.paste(text);
                    automation::Reply::Done(Ok(String::new()))
                }
                None => automation::Reply::Done(Err("there is no window yet".into())),
            },
            Request::Action { name } => {
                let action = Action::named(name).ok_or(format!("there is no action \"{name}\""));
                let done = action.and_then(|action| self.perform(event_loop, action));
                automation::Reply::Done(done.map(|()| String::new()))
            }
            request => match self.tabs.first_mut() {
                Some(open) => {
                    // SAFETY: the view of a window that is open, on the main thread.
                    let background = view_of(&open.window)
                        .and_then(|view| unsafe { platform::window_background(view) });
                    automation::answer(&open.window, &mut open.tab, background, request)
                }
                None => automation::Reply::Done(Err("there is no window yet".into())),
            },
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
            let open = self.tabs.first_mut().ok_or("there is no window yet")?;
            if let Some(action) = open.tab.key(input) {
                self.perform(event_loop, action)?;
            }
        }
        Ok(String::new())
    }

    /// After the event loop: every program left is hung up, and nothing is waited
    /// for, neither programs nor windows.
    fn end(self) -> ExitCode {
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
        let Some((mailbox, started)) = self.first.take() else {
            return;
        };
        trace::step("resumed");
        if let Err(error) = self.open(event_loop, mailbox, started) {
            eprintln!("termy: {error}");
            self.code = 1;
            event_loop.exit();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Mail(number) => self.mail(event_loop, number),
            #[cfg(feature = "automation")]
            UserEvent::Automation(call) => self.automate(event_loop, call),
            #[cfg(feature = "automation")]
            UserEvent::Quit => self.close_all(event_loop),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if let WindowEvent::CloseRequested = event {
            self.close(event_loop, id);
            return;
        }
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.modifiers(modifiers);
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
                let action = key_input(&parts, mods).and_then(|input| open.tab.key(input));
                if let Some(action) = action {
                    if let Err(error) = self.perform(event_loop, action) {
                        eprintln!("termy: {error}");
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                open.tab
                    .pointer_moved(position.x, position.y, mods, Instant::now());
                let shape = open.tab.pointer();
                if open.shape != Some(shape) {
                    open.shape = Some(shape);
                    open.window.set_cursor(match shape {
                        Pointer::Text => CursorIcon::Text,
                        Pointer::Arrow => CursorIcon::Default,
                    });
                }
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
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let delta = match delta {
                    MouseScrollDelta::LineDelta(_, lines) => WheelDelta::Lines(lines),
                    MouseScrollDelta::PixelDelta(pixels) => WheelDelta::Pixels(pixels.y),
                };
                open.tab.wheel(delta, mods);
            }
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
            WindowEvent::Focused(focused) => open.tab.set_focused(focused),
            // A hidden window draws all the same: tests read its pictures.
            WindowEvent::Occluded(occluded) if !hidden => open.tab.set_shown(!occluded),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut drawn = false;
        for open in self.tabs.values_mut() {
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

/// The open tabs, each in a window of its own, by the window's key; and the key of
/// each tab by its number, which its mailbox wakes the app with.
struct Tabs<K, T> {
    by_key: HashMap<K, T>,
    keys: HashMap<u64, K>,
}

impl<K, T> Default for Tabs<K, T> {
    fn default() -> Self {
        Tabs {
            by_key: HashMap::new(),
            keys: HashMap::new(),
        }
    }
}

impl<K: Copy + Eq + Hash, T> Tabs<K, T> {
    fn insert(&mut self, number: u64, key: K, tab: T) {
        self.keys.insert(number, key);
        self.by_key.insert(key, tab);
    }

    /// Takes a tab out. One that is gone already is nothing.
    fn remove(&mut self, key: &K) -> Option<T> {
        let tab = self.by_key.remove(key)?;
        self.keys.retain(|_, kept| kept != key);
        Some(tab)
    }

    /// The key of the tab with this number, while it is open.
    fn find(&self, number: u64) -> Option<K> {
        self.keys.get(&number).copied()
    }

    fn get_mut(&mut self, key: &K) -> Option<&mut T> {
        self.by_key.get_mut(key)
    }

    /// The tab the user is in: in this version there is one.
    fn first_mut(&mut self) -> Option<&mut T> {
        self.by_key.values_mut().next()
    }

    fn values(&self) -> impl Iterator<Item = &T> {
        self.by_key.values()
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.by_key.values_mut()
    }

    #[cfg(feature = "automation")]
    fn keys(&self) -> Vec<K> {
        self.by_key.keys().copied().collect()
    }

    fn is_empty(&self) -> bool {
        self.by_key.is_empty()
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

/// The config, and where it is: the file asked for, else the one at the usual
/// place, where the commented defaults are written at the first start. A file that
/// cannot be used is said, and the defaults are used.
fn read_config(asked: Option<&Path>) -> (Config, PathBuf) {
    let path = match asked {
        Some(path) if !path.exists() => {
            eprintln!(
                "termy: {} is not there; the defaults are used",
                path.display()
            );
            return (Config::default(), path.to_owned());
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
    let config = config::load(&path).unwrap_or_else(|error| {
        eprintln!("termy: {}: {error}; the defaults are used", path.display());
        Config::default()
    });
    (config, path)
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

    #[test]
    fn closing_twice_is_closing_once() {
        let mut tabs: Tabs<char, &str> = Tabs::default();
        tabs.insert(1, 'a', "first");
        tabs.insert(2, 'b', "second");
        assert_eq!(tabs.find(1), Some('a'));
        assert_eq!(tabs.remove(&'a'), Some("first"));
        // Closed again: nothing happens, and the other is left.
        assert_eq!(tabs.remove(&'a'), None);
        assert!(!tabs.is_empty());
        // News for the tab that is gone finds no window.
        assert_eq!(tabs.find(1), None);
        assert_eq!(tabs.find(2), Some('b'));
        assert_eq!(tabs.remove(&'b'), Some("second"));
        assert!(tabs.is_empty());
    }
}

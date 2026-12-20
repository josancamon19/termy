//! The app driven over a socket, for tests and measurements: only in a build with the
//! `automation` feature.
//!
//! A thread of its own answers the socket. What concerns only the session it answers
//! itself, with the session the main thread hands it; the rest the main thread
//! answers, as a user event with a channel for the answer.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use core_graphics::image::CGImage;
use core_graphics::sys::CGImage as CGImageSys;
use core_graphics::window::{
    kCGWindowImageBestResolution, kCGWindowImageBoundsIgnoreFraming,
    kCGWindowListOptionIncludingWindow,
};
use foreign_types::ForeignType;
use objc2::msg_send;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView};
use objc2_foundation::{NSPoint, NSString};
use serde_json::{Value, json};
use termy::config::Rgb;
use termy::control::{EventLog, Listener, Request, answer_session, side_named};
use termy::input::{Mods, MouseButton, WheelDelta, parse_mods};
use termy::platform;
use termy::render::{pixels_of, write_png};
use termy::session::{EventSink, Mailbox, Session, SessionEvent, Side, ViewPoint};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoopProxy;
use winit::window::Window;

use super::tab::Tab;
use super::{MIN_GRID, UserEvent};

/// How much of the program's output is kept for `raw`, as the probe keeps.
pub const CAPTURE: usize = 16 << 20;

/// How long the main thread may take to answer.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long `resize` waits for the program to have the grid asked for.
const RESIZE_PATIENCE: Duration = Duration::from_secs(2);

/// Hands each event of a session to its mailbox and to the log the socket reads.
pub struct Both {
    pub mailbox: Arc<Mailbox>,
    pub log: Arc<EventLog>,
}

impl EventSink for Both {
    fn send(&self, event: SessionEvent) {
        self.log.send(event.clone());
        self.mailbox.send(event);
    }
}

/// A request for the main thread, and where its answer goes.
pub struct Call {
    pub request: Request,
    pub reply: Sender<Reply>,
}

/// What the main thread answers.
pub enum Reply {
    /// The answer.
    Done(Result<String, String>),
    /// The request concerns only the session of tab `tab`: the socket's thread
    /// answers it, with what that session reported to `log`.
    Session {
        tab: u64,
        session: Arc<Session>,
        log: Arc<EventLog>,
    },
    /// The window was asked for the size of a grid: the answer is the grid the
    /// program has once it has that one, or after a while.
    Resizing(Arc<Session>, (u16, u16)),
}

/// Answers requests on `listener` on a thread of its own, for as long as the app
/// runs. After it has answered `kill`, it tells the app to end.
pub fn serve(listener: Listener, proxy: EventLoopProxy<UserEvent>) {
    let served = thread::Builder::new()
        .name("termy-automation".into())
        .spawn(move || {
            // The output of each tab's program that no `raw` has cleared yet.
            let mut raw = HashMap::new();
            loop {
                match listener.serve(|request| ask(&proxy, &mut raw, request)) {
                    Ok(Some(Request::Kill)) => {
                        let _ = proxy.send_event(UserEvent::Quit);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        eprintln!("termy: automation stops: {error}");
                        return;
                    }
                }
            }
        });
    if let Err(error) = served {
        eprintln!("termy: automation cannot start: {error}");
    }
}

/// Has the main thread answer `request`, or answers it with the session it hands
/// over.
fn ask(
    proxy: &EventLoopProxy<UserEvent>,
    raw: &mut HashMap<u64, Vec<u8>>,
    request: &Request,
) -> Result<String, String> {
    let (reply, replied) = mpsc::channel();
    let call = Call {
        request: request.clone(),
        reply,
    };
    proxy
        .send_event(UserEvent::Automation(call))
        .map_err(|_| "the app is ending".to_string())?;
    match replied.recv_timeout(PATIENCE) {
        Ok(Reply::Done(answer)) => answer,
        Ok(Reply::Session { tab, session, log }) => {
            answer_session(&session, &log, raw.entry(tab).or_default(), request)
                .unwrap_or_else(|| Err(format!("\"{}\" went unanswered", request.name())))
        }
        Ok(Reply::Resizing(session, grid)) => Ok(resized(&session, grid)),
        Err(_) => Err("the app did not answer".into()),
    }
}

/// Waits until the program has `grid`, [`RESIZE_PATIENCE`] at most, and says the
/// grid it has.
fn resized(session: &Session, (cols, rows): (u16, u16)) -> String {
    let deadline = Instant::now() + RESIZE_PATIENCE;
    loop {
        let size = session.size();
        if (size.cols, size.rows) == (cols, rows) || Instant::now() >= deadline {
            return format!("{}x{}", size.cols, size.rows);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// The tab a request is for: its window, itself, its number and the log of what
/// its session reported.
pub struct Asked<'a> {
    pub window: &'a Window,
    pub tab: &'a mut Tab,
    pub number: u64,
    pub log: &'a Arc<EventLog>,
}

/// Answers on the main thread what is not the session's alone. `background` is the
/// window's own color, as AppKit has it.
pub fn answer(asked: Asked<'_>, background: Option<Rgb>, request: &Request) -> Reply {
    let Asked {
        window,
        tab,
        number,
        log,
    } = asked;
    match request {
        Request::Send { .. }
        | Request::SendHex { .. }
        | Request::Wait { .. }
        | Request::WaitIdle { .. }
        | Request::Text { .. }
        | Request::Raw { .. }
        | Request::Modes
        | Request::Events { .. }
        | Request::Status => Reply::Session {
            tab: number,
            session: Arc::clone(tab.session()),
            log: Arc::clone(log),
        },
        Request::Window => {
            Reply::Done(Ok(window_json(window, tab, number, background).to_string()))
        }
        Request::Png { path } => Reply::Done(png(tab, path)),
        Request::Shot { path } => Reply::Done(shot(window, path)),
        Request::Resize { cols, rows } => {
            // No smaller than a window can be dragged to.
            let (cols, rows) = (&(*cols).max(MIN_GRID.0), &(*rows).max(MIN_GRID.1));
            let (width, height) = tab.geometry().size_for((*cols).into(), (*rows).into());
            if let Some(size) = window.request_inner_size(PhysicalSize::new(width, height)) {
                // Taken at once, and no word of it comes later.
                tab.resized((size.width, size.height), window.scale_factor());
            }
            Reply::Resizing(Arc::clone(tab.session()), (*cols, *rows))
        }
        Request::Focus { focused } => {
            tab.set_focused(*focused);
            Reply::Done(Ok(String::new()))
        }
        // The socket's thread ends the app once the answer is on its way.
        Request::Kill => Reply::Done(Ok(String::new())),
        Request::NsKey {
            code,
            chars,
            plain,
            mods,
            up,
            repeat,
        } => Reply::Done(send_key(window, *code, chars, plain, mods, *up, *repeat)),
        // Answered where the app's actions are.
        Request::Key { .. } | Request::Action { .. } => Reply::Done(Err("not here".into())),
        Request::Mouse {
            button,
            kind,
            col,
            row,
            mods,
            side,
        } => Reply::Done(mouse(tab, button, kind, (*row, *col), mods, side)),
        Request::Wheel {
            lines,
            col,
            row,
            mods,
        } => Reply::Done(wheel(tab, *lines, (*row, *col), mods)),
        Request::Paste { .. }
        | Request::Clipboard { .. }
        | Request::Tabs
        | Request::Select { .. }
        | Request::Opened
        | Request::Drop { .. } => Reply::Done(Err("not here".into())),
    }
}

/// The middle of a half of a cell, in pixels of the drawing area: where a request
/// puts the pointer.
fn point(tab: &Tab, (row, col): (usize, usize), side: Side) -> (f64, f64) {
    let (left, top, width, height) = tab.geometry().cell_rect(ViewPoint { row, col });
    let quarter = f64::from(width) / 4.0;
    let x = f64::from(left)
        + match side {
            Side::Left => quarter,
            Side::Right => 3.0 * quarter,
        };
    (x, f64::from(top) + f64::from(height) / 2.0)
}

/// Moves the pointer to a half of a cell, and presses or lets go of a button there,
/// as the hand would.
fn mouse(
    tab: &mut Tab,
    button: &str,
    kind: &str,
    at: (usize, usize),
    mods: &str,
    side: &str,
) -> Result<String, String> {
    let mods = parse_mods(mods)?;
    let (x, y) = point(tab, at, side_named(side)?);
    let button = match button {
        "left" => MouseButton::Left,
        "middle" => MouseButton::Middle,
        "right" => MouseButton::Right,
        "none" => MouseButton::None,
        other => {
            return Err(format!(
                "unknown mouse button \"{other}\" (there are left, middle, right and none; \
                 the wheel is a request of its own)"
            ));
        }
    };
    let pressed = match kind {
        "press" => Some(true),
        "release" => Some(false),
        "motion" => None,
        other => {
            return Err(format!(
                "unknown mouse action \"{other}\" (there are press, release and motion)"
            ));
        }
    };
    if pressed.is_some() && button == MouseButton::None {
        return Err("a press or a release needs a button".into());
    }
    let now = Instant::now();
    tab.pointer_moved(x, y, mods, now);
    if let Some(pressed) = pressed {
        tab.button(button, pressed, mods, now);
    }
    Ok(String::new())
}

/// Turns the wheel over a cell by `lines`, as pixels of that many lines, so that the
/// number is what scrolls.
fn wheel(tab: &mut Tab, lines: i32, at: (usize, usize), mods: &str) -> Result<String, String> {
    let mods = parse_mods(mods)?;
    let (x, y) = point(tab, at, Side::Left);
    tab.pointer_moved(x, y, mods, Instant::now());
    let pixels = f64::from(lines) * f64::from(tab.geometry().cell.1);
    tab.wheel(WheelDelta::Pixels(pixels), mods);
    Ok(String::new())
}

/// Makes a key event as macOS makes one and gives it to the window's view, which
/// takes it as it takes the keyboard's: winit, the key table, the shortcuts and the
/// encoder all have their say.
fn send_key(
    window: &Window,
    code: u16,
    chars: &str,
    plain: &str,
    mods: &str,
    up: bool,
    repeat: bool,
) -> Result<String, String> {
    let mods = parse_mods(mods)?;
    let view = super::view_of(window).ok_or("the window has no view")?;
    let mut flags = NSEventModifierFlags::empty();
    for (held, flag) in [
        (Mods::SHIFT, NSEventModifierFlags::NSEventModifierFlagShift),
        (Mods::CTRL, NSEventModifierFlags::NSEventModifierFlagControl),
        (Mods::ALT, NSEventModifierFlags::NSEventModifierFlagOption),
        (
            Mods::SUPER,
            NSEventModifierFlags::NSEventModifierFlagCommand,
        ),
    ] {
        if mods.contains(held) {
            flags |= flag;
        }
    }
    let kind = if up {
        NSEventType::KeyUp
    } else {
        NSEventType::KeyDown
    };
    // SAFETY: the view of a window that is open, on the main thread; the event is
    // made of plain values and given to the view as AppKit gives it one.
    unsafe {
        let view: &NSView = view.cast::<NSView>().as_ref();
        let number = view.window().map_or(0, |window| window.windowNumber());
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            flags,
            0.0,
            number,
            None,
            &NSString::from_str(chars),
            &NSString::from_str(plain),
            repeat,
            code,
        )
        .ok_or("AppKit made no such key event")?;
        if up {
            let _: () = msg_send![view, keyUp: &*event];
        } else {
            let _: () = msg_send![view, keyDown: &*event];
        }
    }
    Ok(String::new())
}

fn window_json(window: &Window, tab: &Tab, number: u64, background: Option<Rgb>) -> Value {
    let (cols, rows) = tab.grid();
    let (width, height) = tab.size();
    let geometry = tab.geometry();
    json!({
        "tab": number,
        "menus": platform::menu_titles(),
        "message": tab.message(),
        "link": tab.hovered_link(),
        "width": width,
        "height": height,
        "scale": tab.scale(),
        "cols": cols,
        "rows": rows,
        "cell_width": geometry.cell.0,
        "cell_height": geometry.cell.1,
        "font_size": tab.font_size(),
        "title": window.title(),
        "focused": tab.focused(),
        "visible": window.is_visible().unwrap_or(false),
        "fullscreen": window.fullscreen().is_some(),
        "frames": tab.frames(),
        "unfinished": tab.unfinished(),
        "submitted_row": tab.submitted_row,
        "submitted_screen": tab.submitted_screen,
        "scrolled_back": tab.scrolled_back(),
        "background": background.map(|color| format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)),
    })
}

/// Saves what the window server shows of the window, its title bar included, as a
/// PNG file at `path`, and says its size. An app may take pictures of its own
/// windows without the permission to record the screen.
fn shot(window: &Window, path: &str) -> Result<String, String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err("the path must be absolute".into());
    }
    let view = super::view_of(window).ok_or("the window has no view")?;
    // SAFETY: the view of a live window; this is the main thread.
    let view: &NSView = unsafe { view.cast::<NSView>().as_ref() };
    let ns_window = view.window().ok_or("the view is in no window")?;
    // SAFETY: reads a property of a live window.
    let number = unsafe { ns_window.windowNumber() };
    let picture = window_picture(number as u32).ok_or("the window is not on the screen")?;
    let image = pixels_of(&picture);
    write_png(&image, path).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(format!("{}x{}", image.width, image.height))
}

/// What the window server shows of a window: without its shadow, a pixel for each
/// pixel of the display it is on (not one for each point). `None` when it shows
/// nothing of it.
fn window_picture(window: u32) -> Option<CGImage> {
    // macOS 15's headers have this function given up for ScreenCaptureKit, which
    // asks for the permission to record the screen even for an app's own windows.
    // It is still in CoreGraphics: asked for by name, it is used while it is there.
    type Capture = unsafe extern "C" fn(CGRect, u32, u32, u32) -> *mut CGImageSys;
    // SAFETY: looks a name up among the libraries loaded.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"CGWindowListCreateImage".as_ptr()) };
    if found.is_null() {
        return None;
    }
    // SAFETY: the function of that name has this signature.
    let capture: Capture = unsafe { std::mem::transmute::<*mut c_void, Capture>(found) };
    let anywhere = CGRect::new(
        &CGPoint::new(f64::INFINITY, f64::INFINITY),
        &CGSize::new(0.0, 0.0),
    );
    // SAFETY: the bounds of the window itself (a null rectangle), one window by its
    // number, and options of CoreGraphics; what it gives is ours, or null.
    let picture = unsafe {
        capture(
            anywhere,
            kCGWindowListOptionIncludingWindow,
            window,
            kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution,
        )
    };
    // SAFETY: a picture of our own, or null.
    (!picture.is_null()).then(|| unsafe { CGImage::from_ptr(picture) })
}

/// Saves what the window shows as a PNG file at `path`, and says its size.
fn png(tab: &mut Tab, path: &str) -> Result<String, String> {
    let path = Path::new(path);
    if !path.is_absolute() {
        return Err("the path must be absolute".into());
    }
    let image = tab.picture()?;
    write_png(&image, path).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(format!("{}x{}", image.width, image.height))
}

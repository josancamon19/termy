//! Windows grouped as tabs, as AppKit shows them. The main thread's only: an
//! `NSWindow` is had nowhere else.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::ClassType;
use objc2::rc::Retained;
use objc2_app_kit::{NSView, NSWindow, NSWindowOrderingMode};

/// The window of a view.
///
/// # Safety
///
/// `view` is a live `NSView` and this is the main thread.
pub unsafe fn window_of(view: NonNull<c_void>) -> Option<Retained<NSWindow>> {
    // SAFETY: the caller's promise.
    let view: &NSView = unsafe { view.cast::<NSView>().as_ref() };
    view.window()
}

/// The windows of `window`'s group in the order its tab bar shows them; the window
/// alone when it is in none.
pub fn tabs_of(window: &NSWindow) -> Vec<Retained<NSWindow>> {
    // SAFETY: reads a property of a live window.
    match unsafe { window.tabbedWindows() } {
        Some(tabs) => tabs.to_vec_retained(),
        None => vec![window.retain()],
    }
}

/// Makes `new` the last tab of `window`'s group (a group of the two when `window`
/// is in none). `new` is not selected.
pub fn add_tab(window: &NSWindow, new: &NSWindow) {
    let last = tabs_of(window).pop().unwrap_or_else(|| window.retain());
    // SAFETY: two live windows of this app, on the main thread.
    unsafe { last.addTabbedWindow_ordered(new, NSWindowOrderingMode::NSWindowAbove) };
}

/// Shows `window` in its group, as its tab would when clicked.
pub fn select_tab(window: &NSWindow) {
    if let Some(group) = window.tabGroup() {
        group.setSelectedWindow(Some(window));
    }
}

/// The window `window`'s group shows; `window` itself when it is in none.
pub fn selected_tab(window: &NSWindow) -> Retained<NSWindow> {
    window
        .tabGroup()
        // SAFETY: reads a property of a live group.
        .and_then(|group| unsafe { group.selectedWindow() })
        .unwrap_or_else(|| window.retain())
}

/// Brings `window` to the front of the app's windows and gives it the keyboard,
/// without making the app the active one (as winit's `focus_window` would).
pub fn show(window: &NSWindow) {
    window.makeKeyAndOrderFront(None);
}

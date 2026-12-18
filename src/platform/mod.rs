//! The parts of macOS the app uses that are neither a window nor the GPU: the
//! pasteboard, the layer a window shows, and a few settings of the system.

pub mod layer;
pub mod pasteboard;

use std::ffi::c_void;
use std::ptr::NonNull;
use std::time::Duration;

use core_graphics::display::CGDisplay;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSColor, NSColorSpace, NSEvent, NSView};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSUserDefaults};

use crate::config::Rgb;

pub use layer::{Drawable, Layer};
pub use pasteboard::Pasteboard;

/// The double-click time used when the system's cannot be read.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// The longest time between the two presses of a double click, as the user has it
/// set in the system's settings.
pub fn double_click_interval() -> Duration {
    // SAFETY: a property of the class that reads a setting, from any thread.
    let seconds = unsafe { NSEvent::doubleClickInterval() };
    if seconds.is_finite() && seconds > 0.0 {
        Duration::from_secs_f64(seconds.min(60.0))
    } else {
        DOUBLE_CLICK
    }
}

/// Pixels a point on the main display: 2 on a Retina display, 1 otherwise, and 1
/// when there is no display to ask. Needs no AppKit, so it can be asked before the
/// app has started.
pub fn main_display_scale() -> f64 {
    let Some(mode) = CGDisplay::main().display_mode() else {
        return 1.0;
    };
    let (pixels, points) = (mode.pixel_width(), mode.width());
    if pixels == 0 || points == 0 {
        return 1.0;
    }
    pixels as f64 / points as f64
}

/// Has a held key repeat in this process, as a terminal's keys must, where macOS
/// would open its menu of accents for a held letter. This registers a default for
/// the running process only; nothing is written to the user's settings.
pub fn keys_repeat_when_held() {
    let key = NSString::from_str("ApplePressAndHoldEnabled");
    let no = NSNumber::new_bool(false);
    let no: Retained<AnyObject> =
        Retained::into_super(Retained::into_super(Retained::into_super(no)));
    let defaults = NSDictionary::from_vec(&[&*key], vec![no]);
    // SAFETY: the defaults of the process may be registered from any thread, and
    // the dictionary holds a string for its key and a number for its value.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

/// Gives the window of `view` a background color: what shows around the layer
/// while the window is being resized.
///
/// # Safety
///
/// `view` is a live `NSView` and this is the main thread.
pub unsafe fn set_window_background(view: NonNull<c_void>, color: Rgb) {
    // SAFETY: the caller's promise.
    let view: &NSView = unsafe { view.cast::<NSView>().as_ref() };
    let Some(window) = view.window() else {
        return;
    };
    let part = |byte: u8| f64::from(byte) / 255.0;
    // SAFETY: makes a color from four numbers.
    let color = unsafe {
        NSColor::colorWithSRGBRed_green_blue_alpha(part(color.r), part(color.g), part(color.b), 1.0)
    };
    window.setBackgroundColor(Some(&color));
}

/// The background color of the window of `view`, in sRGB: `None` when the view is in
/// no window, or its color is no color in sRGB (a pattern).
///
/// # Safety
///
/// `view` is a live `NSView` and this is the main thread.
pub unsafe fn window_background(view: NonNull<c_void>) -> Option<Rgb> {
    // SAFETY: the caller's promise.
    let view: &NSView = unsafe { view.cast::<NSView>().as_ref() };
    let window = view.window()?;
    // SAFETY: reads a property of a live window, and converts the color it gives to
    // a color space there is; the components of a color in sRGB can then be read.
    let (red, green, blue) = unsafe {
        let color = window
            .backgroundColor()
            .colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
        (
            color.redComponent(),
            color.greenComponent(),
            color.blueComponent(),
        )
    };
    let byte = |part: f64| (part * 255.0).round().clamp(0.0, 255.0) as u8;
    Some(Rgb::new(byte(red), byte(green), byte(blue)))
}

#[cfg(test)]
mod tests {
    use objc2::rc::Retained;
    use objc2::{ClassType, msg_send};
    use objc2_foundation::{NSNumber, NSRegistrationDomain, NSString, NSUserDefaults};

    use super::*;

    #[test]
    fn the_main_display_has_a_scale() {
        let scale = main_display_scale();
        assert!((1.0..=3.0).contains(&scale), "{scale}");
        // A whole number or a half, as displays have.
        assert_eq!((scale * 2.0).fract(), 0.0, "{scale}");
    }

    #[test]
    fn the_double_click_time_is_sane() {
        let interval = double_click_interval();
        assert!(
            (Duration::from_millis(100)..=Duration::from_secs(5)).contains(&interval),
            "{interval:?}"
        );
    }

    #[test]
    fn held_keys_repeat() {
        keys_repeat_when_held();
        keys_repeat_when_held();
        // SAFETY: the defaults of this process may be read from any thread.
        let registered = unsafe {
            NSUserDefaults::standardUserDefaults().volatileDomainForName(NSRegistrationDomain)
        };
        let key = NSString::from_str("ApplePressAndHoldEnabled");
        // SAFETY: the dictionary is immutable and the key a string.
        let value = unsafe { registered.objectForKey(&key) }.expect("a registered default");
        // SAFETY: asks an object for its kind.
        let is_number: bool = unsafe { msg_send![&*value, isKindOfClass: NSNumber::class()] };
        assert!(is_number, "not a number");
        // SAFETY: it was just found to be a number.
        let value: Retained<NSNumber> = unsafe { Retained::cast(value) };
        assert!(!value.as_bool());
    }
}

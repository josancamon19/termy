//! Input encoding: turning keys, mouse actions and pasted text into the bytes a terminal
//! program expects. Everything here is a pure function with no window-system types.

pub mod bindings;
pub mod chord;
pub mod click;
pub mod keys;
pub mod mouse;
pub mod paste;
pub mod wheel;

pub use bindings::{Action, Bindings};
pub use chord::{parse_chord, parse_mods};
pub use click::Clicks;
pub use keys::{Key, KeyAction, KeyInput, KeyMode, Keypad, KittyFlags, ModKey, encode_key};
pub use mouse::{MouseButton, MouseInput, MouseKind, MouseMode, encode_mouse};
pub use paste::{encode_paste, join_paths, quote_path};
pub use wheel::{Wheel, WheelDelta};

bitflags::bitflags! {
    /// Modifier keys held during an input event.
    ///
    /// The bit values are the ones the kitty keyboard protocol uses, so a sequence's
    /// modifier parameter is `1 + bits`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct Mods: u8 {
        const SHIFT = 1;
        /// Option on a Mac keyboard.
        const ALT = 2;
        const CTRL = 4;
        /// Command on a Mac keyboard.
        const SUPER = 8;
    }
}

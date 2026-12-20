//! Termy: a small, fast, Mac-native terminal emulator.
//!
//! This library holds everything that can run without a window: configuration, the PTY,
//! the terminal session, the input encoders, the renderer, and the calls into macOS
//! that a window needs.

pub mod config;
#[cfg(feature = "control")]
pub mod control;
pub mod input;
pub mod links;
pub mod platform;
pub mod pty;
pub mod render;
pub mod session;

#[cfg(test)]
#[path = "../tests/perf/mod.rs"]
mod perf;

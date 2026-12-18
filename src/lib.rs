//! Termy: a small, fast, Mac-native terminal emulator.
//!
//! This library holds everything that can run without a window: configuration, the PTY,
//! the terminal session and the input encoders.

pub mod config;
pub mod input;
pub mod pty;
pub mod session;

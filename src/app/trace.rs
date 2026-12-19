//! What the app says about itself when asked, on standard error: each step of its
//! start with `TERMY_TRACE_STARTUP=1`, after the milliseconds since `main` began, and
//! how long each new tab took to its first frame; and with `TERMY_TRACE_KEYS=1`, how
//! long each key took to be on screen.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

struct Clock {
    started: Instant,
    on: bool,
    keys: bool,
}

static CLOCK: OnceLock<Clock> = OnceLock::new();

/// Starts the clock: the first thing `main` does.
pub fn start() {
    CLOCK.get_or_init(|| Clock {
        started: Instant::now(),
        on: std::env::var_os("TERMY_TRACE_STARTUP").is_some_and(|value| value == "1"),
        keys: std::env::var_os("TERMY_TRACE_KEYS").is_some_and(|value| value == "1"),
    });
}

/// Whether keys are traced.
pub fn keys() -> bool {
    CLOCK.get().is_some_and(|clock| clock.keys)
}

/// Says how long a key took from its event to the frame that shows what it did, and
/// how much of that went into waiting for a texture to draw into.
pub fn key_shown(took: Duration, drawable: Duration) {
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    eprintln!(
        "[key] {:.3} ms, {:.3} ms waiting for a drawable",
        ms(took),
        ms(drawable)
    );
}

/// Says that `step` is done, when the trace is on.
pub fn step(step: &str) {
    if let Some(clock) = CLOCK.get().filter(|clock| clock.on) {
        let ms = clock.started.elapsed().as_secs_f64() * 1000.0;
        eprintln!("[{ms:7.2} ms] {step}");
    }
}

/// Says, when the trace is on, how long tab `number` took from the action that made
/// it to its first frame.
pub fn tab_drawn(number: u64, took: Duration) {
    if CLOCK.get().is_some_and(|clock| clock.on) {
        eprintln!(
            "[new tab {number}] {:.1} ms to its first frame",
            took.as_secs_f64() * 1000.0
        );
    }
}

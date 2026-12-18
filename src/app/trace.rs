//! What the app says about its own start when `TERMY_TRACE_STARTUP=1`: each step on
//! a line of standard error, after the milliseconds since `main` began.

use std::sync::OnceLock;
use std::time::Instant;

struct Clock {
    started: Instant,
    on: bool,
}

static CLOCK: OnceLock<Clock> = OnceLock::new();

/// Starts the clock: the first thing `main` does.
pub fn start() {
    CLOCK.get_or_init(|| Clock {
        started: Instant::now(),
        on: std::env::var_os("TERMY_TRACE_STARTUP").is_some_and(|value| value == "1"),
    });
}

/// Says that `step` is done, when the trace is on.
pub fn step(step: &str) {
    if let Some(clock) = CLOCK.get().filter(|clock| clock.on) {
        let ms = clock.started.elapsed().as_secs_f64() * 1000.0;
        eprintln!("[{ms:7.2} ms] {step}");
    }
}

//! `termy`: a terminal for macOS, made for working with coding agents. It opens fast,
//! answers at once, and shows nothing but the terminal.

mod app;

fn main() -> std::process::ExitCode {
    app::run()
}

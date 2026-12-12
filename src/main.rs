use std::io::{self, IsTerminal};
use std::sync::atomic::AtomicBool;
static VERBOSE: AtomicBool = AtomicBool::new(false);
macro_rules! verbose {
    ($($arg:tt)*) => { if crate::VERBOSE.load(std::sync::atomic::Ordering::Relaxed) { eprintln!($($arg)*); } };
}
pub(crate) use verbose;
fn success() -> &'static str {
    if io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()) {
        "\x1b[32m[OK]\x1b[0m"
    } else {
        "[OK]"
    }
}
mod actions;
mod cli;
mod display;
mod forge;
mod markers;
mod model;
mod service;
mod snapshot;
mod tools;
fn main() -> std::process::ExitCode {
    match cli::run() {
        Ok(code) => code.into(),
        Err(e) => {
            let text = format!("{e:#}");
            eprintln!("{text}");
            if !text.starts_with("Warning:") && !text.starts_with("error:") {
                eprintln!("Try 'pr-feedback --help' for details.");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

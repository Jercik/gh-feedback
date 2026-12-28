use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::os::fd::AsFd;
use std::sync::atomic::AtomicBool;
static VERBOSE: AtomicBool = AtomicBool::new(false);
macro_rules! verbose {
    ($($arg:tt)*) => { if crate::VERBOSE.load(std::sync::atomic::Ordering::Relaxed) { crate::write_diagnostic(format_args!($($arg)*)); } };
}
pub(crate) use verbose;
fn write_diagnostic(message: std::fmt::Arguments<'_>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a failed stderr write leaves nowhere to report it, and must not stop Ctrl-C or a half-made change"
    )]
    let _ = writeln!(io::stderr().lock(), "{message}");
}
fn output_file(stdout: impl AsFd) -> io::Result<File> {
    stdout.as_fd().try_clone_to_owned().map(File::from)
}

fn write_line(stdout: impl AsFd, text: &str) -> io::Result<()> {
    let mut out = output_file(stdout)?;
    writeln!(out, "{text}")?;
    out.flush()
}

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
mod strict_json;
mod tools;
fn main() -> std::process::ExitCode {
    match cli::run() {
        Ok(code) => code.into(),
        Err(e) => {
            let text = format!("{e:#}");
            write_diagnostic(format_args!("{text}"));
            if !text.starts_with("Warning:") && !text.starts_with("error:") {
                write_diagnostic(format_args!("Try 'pr-feedback --help' for details."));
            }
            std::process::ExitCode::FAILURE
        }
    }
}

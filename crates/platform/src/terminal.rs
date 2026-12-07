//! The terminal of the modes that run without the window (`--exec`, `mcp --print-config`):
//! reaching it at all, and answers typed without echo. On Unix the echo and the terminal's own
//! line editing go off through its settings (termios, `unix.rs`), on Windows the echo through
//! the console's input mode (`windows.rs`); `unsupported.rs` stands in elsewhere.
//!
//! On Windows the app is a window program, which Windows starts without a console, so those
//! modes first borrow the console of the terminal they were started from
//! ([`use_parent_console`]). cmd and PowerShell do not wait for a window program, though: typed
//! there, such a mode runs while the prompt is back already, unless the shell is told to wait
//! (`start /wait /b` in cmd) or reads its output (a pipe or a redirection).

use std::io::{self, BufRead, Write};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(not(any(unix, windows)))]
use unsupported as sys;

/// Gives the standard handles that the caller did not pass (a pipe, a file) to the console of
/// the terminal this was started from, for a mode that talks to the user there. Only Windows
/// starts a program without them (a window program, as the app is there); started without a
/// terminal (from the Start menu) there is no console to borrow, and what would be printed goes
/// nowhere. Elsewhere this does nothing.
pub fn use_parent_console() {
    sys::use_parent_console();
}

/// Writes `prompt` to stderr and reads one line from the terminal without showing what is typed,
/// for a password or a pasted access token. Fails when stdin is not a terminal, so a script
/// never hangs on a question, and when the user gives up (Ctrl+C on Unix).
pub fn read_hidden(prompt: &str) -> io::Result<String> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "stdin is not a terminal"));
    }
    eprint!("{prompt}");
    io::stderr().flush()?;
    let line = hidden_line();
    eprintln!();
    line
}

/// A line from the terminal without the echo: on Unix with the terminal's own line editing off
/// too, as that cuts a long line short (`unix.rs`).
#[cfg(unix)]
fn hidden_line() -> io::Result<String> {
    sys::read_hidden()
}

/// A line from the terminal without the echo. The console reads a long line whole.
#[cfg(not(unix))]
fn hidden_line() -> io::Result<String> {
    let _echo = sys::EchoOff::new()?;
    line_as_is(&mut io::stdin().lock())
}

/// One line from `input` as the terminal hands it over, without its line break.
#[cfg(not(unix))]
fn line_as_is(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    while line.ends_with(['\n', '\r']) {
        line.pop();
    }
    Ok(line)
}

/// Writes `prompt` to stderr and reads one visible line, for a yes/no question.
pub fn read_line(prompt: &str) -> io::Result<String> {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "stdin is not a terminal"));
    }
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

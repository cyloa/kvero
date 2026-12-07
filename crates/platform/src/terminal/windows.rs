//! The terminal on Windows: the echo goes off through the console's input mode, and a window
//! program borrows the console of the terminal it was started from.

use std::io;

use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_UNKNOWN, GetFileType, OPEN_EXISTING};
use windows_sys::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    SetConsoleMode, SetStdHandle,
};

/// Turns the console's echo off for as long as it lives. A terminal that is no console (the
/// pipe of MSYS2's mintty, which still counts as a terminal) is refused, since what is typed
/// there would show.
pub(super) struct EchoOff {
    /// The console's input mode before, to restore.
    saved: u32,
}

impl EchoOff {
    pub(super) fn new() -> io::Result<EchoOff> {
        let hidden = || io::Error::new(io::ErrorKind::Unsupported, "this terminal cannot hide what is typed");
        let mut mode = 0;
        // SAFETY: the standard input handle is the process's own and needs no closing;
        // GetConsoleMode fails on anything but a console, which changes nothing.
        unsafe {
            if GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut mode) == 0 {
                return Err(hidden());
            }
            // Line input stays on, so a line is read as before, only not shown.
            if SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode & !ENABLE_ECHO_INPUT) == 0 {
                return Err(hidden());
            }
        }
        Ok(EchoOff { saved: mode })
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: restores the mode read in `new` on the same console.
        unsafe {
            SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), self.saved);
        }
    }
}

/// Whether the standard handle `which` was passed to this process, and is one it can use: a
/// handle value the caller left in place without the handle itself (one closed, or not
/// inherited) counts as missing.
fn given(which: STD_HANDLE) -> bool {
    // SAFETY: reads one of the process's standard handles; nothing is changed.
    let h: HANDLE = unsafe { GetStdHandle(which) };
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return false;
    }
    // SAFETY: plain queries; GetFileType gives FILE_TYPE_UNKNOWN with an error for a handle
    // that is no handle of this process, and without one for a usable handle of a kind it does
    // not know.
    unsafe { GetFileType(h) != FILE_TYPE_UNKNOWN || GetLastError() == NO_ERROR }
}

pub(super) fn use_parent_console() {
    let all = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    // Everything redirected (an MCP client's pipes, a script's files): no console is needed.
    if all.iter().all(|&w| given(w)) {
        return;
    }
    // SAFETY: a plain call; it fails (and changes nothing) when there is no parent console or
    // this process has a console already.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    // Attaching may have filled the missing handles already; those still missing are opened on
    // the console. Their handles stay open for the life of the process.
    for which in all.into_iter().filter(|&w| !given(w)) {
        let name: Vec<u16> = if which == STD_INPUT_HANDLE { "CONIN$" } else { "CONOUT$" }.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `name` is NUL-terminated; no security attributes or template.
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            // SAFETY: `h` is a console handle just opened, which the process keeps.
            unsafe { SetStdHandle(which, h) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process that has all its standard handles (as the test harness has, under a console
    /// or with pipes) keeps them: what the caller passed is never replaced.
    #[test]
    fn given_handles_are_kept() {
        let all = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
        // SAFETY: reads the process's standard handles.
        let before: Vec<HANDLE> = all.iter().map(|&w| unsafe { GetStdHandle(w) }).collect();
        super::use_parent_console();
        let after: Vec<HANDLE> = all.iter().map(|&w| unsafe { GetStdHandle(w) }).collect();
        assert_eq!(before, after);
    }
}

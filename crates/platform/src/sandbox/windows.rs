//! The session on Windows: no session bus (the Credential Manager is a Win32 call, not a
//! socket), the OpenSSH agent's pipe and Pageant, and the clipboard of the desktop the process
//! runs on. Claude Code has no sandbox on native Windows, so nothing is listed for one to hide;
//! its deny rules name the clipboard's command.

use super::{Shell, ToHide};
use crate::control::socket_reachable;

/// The Credential Manager, an SSH agent, Kvero's control pipe and the clipboard.
pub(super) fn session_probes() -> Vec<(&'static str, bool)> {
    vec![
        ("the Credential Manager (the database passwords)", credentials_reachable()),
        ("an SSH agent, OpenSSH's or Pageant (the way to the jump hosts)", ssh_agent_reachable()),
        ("Kvero's control pipe", socket_reachable(&crate::paths::control_socket())),
        ("the clipboard", clipboard_reachable()),
    ]
}

/// Bash (Git Bash), and PowerShell with its clipboard command; no program prints a stored
/// password.
pub(super) const SHELLS: &[Shell] = &[Shell { name: "Bash", session_programs: &[] }, Shell { name: "PowerShell", session_programs: &["Get-Clipboard"] }];

/// Claude Code has no sandbox on native Windows.
pub(super) fn to_hide() -> Option<ToHide> {
    None
}

/// The agent `SSH_AUTH_SOCK` names, else the OpenSSH agent's pipe (`paths::ssh_agent`), or
/// Pageant, found by its window as PuTTY's tools find it.
fn ssh_agent_reachable() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    if crate::paths::ssh_agent().is_some_and(|a| socket_reachable(&a)) {
        return true;
    }
    let pageant: Vec<u16> = "Pageant".encode_utf16().chain(Some(0)).collect();
    // SAFETY: both strings are NUL-terminated and live through the call.
    !unsafe { FindWindowW(pageant.as_ptr(), pageant.as_ptr()) }.is_null()
}

/// The Credential Manager is asked for an entry nobody writes, so no entry of the user's is
/// read: a store in reach says it has none, one out of reach that there is no logon session to
/// look in.
fn credentials_reachable() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_NO_SUCH_LOGON_SESSION, GetLastError};
    use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW};
    let target: Vec<u16> = "kvero/check-sandbox/never-written".encode_utf16().chain(Some(0)).collect();
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `target` is NUL-terminated; an entry the call returns is freed with `CredFree`.
    unsafe {
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) != 0 {
            CredFree(found.cast());
            return true;
        }
        GetLastError() != ERROR_NO_SUCH_LOGON_SESSION
    }
}

/// Every process on the user's desktop can reach its clipboard, unless it runs in a window
/// station of its own or in a job kept from the clipboard. Without access the clipboard's
/// sequence number reads 0; only then is the clipboard opened (and closed at once, nothing
/// read) to be sure.
fn clipboard_reachable() -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardSequenceNumber, OpenClipboard};
    // SAFETY: plain calls with no pointers; a clipboard that opens is closed at once.
    unsafe {
        if GetClipboardSequenceNumber() != 0 {
            return true;
        }
        if OpenClipboard(std::ptr::null_mut()) != 0 {
            CloseClipboard();
            return true;
        }
    }
    false
}

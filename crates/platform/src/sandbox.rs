//! What a command of the user's can reach of their desktop session besides files: the store
//! with the database passwords, an SSH agent, Kvero's control socket, the display with its
//! clipboard. An MCP client's shell is such a command, and its sandbox is meant to keep it from
//! all of them (PLAN-MCP section 8). `kvero mcp --check-sandbox` asks here whether it does
//! ([`session_probes`]); `--print-config` asks here which shells the client runs commands in
//! ([`shells`]) and what its sandbox has to hide ([`to_hide`]). Where these live differs from
//! system to system, so it is all here, in one module per system: `unix.rs`, `windows.rs`, and
//! `unsupported.rs` elsewhere.
//!
//! On Windows there is no session bus (the Credential Manager is a Win32 call, not a socket),
//! the agents are the OpenSSH agent's pipe and Pageant, the control socket is a named pipe, and
//! the display is the clipboard of the desktop the process runs on. Claude Code has no sandbox
//! on native Windows, so nothing is listed there for one to hide.

use std::path::PathBuf;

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

/// What a command of the user's could reach of the session, in the order `kvero mcp
/// --check-sandbox` lists it: each with what the check calls it and whether it takes a
/// connection from this process. On Unix the D-Bus session bus (the keyring with the database
/// passwords answers on it), an SSH agent (the one the environment names, or one where agents
/// usually listen), Kvero's control socket, and the display (Wayland or X11, through which the
/// clipboard is read). On Windows the Credential Manager (asked for an entry nobody writes, so
/// no entry of the user's is read), the agent `SSH_AUTH_SOCK` names or else the OpenSSH agent's
/// pipe or Pageant, Kvero's control pipe, and the clipboard of the desktop.
pub fn session_probes() -> Vec<(&'static str, bool)> {
    sys::session_probes()
}

/// A shell an MCP client runs commands in, by the name its permission rules give it (Claude
/// Code's `Bash(…)`, `PowerShell(…)`), with the programs in it that hand out what the session
/// keeps: the keyring's secrets and the clipboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shell {
    pub name: &'static str,
    pub session_programs: &'static [&'static str],
}

/// The shells an MCP client runs commands in here: Bash, with the keyring's `secret-tool` and
/// the clipboard's helpers on Linux. On Windows also PowerShell, whose clipboard command hands
/// out the clipboard; Windows has no program that prints a stored password.
pub fn shells() -> &'static [Shell] {
    sys::SHELLS
}

/// What an MCP client's sandbox has to hide of the session besides its runtime folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToHide {
    /// Folders outside the session's runtime folder that hold session sockets: X11's.
    pub socket_dirs: Vec<PathBuf>,
    /// The environment variables that tell a command where the session's sockets are, for the
    /// sandbox to withhold.
    pub variables: &'static [&'static str],
}

/// What the sandbox an MCP client runs its commands in has to hide here, or `None` where the
/// client has no sandbox: Claude Code sandboxes its commands on macOS, Linux and WSL2, and runs
/// them unsandboxed on native Windows.
pub fn to_hide() -> Option<ToHide> {
    sys::to_hide()
}

#[cfg(test)]
mod tests {
    /// Four probes, each asked once, Kvero's control socket among them; Bash is always a shell;
    /// a sandbox is described where Claude Code has one, with X11's folder and the agent's
    /// variable on Unix.
    #[test]
    fn the_session_is_described_for_this_system() {
        let probes = super::session_probes();
        let names: Vec<&str> = probes.iter().map(|(name, _)| *name).collect();
        assert_eq!(names.len(), 4, "{names:?}");
        assert!(names.iter().any(|n| n.starts_with("Kvero's control ")), "{names:?}");
        assert_eq!(super::shells()[0].name, "Bash");
        let hide = super::to_hide();
        assert_eq!(hide.is_none(), cfg!(windows), "{hide:?}");
        if cfg!(windows) {
            assert!(super::shells().iter().any(|s| s.name == "PowerShell" && s.session_programs == ["Get-Clipboard"]));
        }
        if let Some(hide) = hide.filter(|_| cfg!(unix)) {
            assert_eq!(hide.socket_dirs, [std::path::PathBuf::from("/tmp/.X11-unix")]);
            assert!(hide.variables.contains(&"SSH_AUTH_SOCK"), "{:?}", hide.variables);
        }
    }
}

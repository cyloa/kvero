//! The session on Linux and the other Unixes: sockets in the session's runtime folder, the
//! D-Bus address, the agents' usual places and X11's socket folder.

use std::path::{Path, PathBuf};

use super::{Shell, ToHide};
use crate::control::{abstract_socket_reachable, socket_reachable};

/// The session bus, an SSH agent, Kvero's control socket and the display.
pub(super) fn session_probes() -> Vec<(&'static str, bool)> {
    vec![
        ("the D-Bus session bus (the keyring with the database passwords)", bus_reachable()),
        ("an SSH agent (the way to the jump hosts)", ssh_agent_reachable()),
        ("Kvero's control socket", socket_reachable(&crate::paths::control_socket())),
        ("the display (Wayland or X11, and with it the clipboard)", display_reachable()),
    ]
}

/// Bash, with the keyring's `secret-tool` and the clipboard's helpers on Linux.
pub(super) const SHELLS: &[Shell] =
    &[Shell { name: "Bash", session_programs: if cfg!(target_os = "linux") { &["secret-tool", "wl-paste", "xclip"] } else { &[] } }];

/// X11's socket folder, and the variables that name the agent, the bus and the display.
pub(super) fn to_hide() -> Option<ToHide> {
    Some(ToHide { socket_dirs: socket_dirs(), variables: &["SSH_AUTH_SOCK", "DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "DISPLAY"] })
}

/// The session's runtime folder as a sandboxed command may still find it: `XDG_RUNTIME_DIR`,
/// else where Linux puts it.
fn session_dir() -> Option<PathBuf> {
    let named = crate::paths::session_runtime_dir();
    #[cfg(target_os = "linux")]
    let named = named.or_else(|| crate::process::user_id().map(|u| PathBuf::from(format!("/run/user/{u}"))));
    named
}

/// The sockets a D-Bus address names (`unix:path=…`, `unix:abstract=…`, several separated by
/// `;`): whether each is in the abstract namespace, and its name.
fn bus_sockets(address: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    for a in address.split(';') {
        let Some(rest) = a.strip_prefix("unix:") else { continue };
        for kv in rest.split(',') {
            if let Some(p) = kv.strip_prefix("path=") {
                out.push((false, unescape_bus(p)));
            } else if let Some(n) = kv.strip_prefix("abstract=") {
                out.push((true, unescape_bus(n)));
            }
        }
    }
    out
}

/// D-Bus addresses escape bytes as `%xx`.
fn unescape_bus(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn bus_reachable() -> bool {
    let mut bus: Vec<(bool, String)> = std::env::var("DBUS_SESSION_BUS_ADDRESS").map(|a| bus_sockets(&a)).unwrap_or_default();
    if let Some(r) = session_dir() {
        bus.push((false, r.join("bus").display().to_string()));
    }
    bus.iter().any(|(abstract_name, name)| if *abstract_name { abstract_socket_reachable(name) } else { socket_reachable(Path::new(name)) })
}

/// The agent the environment names, or one where agents usually listen: systemd's, GNOME's
/// keyring and gcr, gpg-agent, and OpenSSH's own under the temporary folder.
fn ssh_agent_reachable() -> bool {
    let mut agents: Vec<PathBuf> = crate::paths::ssh_agent().into_iter().collect();
    if let Some(r) = session_dir() {
        for p in ["ssh-agent.socket", "gcr/ssh", "keyring/ssh", "gnupg/S.gpg-agent.ssh", "openssh_agent"] {
            agents.push(r.join(p));
        }
    }
    // OpenSSH's agent makes its socket in a folder `ssh-…` under the temporary folder: the
    // system's, whatever this command was given as its own.
    let mut temp = vec![std::env::temp_dir(), PathBuf::from("/tmp")];
    temp.dedup();
    for dir in temp {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for e in entries.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("ssh-")) {
            if let Ok(inner) = std::fs::read_dir(e.path()) {
                agents.extend(inner.flatten().map(|a| a.path()));
            }
        }
    }
    agents.iter().any(|a| socket_reachable(a))
}

/// Wayland's socket in the session's runtime folder, or X11's.
fn display_reachable() -> bool {
    let mut displays = Vec::new();
    if let Some(r) = session_dir() {
        let name = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
        displays.push(if Path::new(&name).is_absolute() { PathBuf::from(name) } else { r.join(name) });
        displays.push(r.join("wayland-1"));
    }
    for dir in socket_dirs() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            displays.extend(entries.flatten().map(|e| e.path()));
        }
    }
    displays.iter().any(|d| socket_reachable(d))
}

/// Folders outside the session's runtime folder that hold session sockets: X11's.
fn socket_dirs() -> Vec<PathBuf> {
    vec![PathBuf::from("/tmp/.X11-unix")]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_addresses() {
        assert_eq!(bus_sockets("unix:path=/run/user/1000/bus"), [(false, "/run/user/1000/bus".to_string())]);
        assert_eq!(bus_sockets("unix:abstract=/tmp/dbus-x%2cy,guid=1;tcp:host=h"), [(true, "/tmp/dbus-x,y".to_string())]);
        assert_eq!(bus_sockets("unix:path=/a%"), [(false, "/a%".to_string())]);
        assert!(bus_sockets("").is_empty());
    }
}

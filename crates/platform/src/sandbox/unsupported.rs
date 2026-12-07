//! The session where no port provides sockets yet: none can be reached (the control module
//! reaches none either), and there is nothing to hide.

use super::{Shell, ToHide};

/// What Unix has, none of it reachable.
pub(super) fn session_probes() -> Vec<(&'static str, bool)> {
    vec![
        ("the D-Bus session bus (the keyring with the database passwords)", false),
        ("an SSH agent (the way to the jump hosts)", false),
        ("Kvero's control socket", crate::control::socket_reachable(&crate::paths::control_socket())),
        ("the display (Wayland or X11, and with it the clipboard)", false),
    ]
}

/// Bash, with no program that hands out the session's secrets.
pub(super) const SHELLS: &[Shell] = &[Shell { name: "Bash", session_programs: &[] }];

/// A sandbox, with nothing to hide but the folders.
pub(super) fn to_hide() -> Option<ToHide> {
    Some(ToHide::default())
}

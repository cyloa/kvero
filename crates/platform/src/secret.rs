//! A password or passphrase in memory. This is the one type for it: `kvero-core` (the keyring,
//! the session's memory, the database logins) and `kvero-ssh` (the SSH logins) re-export it. It
//! lives here because this is the one crate both build on, so a secret goes from the keyring or
//! a prompt to the SSH layer by being moved, never copied out as text into a type of the other
//! crate.
//!
//! The memory is wiped with `zeroize` when a [`Secret`] is dropped. It wipes the whole buffer,
//! also the capacity the text does not fill, and needs no `unsafe` code of ours. A copy that a
//! library makes of [`Secret::expose`] is that library's to wipe or not.

use std::fmt;

use zeroize::Zeroize;

/// A password or passphrase. It has no `Display`, its `Debug` prints `Secret(***)`, and its
/// memory is overwritten when it is dropped, so it cannot end up in a log line or an error
/// message by accident.
///
/// It can be cloned because a secret is needed in two places at once: the session's memory keeps
/// one while a login uses another, and an SSH profile carries its own into each session of the
/// SSH manager. Every clone is wiped when it is dropped. It can be compared so that the types
/// that carry one (an SSH profile, a test's answers) can be compared too.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Takes `value` over: a `String` is moved in as it is, not copied.
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The secret itself, for handing to a driver, the keyring or the SSH library, and nowhere
    /// else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(value: String) -> Secret {
        Secret(value)
    }
}

impl From<&str> for Secret {
    fn from(value: &str) -> Secret {
        Secret(value.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The value is not in any `Debug` output, also not inside the types that carry it, and
    /// `expose` still gives it.
    #[test]
    fn debug_hides_the_value() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        assert_eq!(format!("{s:#?}"), "Secret(***)");
        let carried = (Some(s.clone()), vec![Secret::from("hunter2"), Secret::from(String::from("hunter2"))]);
        for shown in [format!("{carried:?}"), format!("{carried:#?}")] {
            assert!(!shown.contains("hunter2"), "{shown}");
        }
        assert_eq!(s.expose(), "hunter2");
    }

    /// A secret made from a `String` (a dialog's field, a line typed on the terminal, the
    /// keyring's answer) keeps that string's memory: there is no second copy to forget to wipe.
    #[test]
    fn a_string_is_taken_over_not_copied() {
        let typed = String::from("typed");
        let at = typed.as_ptr();
        assert_eq!(Secret::new(typed).expose().as_ptr(), at);
        let typed = String::from("typed");
        let at = typed.as_ptr();
        assert_eq!(Secret::from(typed).expose().as_ptr(), at);
    }
}

//! Logging in to a server as the user this process runs as, with no password: the system's
//! Negotiate package, which picks Kerberos where the domain offers it and NTLM otherwise. SQL
//! Server's Windows login (`auth = "windows"`) is its one user.
//!
//! A [`Negotiate`] is one login's security context: its first token goes to the server with the
//! login, and each token the server answers with goes to [`Negotiate::step`], whose answer goes
//! back, until the context is complete (NTLM takes two rounds, Kerberos one or two). The
//! protocol the tokens travel in is the caller's.
//!
//! A step may wait on the network (Kerberos asks the domain controller for a ticket, for as
//! long as it takes to find none), so a caller with other work on its thread runs it on one of
//! its own.
//!
//! `windows.rs` asks SSPI; `unsupported.rs` stands in elsewhere, where there is no such login
//! ([`AVAILABLE`] is false and [`Negotiate::new`] fails).

use std::io;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
use unsupported as sys;

/// Whether this system can log in as its signed-in user.
pub const AVAILABLE: bool = sys::AVAILABLE;

/// One login's security context, as the user this process runs as.
pub struct Negotiate(sys::Negotiate);

/// What a [`Negotiate::step`] gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    /// The token for the server; empty when there is nothing to send.
    pub token: Vec<u8>,
    /// The context waits for the server to prove who it is (Kerberos' mutual authentication,
    /// in the server's last token). A server that accepts the login before giving that proof
    /// is not the one the ticket was for. NTLM has no such proof, so it never waits for one.
    pub awaits_proof: bool,
}

impl Negotiate {
    /// A context for logging in to `target`, the server's service principal name (for SQL
    /// Server `MSSQLSvc/<host>:<port>`), which Kerberos asks a ticket for. Fails where the
    /// system has no such login ([`AVAILABLE`]), or no credentials for the user.
    pub fn new(target: &str) -> io::Result<Negotiate> {
        sys::Negotiate::new(target).map(Negotiate)
    }

    /// The next token for the server: the first with no `input`, then the answer to each token
    /// of the server's. Once the context is complete a further token of the server's (SPNEGO's
    /// closing one) is taken without an answer.
    pub fn step(&mut self, input: Option<&[u8]>) -> io::Result<Step> {
        self.0.step(input)
    }
}

/// Windows' own test is `windows.rs`'s: a login to a server of its own.
#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    /// Where there is no such login, a context cannot be made, and the error says why.
    #[test]
    fn no_login_without_sspi() {
        const { assert!(!AVAILABLE) };
        let e = Negotiate::new("MSSQLSvc/db.example:1433").err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert!(e.to_string().contains("Windows"), "{e}");
    }
}

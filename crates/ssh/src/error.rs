//! Connection errors that name the stage that failed, so the user knows where to look: the
//! name, the network, the server's identity, the login, or the database address behind the
//! SSH host.
//!
//! No variant carries a password or passphrase; texts from the server and the system `ssh`
//! are passed on as they are.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// The step of a tunnelled connection that failed, in the order they happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The SSH profile or ssh_config cannot be used as it is.
    Config,
    Dns,
    /// The TCP connection to the SSH host.
    Tcp,
    /// The SSH handshake, or the session broke down after it.
    Session,
    HostKey,
    Auth,
    /// The `direct-tcpip` channel to the database address behind the SSH host.
    Channel,
    /// The user cancelled a question (password, host key, …).
    Cancelled,
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Stage::Config => "configuration",
            Stage::Dns => "DNS",
            Stage::Tcp => "TCP to SSH host",
            Stage::Session => "SSH session",
            Stage::HostKey => "host key",
            Stage::Auth => "SSH authentication",
            Stage::Channel => "channel",
            Stage::Cancelled => "cancelled",
        })
    }
}

/// Why a host key was not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostKeyError {
    /// The host has a different key of the same type on record. There is deliberately no way
    /// to connect anyway: the entry has to be removed by hand.
    Changed {
        /// `host` or `[host]:port`, as in known_hosts.
        host: String,
        key_type: String,
        /// The key the server presents now.
        fingerprint: String,
        /// The key on record, `None` when the stored entry cannot be read as a key.
        trusted: Option<String>,
        /// When the key on record was trusted in Kvero, in seconds since 1970 (UTC), from our
        /// own record ([`SshEnv::trust_record`](crate::SshEnv::trust_record)); `None` for a
        /// key trusted outside it, or when the record does not say.
        trusted_added: Option<u64>,
        known_hosts: PathBuf,
        line: usize,
    },
    Revoked {
        host: String,
        fingerprint: String,
        known_hosts: PathBuf,
        line: usize,
    },
    /// ssh_config's `RevokedHostKeys` file revokes the host key or host certificate the host
    /// presents. `why` says how, as a clause ("it lists the SHA-256 hash of the key", "it
    /// revokes serial 5 of the CA SHA256:…").
    RevokedByFile {
        host: String,
        /// The host key, or the key inside the certificate.
        fingerprint: String,
        revoked_keys: PathBuf,
        why: String,
    },
    /// The host presented a host certificate that is refused outright, as `ssh` refuses it,
    /// rather than set aside for the plain key inside it (which is what happens to one that is
    /// merely expired, for another name, or signed by a CA nobody trusts here).
    CertificateRefused {
        host: String,
        /// The host key inside the certificate.
        fingerprint: String,
        /// The key of the CA the certificate names as its signer.
        authority: String,
        why: CertificateRefusal,
    },
    /// The user declined an unknown key.
    Rejected {
        host: String,
        fingerprint: String,
    },
    /// The host presented a key that cannot be encoded, so no known_hosts line can be compared
    /// with it: neither one that trusts it nor one that revokes it. It is refused rather than
    /// asked about, as nothing could tell that it is not revoked.
    Unencodable {
        host: String,
        key_type: String,
    },
    /// known_hosts could not be read or written, or ssh_config's `RevokedHostKeys` file
    /// (`known_hosts` names it then) could not be read: `ssh` refuses the connection then too.
    File {
        known_hosts: PathBuf,
        reason: String,
    },
    /// The system ssh did not accept a host key: the SSH host's or a jump host's, unknown in
    /// batch mode, changed or revoked. ssh says which, and why, only in its own words, so they
    /// are the reason, and nothing here is typed for the app's host key dialog.
    Unverified {
        /// The SSH host the system ssh was started for, named as in [`SshError`]'s texts.
        ssh_host: String,
        /// What ssh said, without its debug lines.
        reason: String,
    },
}

/// Which check refused a host certificate ([`HostKeyError::CertificateRefused`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CertificateRefusal {
    /// Its signature does not verify with the CA key it names: it was altered or made up.
    BadSignature,
    /// The CA key that signed it is marked `@revoked` in `known_hosts` line `line`.
    AuthorityRevoked { known_hosts: PathBuf, line: usize },
}

impl From<HostKeyError> for SshError {
    fn from(e: HostKeyError) -> SshError {
        SshError::HostKey(Box::new(e))
    }
}

impl HostKeyError {
    /// The command that removes the old entries of `host` (`host` or `[host]:port`) from
    /// `known_hosts`, quoted for a POSIX shell.
    pub fn remove_command(host: &str, known_hosts: &Path) -> String {
        format!("ssh-keygen -R {} -f {}", shell_quote(host, true), shell_quote(&known_hosts.display().to_string(), false))
    }
}

/// `s` as one shell word: in single quotes when `always` or when it holds anything a shell
/// would read differently (spaces, globs, quotes).
fn shell_quote(s: &str, always: bool) -> String {
    let plain = !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=:@,%".contains(c));
    if plain && !always { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

impl fmt::Display for HostKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostKeyError::Changed { host, key_type, fingerprint, known_hosts, line, .. } => write!(
                f,
                "Host key: the {key_type} key of {host} has CHANGED. The server now presents \
                 {fingerprint}, but {} line {line} holds a different key. Either the server was \
                 reinstalled or someone is intercepting the connection. If the change is \
                 expected (ask the server's administrator), remove the old entry with \
                 `{}` and connect again.",
                known_hosts.display(),
                HostKeyError::remove_command(host, known_hosts)
            ),
            HostKeyError::Revoked { host, fingerprint, known_hosts, line } => {
                write!(f, "Host key: {host} presents {fingerprint}, which {} line {line} marks as revoked.", known_hosts.display())
            }
            HostKeyError::RevokedByFile { host, fingerprint, revoked_keys, why } => write!(
                f,
                "Host key: {host} presents {fingerprint}, which ssh_config's RevokedHostKeys file \
                 {} revokes ({why}): not connected.",
                revoked_keys.display()
            ),
            HostKeyError::CertificateRefused { host, fingerprint, authority, why } => match why {
                CertificateRefusal::BadSignature => write!(
                    f,
                    "Host key: {host} presents a host certificate for {fingerprint} whose \
                     signature does not verify with the CA key it names ({authority}). The \
                     certificate was altered or made up: not connected."
                ),
                CertificateRefusal::AuthorityRevoked { known_hosts, line } => write!(
                    f,
                    "Host key: {host} presents a host certificate for {fingerprint} signed by \
                     the CA key {authority}, which {} line {line} marks as revoked: not \
                     connected.",
                    known_hosts.display()
                ),
            },
            HostKeyError::Rejected { host, fingerprint } => {
                write!(f, "Host key: the key {fingerprint} of {host} was not accepted.")
            }
            HostKeyError::Unencodable { host, key_type } => write!(
                f,
                "Host key: {host} presents a {key_type} key that cannot be encoded, so it cannot \
                 be compared with known_hosts: not connected."
            ),
            HostKeyError::File { known_hosts, reason } => {
                write!(f, "Host key: cannot use {}: {reason}", known_hosts.display())
            }
            HostKeyError::Unverified { ssh_host, reason } => {
                write!(f, "Host key: the system ssh to {ssh_host} did not accept a host key: {reason}")
            }
        }
    }
}

/// What a connection could not reach where an allow list on the way may be what stopped it:
/// its TCP connection or SSH channel was refused, reset or not answered. Never a configuration,
/// DNS, host key or login failure, nor a channel the SSH server prohibits. A script the user
/// runs before connecting (to put this machine's address on that list) runs again for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unreached {
    /// The SSH host of this profile. For the system ssh, which does not say which of its hops
    /// TCP failed for, the profile of the stream: it and every hop outside it.
    Ssh(String),
    /// The address the stream goes to, from the last SSH host.
    Target,
}

/// Why an address could not be reached, as far as it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// Nothing listens on the port there.
    Refused,
    /// No answer came in time, or no way leads there.
    NoAnswer,
    /// No address is known for the name.
    UnknownName,
}

impl Cause {
    /// What a TCP connection made here failed with.
    pub(crate) fn of(kind: io::ErrorKind) -> Option<Cause> {
        match kind {
            io::ErrorKind::ConnectionRefused => Some(Cause::Refused),
            io::ErrorKind::TimedOut | io::ErrorKind::HostUnreachable | io::ErrorKind::NetworkUnreachable => Some(Cause::NoAnswer),
            _ => None,
        }
    }

    /// What an SSH host, or the system ssh, says of a connection it could not make. The protocol
    /// has one code for all of them ("connect failed") and the system's words beside it, which
    /// OpenSSH writes in English whatever the host's language; "did not answer" is this crate's
    /// own, for an SSH host that was not heard from in time. Other words give none.
    pub(crate) fn in_words(reason: &str) -> Option<Cause> {
        let reason = reason.to_ascii_lowercase();
        let says = |words: &[&str]| words.iter().any(|w| reason.contains(w));
        if says(&["refused"]) {
            Some(Cause::Refused)
        } else if says(&["timed out", "no route to host", "unreachable", "did not answer"]) {
            Some(Cause::NoAnswer)
        } else if says(&["name or service not known", "nodename nor servname", "no address associated", "name resolution", "unknown host", "no such host"]) {
            Some(Cause::UnknownName)
        } else {
            None
        }
    }
}

/// A failed SSH connection or tunnel, by stage. `ssh_host` texts read `user@host:port`, with
/// `via …` for hosts reached through a jump host.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SshError {
    #[error("Configuration of SSH profile \"{profile}\": {message}")]
    Config { profile: String, message: String },

    #[error("DNS: cannot resolve SSH host {host}: {reason}")]
    Dns { host: String, reason: String },

    #[error("TCP: cannot connect to SSH host {host}:{port}: {reason}")]
    Tcp {
        host: String,
        port: u16,
        reason: String,
        /// The profile whose SSH host it is ([`Unreached::Ssh`]).
        profile: String,
        cause: Option<Cause>,
    },

    #[error("SSH session with {ssh_host}: {reason}")]
    Session { ssh_host: String, reason: String },

    /// Boxed: it is the largest of the errors, and rare.
    #[error("{0}")]
    HostKey(Box<HostKeyError>),

    #[error("{}", auth_text(.ssh_host, .tried, .server_methods, .detail.as_deref()))]
    Auth {
        ssh_host: String,
        /// What was tried, e.g. "publickey from the agent (2 keys)", "password".
        tried: Vec<String>,
        /// The methods the server accepts, e.g. "publickey", "keyboard-interactive".
        server_methods: Vec<String>,
        detail: Option<String>,
    },

    #[error("Channel to {target} through SSH host {ssh_host}: {reason}")]
    Channel {
        ssh_host: String,
        /// `host:port` as seen from the SSH host.
        target: String,
        /// The SSH server's reason, e.g. "connect failed: Connection refused".
        reason: String,
        /// What could not be reached, when the SSH host could not connect to it or did not
        /// answer: the target, or the SSH host of a profile the channel was opened to reach.
        /// `None` for a channel the SSH server refused for another reason.
        unreached: Option<Unreached>,
    },

    #[error("Cancelled: {what} for {ssh_host}")]
    Cancelled { ssh_host: String, what: String },
}

impl SshError {
    /// What the connection could not reach, where an allow list may be what stopped it.
    pub fn unreached(&self) -> Option<Unreached> {
        match self {
            SshError::Tcp { profile, .. } => Some(Unreached::Ssh(profile.clone())),
            SshError::Channel { unreached, .. } => unreached.clone(),
            _ => None,
        }
    }

    /// Why the address could not be reached, for a name, a TCP connection or a channel that
    /// failed for a reason known.
    pub fn cause(&self) -> Option<Cause> {
        match self {
            SshError::Dns { .. } => Some(Cause::UnknownName),
            SshError::Tcp { cause, .. } => *cause,
            SshError::Channel { reason, unreached: Some(_), .. } => Cause::in_words(reason),
            _ => None,
        }
    }

    /// The session with `ssh_host` could not be set up, or broke down, for `reason`.
    pub(crate) fn session(ssh_host: &str, reason: impl Into<String>) -> SshError {
        SshError::Session { ssh_host: ssh_host.to_owned(), reason: reason.into() }
    }

    pub fn stage(&self) -> Stage {
        match self {
            SshError::Config { .. } => Stage::Config,
            SshError::Dns { .. } => Stage::Dns,
            SshError::Tcp { .. } => Stage::Tcp,
            SshError::Session { .. } => Stage::Session,
            SshError::HostKey(_) => Stage::HostKey,
            SshError::Auth { .. } => Stage::Auth,
            SshError::Channel { .. } => Stage::Channel,
            SshError::Cancelled { .. } => Stage::Cancelled,
        }
    }
}

fn auth_text(host: &str, tried: &[String], server: &[String], detail: Option<&str>) -> String {
    let mut s = format!("SSH authentication as {host} failed");
    if let Some(d) = detail {
        s.push_str(": ");
        s.push_str(d);
    }
    // The system ssh's words end with a full stop of their own.
    s.push_str(if s.ends_with('.') { " Tried: " } else { ". Tried: " });
    s.push_str(&if tried.is_empty() { "nothing".to_owned() } else { tried.join(", ") });
    s.push_str(". The server accepts: ");
    s.push_str(&if server.is_empty() { "(nothing it would name)".to_owned() } else { server.join(", ") });
    s.push('.');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command that removes a changed key's old entry is one a shell takes as it is meant.
    /// (The host key errors themselves reach the app typed: see the engine's `ssh_error`.)
    #[test]
    fn remove_commands_are_quoted_for_a_shell() {
        assert_eq!(
            HostKeyError::remove_command("[127.0.0.1]:2222", Path::new("/home/a b/.ssh/known_hosts")),
            "ssh-keygen -R '[127.0.0.1]:2222' -f '/home/a b/.ssh/known_hosts'"
        );
        assert_eq!(HostKeyError::remove_command("o'neil", Path::new("/home/u/.ssh/known_hosts")), "ssh-keygen -R 'o'\\''neil' -f /home/u/.ssh/known_hosts");
    }

    /// A channel the SSH host could not connect says so in the host's words alone, and why, so
    /// that the app says what to check: OpenSSH's texts for a port nothing listens on, an
    /// address that does not answer and a name it does not know. A reason in other words, and a
    /// channel refused for a reason of the SSH server's own, has none.
    #[test]
    fn a_refused_channel_says_why() {
        let channel =
            |reason: &str, unreached| SshError::Channel { ssh_host: "me@jump:22".into(), target: "10.0.0.4:1435".into(), reason: reason.into(), unreached };
        let e = channel("connect failed: Connection refused", Some(Unreached::Target));
        assert_eq!(e.to_string(), "Channel to 10.0.0.4:1435 through SSH host me@jump:22: connect failed: Connection refused");
        assert_eq!(e.stage(), Stage::Channel);
        for (reason, cause) in [
            ("connect failed: Connection refused", Some(Cause::Refused)),
            ("connect failed: Connection timed out", Some(Cause::NoAnswer)),
            ("connect failed: No route to host", Some(Cause::NoAnswer)),
            ("connect failed: Name or service not known", Some(Cause::UnknownName)),
            ("connect failed: Temporary failure in name resolution", Some(Cause::UnknownName)),
            ("connect failed", None),
        ] {
            assert_eq!(channel(reason, Some(Unreached::Target)).cause(), cause, "{reason}");
        }
        assert_eq!(channel("administratively prohibited: connection refused by policy", None).cause(), None);
    }

    #[test]
    fn auth_lists_what_was_tried() {
        let e = SshError::Auth {
            ssh_host: "me@h:22".into(),
            tried: vec!["publickey from the agent (1 key)".into(), "password".into()],
            server_methods: vec!["publickey".into()],
            detail: None,
        };
        let t = e.to_string();
        assert!(t.contains("agent (1 key), password") && t.contains("accepts: publickey"), "{t}");
    }
}

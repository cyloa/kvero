//! Kvero: SSH sessions and tunnels.
//!
//! Database drivers ask an [`SshManager`] for a byte stream to `host:port` as seen from an SSH
//! host ([`SshManager::open_stream`]): PostgreSQL and MSSQL talk over it, and MySQL pipes it to
//! a loopback port of its own, as `mysql_async` connects by address only. One SSH session per
//! [`SshProfile`] carries all of them. Questions for the user (unknown host key, passwords,
//! passphrases) go through the application's [`Prompter`]; failures come back as an
//! [`SshError`] that names the stage that failed.

mod config;
mod error;
mod keys;
mod known_hosts;
mod manager;
mod pattern;
mod profile;
mod prompt;
mod revoked;
mod session;
mod system;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod text;
mod trusted;

pub use config::{HostConfig, SshConfig};
pub use error::{Cause, CertificateRefusal, HostKeyError, SshError, Stage, Unreached};
pub use manager::{SshManager, TunnelStream};
pub use profile::{SshAuth, SshEnv, SshOptions, SshProfile, Via};
pub use prompt::{ChainHop, Destination, HopChain, HostKeyDecision, KeyboardInteractive, LoginTarget, PromptFuture, Prompter, UnknownHostKey};
// A password or passphrase on its way from the user (or the keyring) to the SSH server. It is
// the project's one secret type, so the engine hands this crate the very one it looked up or
// was given.
pub use kvero_platform::secret::Secret;

//! Everything the SSH layer needs to ask the user goes through one trait, implemented by the
//! application (dialogs) or by tests (fixed answers).

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use crate::Secret;

/// The future a [`Prompter`] method returns. Boxed so the trait can be used as `dyn Prompter`.
pub type PromptFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A host whose key is not in known_hosts.
#[derive(Clone, Debug)]
pub struct UnknownHostKey {
    pub host: String,
    pub port: u16,
    /// e.g. `ssh-ed25519`.
    pub key_type: String,
    /// `SHA256:…`, as `ssh-keygen -l` prints it.
    pub fingerprint: String,
    /// Key types known for this host already; non-empty means the server offers a key type
    /// that was not stored before, which is worth a closer look.
    pub other_known_types: Vec<String>,
    /// Why the host's certificate was not used, when it presented one (it is asked for one
    /// when an `@cert-authority` line names it) that failed a check: signed by another CA,
    /// expired, for other names, …. The key asked about is then the plain key inside it. One
    /// clause, for "The host's certificate was not used: …", e.g. "it expired on 2026-10-01".
    pub certificate_set_aside: Option<String>,
    /// The way from this machine to the database the connection goes to, this host marked as
    /// the one asking.
    pub chain: HopChain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKeyDecision {
    Reject,
    /// Trust the key for this session only.
    AcceptOnce,
    /// Trust it and add it to known_hosts.
    AcceptAndSave,
}

/// Who a question is for: the SSH profile that logs in, and where.
#[derive(Clone, Debug)]
pub struct LoginTarget {
    /// The [`SshProfile`](crate::SshProfile)'s name. The application keeps what it remembers
    /// for a login under this name. A jump host that ssh_config's `ProxyJump` adds has a name
    /// of its own, `ssh_config jump <host>`.
    pub profile: String,
    pub user: String,
    pub host: String,
    pub port: u16,
    /// The way from this machine to the database the connection goes to, this login's host
    /// marked as the one asking.
    pub chain: HopChain,
}

/// The way a connection takes, for a question to show where it is asked: every SSH host from
/// this machine on (the first jump host first, the SSH host the connection names last), which
/// of them asks, and the server behind the last one. Each session is asked for by the first
/// connection that needs it, and the chain is that connection's; a session the next one shares
/// asks nothing.
///
/// Empty (the default) where the question was not asked along a chain, as in a test that
/// makes one up: [`HopChain::hops`] is then empty and the question names only its own host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HopChain {
    pub hops: Vec<ChainHop>,
    /// The index into [`HopChain::hops`] of the host that asks.
    pub asking: usize,
    /// Where the channel of the last host goes: the database server, as that host reaches it.
    /// `None` for a login that names no stream: [`SshManager::connect`] without a destination.
    ///
    /// [`SshManager::connect`]: crate::SshManager::connect
    pub to: Option<Destination>,
    /// What the caller noted on the profile that asks ([`SshProfile::note`]).
    ///
    /// [`SshProfile::note`]: crate::SshProfile::note
    pub note: Option<String>,
}

impl HopChain {
    /// The host that asks, when the chain has hops.
    pub fn asking_hop(&self) -> Option<&ChainHop> {
        self.hops.get(self.asking)
    }
}

/// One SSH host of a [`HopChain`], as its profile resolves with ssh_config applied. A jump host
/// that ssh_config's `ProxyJump` adds has the name `ssh_config jump <host>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainHop {
    pub profile: String,
    pub user: String,
    pub host: String,
    pub port: u16,
}

/// What a stream goes to through the SSH hosts: `host:port` as the last of them reaches it,
/// and the name the user knows it by (the connection's), empty when the caller gives none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Destination {
    pub host: String,
    pub port: u16,
    pub name: String,
}

impl Destination {
    pub fn new(host: &str, port: u16, name: &str) -> Destination {
        Destination { host: host.to_owned(), port, name: name.to_owned() }
    }
}

/// One round of keyboard-interactive authentication.
#[derive(Clone, Debug)]
pub struct KeyboardInteractive {
    pub target: LoginTarget,
    pub name: String,
    pub instructions: String,
    /// Each prompt with whether the answer may be shown while typed.
    pub prompts: Vec<(String, bool)>,
}

/// Answers the questions an SSH connection asks. `None` means the user cancelled, and the
/// connection attempt stops with a `Cancelled` error.
///
/// A password or passphrase is `own` when it is the secret of the profile's own [`SshAuth`]
/// (the password of [`SshAuth::Password`], the passphrase of [`SshAuth::KeyFile`]'s file): the
/// one the caller can hand back the next time. Others (a password `ssh` would ask for besides,
/// the passphrase of a key file from ssh_config) cannot be handed back, so keeping them is no
/// use. Each login of a profile is framed by [`Prompter::login_started`] and
/// [`Prompter::login_ended`], so an application that keeps a secret can wait until the server
/// took it: one mistyped would otherwise be tried on every connect.
///
/// [`SshAuth`]: crate::SshAuth
/// [`SshAuth::Password`]: crate::SshAuth::Password
/// [`SshAuth::KeyFile`]: crate::SshAuth::KeyFile
pub trait Prompter: Send + Sync {
    fn unknown_host_key<'a>(&'a self, key: &'a UnknownHostKey) -> PromptFuture<'a, HostKeyDecision>;

    /// The password of `target`'s login; `own` as the trait says.
    fn password<'a>(&'a self, target: &'a LoginTarget, own: bool) -> PromptFuture<'a, Option<Secret>>;

    /// The passphrase of `key_file`, for `target`'s login; `own` as the trait says.
    fn key_passphrase<'a>(&'a self, target: &'a LoginTarget, key_file: &'a Path, own: bool) -> PromptFuture<'a, Option<Secret>>;

    /// One answer per prompt, in order.
    fn keyboard_interactive<'a>(&'a self, round: &'a KeyboardInteractive) -> PromptFuture<'a, Option<Vec<Secret>>>;

    /// The login of `target` starts, after the host key was checked. What was answered for a
    /// login of the profile that never ended (it was given up from outside) is void now.
    fn login_started(&self, _target: &LoginTarget) {}

    /// The login of `target` ended: the server let the user in (`ok`), or it did not, or a
    /// question was cancelled. Each hop of a jump chain logs in on its own, so the hops before
    /// a refused one have ended with `ok` already. The connection goes on once this returns.
    fn login_ended<'a>(&'a self, _target: &'a LoginTarget, _ok: bool) -> PromptFuture<'a, ()> {
        Box::pin(async {})
    }
}

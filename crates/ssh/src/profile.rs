//! What the caller tells this crate about an SSH host, the environment it runs in, and how a
//! profile plus `~/.ssh/config` becomes the concrete host, port, user and keys to connect with.

use std::borrow::Cow;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kvero_platform::{paths, process};

use crate::config::{HostConfig, SshConfig, Tokens, Who};
use crate::known_hosts::{self, HostKeyFiles};
use crate::prompt::{ChainHop, HopChain, LoginTarget};
use crate::{Secret, SshError};

/// One SSH host as the user defined it. The `name` identifies the shared session: two
/// connection profiles that name the same SSH profile share one SSH session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshProfile {
    pub name: String,
    /// A host name, an address, or a `Host` alias from ssh_config.
    pub host: String,
    /// Overrides ssh_config's `Port`; default 22.
    pub port: Option<u16>,
    /// Overrides ssh_config's `User`; default the local user name.
    pub user: Option<String>,
    pub auth: SshAuth,
    /// The host to jump through. Overrides ssh_config's `ProxyJump`.
    pub jump: Option<Box<SshProfile>>,
    /// The client that carries the profile's streams.
    pub via: Via,
    /// Something of the caller's about this host, which the questions of its login hand back as
    /// it is ([`HopChain::note`]). Nothing here reads it. Like the rest of the profile, another
    /// note makes it another session.
    pub note: Option<String>,
}

impl SshProfile {
    /// A profile for `host` with defaults for everything else.
    pub fn new(name: impl Into<String>, host: impl Into<String>, auth: SshAuth) -> Self {
        SshProfile { name: name.into(), host: host.into(), port: None, user: None, auth, jump: None, via: Via::Builtin, note: None }
    }

    /// The jump hosts on the way to this host, the nearest first: its own jump host, then that
    /// one's, and so on.
    pub(crate) fn jumps(&self) -> impl Iterator<Item = &SshProfile> {
        std::iter::successors(self.jump.as_deref(), |j| j.jump.as_deref())
    }
}

/// The client that carries a profile's streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// The built-in client: one SSH session per profile, shared by every stream through it.
    Builtin,
    /// The system `ssh -W`, one process per stream, for what only OpenSSH can do (a
    /// ProxyCommand, hardware keys, GSSAPI).
    System,
}

/// How to log in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SshAuth {
    /// Every key the SSH agent at `$SSH_AUTH_SOCK` holds.
    Agent,
    /// A private key file; asks for the passphrase if the key is encrypted and none is given.
    /// The path is used as it is: a `~` the user typed is the caller's to expand, once, as the
    /// engine does.
    KeyFile { path: PathBuf, passphrase: Option<Secret> },
    /// A password, asked for when not given. Servers that take passwords only through
    /// keyboard-interactive get it that way; other keyboard-interactive prompts are asked.
    Password { password: Option<Secret> },
    /// What `ssh` would do without options: the agent, then the `IdentityFile` keys from
    /// ssh_config (or, when it names none, `ssh`'s default key files next to ssh_config:
    /// `id_rsa`, `id_ecdsa`, `id_ed25519`, …), then keyboard-interactive and a password,
    /// asked for. Used for jump hosts that come from a `ProxyJump` line.
    Default,
}

/// Where the user's SSH files are, which programs to use, and what ssh_config's `~`, `%`
/// tokens and `${…}` stand for: everything this crate would otherwise ask the system, so that
/// nothing below [`SshEnv::from_system`] does. That gives the real ones; [`SshEnv::isolated`]
/// points everything into a temporary folder for tests.
#[derive(Clone)]
pub struct SshEnv {
    /// `~/.ssh/config`; `None` reads no config. Its folder is where [`SshAuth::Default`] looks
    /// for `ssh`'s default key files; with `None` it tries none.
    pub ssh_config: Option<PathBuf>,
    /// The user's known_hosts file: host keys are checked against it, and a key the user
    /// accepts is added to it. ssh_config's `UserKnownHostsFile` takes its place for the hosts
    /// it names one for.
    pub known_hosts: PathBuf,
    /// The machine's known_hosts files ([`paths::global_known_hosts`]), checked as well, their
    /// `@revoked` lines included, and never written to. ssh_config's `GlobalKnownHostsFile`
    /// takes their place for the hosts it names one for.
    pub global_known_hosts: Vec<PathBuf>,
    /// Our own record of when a host key was trusted ([`crate::trusted`]), which known_hosts
    /// does not keep: written when the user trusts and saves a key, read for the date a changed
    /// key's dialog shows next to the key on record. `None` keeps no record.
    pub trust_record: Option<PathBuf>,
    /// The agent socket ([`paths::ssh_agent`]): `$SSH_AUTH_SOCK`, or the system's own.
    pub agent_socket: Option<PathBuf>,
    /// The local user: the remote user where neither the profile nor ssh_config names one,
    /// and what `Match localuser` and `%u` see.
    pub local_user: String,
    /// The local user's home folder: what `~` and `%d` in ssh_config stand for.
    pub home: PathBuf,
    /// Where the system ssh's config for one forward is written while it starts ([`Via::System`]):
    /// a folder private to the user, which [`SshEnv::from_system`] puts in the session's
    /// runtime folder.
    pub run_dir: PathBuf,
    /// The local user id, `%i` in ssh_config; `None` where the system has none (Windows), and
    /// then `%i` stays as written.
    pub uid: Option<u32>,
    /// This machine's name, `%l` in ssh_config, and what `%L` and `%C` are made from; `None`
    /// where the system gives none, and then they stay as written.
    pub local_host: Option<String>,
    /// The `ssh` binary for [`Via::System`].
    pub ssh_program: PathBuf,
    /// The environment variables `${NAME}` in ssh_config stands for, in the options where `ssh`
    /// expands it ([`crate::config`]), names and values. The system ssh takes them from the
    /// environment it inherits, which is this process's.
    pub vars: Vec<(String, String)>,
}

impl SshEnv {
    /// The user's and the machine's own, as `ssh` would find them run by this process. The
    /// local user is the system's (an empty name, which no server takes, when it names none:
    /// never a guess such as `root`), and the variables are this process's.
    pub fn from_system() -> Self {
        let ssh = paths::ssh_dir();
        SshEnv {
            ssh_config: Some(ssh.join("config")),
            known_hosts: ssh.join("known_hosts"),
            global_known_hosts: paths::global_known_hosts(),
            trust_record: Some(paths::state_dir().join("trusted-host-keys")),
            agent_socket: paths::ssh_agent(),
            local_user: process::user_name().unwrap_or_default(),
            home: paths::home(),
            run_dir: paths::runtime_dir(),
            uid: process::user_id(),
            local_host: process::host_name(),
            ssh_program: PathBuf::from("ssh"),
            vars: process::environment(),
        }
    }

    /// An environment that reads and writes nothing of the user's or the machine's, for tests:
    /// known_hosts and the record of trusted keys in `dir` and none of the machine's, no
    /// ssh_config (so no default key files either), no agent, `dir` as the home folder and
    /// `run` in it as the runtime folder, a local user name no machine has, no user id and no
    /// host name (so `%i`, `%l`, `%L` and `%C` stay as written), `ssh` from `PATH` for
    /// [`Via::System`], and no environment variables for ssh_config's `${…}`. CLAUDE.md keeps
    /// tests away from the user's `~/.ssh` and the machine's `/etc/ssh`; a test sets what it
    /// needs on top, such as an ssh_config or a machine-wide known_hosts file of its own.
    pub fn isolated(dir: &Path) -> Self {
        SshEnv {
            ssh_config: None,
            known_hosts: dir.join("known_hosts"),
            global_known_hosts: Vec::new(),
            trust_record: Some(dir.join("trusted-host-keys")),
            agent_socket: None,
            local_user: "nobody-local".to_owned(),
            home: dir.to_owned(),
            run_dir: dir.join("run"),
            uid: None,
            local_host: None,
            ssh_program: PathBuf::from("ssh"),
            vars: Vec::new(),
        }
    }

    /// The value of the environment variable `name` of [`SshEnv::vars`], `None` when it is not
    /// set. Names are matched as the system matches them (on Windows in any case).
    pub(crate) fn var(&self, name: &str) -> Option<&str> {
        self.vars.iter().find(|(n, _)| process::same_variable(n, name)).map(|(_, v)| v.as_str())
    }
}

/// The values of the variables are left out: the process's environment may hold secrets (a
/// token, a password), which have no place in a log.
impl fmt::Debug for SshEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SshEnv")
            .field("ssh_config", &self.ssh_config)
            .field("known_hosts", &self.known_hosts)
            .field("global_known_hosts", &self.global_known_hosts)
            .field("trust_record", &self.trust_record)
            .field("agent_socket", &self.agent_socket)
            .field("local_user", &self.local_user)
            .field("home", &self.home)
            .field("run_dir", &self.run_dir)
            .field("uid", &self.uid)
            .field("local_host", &self.local_host)
            .field("ssh_program", &self.ssh_program)
            .field("vars", &self.vars.iter().map(|(name, _)| name).collect::<Vec<_>>())
            .finish()
    }
}

/// Timings of the session manager.
#[derive(Clone, Debug)]
pub struct SshOptions {
    /// Keepalive interval; three unanswered keepalives end the session.
    pub keepalive: Duration,
    /// How long a session stays open after its last stream closed.
    pub idle_close: Duration,
    /// Limit for DNS plus TCP connect, and for the SSH handshake (not counting time spent in a
    /// prompt).
    pub connect_timeout: Duration,
    /// Limit for the SSH host to open a channel to the target.
    pub channel_timeout: Duration,
}

impl Default for SshOptions {
    fn default() -> Self {
        SshOptions {
            keepalive: Duration::from_secs(30),
            idle_close: Duration::from_secs(120),
            connect_timeout: Duration::from_secs(15),
            channel_timeout: Duration::from_secs(30),
        }
    }
}

/// A profile with ssh_config applied: the concrete thing to connect to.
#[derive(Clone, Debug)]
pub(crate) struct Hop {
    /// The profile's name, which the questions of its login carry.
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    pub identity_files: Vec<PathBuf>,
    pub jump: Option<SshProfile>,
    /// ssh_config's `HostKeyAlias`: the name to look the host key up under.
    pub host_key_alias: Option<String>,
    /// Where the host key is looked up: ssh_config's `UserKnownHostsFile`, else
    /// [`SshEnv::known_hosts`]; and ssh_config's `GlobalKnownHostsFile`, else
    /// [`SshEnv::global_known_hosts`].
    pub known_hosts: HostKeyFiles,
    /// ssh_config's `RevokedHostKeys`: host keys and certificates trusted nowhere.
    pub revoked_host_keys: Option<PathBuf>,
    /// ssh_config's `CASignatureAlgorithms`, or OpenSSH's default: what a CA may sign a host
    /// certificate with.
    pub ca_signature_algorithms: Vec<String>,
    /// `user@host:port`, plus `via …` for the error texts.
    pub label: String,
    /// The way the connection that opens this hop's session takes, this hop the one asking:
    /// what its questions show. The session manager sets it once the hops before are open;
    /// [`resolve`] leaves it empty.
    pub chain: HopChain,
}

impl Hop {
    /// Who the questions of this hop's login are for.
    pub fn target(&self) -> LoginTarget {
        LoginTarget { profile: self.name.clone(), user: self.user.clone(), host: self.host.clone(), port: self.port, chain: self.chain.clone() }
    }

    /// This hop as a host of a [`HopChain`].
    pub fn chain_hop(&self) -> ChainHop {
        ChainHop { profile: self.name.clone(), user: self.user.clone(), host: self.host.clone(), port: self.port }
    }
}

/// Where a profile leads once ssh_config is applied: the host, port and user to log in with,
/// and the jump host on the way there.
struct Place {
    host: String,
    port: u16,
    user: String,
    jump: Option<SshProfile>,
}

impl Place {
    fn of(hc: &HostConfig, env: &SshEnv, p: &SshProfile, jump: Option<SshProfile>) -> Place {
        Place {
            host: hc.host_name.clone().unwrap_or_else(|| p.host.clone()),
            port: p.port.or(hc.port).unwrap_or(22),
            user: p.user.clone().or(hc.user.clone()).unwrap_or_else(|| env.local_user.clone()),
            jump,
        }
    }

    /// The jump host of `p`: its own, else ssh_config's `ProxyJump`.
    fn jump(hc: &HostConfig, p: &SshProfile) -> Result<Option<SshProfile>, SshError> {
        match (&p.jump, &hc.proxy_jump) {
            (Some(j), _) => Ok(Some((**j).clone())),
            (None, Some(spec)) => jump_chain(spec).map(Some).map_err(|message| SshError::Config { profile: p.name.clone(), message }),
            (None, None) => Ok(None),
        }
    }

    /// `user@host:port`, plus `via <jump>`: how the error texts of both backends name the SSH
    /// host.
    fn label(&self) -> String {
        let mut label = format!("{}@{}:{}", self.user, self.host, self.port);
        if let Some(j) = &self.jump {
            label.push_str(" via ");
            label.push_str(&j.name);
        }
        label
    }
}

/// One host on the way of a system ssh forward, as its error texts name it ([`hop_names`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HopName {
    /// The profile of the hop: the user's, or `ssh_config jump <host>` for one that ssh_config's
    /// `ProxyJump` adds.
    pub profile: String,
    pub user: String,
    pub host: String,
    pub port: u16,
    /// `user@host:port`, plus `via …`, as the built-in client names the hop ([`Hop::label`]).
    pub label: String,
}

impl HopName {
    /// `user@host`, as ssh names the hop in its own messages ("me@gw: Permission denied").
    pub fn user_host(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    /// `host:port`, the address the hop before this one connects to.
    pub fn address(&self) -> String {
        format!("{}:{}", bracketed(&self.host), self.port)
    }
}

/// The SSH host of `p` and the jump hosts on the way to it, the SSH host first and then the
/// nearest jump host, for the system ssh, which applies ssh_config itself and names a hop in its
/// messages only by `user@host`. The list ends at a `ProxyJump` value this crate cannot read,
/// and after as many hops as the built-in client follows, so a loop in ssh_config ends it too.
pub(crate) fn hop_names(cfg: &SshConfig, env: &SshEnv, p: &SshProfile) -> Vec<HopName> {
    let mut hops = Vec::new();
    let mut next = Some(p.clone());
    while let Some(p) = next.take()
        && hops.len() < crate::manager::MAX_HOPS
    {
        let hc = resolve_config(cfg, env, &p);
        let place = Place::of(&hc, env, &p, Place::jump(&hc, &p).unwrap_or(None));
        let label = place.label();
        hops.push(HopName { profile: p.name.clone(), user: place.user, host: place.host, port: place.port, label });
        next = place.jump;
    }
    hops
}

/// Applies ssh_config to `p`. A host that ssh_config reaches through a `ProxyCommand` is
/// refused: the built-in client cannot run one, and connecting to the name directly would reach
/// whatever it means locally. So is one whose `RevokedHostKeys` or `CASignatureAlgorithms`
/// sits under a `Match` this client cannot judge ([`HostConfig::match_refusal`]), and every host
/// while an `Include` names what cannot be read ([`SshConfig::unread`]). A host name or
/// `HostKeyAlias` that known_hosts would read as more than the one host is refused here, before
/// anything is connected or asked ([`known_hosts::check_name`]). The system ssh is given only
/// names plainer than that ([`crate::system`]).
pub(crate) fn resolve(cfg: &SshConfig, env: &SshEnv, p: &SshProfile) -> Result<Hop, SshError> {
    let hc = resolve_config(cfg, env, p);
    if let Some(message) = cfg.unread().or(hc.match_refusal.as_deref()) {
        return Err(SshError::Config { profile: p.name.clone(), message: message.to_owned() });
    }
    if p.jump.is_none() && hc.proxy_command.is_some() {
        return Err(SshError::Config {
            profile: p.name.clone(),
            message: format!(
                "ssh_config reaches \"{}\" through a ProxyCommand, which the built-in SSH client \
                 cannot run; set via = \"system\" on the SSH profile",
                p.host
            ),
        });
    }
    let place = Place::of(&hc, env, p, Place::jump(&hc, p)?);
    let label = place.label();
    let Place { host, port, user, jump } = place;
    // An option `ssh` cannot expand (a variable that is not set) or read (an unknown CA
    // signature algorithm) ends `ssh` before it connects; so it ends this connection too.
    let config_err = |message: String| SshError::Config { profile: p.name.clone(), message };
    known_hosts::check_name(&host).map_err(|why| config_err(format!("the host name {why}")))?;
    if let Some(alias) = &hc.host_key_alias {
        known_hosts::check_name(alias).map_err(|why| config_err(format!("ssh_config's HostKeyAlias {why}")))?;
    }
    let auth = p.auth.clone();
    // Expanded now that the host, port and user are final, the profile's own included. `ssh`
    // puts the host and a HostKeyAlias in lower case.
    let tokens = Tokens {
        env,
        host: host.to_ascii_lowercase(),
        original_host: p.host.clone(),
        port,
        user: user.clone(),
        host_key_alias: hc.host_key_alias.as_deref().map(str::to_ascii_lowercase),
        proxy_jump: jump.as_ref().map(|j| j.host.clone()).unwrap_or_default(),
    };
    let mut identity_files = hc.identity_paths(&tokens).map_err(config_err)?;
    if identity_files.is_empty() {
        identity_files = default_identity_files(env);
    }
    let known_hosts = HostKeyFiles {
        user: hc.user_known_hosts_paths(&tokens).map_err(config_err)?.unwrap_or_else(|| vec![env.known_hosts.clone()]),
        global: hc.global_known_hosts_paths(env).map_err(config_err)?.unwrap_or_else(|| env.global_known_hosts.clone()),
    };
    let revoked_host_keys = hc.revoked_host_keys_path(&tokens).map_err(config_err)?;
    let ca_signature_algorithms = hc.ca_signature_algorithms().map_err(config_err)?;
    Ok(Hop {
        name: p.name.clone(),
        host,
        port,
        user,
        auth,
        identity_files,
        jump,
        host_key_alias: hc.host_key_alias,
        known_hosts,
        revoked_host_keys,
        ca_signature_algorithms,
        label,
        chain: HopChain::default(),
    })
}

/// What ssh_config says about the host of `p`, its `Match user` and `Match localuser` judged
/// for the profile's user and the local user of `env`.
fn resolve_config(cfg: &SshConfig, env: &SshEnv, p: &SshProfile) -> HostConfig {
    cfg.resolve_as(&p.host, Who { user: p.user.as_deref(), local_user: &env.local_user })
}

/// The key files `ssh` tries when ssh_config names none, in its order (OpenSSH 10), in the
/// folder that holds ssh_config (`~/.ssh`). Without an ssh_config there are none, so a test
/// environment never reaches the user's own keys.
pub(crate) const DEFAULT_IDENTITY_FILES: [&str; 6] = ["id_rsa", "id_ecdsa", "id_ecdsa_sk", "id_ed25519", "id_ed25519_sk", "id_mldsa44_ed25519"];

fn default_identity_files(env: &SshEnv) -> Vec<PathBuf> {
    let Some(dir) = env.ssh_config.as_deref().and_then(|c| c.parent()) else {
        return Vec::new();
    };
    DEFAULT_IDENTITY_FILES.iter().map(|f| dir.join(f)).collect()
}

/// Turns a `ProxyJump` value (`a,b`: first a, then b through a) into a profile chain: the last
/// hop, whose `jump` is the one before it.
pub(crate) fn jump_chain(spec: &str) -> Result<SshProfile, String> {
    let mut prev: Option<SshProfile> = None;
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (user, host, port) = parse_jump(part)?;
        let mut p = SshProfile::new(format!("ssh_config jump {part}"), host, SshAuth::Default);
        p.user = user;
        p.port = port;
        p.jump = prev.map(Box::new);
        prev = Some(p);
    }
    prev.ok_or_else(|| format!("empty ProxyJump \"{spec}\""))
}

/// `[ssh://][user@]host[:port]`, with `[v6addr]` in brackets.
fn parse_jump(s: &str) -> Result<(Option<String>, String, Option<u16>), String> {
    let bad = || format!("cannot read ProxyJump host \"{s}\"");
    let rest = s.strip_prefix("ssh://").unwrap_or(s);
    let (user, hostport) = match rest.rsplit_once('@') {
        Some((u, h)) => (Some(u.to_owned()), h),
        None => (None, rest),
    };
    let (host, port) = if let Some(r) = hostport.strip_prefix('[') {
        let (h, after) = r.split_once(']').ok_or_else(bad)?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse().map_err(|_| bad())?),
            None if after.is_empty() => None,
            None => return Err(bad()),
        };
        (h.to_owned(), port)
    } else {
        match hostport.split_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p.parse().map_err(|_| bad())?)),
            None => (hostport.to_owned(), None),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    Ok((user, host, port))
}

/// `host` as it is written before a `:port`: an IPv6 address in brackets, so that its own
/// colons are not taken for the port's; any other host as it is.
pub(crate) fn bracketed(host: &str) -> Cow<'_, str> {
    if host.contains(':') { Cow::Owned(format!("[{host}]")) } else { Cow::Borrowed(host) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// An environment of no files, whose local user is `local`.
    fn local_env() -> SshEnv {
        SshEnv { local_user: "local".into(), ..SshEnv::isolated(Path::new("/nonexistent")) }
    }

    #[test]
    fn jump_specs() {
        assert_eq!(parse_jump("h").unwrap(), (None, "h".into(), None));
        assert_eq!(parse_jump("u@h:2200").unwrap(), (Some("u".into()), "h".into(), Some(2200)));
        assert_eq!(parse_jump("ssh://u@[::1]:22").unwrap(), (Some("u".into()), "::1".into(), Some(22)));
        assert!(parse_jump("h:port").is_err());
        assert!(parse_jump("u@").is_err());
    }

    #[test]
    fn jump_chain_order() {
        let last = jump_chain("first, u@second:2").unwrap();
        assert_eq!(last.host, "second");
        assert_eq!(last.port, Some(2));
        assert_eq!(last.jump.as_ref().unwrap().host, "first");
        assert!(last.jump.unwrap().jump.is_none());
    }

    #[test]
    fn profile_overrides_config() {
        let cfg = SshConfig::parse("Host db\n HostName db.example\n Port 2200\n User cfg\n ProxyJump j1\n", Path::new("/"));
        let env = local_env();
        let mut p = SshProfile::new("x", "db", SshAuth::Agent);
        let h = resolve(&cfg, &env, &p).unwrap();
        assert_eq!((h.host.as_str(), h.port, h.user.as_str()), ("db.example", 2200, "cfg"));
        assert_eq!(h.jump.unwrap().host, "j1");
        assert_eq!(h.label, "cfg@db.example:2200 via ssh_config jump j1");
        p.port = Some(1);
        p.user = Some("me".into());
        p.jump = Some(Box::new(SshProfile::new("mine", "j2", SshAuth::Agent)));
        let h = resolve(&cfg, &env, &p).unwrap();
        assert_eq!((h.port, h.user.as_str()), (1, "me"));
        assert_eq!(h.jump.unwrap().name, "mine");
        let h = resolve(&cfg, &env, &SshProfile::new("y", "plain", SshAuth::Agent)).unwrap();
        assert_eq!((h.host.as_str(), h.port, h.user.as_str()), ("plain", 22, "local"));
    }

    /// IdentityFile's `%h` and `%r` are the host and user the hop ends up with: HostName's
    /// host, and the profile's user over ssh_config's, over the local one.
    #[test]
    fn identity_files_follow_the_final_host_and_user() {
        let cfg =
            SshConfig::parse("Host db\n IdentityFile /keys/%h_%r\n HostName db.example\n User cfg\nHost other\n IdentityFile /keys/%h_%r\n", Path::new("/"));
        let env = local_env();
        let mut p = SshProfile::new("x", "db", SshAuth::Default);
        let h = resolve(&cfg, &env, &p).unwrap();
        assert_eq!(h.identity_files, [PathBuf::from("/keys/db.example_cfg")]);
        p.user = Some("me".into());
        let h = resolve(&cfg, &env, &p).unwrap();
        assert_eq!(h.identity_files, [PathBuf::from("/keys/db.example_me")]);
        let h = resolve(&cfg, &env, &SshProfile::new("y", "other", SshAuth::Default)).unwrap();
        assert_eq!(h.identity_files, [PathBuf::from("/keys/other_local")]);
    }

    /// The default key files are the ones `ssh -G` lists for a host its config gives no
    /// IdentityFile, in the same order (versions differ in the rarer types, so only the files
    /// both know are compared). Skipped without an `ssh` to ask.
    #[test]
    fn default_identity_files_follow_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(&config, "Host bastion\n HostName bastion.example\n").unwrap();
        // `-G` only prints the options; it reads no key and contacts no agent. The agent and
        // known_hosts are set to nothing of the user's all the same. The default key files
        // it lists stay, since they are what is compared.
        let Ok(out) = std::process::Command::new("ssh")
            .arg("-G")
            .arg("-F")
            .arg(&config)
            .args(["-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none"])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", dir.path().join("known_hosts").display()))
            .arg("bastion")
            .stdin(std::process::Stdio::null())
            .env_remove("SSH_AUTH_SOCK")
            .output()
        else {
            eprintln!("no ssh to compare with");
            return;
        };
        let theirs: Vec<String> =
            String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.strip_prefix("identityfile ~/.ssh/")).map(str::to_owned).collect();
        for f in ["id_rsa", "id_ecdsa", "id_ed25519"] {
            assert!(theirs.iter().any(|t| t == f), "{theirs:?}");
        }
        let ours: Vec<&str> = DEFAULT_IDENTITY_FILES.iter().copied().filter(|f| theirs.iter().any(|t| t == f)).collect();
        let common: Vec<&str> = theirs.iter().map(String::as_str).filter(|t| DEFAULT_IDENTITY_FILES.contains(t)).collect();
        assert_eq!(ours, common);

        let env = SshEnv { ssh_config: Some(config.clone()), local_user: "local".into(), ..SshEnv::isolated(dir.path()) };
        let cfg = SshConfig::load(&config, &env).unwrap();
        let h = resolve(&cfg, &env, &SshProfile::new("b", "bastion", SshAuth::Default)).unwrap();
        assert_eq!(h.identity_files.first(), Some(&dir.path().join("id_rsa")));
        assert_eq!(h.identity_files.len(), DEFAULT_IDENTITY_FILES.len());
        // An IdentityFile line replaces the defaults, as in ssh.
        let cfg = SshConfig::parse("Host bastion\n IdentityFile /k/one\n", Path::new("/"));
        let h = resolve(&cfg, &env, &SshProfile::new("b", "bastion", SshAuth::Default)).unwrap();
        assert_eq!(h.identity_files, [PathBuf::from("/k/one")]);
    }

    /// B43 and L5: the tokens of `UserKnownHostsFile`, `%l %L %C` among them, expand to what
    /// `ssh -G` prints for the same temp config, also with a HostName in capitals, a
    /// HostKeyAlias and a ProxyJump chain. `IdentityFile` takes the same tokens through the same
    /// code; `ssh -G` prints it unexpanded, so it is compared through the known_hosts file.
    /// Skipped without an `ssh`. The config names only temp files, a throwaway key that exists,
    /// no agent, and `-G` connects nowhere and reads no key.
    #[test]
    fn known_hosts_tokens_follow_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display().to_string();
        let key = dir.path().join("throwaway");
        crate::testing::write_key(&key, 5);
        let tokens = "%l_%L_%C_%h_%n_%k_%r_%p_%j_%i_%%";
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            format!(
                "Host db\n  HostName Db.Example\n  User remote\n  Port 2200\n  \
                 ProxyJump ju@gw1:2201,ju2@gw2:2202\n  HostKeyAlias Db-Key\n  \
                 UserKnownHostsFile {d}/a-{tokens} {d}/b-%C\n  GlobalKnownHostsFile {d}/g\n\
                 Host plain\n  UserKnownHostsFile {d}/p-{tokens}\n\
                 Host *\n  IdentitiesOnly yes\n  IdentityAgent none\n  IdentityFile {}\n  \
                 UserKnownHostsFile {d}/unused\n",
                key.display()
            ),
        )
        .unwrap();
        // ssh's value of `option` for `host`.
        let theirs = |host: &str, option: &str| -> Option<String> {
            let out = std::process::Command::new("ssh")
                .arg("-G")
                .arg("-F")
                .arg(&config)
                .args(["-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none"])
                .arg(host)
                .stdin(std::process::Stdio::null())
                .env_remove("SSH_AUTH_SOCK")
                .output()
                .ok()?;
            let prefix = format!("{option} ");
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines().find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
        };
        let Some(db) = theirs("db", "userknownhostsfile") else {
            eprintln!("no ssh to compare with");
            return;
        };
        // `%r` of a host without `User` is the local user: the profile's here, the system's
        // for ssh, so the environment takes ssh's, and its user id and host name (`%i`, `%l`,
        // `%L`, `%C`) are the system's too, which ssh puts in.
        let env = SshEnv {
            ssh_config: Some(config.clone()),
            local_user: theirs("plain", "user").unwrap(),
            uid: kvero_platform::process::user_id(),
            local_host: kvero_platform::process::host_name(),
            ..SshEnv::isolated(dir.path())
        };
        let cfg = SshConfig::load(&config, &env).unwrap();
        let ours = |host: &str| -> Hop { resolve(&cfg, &env, &SshProfile::new("x", host, SshAuth::Default)).unwrap() };
        let user_files = |h: &Hop| -> String {
            let files: Vec<String> = h.known_hosts.user.iter().map(|p| p.display().to_string()).collect();
            files.join(" ")
        };
        assert!(db.contains("_gw2_") && !db.contains("%C"), "{db}");
        assert_eq!(user_files(&ours("db")), db);
        assert_eq!(ours("db").known_hosts.global, [dir.path().join("g")]);
        assert_eq!(user_files(&ours("plain")), theirs("plain", "userknownhostsfile").unwrap());
        // Without a UserKnownHostsFile the environment's file, as before.
        let cfg = SshConfig::parse("Host x\n Port 1\n", Path::new("/"));
        let h = resolve(&cfg, &env, &SshProfile::new("x", "x", SshAuth::Default)).unwrap();
        assert_eq!(h.known_hosts, HostKeyFiles::single(dir.path().join("known_hosts")));
    }

    /// B43: `${NAME}` in `UserKnownHostsFile` and `RevokedHostKeys` expands to what `ssh -G`
    /// prints for the same temp config and the same variables (one value with a `%`, which
    /// stays one), with the `%` tokens beside it; `GlobalKnownHostsFile` keeps it as written.
    /// A variable that is not set makes `ssh -G` fail for the host ("invalid environment
    /// variable expansion"), and the hop is refused at the configuration stage. (`ssh -G`
    /// prints `IdentityFile` unexpanded; a real `ssh` ends on such an `IdentityFile` before it
    /// sends anything, with the same words, so it is refused here too.) ssh runs with a
    /// cleared environment that holds only `PATH`, a temp `HOME` and the test's variables, and
    /// connects nowhere. Skipped without an `ssh`.
    #[test]
    fn environment_variables_follow_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display().to_string();
        let key = dir.path().join("throwaway");
        crate::testing::write_key(&key, 5);
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            format!(
                "Host db\n  UserKnownHostsFile ${{KVERO_KH}}/a-%h \"${{KVERO_ODD}}/b\"\n  \
                 RevokedHostKeys ${{KVERO_KH}}/revoked-%h\n  GlobalKnownHostsFile {d}/${{KVERO_KH}}\n\
                 Host unset\n  UserKnownHostsFile ${{KVERO_UNSET}}/kh\n\
                 Host unset-key\n  IdentityFile ${{KVERO_UNSET}}/id\n\
                 Host *\n  IdentitiesOnly yes\n  IdentityAgent none\n  IdentityFile {}\n",
                key.display()
            ),
        )
        .unwrap();
        let vars = [("KVERO_KH", format!("{d}/kh")), ("KVERO_ODD", format!("{d}/100%h"))];
        let ssh_g = |host: &str| {
            let mut cmd = std::process::Command::new("ssh");
            cmd.arg("-G").arg("-F").arg(&config).arg(host).stdin(std::process::Stdio::null()).env_clear();
            cmd.env("PATH", std::env::var_os("PATH").unwrap_or_default()).env("HOME", dir.path());
            // Windows' ssh.exe ends at once, without a word, when `ProgramData` (where its
            // machine folder is) is not set; with `-F` it still reads no machine config.
            if cfg!(windows) {
                cmd.envs(["ProgramData", "SystemRoot"].into_iter().filter_map(|n| Some((n, std::env::var_os(n)?))));
            }
            cmd.envs(vars.iter().map(|(n, v)| (n, v))).output().ok()
        };
        let Some(db) = ssh_g("db") else {
            eprintln!("no ssh to compare with");
            return;
        };
        let text = String::from_utf8_lossy(&db.stdout).into_owned();
        let theirs = |option: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{option} ")).map(str::to_owned));
        let env = SshEnv { ssh_config: Some(config.clone()), vars: vars.iter().map(|(n, v)| ((*n).to_owned(), v.clone())).collect(), ..local_env() };
        let cfg = SshConfig::load(&config, &env).unwrap();
        let hop = |host: &str| resolve(&cfg, &env, &SshProfile::new("x", host, SshAuth::Default));
        let ours = hop("db").unwrap();
        let joined = |files: &[PathBuf]| files.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" ");
        assert_eq!(theirs("userknownhostsfile"), Some(joined(&ours.known_hosts.user)));
        assert_eq!(theirs("userknownhostsfile"), Some(format!("{d}/kh/a-db {d}/100%h/b")));
        assert_eq!(theirs("revokedhostkeys"), ours.revoked_host_keys.map(|p| p.display().to_string()));
        assert_eq!(theirs("globalknownhostsfile"), Some(joined(&ours.known_hosts.global)));
        assert_eq!(theirs("globalknownhostsfile"), Some(format!("{d}/${{KVERO_KH}}")));

        let unset = ssh_g("unset").unwrap();
        assert!(!unset.status.success());
        assert!(String::from_utf8_lossy(&unset.stderr).contains("invalid environment variable expansion"));
        for host in ["unset", "unset-key"] {
            let e = hop(host).err().unwrap();
            assert_eq!(e.stage(), crate::Stage::Config, "{e}");
            assert!(e.to_string().contains("the environment variable KVERO_UNSET is not set"), "{e}");
        }
    }

    /// What `~`, `%d` and `${…}` stand for in ssh_config, in `Include` and `IdentityFile`
    /// alike, is the environment's own: an isolated one with a home folder in a temporary
    /// folder reads the files under it and takes its own variables. A variable the process has
    /// (`PATH`, which every process has) is not set for it. Before, `~` and `%d` were this
    /// process's home folder whatever the environment, so a test read the user's files there.
    #[test]
    fn an_isolated_environment_expands_from_its_own_home_and_variables() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let conf_d = home.join(".ssh").join("conf.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        std::fs::write(conf_d.join("tilde.conf"), "Host by-tilde\n  Port 2201\n  IdentityFile ~/.ssh/id_tilde\n").unwrap();
        std::fs::write(conf_d.join("var.conf"), "Host by-var\n  Port 2202\n  IdentityFile %d/keys/${KVERO_TEST_KEYS}/id\n").unwrap();
        let config = home.join(".ssh").join("config");
        std::fs::write(&config, "Include ~/.ssh/conf.d/tilde.conf\nInclude ${KVERO_TEST_CONF}/var.conf\nHost by-path\n  IdentityFile ${PATH}/id\n").unwrap();
        let vars = vec![("KVERO_TEST_CONF".to_owned(), conf_d.display().to_string()), ("KVERO_TEST_KEYS".to_owned(), "mine".to_owned())];
        let env = SshEnv { ssh_config: Some(config.clone()), home: home.clone(), vars, ..SshEnv::isolated(dir.path()) };
        let cfg = SshConfig::load(&config, &env).unwrap();
        let hop = |host: &str| resolve(&cfg, &env, &SshProfile::new("x", host, SshAuth::Default));
        let tilde = hop("by-tilde").unwrap();
        assert_eq!((tilde.port, tilde.identity_files), (2201, vec![home.join(".ssh/id_tilde")]));
        let var = hop("by-var").unwrap();
        assert_eq!((var.port, var.identity_files), (2202, vec![PathBuf::from(format!("{}/keys/mine/id", home.display()))]));
        let e = hop("by-path").err().unwrap();
        assert!(e.to_string().contains("the environment variable PATH is not set"), "{e}");
    }

    /// B33: the machine's known_hosts files of the environment are read for every host, after
    /// the user's, unless ssh_config names a `GlobalKnownHostsFile` for it (`none` included).
    /// A key the user accepts still goes to the user's file only. An isolated environment names
    /// none of the machine's files, so no test reads `/etc/ssh`.
    #[test]
    fn the_machines_known_hosts_files_are_read_unless_ssh_config_names_others() {
        let cfg = SshConfig::parse("Host own\n GlobalKnownHostsFile /cfg/global\nHost off\n GlobalKnownHostsFile none\n", Path::new("/"));
        let env = SshEnv { global_known_hosts: vec![PathBuf::from("/machine/a"), PathBuf::from("/machine/b")], ..local_env() };
        let files = |host: &str| resolve(&cfg, &env, &SshProfile::new("x", host, SshAuth::Agent)).unwrap().known_hosts;
        let user = PathBuf::from("/nonexistent/known_hosts");
        assert_eq!(files("plain"), HostKeyFiles { user: vec![user.clone()], global: env.global_known_hosts.clone() });
        assert_eq!(files("plain").write_to(), Some(user.as_path()));
        assert_eq!(files("own").global, [PathBuf::from("/cfg/global")]);
        assert!(files("off").global.is_empty());
        assert!(SshEnv::isolated(Path::new("/x")).global_known_hosts.is_empty());
    }

    /// Q24: the system ssh's errors name the SSH host and its jump hosts as the built-in
    /// client's do, ssh_config applied, also a host that only the system ssh can reach (through
    /// a ProxyCommand). A ProxyJump this crate cannot read leaves out the jump host, and a loop
    /// of them ends where the built-in client gives up.
    #[test]
    fn both_backends_name_the_hosts_alike() {
        let cfg = SshConfig::parse(
            "Host db\n HostName db.example\n Port 2200\n User cfg\n ProxyJump j1\n\
             Host j1\n ProxyJump me@[fe80::1]:2222\n\
             Host cmd\n ProxyCommand nc %h %p\nHost odd\n ProxyJump u@\n\
             Host loop\n ProxyJump loop\n",
            Path::new("/"),
        );
        let env = SshEnv::isolated(Path::new("/nonexistent"));
        let labels = |p: &SshProfile| hop_names(&cfg, &env, p).into_iter().map(|h| h.label).collect::<Vec<_>>();
        let db = SshProfile::new("x", "db", SshAuth::Agent);
        let hops = hop_names(&cfg, &env, &db);
        assert_eq!(hops[0].label, resolve(&cfg, &env, &db).unwrap().label);
        assert_eq!(labels(&db), ["cfg@db.example:2200 via ssh_config jump j1", "nobody-local@j1:22 via ssh_config jump me@[fe80::1]:2222", "me@fe80::1:2222"]);
        // As ssh names a hop in its messages, and as the hop before it reaches it.
        assert_eq!((hops[0].user_host(), hops[0].address()), ("cfg@db.example".to_owned(), "db.example:2200".to_owned()));
        assert_eq!((hops[2].user_host(), hops[2].address()), ("me@fe80::1".to_owned(), "[fe80::1]:2222".to_owned()));
        assert_eq!(labels(&SshProfile::new("y", "cmd", SshAuth::Agent)), ["nobody-local@cmd:22"]);
        assert_eq!(labels(&SshProfile::new("z", "odd", SshAuth::Agent)), ["nobody-local@odd:22"]);
        assert_eq!(hop_names(&cfg, &env, &SshProfile::new("l", "loop", SshAuth::Agent)).len(), crate::manager::MAX_HOPS);
    }

    /// B34: a key file is used as the caller names it. The engine has expanded `~` already;
    /// expanding it again here went through `to_string_lossy`, which turned a path that is not
    /// UTF-8 (one under such a HOME) into another path, and the key was not found.
    #[cfg(unix)]
    #[test]
    fn key_paths_are_used_as_given() {
        // SAFETY: on Unix an OsStr's encoded bytes are the raw bytes, and any bytes are valid.
        let raw = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(b"/home/\xff/.ssh/id_ed25519") };
        let auth = SshAuth::KeyFile { path: PathBuf::from(raw), passphrase: None };
        let env = SshEnv::isolated(Path::new("/nonexistent"));
        let h = resolve(&SshConfig::default(), &env, &SshProfile::new("x", "db", auth.clone())).unwrap();
        assert_eq!(h.auth, auth);
    }

    /// A ProxyCommand host is refused with a pointer to the system ssh, unless the profile
    /// names its own jump host; a HostKeyAlias comes along.
    #[test]
    fn proxy_command_hosts_are_refused() {
        let cfg = SshConfig::parse("Host db\n ProxyCommand nc -X 5 -x proxy:1080 %h %p\n HostKeyAlias db-key\n", Path::new("/"));
        let env = local_env();
        let mut p = SshProfile::new("x", "db", SshAuth::Agent);
        let e = resolve(&cfg, &env, &p).err().unwrap().to_string();
        assert!(e.contains("ProxyCommand") && e.contains("via = \"system\""), "{e}");
        p.jump = Some(Box::new(SshProfile::new("j", "jump", SshAuth::Agent)));
        let h = resolve(&cfg, &env, &p).unwrap();
        assert_eq!(h.host_key_alias.as_deref(), Some("db-key"));
    }

    /// A host name that known_hosts would read as other hosts too is refused at the
    /// configuration stage, before anything is connected or asked, wherever it comes from: the
    /// profile, a `HostName` made from it, or a `HostKeyAlias`. An alias of ssh_config may be
    /// called anything, as only what it stands for is looked up. An address with a zone, and a
    /// name or alias of any script or with a port, resolve as before.
    #[test]
    fn a_host_name_that_covers_other_hosts_is_refused() {
        let cfg = SshConfig::parse(
            "Host lab,*\n HostName %h.example\nHost my,db\n HostName db.example\n\
             Host aliased\n HostKeyAlias *.example\nHost fine\n HostKeyAlias [db.example]:2200\n",
            Path::new("/"),
        );
        let env = local_env();
        let hop = |host: &str| resolve(&cfg, &env, &SshProfile::new("x", host, SshAuth::Agent));
        for (host, says) in [
            ("db,bank.example", "the host name \"db,bank.example\" cannot be used"),
            ("*", "the host name \"*\" cannot be used"),
            ("@revoked", "the host name \"@revoked\" cannot be used"),
            ("db\n*", "the host name \"db\\n*\" cannot be used"),
            ("lab,*", "the host name \"lab,*.example\" cannot be used"),
            ("aliased", "ssh_config's HostKeyAlias \"*.example\" cannot be used"),
        ] {
            let e = hop(host).err().unwrap();
            assert_eq!(e.stage(), crate::Stage::Config, "{host}: {e}");
            assert!(e.to_string().contains(says), "{host}: {e}");
        }
        for host in ["my,db", "fine", "DB.example", "fe80::1%eth0", "10.0.0.5", "b\u{fc}cher.example"] {
            assert!(hop(host).is_ok(), "{host}: {:?}", hop(host).err());
        }
    }

    /// B81: a `RevokedHostKeys` under `Match all` reaches the hop; one under a `Match` the
    /// built-in client cannot judge refuses the connection at the configuration stage. `Match
    /// user` sees the profile's user, and `Match localuser` the local user of the environment.
    #[test]
    fn match_blocks_reach_the_hop_or_refuse_it() {
        let env = local_env();
        let cfg = SshConfig::parse("Match user admin localuser local\n  RevokedHostKeys /r/admin\nMatch all\n  RevokedHostKeys /r/all\n", Path::new("/"));
        let mut p = SshProfile::new("x", "db", SshAuth::Agent);
        assert_eq!(resolve(&cfg, &env, &p).unwrap().revoked_host_keys, Some(PathBuf::from("/r/all")));
        p.user = Some("admin".into());
        assert_eq!(resolve(&cfg, &env, &p).unwrap().revoked_host_keys, Some(PathBuf::from("/r/admin")));
        let cfg = SshConfig::parse("Match exec \"true\"\n  RevokedHostKeys /r\n", Path::new("/"));
        let e = resolve(&cfg, &env, &p).err().unwrap();
        assert!(matches!(e, SshError::Config { .. }), "{e:?}");
        assert!(e.to_string().contains("RevokedHostKeys on line 2"), "{e}");
    }
}

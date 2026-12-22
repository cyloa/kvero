//! Reading `~/.ssh/config`: what a `Host` alias stands for, and which aliases exist for the
//! connection form.
//!
//! Only the options Kvero uses are interpreted (`HostName`, `User`, `Port`, `IdentityFile`,
//! `ProxyJump`, `HostKeyAlias`, `UserKnownHostsFile`, `GlobalKnownHostsFile`,
//! `RevokedHostKeys`, `CASignatureAlgorithms`), with OpenSSH's rule that the first value
//! obtained for an option wins. `ProxyCommand` is read only so the
//! built-in client can refuse a host that needs it (the system ssh can run it). Without a
//! `UserKnownHostsFile`, host keys are checked against the user's known_hosts file of
//! [`crate::SshEnv`]; without a `GlobalKnownHostsFile`, against the machine's files it names
//! (`/etc/ssh/ssh_known_hosts` and `ssh_known_hosts2`, as OpenSSH has them by default).
//! `Include` is followed (glob(3) patterns, `~`, paths relative to the folder of the main file),
//! also inside a `Host` or `Match` block, where what it brings in applies only when the block
//! does. A file that an `Include` names and that is there but cannot be read ends the connection,
//! as it ends `ssh`: what it revokes would be lost ([`SshConfig::unread`]). The files are read as
//! bytes, as `ssh` reads them ([`crate::text`]).
//!
//! What `~`, the `%` tokens of the local side (`%u`, `%d`, `%i`, `%l`, `%L`, `%C`) and `${…}`
//! stand for comes from the [`SshEnv`] the file is read and resolved for, never from this
//! process directly: a test's environment reads nothing of the user's.
//!
//! `Match` blocks are judged as `ssh` judges them, for the criteria this client can know
//! (`all`, `host`, `originalhost`, `user`, `localuser`, and `canonical` and `final` as they are
//! without `CanonicalizeHostname`), with a second reading of the files when a `Match` line has
//! `final` ([`matching`]). A block under a `Match` it cannot judge (`exec`, `tagged`,
//! `localnetwork`, …) is left out, unless it holds a `RevokedHostKeys` or
//! `CASignatureAlgorithms` that no line before has set: leaving one of those out could let in
//! a key it keeps out, so the connection is refused then ([`HostConfig::match_refusal`]).
//!
//! `${NAME}` stands for the environment variable `NAME` ([`SshEnv::vars`]) where OpenSSH
//! expands it, among the options read here: `IdentityFile`, `UserKnownHostsFile`,
//! `RevokedHostKeys` and `Include` (ssh_config(5), "ENVIRONMENT VARIABLES"; the `ssh -G` of
//! OpenSSH 10.6 expands it in `RevokedHostKeys` too, which the manual does not list). A
//! variable that is not set ends the connection, as it ends `ssh` ("invalid environment
//! variable expansion"), except in an `Include`, which `ssh` then leaves out with a message,
//! and goes on.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use kvero_platform::paths;

use crate::SshEnv;
use crate::pattern;
use crate::text;

mod matching;

use matching::{Facts, MatchLine, Verdict};

/// How deep `Include` may nest, as in OpenSSH, so that a file including itself ends.
const MAX_INCLUDE_DEPTH: usize = 16;

/// A parsed ssh_config file with everything it includes.
#[derive(Clone, Debug, Default)]
pub struct SshConfig {
    blocks: Vec<Block>,
    /// The files the blocks come from, for the error texts ([`Block::file`]).
    files: Vec<String>,
    /// The first `Include` that could not be followed, as [`SshConfig::unread`] says it.
    unread: Option<String>,
    /// Whether a `Match` line has `final`: then `ssh` reads the files a second time.
    final_pass: bool,
    /// The local user of the environment the files were read for ([`SshEnv::local_user`]):
    /// whom [`SshConfig::resolve`] and [`SshConfig::resolve_for`] judge `Match` lines for.
    local_user: String,
}

#[derive(Clone, Debug)]
struct Block {
    scope: Scope,
    /// The block an `Include` that brought this one in sat in: an `Include` inside a `Host`
    /// or `Match` block is conditional, so everything it brings in applies only when that
    /// block applies too.
    within: Option<usize>,
    /// Which of [`SshConfig::files`] the block is in.
    file: usize,
    options: Vec<Setting>,
}

/// One option line: its lower-cased keyword, its arguments and its line number.
#[derive(Clone, Debug)]
struct Setting {
    key: String,
    args: Vec<String>,
    line: usize,
}

/// Which hosts the options of a [`Block`] are for.
#[derive(Clone, Debug)]
enum Scope {
    /// Every host: the options before the first `Host` line of a file.
    Every,
    /// The hosts a `Host` line's patterns match.
    Hosts(Vec<String>),
    /// The connections a `Match` line's criteria hold for ([`matching`]).
    Match(MatchLine),
    /// The lines after an `Include`, which still belong to the block it sat in (this index):
    /// they apply when that block does, as its line judged it.
    Resume(usize),
}

/// Whether a block applies to the connection being resolved.
#[derive(Clone, Debug)]
enum Applies {
    Yes,
    No,
    /// Unknown, because of the `Match` block of this index, for the reason given.
    Unknown {
        block: usize,
        why: String,
    },
}

impl Applies {
    /// Whether a block applies whose including block came to `self` and whose own line to
    /// `other`: when both do. One that surely does not decides it, whatever the other.
    fn and(self, other: Applies) -> Applies {
        match (self, other) {
            (Applies::No, _) | (_, Applies::No) => Applies::No,
            (u @ Applies::Unknown { .. }, _) | (_, u @ Applies::Unknown { .. }) => u,
            (Applies::Yes, Applies::Yes) => Applies::Yes,
        }
    }
}

/// Who connects, for `Match user` and `Match localuser`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Who<'a> {
    /// The user the profile names. As a user given to `ssh` on its command line, it rules
    /// over ssh_config's `User`.
    pub user: Option<&'a str>,
    /// The user this program runs as.
    pub local_user: &'a str,
}

/// The options that keep a host key out, which a `Match` this client cannot judge must not
/// leave out unseen: under one, the connection is refused ([`HostConfig::match_refusal`]).
const GUARDS: [(&str, &str); 2] = [("revokedhostkeys", "RevokedHostKeys"), ("casignaturealgorithms", "CASignatureAlgorithms")];

/// What ssh_config says about one host alias. `None` and empty mean the file does not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// The `IdentityFile` values as written, in file order: their `%h`, `%r`, `%p` and the
    /// other tokens are what the connection ends up with, which a profile can still change,
    /// so they are expanded only then ([`HostConfig::identity_paths`]).
    pub identity_files: Vec<String>,
    /// The raw `ProxyJump` value (`[user@]host[:port]`, comma separated), never `none`.
    pub proxy_jump: Option<String>,
    /// The raw `ProxyCommand`, never `none`. As in OpenSSH, whichever of `ProxyJump` and
    /// `ProxyCommand` comes first rules out the other.
    pub proxy_command: Option<String>,
    /// The name the host's keys are stored under in known_hosts instead of the host name.
    pub host_key_alias: Option<String>,
    /// The raw `UserKnownHostsFile` values, tokens unexpanded ([`HostConfig::user_known_hosts_paths`]).
    /// `None` when ssh_config does not say; empty for `none`.
    pub user_known_hosts_files: Option<Vec<String>>,
    /// The raw `GlobalKnownHostsFile` values. `None` when ssh_config does not say; empty for
    /// `none`.
    pub global_known_hosts_files: Option<Vec<String>>,
    /// The raw `RevokedHostKeys` value ([`HostConfig::revoked_host_keys_path`]), never `none`.
    pub revoked_host_keys: Option<String>,
    /// The raw `CASignatureAlgorithms` value ([`HostConfig::ca_signature_algorithms`]).
    pub ca_signature_algorithms: Option<String>,
    /// Why the built-in client cannot connect: a `RevokedHostKeys` or `CASignatureAlgorithms`
    /// sits under a `Match` it cannot judge (`exec`, …), so it cannot know whether a key that
    /// file revokes is to be kept out. Leaving such an option out would let that key in.
    pub match_refusal: Option<String>,
}

/// `value` with each `${NAME}` replaced by the value of the variable of `env`, as `ssh`
/// replaces it, and the text around them passed through `text`. An unset variable, or a `${`
/// without its `}`, is an error that names it. A variable's value is never passed through
/// `text`: `ssh` expands variables and `%` tokens in one pass (`percent_dollar_expand`), so a
/// `%` in a value stays a `%`.
fn expand_vars(env: &SshEnv, value: &str, text: impl Fn(&str) -> String) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("${") {
        out.push_str(&text(&rest[..at]));
        let (name, after) = rest[at + 2..].split_once('}').ok_or_else(|| "a \"${\" has no closing \"}\"".to_owned())?;
        out.push_str(env.var(name).ok_or_else(|| format!("the environment variable {name} is not set"))?);
        rest = after;
    }
    out.push_str(&text(rest));
    Ok(out)
}

/// What the `%` tokens of `IdentityFile` and `UserKnownHostsFile` stand for, once the profile
/// is applied: the connection's, and the environment's for the local side. The fields hold
/// what `ssh` puts in: `%h` and a `HostKeyAlias` in lower case, as `ssh` has them.
#[derive(Clone, Debug)]
pub(crate) struct Tokens<'a> {
    /// `%u` (the local user), `%d` (its home folder, which `~` stands for too), `%i` (its user
    /// id), `%l` (this machine's name, and `%L` and `%C`, which are made from it), and what
    /// `${NAME}` stands for. Of these, a token without a value in it stays as written.
    pub env: &'a SshEnv,
    /// `%h`: the host connected to, after `HostName`.
    pub host: String,
    /// `%n`: the host as the profile names it, before `HostName`.
    pub original_host: String,
    /// `%p`.
    pub port: u16,
    /// `%r`: the remote user.
    pub user: String,
    /// `%k`: `HostKeyAlias`, else the host as the profile names it.
    pub host_key_alias: Option<String>,
    /// `%j`: the host of the jump host the connection goes through last, empty without one.
    /// That is what `ssh` puts in: the host alone, without user and port, and of a chain
    /// (`ProxyJump a,b`) only the last (`b`).
    pub proxy_jump: String,
}

impl Tokens<'_> {
    /// `%C`: the SHA-1 of `%l%h%p%r%j` in lower-case hex, as `ssh` computes it, so that a
    /// file named after it is the one `ssh` uses. `None` without a local host name.
    fn connection_hash(&self) -> Option<String> {
        use sha1::{Digest, Sha1};
        let l = self.env.local_host.as_deref()?;
        let mut h = Sha1::new();
        for part in [l, &self.host, &self.port.to_string(), &self.user, &self.proxy_jump] {
            h.update(part.as_bytes());
        }
        Some(data_encoding::HEXLOWER.encode(&h.finalize()))
    }
}

impl HostConfig {
    /// The identity files for a connection as `tokens` describe it: the `%` tokens OpenSSH
    /// allows in `IdentityFile` expanded, `${…}`, and `~`. The error names the option and
    /// what could not be expanded.
    pub(crate) fn identity_paths(&self, tokens: &Tokens) -> Result<Vec<PathBuf>, String> {
        expanded_paths("IdentityFile", &self.identity_files, tokens.env, Some(tokens))
    }

    /// The `UserKnownHostsFile` files for a connection as `tokens` describe it, `~`, `${…}` and
    /// the `%` tokens expanded as `ssh` does. `None` when ssh_config does not say; empty for
    /// `none`.
    pub(crate) fn user_known_hosts_paths(&self, tokens: &Tokens) -> Result<Option<Vec<PathBuf>>, String> {
        let Some(files) = &self.user_known_hosts_files else {
            return Ok(None);
        };
        expanded_paths("UserKnownHostsFile", files, tokens.env, Some(tokens)).map(Some)
    }

    /// The `GlobalKnownHostsFile` files, `~` expanded to the home folder of `env`. `ssh`
    /// expands no `%` tokens and no variables in them. `None` when ssh_config does not say;
    /// empty for `none`.
    pub(crate) fn global_known_hosts_paths(&self, env: &SshEnv) -> Result<Option<Vec<PathBuf>>, String> {
        let Some(files) = &self.global_known_hosts_files else {
            return Ok(None);
        };
        expanded_paths("GlobalKnownHostsFile", files, env, None).map(Some)
    }

    /// The `RevokedHostKeys` file, `~`, `${…}` and the `%` tokens expanded as `ssh -G` shows
    /// them. `None` when ssh_config names none.
    pub(crate) fn revoked_host_keys_path(&self, tokens: &Tokens) -> Result<Option<PathBuf>, String> {
        let Some(file) = &self.revoked_host_keys else {
            return Ok(None);
        };
        Ok(expanded_paths("RevokedHostKeys", std::slice::from_ref(file), tokens.env, Some(tokens))?.pop())
    }

    /// The signature algorithms a CA may sign host certificates with
    /// ([`ca_signature_algorithms`]).
    pub(crate) fn ca_signature_algorithms(&self) -> Result<Vec<String>, String> {
        ca_signature_algorithms(self.ca_signature_algorithms.as_deref())
    }
}

/// OpenSSH's default `CASignatureAlgorithms`, as the `ssh -G` of OpenSSH 10.6 prints it: no
/// RSA with SHA-1, no DSA.
pub(crate) const DEFAULT_CA_SIGNATURE_ALGORITHMS: [&str; 9] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "webauthn-sk-ecdsa-sha2-nistp256@openssh.com",
    "rsa-sha2-512",
    "rsa-sha2-256",
];

/// Every signature algorithm OpenSSH 10.6 knows for a CA, in the order its `ssh` lists them
/// (`sshkey_alg_list(0, 1, 1, …)` over `keyimpls` in its `sshkey.c`): what a pattern in
/// `CASignatureAlgorithms` is matched against. Certificates are not among them; the defaults
/// are, and beyond them RSA with SHA-1 and the ML-DSA hybrid that ssh knows but does not
/// allow unless asked.
const KNOWN_CA_SIGNATURE_ALGORITHMS: [&str; 11] = [
    "ssh-ed25519",
    "sk-ssh-ed25519@openssh.com",
    "ssh-mldsa44-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "webauthn-sk-ecdsa-sha2-nistp256@openssh.com",
    "ssh-rsa",
    "rsa-sha2-256",
    "rsa-sha2-512",
];

/// The certificate types OpenSSH 10.6 knows. A pattern in `CASignatureAlgorithms` that matches
/// only these is still one `ssh` accepts (it checks patterns against every key type), though
/// it stands for no signature algorithm.
const CERTIFICATE_TYPES: [&str; 11] = [
    "ssh-ed25519-cert-v01@openssh.com",
    "sk-ssh-ed25519-cert-v01@openssh.com",
    "ssh-mldsa44-ed25519-cert",
    "ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ecdsa-sha2-nistp384-cert-v01@openssh.com",
    "ecdsa-sha2-nistp521-cert-v01@openssh.com",
    "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "webauthn-sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ssh-rsa-cert-v01@openssh.com",
    "rsa-sha2-256-cert-v01@openssh.com",
    "rsa-sha2-512-cert-v01@openssh.com",
];

/// `CASignatureAlgorithms` as `ssh` reads it: `None` gives the defaults, a list replaces
/// them, `+list` appends to them, `^list` puts in front of them, and `-list` takes out what
/// its patterns match (`kex_assemble_names` in OpenSSH's `kex-names.c`). Outside `-`, each
/// entry is a name or a pattern (`*`, `?`) and stands for every known algorithm it matches,
/// in [`KNOWN_CA_SIGNATURE_ALGORITHMS`]' order, each kept once.
///
/// What ends `ssh` before it connects is an error here too, so the connection is refused
/// rather than made with a list ssh would never use: outside `-`, a name ssh does not know, a
/// certificate type, or a pattern that matches no key type at all ("Bad key types", from
/// `sshkey_names_valid2` in `readconf.c`); a negated entry (`!name`), which ssh takes only
/// after `-`; a `+` or `^` with nothing after it; and a list that leaves no algorithm at all.
/// After `-` ssh checks nothing, and neither does this: a pattern that matches nothing takes
/// nothing out.
///
/// One difference, on purpose: ssh stops checking at the first empty entry, so it takes
/// `ssh-ed25519,,bogus` and ignores the rest; this checks every entry and refuses `bogus`, as a
/// list with a name in it that means nothing is a mistake to say, not to skip.
pub(crate) fn ca_signature_algorithms(value: Option<&str>) -> Result<Vec<String>, String> {
    let defaults = DEFAULT_CA_SIGNATURE_ALGORITHMS.map(str::to_owned).to_vec();
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(defaults);
    };
    let (op, list) = ["+", "^", "-"].into_iter().find_map(|op| value.strip_prefix(op).map(|l| (op, l))).unwrap_or(("", value));
    let entries: Vec<&str> = list.split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
    // `ssh` finds no key type in an empty list and ends ("Bad key types"); only after `-` is
    // it taken, as taking nothing out.
    if entries.is_empty() && op != "-" {
        return Err(format!("ssh_config's CASignatureAlgorithms \"{value}\" names no signature algorithm"));
    }
    let mut out: Vec<String> = Vec::new();
    if op == "-" {
        // A default goes when the list matches it as a pattern list: a positive entry matches
        // and no negated one does (`match_filter_denylist`).
        out.extend(defaults.into_iter().filter(|d| !pattern::match_list(entries.iter().copied(), d, false)));
    } else {
        for entry in &entries {
            check_ca_signature_entry(entry)?;
        }
        let defaults: Vec<&str> = DEFAULT_CA_SIGNATURE_ALGORITHMS.to_vec();
        let patterns = match op {
            "+" => [defaults, entries].concat(),
            "^" => [entries, defaults].concat(),
            _ => entries,
        };
        for p in patterns {
            for known in KNOWN_CA_SIGNATURE_ALGORITHMS.into_iter().filter(|k| pattern::wildcard(p, k)) {
                if !out.iter().any(|o| o == known) {
                    out.push(known.to_owned());
                }
            }
        }
    }
    if out.is_empty() {
        return Err(format!("ssh_config's CASignatureAlgorithms \"{value}\" leaves no signature algorithm a CA may sign with"));
    }
    Ok(out)
}

/// Whether ssh accepts `entry` in a `CASignatureAlgorithms` list that is not after `-`: the
/// name of a signature algorithm it knows, or a pattern that matches some key type it knows,
/// certificate types included (`sshkey_names_valid2(…, 1, 1)` in OpenSSH's `sshkey.c`). An
/// entry with `!` passes that check but then ends ssh (`kex_assemble_names`), so it is an
/// error too.
fn check_ca_signature_entry(entry: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("ssh_config's CASignatureAlgorithms names \"{entry}\", {why}"));
    if entry.starts_with('!') {
        return bad("a negated entry, which ssh takes only in a list after -");
    }
    if KNOWN_CA_SIGNATURE_ALGORITHMS.contains(&entry) {
        return Ok(());
    }
    if CERTIFICATE_TYPES.contains(&entry) {
        return bad("a certificate type, not a signature algorithm");
    }
    if pattern::has_wildcard(entry) && KNOWN_CA_SIGNATURE_ALGORITHMS.iter().chain(&CERTIFICATE_TYPES).any(|k| pattern::wildcard(entry, k)) {
        return Ok(());
    }
    bad("which is no signature algorithm ssh knows")
}

/// The values of the option `option` as paths, each once in their order: `~` expanded to the
/// home folder of `env`, and `${…}` and the `%` tokens when `tokens` are given. A path that is
/// not UTF-8 names another file than it did ([`text::read`]). For a file of host keys that is an
/// error, since a file that is not there reads as one that revokes nothing; a key file that is
/// not there is passed over anyway.
fn expanded_paths(option: &str, files: &[String], env: &SshEnv, tokens: Option<&Tokens>) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    for f in files {
        if option != "IdentityFile" && f.contains(text::UNREADABLE) {
            return Err(format!("ssh_config's {option} {f}: the path is not in UTF-8, so the file it names cannot be found"));
        }
        let expanded = match tokens {
            Some(t) => expand_vars(env, f, |s| expand_tokens(s, t)).map_err(|why| format!("ssh_config's {option} {f}: {why}"))?,
            None => f.clone(),
        };
        let p = paths::expand_tilde_with(&expanded, &env.home);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

/// `value` with the tokens of ssh_config(5) that `IdentityFile` and `UserKnownHostsFile` take
/// replaced. A token without a value here (`%i` without user ids, `%l`, `%L` and `%C` without
/// a host name) and unknown ones are kept as written.
fn expand_tokens(value: &str, t: &Tokens) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let Some(k) = chars.next() else {
            out.push('%');
            break;
        };
        let local = t.env.local_host.as_deref();
        match k {
            '%' => out.push('%'),
            'h' => out.push_str(&t.host),
            'n' => out.push_str(&t.original_host),
            'p' => out.push_str(&t.port.to_string()),
            'r' => out.push_str(&t.user),
            'u' => out.push_str(&t.env.local_user),
            'd' => out.push_str(&t.env.home.to_string_lossy()),
            'i' if t.env.uid.is_some() => out.push_str(&t.env.uid.unwrap_or_default().to_string()),
            'l' if local.is_some() => out.push_str(local.unwrap_or_default()),
            // The name up to its first dot, as `ssh` cuts it.
            'L' if local.is_some() => {
                out.push_str(local.unwrap_or_default().split('.').next().unwrap_or_default());
            }
            'C' if local.is_some() => out.push_str(&t.connection_hash().unwrap_or_default()),
            'k' => out.push_str(t.host_key_alias.as_deref().unwrap_or(&t.original_host)),
            'j' => out.push_str(&t.proxy_jump),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

impl SshConfig {
    /// Reads `path` and its includes as `env` sees them: `~` in `Include` is its home folder,
    /// `${…}` its variables, and [`SshConfig::resolve`] judges `Match` for its local user. A
    /// missing file is an empty configuration, and a missing include is left out, as OpenSSH
    /// does; one that is there and cannot be read is noted ([`SshConfig::unread`]).
    pub fn load(path: &Path, env: &SshEnv) -> io::Result<Self> {
        let text = match text::read(path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let base = path.parent().unwrap_or(Path::new("."));
        Ok(Self::parse_file(&text, base, env, &path.display().to_string()))
    }

    /// Parses config text that is no file of the user's (a test's, say) as
    /// [`SshEnv::isolated`]`(base)` sees it: relative `Include` paths, and `~`, are `base`, no
    /// variable is set, and the local user is no one's.
    pub fn parse(text: &str, base: &Path) -> Self {
        Self::parse_file(text, base, &SshEnv::isolated(base), "ssh_config")
    }

    /// Parses `text`, which the error texts call `name`, for `env`.
    fn parse_file(text: &str, base: &Path, env: &SshEnv, name: &str) -> Self {
        let mut cfg = SshConfig {
            blocks: vec![Block { scope: Scope::Every, within: None, file: 0, options: Vec::new() }],
            files: vec![name.to_owned()],
            unread: None,
            final_pass: false,
            local_user: env.local_user.clone(),
        };
        cfg.parse_into(text, base, env, 0, None, 0);
        cfg
    }

    /// Adds the blocks of `text`, the file numbered `file`, which an `Include` in the block
    /// `within` brought in (`None` for the main file).
    fn parse_into(&mut self, text: &str, base: &Path, env: &SshEnv, depth: usize, within: Option<usize>, file: usize) {
        for (n, line) in text.lines().enumerate() {
            let Some((key, args)) = split_line(line) else {
                continue;
            };
            let block = |scope| Block { scope, within, file, options: Vec::new() };
            match key.as_str() {
                "host" => self.blocks.push(block(Scope::Hosts(args))),
                "match" => {
                    let m = MatchLine::new(line, args, n + 1);
                    // `ssh` notes a `final` on every Match line it reads, judged or not.
                    self.final_pass |= m.wants_final_pass();
                    self.blocks.push(block(Scope::Match(m)));
                }
                "include" => {
                    if depth >= MAX_INCLUDE_DEPTH {
                        continue;
                    }
                    // What the included files bring in applies only when the block the
                    // include sits in does; the lines after it belong to that block again,
                    // whatever `Host` and `Match` lines the files had.
                    let Some(cur) = self.blocks.len().checked_sub(1) else {
                        continue;
                    };
                    let resume = match self.blocks[cur].scope {
                        Scope::Resume(j) => j,
                        _ => cur,
                    };
                    for arg in &args {
                        // An argument whose variable is not set is left out, as `ssh` leaves
                        // it out ("Unable to expand user config file").
                        let arg = match expand_vars(env, arg, str::to_owned) {
                            Ok(a) => a,
                            Err(why) => {
                                log::warn!("ssh_config's Include {arg} is left out: {why}");
                                continue;
                            }
                        };
                        let paths = match expand_include(&arg, base, &env.home) {
                            Ok(paths) => paths,
                            Err((path, e)) => {
                                self.note_unread(file, n + 1, &path, &e);
                                continue;
                            }
                        };
                        for path in paths {
                            let t = match text::read(&path) {
                                Ok(t) => t,
                                Err(e) if not_there(&e) => continue,
                                Err(e) => {
                                    self.note_unread(file, n + 1, &path, &e);
                                    continue;
                                }
                            };
                            let inner = self.files.len();
                            self.files.push(path.display().to_string());
                            // The included file starts inside the including block.
                            self.blocks.push(Block { scope: Scope::Every, within: Some(cur), file: inner, options: Vec::new() });
                            self.parse_into(&t, base, env, depth + 1, Some(cur), inner);
                        }
                    }
                    self.blocks.push(block(Scope::Resume(resume)));
                }
                _ => {
                    if let Some(b) = self.blocks.last_mut() {
                        b.options.push(Setting { key, args, line: n + 1 });
                    }
                }
            }
        }
    }

    /// Notes that the `Include` on `line` of the file numbered `file` names `path`, which is
    /// there but cannot be read, for `why`. The first one is kept.
    fn note_unread(&mut self, file: usize, line: usize, path: &Path, why: &io::Error) {
        let from = &self.files[file];
        self.unread.get_or_insert_with(|| {
            format!(
                "ssh_config's Include on line {line} of {from} names {}, which cannot be read ({why}), so a key revoked there \
                 would be missed; make it readable, or take it out of the Include",
                path.display()
            )
        });
    }

    /// Why no connection may be made with this configuration: an `Include` names a file or folder
    /// that is there and cannot be read, whichever host it is for. `ssh` ends on such a file too
    /// ("Can't open user config file"); a folder it cannot look into it passes over without a
    /// word, but a `RevokedHostKeys` in there would then be lost without a word as well.
    pub(crate) fn unread(&self) -> Option<&str> {
        self.unread.as_deref()
    }

    /// The settings that apply to `alias`, as `ssh alias` would see them, for the local user of
    /// the environment the files were read for and no user named by a profile.
    pub fn resolve(&self, alias: &str) -> HostConfig {
        self.resolve_for(alias, None)
    }

    /// The settings that apply to `alias` for a profile that names `user` (as `ssh user@alias`
    /// would see them): what connecting it reads, `Match user` included.
    pub fn resolve_for(&self, alias: &str, user: Option<&str>) -> HostConfig {
        self.resolve_as(alias, Who { user, local_user: &self.local_user })
    }

    /// The settings that apply to `alias` when `who` connects. As `ssh` does, the files are
    /// read once, and a second time when a `Match` line asks for it with `final`: then
    /// `canonical` and `final` hold, `Host` lines and `Match host` see the final host name in
    /// lower case, and what the first reading set stays.
    pub(crate) fn resolve_as(&self, alias: &str, who: Who) -> HostConfig {
        let mut r = Resolving { alias, who, out: HostConfig::default(), seen: HashSet::new() };
        self.read(&mut r, alias, false);
        if self.final_pass {
            let host = r.out.host_name.clone().unwrap_or_else(|| alias.to_owned());
            let host = if host.parse::<std::net::IpAddr>().is_ok() { host } else { host.to_ascii_lowercase() };
            // `ssh` sets the host name before its second reading, so a `HostName` met only
            // then comes too late.
            r.seen.insert("hostname");
            self.read(&mut r, &host, true);
        }
        r.out
    }

    /// One reading of the blocks in file order. `host` is what `Host` lines match: the alias
    /// in the first reading, the final host name in the second.
    fn read<'a>(&'a self, r: &mut Resolving<'a>, host: &str, final_pass: bool) {
        let mut verdicts: Vec<Applies> = Vec::with_capacity(self.blocks.len());
        for (i, b) in self.blocks.iter().enumerate() {
            let own = match &b.scope {
                Scope::Every => Applies::Yes,
                Scope::Hosts(patterns) => {
                    if matches(patterns, host) {
                        Applies::Yes
                    } else {
                        Applies::No
                    }
                }
                Scope::Match(m) => {
                    let facts = Facts {
                        host: if final_pass { host } else { r.out.host_name.as_deref().unwrap_or(r.alias) },
                        original_host: r.alias,
                        user: r.who.user.or(r.out.user.as_deref()).unwrap_or(r.who.local_user),
                        local_user: r.who.local_user,
                        final_pass,
                    };
                    match m.judge(&facts) {
                        Verdict::Applies => Applies::Yes,
                        Verdict::DoesNot => Applies::No,
                        Verdict::Unknown(why) => Applies::Unknown { block: i, why },
                    }
                }
                // Already judged, together with the blocks it is inside.
                Scope::Resume(j) => verdicts[*j].clone(),
            };
            let verdict = match (&b.scope, b.within) {
                (Scope::Resume(_), _) | (_, None) => own,
                (_, Some(k)) => verdicts[k].clone().and(own),
            };
            match &verdict {
                Applies::Yes => b.options.iter().for_each(|s| r.apply(s)),
                Applies::No => {}
                Applies::Unknown { block, why } => {
                    if r.out.match_refusal.is_none() {
                        r.out.match_refusal = self.refusal(b, *block, why, &r.seen);
                    }
                }
            }
            verdicts.push(verdict);
        }
    }

    /// Why a block under the `Match` block `matched`, which this client cannot judge for
    /// `why`, refuses the connection: it holds a [`GUARDS`] option that no line before has
    /// set. Other options there are left out, as before this client judged `Match` at all.
    fn refusal(&self, b: &Block, matched: usize, why: &str, seen: &HashSet<&str>) -> Option<String> {
        let s = b.options.iter().find(|s| GUARDS.iter().any(|(k, _)| *k == s.key) && !seen.contains(s.key.as_str()))?;
        let name = GUARDS.iter().find(|(k, _)| *k == s.key).map_or("", |(_, n)| n);
        let m = &self.blocks[matched];
        let Scope::Match(line) = &m.scope else {
            return None;
        };
        Some(format!(
            "ssh_config's {name} on line {} of {} is under \"{}\" on line {} of {}, which the built-in SSH client \
             cannot judge ({why}), so it cannot tell whether that {name} holds for this host; set via = \"system\" \
             on the SSH profile, or move the {name} out of that Match block",
            s.line, self.files[b.file], line.text, line.line, self.files[m.file],
        ))
    }

    /// The host aliases a user can pick: every `Host` name without wildcards or negation, in
    /// file order, each once.
    pub fn aliases(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for b in &self.blocks {
            let Scope::Hosts(patterns) = &b.scope else {
                continue;
            };
            for p in patterns {
                if self.reachable(b, p) && !pattern::has_wildcard(p) && !out.iter().any(|o| o == p) {
                    out.push(p.clone());
                }
            }
        }
        out
    }

    /// Whether the `Host` lines that `b` was included under let `name` reach it. A `Match`
    /// it was included under is taken to: whether it holds depends on the connection.
    fn reachable(&self, b: &Block, name: &str) -> bool {
        let mut at = b.within;
        while let Some(k) = at {
            let outer = &self.blocks[k];
            let scope = match &outer.scope {
                Scope::Resume(j) => &self.blocks[*j].scope,
                s => s,
            };
            if let Scope::Hosts(patterns) = scope
                && !matches(patterns, name)
            {
                return false;
            }
            at = outer.within;
        }
        true
    }
}

/// What one resolution has found so far.
struct Resolving<'a> {
    alias: &'a str,
    who: Who<'a>,
    out: HostConfig,
    /// The settings a value was found for already: the first one wins, as in OpenSSH.
    seen: HashSet<&'a str>,
}

impl<'a> Resolving<'a> {
    /// Takes the option line `s` of a block that applies, unless an earlier line set it.
    fn apply(&mut self, s: &'a Setting) {
        let (key, args, out) = (&s.key, &s.args, &mut self.out);
        let Some(first) = args.first() else { return };
        // IdentityFile adds up instead. ProxyJump and ProxyCommand are one setting:
        // whichever comes first rules out the other.
        let setting = if key == "proxycommand" { "proxyjump" } else { key.as_str() };
        if key != "identityfile" && !self.seen.insert(setting) {
            return;
        }
        match key.as_str() {
            "hostname" => out.host_name = Some(percent(first, self.alias)),
            "user" => out.user = Some(first.clone()),
            "port" => out.port = first.parse().ok(),
            "proxyjump" => {
                if !first.eq_ignore_ascii_case("none") {
                    out.proxy_jump = Some(first.clone());
                }
            }
            "proxycommand" => {
                if !first.eq_ignore_ascii_case("none") {
                    out.proxy_command = Some(args.join(" "));
                }
            }
            "hostkeyalias" => out.host_key_alias = Some(first.clone()),
            // Several files on one line; `none` stands alone and means no file.
            "userknownhostsfile" => out.user_known_hosts_files = Some(known_hosts_files(args)),
            "globalknownhostsfile" => out.global_known_hosts_files = Some(known_hosts_files(args)),
            // `none` is the default, and holds for the host all the same: a later file does
            // not count for it then.
            "revokedhostkeys" => out.revoked_host_keys = (!first.eq_ignore_ascii_case("none")).then(|| first.clone()),
            "casignaturealgorithms" => out.ca_signature_algorithms = Some(first.clone()),
            "identityfile" if !first.eq_ignore_ascii_case("none") && !out.identity_files.contains(first) => out.identity_files.push(first.clone()),
            _ => {}
        }
    }
}

/// `Host` patterns match the alias exactly, case included, as in `ssh`.
fn matches(patterns: &[String], alias: &str) -> bool {
    pattern::match_list(patterns.iter().map(String::as_str), alias, false)
}

/// The files of a `UserKnownHostsFile` or `GlobalKnownHostsFile` line: none for `none`.
fn known_hosts_files(args: &[String]) -> Vec<String> {
    match args {
        [only] if only.eq_ignore_ascii_case("none") => Vec::new(),
        files => files.to_vec(),
    }
}

/// `%h` (`host`, the alias) and `%%`, the tokens HostName accepts.
fn percent(value: &str, host: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(host),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Splits a config line into its lower-cased keyword and arguments. `Key value`, `Key=value`
/// and `"quoted args"` are all accepted; comments and blank lines give `None`.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let key = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        rest = r.trim_start();
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let (mut quoted, mut in_arg) = (false, false);
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                in_arg = true;
            }
            c if c.is_whitespace() && !quoted => {
                if in_arg {
                    args.push(std::mem::take(&mut cur));
                    in_arg = false;
                }
            }
            '#' if !quoted && !in_arg => break,
            c => {
                cur.push(c);
                in_arg = true;
            }
        }
    }
    if in_arg {
        args.push(cur);
    }
    Some((key, args))
}

/// Whether reading a file failed because there is none.
fn not_there(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// The files an `Include` argument names: `~` expanded to `home`, relative to `base`, each
/// path component with wildcards or sets matched against the folder contents as glob(3)
/// matches it ([`pattern::glob`]: dot files only for a component that starts with `.`), in
/// sorted order.
///
/// A file that cannot be looked at is among them, so that reading it says why. A folder that
/// cannot be searched for the names of a wildcard is the error, with why. Past a folder that a
/// wildcard found, neither is: nothing says there is anything in it for ssh, and an `Include` of
/// `~/src/*/ssh` must not fail for one folder there of another user's, as it does not fail `ssh`.
fn expand_include(arg: &str, base: &Path, home: &Path) -> Result<Vec<PathBuf>, (PathBuf, io::Error)> {
    let p = paths::expand_tilde_with(arg, home);
    let p = if p.is_absolute() { p } else { base.join(p) };
    if arg.contains(text::UNREADABLE) {
        return Err((p, io::Error::new(io::ErrorKind::InvalidData, "its name is not in UTF-8")));
    }
    let mut found = vec![PathBuf::new()];
    // Whether a wildcard found the folder looked into.
    let mut guessed = false;
    let mut comps = p.components().peekable();
    while let Some(comp) = comps.next() {
        let name = comp.as_os_str().to_string_lossy();
        // Only a name is a pattern: a drive and the root are where the path starts, and
        // Windows writes its root `\`, which a pattern would read as an escape.
        let wild = matches!(comp, Component::Normal(_)) && pattern::has_glob_magic(&name);
        let mut next = Vec::new();
        for dir in &found {
            if wild {
                let rd = match fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir }) {
                    Ok(rd) => rd,
                    Err(e) if guessed || not_there(&e) => continue,
                    Err(e) => return Err((dir.clone(), e)),
                };
                // Each name as the system has it: one that is not UTF-8 is matched as it reads,
                // and opened as it is.
                let mut names: Vec<OsString> =
                    rd.filter_map(|e| e.ok()).map(|e| e.file_name()).filter(|n| pattern::glob(&name, &n.to_string_lossy())).collect();
                names.sort();
                next.extend(names.into_iter().map(|n| dir.join(n)));
            } else {
                next.push(dir.join(comp.as_os_str()));
            }
        }
        found = next;
        guessed |= wild && comps.peek().is_some();
    }
    found.retain(|f| match fs::metadata(f) {
        Ok(m) => m.is_file(),
        Err(e) => !guessed && !not_there(&e),
    });
    Ok(found)
}

#[cfg(test)]
mod tests;

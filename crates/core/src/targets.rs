//! For which server each kept credential was given. `connections.toml` is read again when it
//! changes, and it may live in a synced folder: a password kept for a connection must not go to
//! whatever host the file names today. So the state folder has a record of the target each one
//! was given for, and a login uses a kept credential only where its target still fits
//! ([`Target::fits`]). What does not fit is asked for again, and the question says where the
//! credential was given for and where it would go now ([`Place::moved_text`]).
//!
//! The record holds the database and SSH passwords of the keyring, by the same names, and two
//! logins that need no secret of Kvero's: a Windows login, which signs the user in to whatever
//! server is named, and an Entra ID sign-in at a host that is not Azure SQL's
//! ([`Target::is_azure_sql`]), whose token opens every database of the account. The passphrase of a key
//! file is not in it: it opens the file here and never leaves this machine.
//!
//! One line of JSON per credential; a target has no secret in it, only what the connection file
//! says. The file is private all the same, and written as the record of the trusted scripts is:
//! replaced whole, under a lock in this process and one across processes, since `--exec` is
//! another process. Where no file is there yet, the targets configured at that start are taken
//! as the recorded ones, once ([`Record::seed`]), so that nobody is asked about passwords kept
//! before there was a record. After that, a credential without a line fits nothing.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use kvero_platform::paths;
use serde_json::{Map, Value, json};

use crate::config::azure::sql_domain;
use crate::config::{Cloud, Connection, DbAuth, Port, SshProfile, TlsMode, jump_chain};
use crate::driver::Engine;
use crate::query::visible;
use crate::secrets::SecretKey;

/// How many credentials the record keeps; the oldest go first. Far more than anyone has, so it
/// only keeps the file from growing without end.
const KEEP: usize = 20_000;

/// A record bigger than this is not read: it is not one this module wrote.
const MAX_BYTES: u64 = 16 << 20;

/// Held by a write of this process, from reading the record to renaming the new one over it.
static WRITING: Mutex<()> = Mutex::new(());

/// One SSH host on the way to a target, as its profile names it (before `~/.ssh/config`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshHop {
    pub host: String,
    pub port: Option<u16>,
    pub user: Option<String>,
}

impl SshHop {
    fn of(p: &SshProfile) -> SshHop {
        SshHop { host: host(&p.host), port: p.port, user: text(p.user.as_deref()) }
    }
}

impl fmt::Display for SshHop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_address(f, self.user.as_deref(), &self.host, self.port, None)
    }
}

/// Where a login goes, and as whom: a connection's database server, or an SSH profile's host.
/// Only what decides who gets the credential: neither a name nor the database, and nothing of
/// the credential itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// `None` for an SSH login.
    pub engine: Option<Engine>,
    pub host: String,
    pub port: Option<u16>,
    /// The SQL Server instance whose port the server is asked for, where the profile names none.
    pub instance: Option<String>,
    pub user: Option<String>,
    /// The TLS mode in effect; `None` for an SSH login.
    pub tls: Option<TlsMode>,
    /// The CA certificates a checked server certificate is checked against, when not this
    /// computer's.
    pub ca: Option<String>,
    /// The SSH hosts on the way, the last one first, as [`jump_chain`] gives them.
    pub ssh: Vec<SshHop>,
}

impl Target {
    /// Where the login of `conn` goes, through the SSH hosts of `profiles` it names.
    pub fn of(conn: &Connection, profiles: &[SshProfile]) -> Target {
        let port = conn.effective_port();
        Target {
            engine: Some(conn.engine),
            host: host(conn.host.as_deref().unwrap_or_default()),
            port: port.and_then(Port::known),
            instance: match port {
                Some(Port::FromBrowser(i)) => Some(i.to_ascii_lowercase()),
                _ => None,
            },
            user: text(conn.user.as_deref()),
            tls: Some(conn.tls()),
            ca: text(conn.tls_ca.as_deref()),
            ssh: conn.ssh.as_deref().map(|name| hops(profiles, name)).unwrap_or_default(),
        }
    }

    /// Where the SSH login of the profile named `name` goes, through its own jump hosts.
    pub fn ssh(profiles: &[SshProfile], name: &str) -> Target {
        let mut hops = hops(profiles, name).into_iter();
        let SshHop { host, port, user } = hops.next().unwrap_or_default();
        Target { host, port, user, ssh: hops.collect(), ..Target::default() }
    }

    /// Where the Entra ID token of `conn` goes: a server that proves its name with a certificate,
    /// so nothing on the way counts.
    pub fn entra(conn: &Connection) -> Target {
        let host = host(conn.host.as_deref().unwrap_or_default());
        Target { host, tls: Some(TlsMode::Verify), ca: text(conn.tls_ca.as_deref()), ..Target::default() }
    }

    /// Whether a token sent here ([`Target::entra`]) reaches one of Azure SQL's own servers: a
    /// host under one of its domains, whole labels compared, whose certificate this computer's
    /// CAs check. The token opens every database the account may open, so it goes to other hosts
    /// only with the user's word. A profile that names CA certificates of its own is not sure to
    /// reach Azure, as whoever wrote the file could have made them.
    pub fn is_azure_sql(&self) -> bool {
        const GOVERNMENT: &str = "database.usgovcloudapi.net";
        let under =
            |domain: &str| self.host.strip_suffix(domain).and_then(|h| h.strip_suffix('.')).is_some_and(|h| h.split('.').all(|label| !label.is_empty()));
        self.ca.is_none() && [sql_domain(Cloud::Global), sql_domain(Cloud::China), GOVERNMENT].into_iter().any(under)
    }

    /// Whether what was given for this target may go to `now`: the same server, user and way
    /// there, over TLS at least as strict as it was given for. A checked certificate counts only
    /// against the CA it was given for.
    pub fn fits(&self, now: &Target) -> bool {
        let ca = |t: &Target| if self.tls == Some(TlsMode::Verify) { t.ca.clone() } else { None };
        let same = |t: &Target| Target { tls: None, ca: ca(t), ..t.clone() };
        strictness(now.tls) >= strictness(self.tls) && same(self) == same(now)
    }

    /// `host:port`, or `host\instance`, as a question names the server. It comes from the
    /// connection file, so a character that would hide or turn the text around is spelled out.
    pub fn address(&self) -> String {
        struct Address<'a>(&'a Target);
        impl fmt::Display for Address<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write_address(f, None, &self.0.host, self.0.port, self.0.instance.as_deref())
            }
        }
        visible(&Address(self).to_string()).into_owned()
    }

    /// The target in words, for a sentence that sets it against `other`: the login and the
    /// server always, and what else differs between the two.
    fn against(&self, other: &Target) -> String {
        let mut s = String::new();
        if self.engine != other.engine
            && let Some(e) = self.engine
        {
            s.push_str(&format!("{} at ", e.label()));
        }
        if let Some(u) = &self.user {
            s.push_str(&format!("{u}@"));
        }
        s.push_str(&self.address());
        if self.ssh != other.ssh {
            let hops: Vec<String> = self.ssh.iter().map(SshHop::to_string).collect();
            s.push_str(&if hops.is_empty() { " without an SSH host".to_string() } else { format!(" through {}", hops.join(" and ")) });
        }
        if self.tls != other.tls
            && let Some(t) = self.tls
        {
            s.push_str(&format!(" with TLS mode {}", t.key()));
        }
        if self.ca != other.ca {
            s.push_str(&match &self.ca {
                Some(ca) => format!(" with the CA certificates of {ca}"),
                None => " with this computer's CA certificates".to_string(),
            });
        }
        visible(&s).into_owned()
    }

    fn to_json(&self) -> Value {
        let hops: Vec<Value> = self.ssh.iter().map(|h| object([("host", json!(h.host)), ("port", json!(h.port)), ("user", json!(h.user))])).collect();
        object([
            ("engine", json!(self.engine.map(Engine::key))),
            ("host", json!(self.host)),
            ("port", json!(self.port)),
            ("instance", json!(self.instance)),
            ("user", json!(self.user)),
            ("tls", json!(self.tls.map(TlsMode::key))),
            ("ca", json!(self.ca)),
            ("ssh", if hops.is_empty() { Value::Null } else { Value::Array(hops) }),
        ])
    }

    /// The target [`Target::to_json`] wrote; `None` for anything else, as a field read wrongly
    /// could make a credential fit where it does not.
    fn from_json(v: &Value) -> Option<Target> {
        let known = |k: &str| matches!(k, "engine" | "host" | "port" | "instance" | "user" | "tls" | "ca" | "ssh");
        let fields = v.as_object().filter(|o| o.keys().all(|k| known(k)))?;
        let hop = |v: &Value| Some(SshHop { host: string(v, "host")??, port: port(v)?, user: string(v, "user")? });
        Some(Target {
            engine: match string(v, "engine")? {
                Some(e) => Some(Engine::parse(&e)?),
                None => None,
            },
            host: string(v, "host")??,
            port: port(v)?,
            instance: string(v, "instance")?,
            user: string(v, "user")?,
            tls: match string(v, "tls")? {
                Some(t) => Some(TlsMode::parse(&t)?),
                None => None,
            },
            ca: string(v, "ca")?,
            ssh: match fields.get("ssh") {
                Some(hops) => hops.as_array()?.iter().map(hop).collect::<Option<_>>()?,
                None => Vec::new(),
            },
        })
    }
}

/// `user@host:port`, with an IPv6 address in brackets.
fn write_address(f: &mut fmt::Formatter<'_>, user: Option<&str>, host: &str, port: Option<u16>, instance: Option<&str>) -> fmt::Result {
    if let Some(u) = user {
        write!(f, "{u}@")?;
    }
    if host.contains(':') {
        write!(f, "[{host}]")?
    } else {
        f.write_str(host)?
    }
    if let Some(i) = instance {
        write!(f, "\\{i}")?;
    }
    if let Some(p) = port {
        write!(f, ":{p}")?;
    }
    Ok(())
}

/// A host name as two profiles that name the same one have it alike.
fn host(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn text(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The SSH hosts of the profile named `name`. A chain that cannot be followed, which no connect
/// goes through either, is the name alone: it is no way without an SSH host.
fn hops(profiles: &[SshProfile], name: &str) -> Vec<SshHop> {
    match jump_chain(profiles, name) {
        Ok(chain) => chain.into_iter().map(SshHop::of).collect(),
        Err(_) => vec![SshHop { host: name.to_string(), ..SshHop::default() }],
    }
}

fn strictness(tls: Option<TlsMode>) -> u8 {
    match tls {
        None | Some(TlsMode::Off) => 0,
        Some(TlsMode::Prefer) => 1,
        Some(TlsMode::Require) => 2,
        Some(TlsMode::Verify) => 3,
    }
}

/// A JSON object of the fields that say something.
fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.to_string(), v)).collect::<Map<_, _>>())
}

/// Field `key` of `v`: `Some(None)` when it is not there, `None` when it is not text.
fn string(v: &Value, key: &str) -> Option<Option<String>> {
    match v.get(key) {
        None => Some(None),
        Some(s) => s.as_str().map(|s| Some(s.to_string())),
    }
}

/// Field `port` of `v`, as [`string`].
fn port(v: &Value) -> Option<Option<u16>> {
    match v.get("port") {
        None => Some(None),
        Some(p) => p.as_u64().and_then(|p| u16::try_from(p).ok()).map(Some),
    }
}

/// That a kept credential is not used where the login goes now: it was given for `from`, or
/// nobody knows for which target (`None`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub from: Option<Target>,
}

/// Where the login of a question goes, and that a kept credential was not sent there, when it
/// was given for somewhere else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub target: Target,
    pub moved: Option<Moved>,
}

impl Place {
    /// Why `what` ("saved password") is not used, for a question to say above its field: the
    /// target it was given for and the one the login goes to now.
    pub fn moved_text(&self, what: &str) -> Option<String> {
        Some(match &self.moved.as_ref()?.from {
            Some(from) => {
                format!(
                    "The {what} was given for {}, and the login now goes to {}. It was not sent there.",
                    from.against(&self.target),
                    self.target.against(from)
                )
            }
            None => format!("Kvero has no record of the server the {what} was given for. It was not sent to {}.", self.target.address()),
        })
    }

    /// The place as text, for a layer that hands it back as it got it (the SSH layer's
    /// `SshProfile::note`).
    pub fn to_note(&self) -> String {
        let moved = self.moved.as_ref().map(|m| m.from.as_ref().map_or(json!({}), Target::to_json));
        object([("to", self.target.to_json()), ("moved", json!(moved))]).to_string()
    }

    /// The place [`Place::to_note`] wrote.
    pub fn from_note(note: &str) -> Option<Place> {
        let v: Value = serde_json::from_str(note).ok()?;
        let moved = v.get("moved").map(|from| Moved { from: Target::from_json(from) });
        Some(Place { target: Target::from_json(v.get("to")?)?, moved })
    }
}

/// What the record has a target for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Credential {
    /// A password of the keyring.
    Secret(SecretKey),
    /// The Windows login of a connection, by its id.
    Windows(String),
    /// The Entra ID sign-in of a connection, by its id.
    Entra(String),
}

impl Credential {
    fn kind(&self) -> &'static str {
        match self {
            Credential::Secret(key) => key.kind.key(),
            Credential::Windows(_) => "windows-login",
            Credential::Entra(_) => "entra-login",
        }
    }

    /// Whose it is, as [`SecretKey::owner`]: a connection's id, or `ssh/<profile name>`.
    fn owner(&self) -> &str {
        match self {
            Credential::Secret(key) => &key.owner,
            Credential::Windows(id) | Credential::Entra(id) => id,
        }
    }
}

/// A change of a target that the user made in one of Kvero's own forms: what was given for
/// `from` holds for `to` from now on. What the record has for another target than `from` stays
/// as it is: the file had changed before the form did, and the user has not been asked yet.
/// `from` is `None` for a login that is new with the form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Follow {
    pub credential: Credential,
    pub from: Option<Target>,
    pub to: Target,
}

/// The connections and SSH profiles of `connections.toml`.
pub type Profiles<'a> = (&'a [Connection], &'a [SshProfile]);

/// What follows an edit in one of Kvero's own forms that made `new` of `old`: the kept
/// passwords of the connections and SSH profiles that go elsewhere since, also of those the form
/// did not show but whose way leads through the SSH host it changed, and a Windows login. An SSH
/// profile's new name comes with `renamed`, from and to. An Entra ID sign-in does not follow:
/// each host that is not Azure SQL's is asked about.
pub fn followed(old: Profiles<'_>, new: Profiles<'_>, renamed: Option<(&str, &str)>) -> Vec<Follow> {
    let connections = new.0.iter().filter_map(|c| {
        let before = old.0.iter().find(|b| b.id == c.id);
        let credential = match c.auth() {
            DbAuth::Windows => Credential::Windows(c.id.clone()),
            DbAuth::Sql => Credential::Secret(SecretKey::database(&c.id)),
            DbAuth::EntraCli | DbAuth::EntraToken => return None,
        };
        let from = before.filter(|b| c.uses_password() || b.auth() == c.auth()).map(|b| Target::of(b, old.1));
        // A password is recorded as it is typed; only a Windows login is new without one.
        (from.is_some() || !c.uses_password()).then(|| Follow { credential, from, to: Target::of(c, new.1) })
    });
    let ssh = new.1.iter().filter_map(|p| {
        let before = renamed.filter(|(_, to)| *to == p.name).map_or(p.name.as_str(), |(from, _)| from);
        old.1.iter().any(|b| b.name == before).then(|| Follow {
            credential: Credential::Secret(SecretKey::ssh_password(&p.name)),
            from: Some(Target::ssh(old.1, before)),
            to: Target::ssh(new.1, &p.name),
        })
    });
    connections.chain(ssh).filter(|f| f.from.as_ref() != Some(&f.to)).collect()
}

/// A line of the record.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    kind: String,
    owner: String,
    target: Target,
}

impl Entry {
    fn new(credential: &Credential, target: Target) -> Entry {
        Entry { kind: credential.kind().to_string(), owner: credential.owner().to_string(), target }
    }

    fn is(&self, credential: &Credential) -> bool {
        self.kind == credential.kind() && self.owner == credential.owner()
    }

    fn parse(line: &str) -> Option<Entry> {
        let v: Value = serde_json::from_str(line).ok()?;
        Some(Entry { kind: string(&v, "login")??, owner: string(&v, "of")??, target: Target::from_json(v.get("for")?)? })
    }

    fn line(&self) -> String {
        format!("{}\n", json!({ "login": self.kind, "of": self.owner, "for": self.target.to_json() }))
    }
}

/// The record: a file in the state folder, or for this run of Kvero only where there is none.
#[derive(Default)]
pub struct Record {
    path: Option<PathBuf>,
    /// The entries while they are in no file: there is no path, or it could not be written. They
    /// hold until the app quits.
    unsaved: Mutex<Option<Vec<Entry>>>,
}

impl Record {
    pub fn at(path: Option<PathBuf>) -> Record {
        Record { path, unsaved: Mutex::default() }
    }

    fn unsaved(&self) -> MutexGuard<'_, Option<Vec<Entry>>> {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entries; none from a file that is missing, too big or cannot be read. A line that
    /// makes no sense is left out, and dropped at the next write.
    fn load(&self) -> Vec<Entry> {
        if let Some(entries) = &*self.unsaved() {
            return entries.clone();
        }
        let Some(path) = &self.path else { return Vec::new() };
        match std::fs::metadata(path) {
            Ok(m) if m.is_file() && m.len() <= MAX_BYTES => {}
            _ => return Vec::new(),
        }
        let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
        String::from_utf8_lossy(&bytes).lines().filter_map(Entry::parse).collect()
    }

    /// The target `credential` was given for.
    pub fn get(&self, credential: &Credential) -> Option<Target> {
        self.load().into_iter().find(|e| e.is(credential)).map(|e| e.target)
    }

    /// Makes `change`, which says whether it changed anything. What cannot be written holds for
    /// this run of Kvero, and the error says why.
    fn change(&self, change: impl FnOnce(&mut Vec<Entry>) -> bool) -> io::Result<()> {
        // From the read to the rename no other write may run, or the later rename would drop
        // what the earlier one noted.
        let _in_process = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let across = self.path.as_deref().map(paths::lock_beside).transpose();
        let mut entries = self.load();
        if !change(&mut entries) {
            return Ok(());
        }
        if entries.len() > KEEP {
            entries.drain(..entries.len() - KEEP);
        }
        let written = across.and_then(|_lock| match &self.path {
            Some(path) => {
                let text: String = entries.iter().map(Entry::line).collect();
                paths::replace(path, text.as_bytes(), paths::NewFile::Private).map(|()| true)
            }
            None => Ok(false),
        });
        *self.unsaved() = if matches!(written, Ok(true)) { None } else { Some(entries) };
        written.map(|_| ())
    }

    /// Records that `credential` was given for `target`, in place of what the record had for it;
    /// for `None`, that nobody knows for which.
    pub fn note(&self, credential: &Credential, target: Option<Target>) -> io::Result<()> {
        self.change(|entries| {
            let before = entries.len();
            entries.retain(|e| !e.is(credential));
            let had = entries.len() < before;
            let has = target.is_some();
            entries.extend(target.map(|t| Entry::new(credential, t)));
            had || has
        })
    }

    /// The password of `from` is `to`'s now, as [`crate::secrets::Secrets::rename`] moves it.
    pub fn rename(&self, from: &SecretKey, to: &SecretKey) -> io::Result<()> {
        let (from, to) = (Credential::Secret(from.clone()), Credential::Secret(to.clone()));
        self.change(|entries| {
            let before = entries.len();
            let moved = entries.iter().position(|e| e.is(&from)).map(|i| entries.remove(i).target);
            entries.retain(|e| !e.is(&to));
            let changed = entries.len() < before;
            entries.extend(moved.map(|t| Entry::new(&to, t)));
            changed
        })
    }

    /// Forgets every credential of an owner that is gone.
    pub fn forget_owner(&self, owner: &str) -> io::Result<()> {
        self.change(|entries| {
            let before = entries.len();
            entries.retain(|e| e.owner != owner);
            entries.len() < before
        })
    }

    /// Makes the changes the user made in a form ([`Follow`]).
    pub fn follow(&self, changes: &[Follow]) -> io::Result<()> {
        self.change(|entries| {
            let mut changed = false;
            for Follow { credential, from, to } in changes {
                match (entries.iter_mut().find(|e| e.is(credential)), from) {
                    (Some(e), from) if e.target != *to && from.as_ref().is_none_or(|f| e.target.fits(f)) => e.target = to.clone(),
                    (None, None) => entries.push(Entry::new(credential, to.clone())),
                    _ => continue,
                }
                changed = true;
            }
            changed
        })
    }

    /// At the first start with this record, takes the targets `connections` and `ssh` name as
    /// those their credentials were given for; does nothing once there is a record.
    pub fn seed(&self, connections: &[Connection], ssh: &[SshProfile]) -> io::Result<()> {
        // Nothing is configured yet (the app starts the engine before it told it of the
        // profiles), so there is nothing to take over.
        if connections.is_empty() && ssh.is_empty() {
            return Ok(());
        }
        if self.unsaved().is_some() || self.path.as_deref().is_some_and(|p| !matches!(p.try_exists(), Ok(false))) {
            return Ok(());
        }
        let servers = connections.iter().filter(|c| text(c.host.as_deref()).is_some()).filter_map(|c| {
            let credential = match c.auth() {
                DbAuth::Sql => Credential::Secret(SecretKey::database(&c.id)),
                DbAuth::Windows => Credential::Windows(c.id.clone()),
                DbAuth::EntraCli | DbAuth::EntraToken => return None,
            };
            Some(Entry::new(&credential, Target::of(c, ssh)))
        });
        let hosts = ssh.iter().map(|p| Entry::new(&Credential::Secret(SecretKey::ssh_password(&p.name)), Target::ssh(ssh, &p.name)));
        let all: Vec<Entry> = servers.chain(hosts).collect();
        self.change(|entries| {
            // Another process may have made the record meanwhile.
            let first = entries.is_empty();
            if first {
                *entries = all;
            }
            first
        })
    }
}

#[cfg(test)]
mod tests;

//! Passwords and passphrases: the system keyring under `kvero/<owner>`, with an in-memory
//! store for the session behind it. On Linux that is the Secret Service; on Windows the
//! Credential Manager, where each secret is a generic credential named
//! `<kind>@kvero/<owner>` (`database-password@kvero/k3f9q2`), with the kind as its user
//! name. A secret there holds at most 1280 UTF-16 characters; a longer one is kept for the
//! session only, and the error says why. Other
//! systems have no keyring yet and keep secrets for the session only.
//!
//! No keyring service is a normal state, not an error: secrets are then asked once per session
//! and kept in memory only, and [`Secrets::status`] says why, for the UI to show. A secret never
//! reaches a log, an error message or `Debug` output: [`Secret`] prints as `Secret(***)` and the
//! keyring's own errors are reported by kind, without their details. [`Secret`] is the project's
//! one secret type, from `kvero-platform`; the SSH layer takes the same one.
//!
//! A password goes only where it was given for: this session's copy has its target with it, and a
//! record in the state folder has those of the keyring's ([`crate::targets`]). A login asks with
//! the target it goes to ([`Secrets::lookup`]).
//!
//! The keyring calls block (on D-Bus, and the desktop may ask to unlock the keyring), so the
//! engine calls them off the UI thread, and they run without the lock that [`Secrets::status`]
//! and the session memory share. Nothing is contacted until the first lookup.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use keyring_core::{CredentialStore, Error as KeyringError};

use crate::config::{Connection, SshProfile};
use crate::targets::{Credential, Follow, Moved, Record, Target};

// A password or passphrase, wiped when dropped: the one type the SSH layer takes too.
pub use kvero_platform::secret::Secret;

/// The keyring service prefix; entries are `kvero/<owner>`.
const SERVICE: &str = "kvero";

/// Which secret of an owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SecretKind {
    /// The database login of a connection.
    DatabasePassword,
    /// The password of an SSH profile.
    SshPassword,
    /// The passphrase of an SSH profile's key file.
    KeyPassphrase,
}

impl SecretKind {
    pub const ALL: [SecretKind; 3] = [SecretKind::DatabasePassword, SecretKind::SshPassword, SecretKind::KeyPassphrase];

    /// The keyring "user" of the entry.
    pub fn key(self) -> &'static str {
        match self {
            SecretKind::DatabasePassword => "database-password",
            SecretKind::SshPassword => "ssh-password",
            SecretKind::KeyPassphrase => "key-passphrase",
        }
    }
}

/// Names one secret: a connection's (by its stable id) or an SSH profile's (by name).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SecretKey {
    /// `<connection id>` or `ssh/<profile name>`.
    pub owner: String,
    pub kind: SecretKind,
}

impl SecretKey {
    pub fn database(connection_id: &str) -> SecretKey {
        SecretKey { owner: connection_id.to_string(), kind: SecretKind::DatabasePassword }
    }

    pub fn ssh_password(profile: &str) -> SecretKey {
        SecretKey { owner: format!("ssh/{profile}"), kind: SecretKind::SshPassword }
    }

    pub fn key_passphrase(profile: &str) -> SecretKey {
        SecretKey { owner: format!("ssh/{profile}"), kind: SecretKind::KeyPassphrase }
    }

    /// The keyring service name, `kvero/<owner>`.
    pub fn service(&self) -> String {
        format!("{SERVICE}/{}", self.owner)
    }
}

/// Where secrets are kept this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyringStatus {
    /// Not contacted yet.
    Unknown,
    /// The system keyring works; remembered secrets survive the session.
    Available,
    /// No keyring: secrets live in memory until the app quits. The reason is for the UI.
    SessionOnly(String),
}

/// Why a keyring operation failed. Carries no secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretError(pub String);

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SecretError {}

/// A change of the kept secrets: a password saved with its connection, an SSH profile's secrets
/// following its new name or going with a changed host, a deleted connection's, and a password or
/// passphrase answered with "Remember" during a login. Each has two parts. What it does to this
/// session's copies holds at once ([`SecretOp::hold`]), so those follow the changes in the order
/// they were asked, together with the copies a login keeps or forgets on its own. The keyring may
/// wait on the desktop's unlock prompt, so its part ([`SecretOp::apply`]), with what the record
/// says about it, is made off the window's thread, by one owner one after the other in the same order: a rename that ran before
/// the one it follows would read a name that does not hold the secret yet, and the secret would
/// end up under a name no profile has.
#[derive(Clone, Debug)]
pub enum SecretOp {
    /// Keeps `secret`, given for `target`, for the session and in the keyring.
    Remember { key: SecretKey, secret: Secret, target: Option<Target> },
    /// Moves a secret to its owner's new name ([`Secrets::rename`]).
    Rename { from: SecretKey, to: SecretKey },
    /// Forgets a secret that no longer fits its owner.
    Delete(SecretKey),
    /// Forgets every secret of an owner that is gone.
    ForgetOwner(String),
    /// Kept credentials go elsewhere since the user changed the profile in Kvero's own form.
    Follow(Vec<Follow>),
}

impl SecretOp {
    /// The change's part in this session's copies, which holds at once, before the keyring is
    /// reached and also while changes asked before it still wait for the keyring: a secret
    /// remembered is this session's from now on, as one typed into a question is; a renamed one
    /// is found under its new name, a deleted one no more.
    pub fn hold(&self, secrets: &Secrets) {
        match self {
            SecretOp::Remember { key, secret, target } => secrets.hold(key, secret.clone(), target.clone()),
            SecretOp::Rename { from, to } => secrets.move_session(from, to),
            SecretOp::Delete(key) => secrets.forget_session(key),
            SecretOp::ForgetOwner(owner) => secrets.lock().memory.retain(|k, _| k.owner != *owner),
            SecretOp::Follow(changes) => {
                secrets.follow_session(changes);
                // The record too, at once: a tab on the changed profile connects right after, and
                // reads there what the keyring's copy is for. A record that cannot be written
                // is said when the change's other part is made.
                let _ = secrets.record().follow(changes);
            }
        }
    }

    /// The change's part in the keyring, after [`SecretOp::hold`] made the session's. What
    /// failed says which secret, never the secret itself.
    pub fn apply(self, secrets: &Secrets) -> Result<(), SecretError> {
        // The record says what the keyring's copy was given for, so it changes after that did:
        // stopped between the two, it still names the old target, and the user is asked.
        let record = secrets.record();
        let noted = |r: std::io::Result<()>| r.map_err(|e| SecretError(format!("the record of the server it is for could not be written: {e}")));
        let (what, result) = match self {
            SecretOp::Remember { key, secret, target } => (
                format!("the {} was kept for this session only", what(&key)),
                secrets.save(&key, secret).and_then(|saved| if saved { noted(record.note(&Credential::Secret(key), target)) } else { Ok(()) }),
            ),
            SecretOp::Rename { from, to } => (
                format!("the {} did not follow it to {}", what(&from), to.owner),
                secrets.move_saved(&from, &to).and_then(|()| noted(record.rename(&from, &to))),
            ),
            SecretOp::Delete(key) => {
                (format!("the {} was not forgotten", what(&key)), secrets.unsave(&key).and_then(|()| noted(record.note(&Credential::Secret(key), None))))
            }
            SecretOp::ForgetOwner(owner) => {
                (format!("the secrets of {owner} were not forgotten"), secrets.unsave_owner(&owner).and_then(|()| noted(record.forget_owner(&owner))))
            }
            // Again behind the changes asked before it: a password remembered just before is
            // recorded only now.
            SecretOp::Follow(changes) => ("a kept login will be asked about again".to_string(), noted(record.follow(&changes))),
        };
        result.map_err(|e| SecretError(format!("{what} ({e})")))
    }

    /// Where a secret that is to be kept under `key` later, once something happened (an SSH
    /// login that has to work first), belongs after this change: under a rename's new name,
    /// nowhere when this change deletes or replaces what its owner keeps under `key`, else where
    /// it was. So it ends as if it had been kept before this change was asked.
    pub fn follow(&self, key: &SecretKey) -> Option<SecretKey> {
        match self {
            SecretOp::Rename { from, to } if from == key && from != to => Some(to.clone()),
            SecretOp::Rename { from, to } if to == key && from != to => None,
            SecretOp::Remember { key: k, .. } | SecretOp::Delete(k) if k == key => None,
            SecretOp::ForgetOwner(owner) if key.owner == *owner => None,
            _ => Some(key.clone()),
        }
    }

    /// Whose secret the change is about: a connection's or an SSH profile's.
    pub fn is_ssh(&self) -> bool {
        match self {
            SecretOp::Remember { key, .. } | SecretOp::Rename { from: key, .. } | SecretOp::Delete(key) => key.kind != SecretKind::DatabasePassword,
            SecretOp::ForgetOwner(_) | SecretOp::Follow(_) => false,
        }
    }
}

/// A secret as the user reads which one it is: "password of k3f9q2", "key passphrase of
/// ssh/jump".
fn what(key: &SecretKey) -> String {
    let kind = match key.kind {
        SecretKind::DatabasePassword => "password",
        SecretKind::SshPassword => "SSH password",
        SecretKind::KeyPassphrase => "key passphrase",
    };
    format!("{kind} of {}", key.owner)
}

/// What a keyring error is, in words that hold none of its data (a bad-encoding error, for one,
/// carries the stored bytes).
fn describe(e: &KeyringError) -> String {
    match e {
        KeyringError::PlatformFailure(_) => "the keyring service failed".to_string(),
        KeyringError::NoStorageAccess(_) => "the keyring is locked or not reachable".to_string(),
        KeyringError::NoEntry => "no entry".to_string(),
        KeyringError::BadEncoding(_) => "the stored secret is not text".to_string(),
        KeyringError::Ambiguous(_) => "several keyring entries match".to_string(),
        KeyringError::NoDefaultStore => "no keyring service".to_string(),
        // The Credential Manager holds at most 2560 bytes, 1280 UTF-16 characters, per secret.
        KeyringError::TooLong(..) => "the secret is longer than the keyring takes".to_string(),
        _ => "the keyring rejected the request".to_string(),
    }
}

/// Opens the system's credential store, if this system has one we support.
fn open_store() -> Result<Arc<CredentialStore>, String> {
    #[cfg(target_os = "linux")]
    {
        match dbus_secret_service_keyring_store::Store::new() {
            Ok(store) => Ok(store),
            Err(e) => Err(format!("no Secret Service keyring ({})", describe(&e))),
        }
    }
    #[cfg(windows)]
    {
        match windows_store() {
            Ok(store) => Ok(store),
            Err(e) => Err(format!("no Windows Credential Manager ({})", describe(&e))),
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Err("no keyring support on this system yet".to_string())
    }
}

/// What the Credential Manager store joins the kind (the keyring "user") and the service
/// (`kvero/<owner>`) with to name an entry: `<kind>@kvero/<owner>`, as the user reads it
/// in the list of generic credentials. The store's own default would be a dot,
/// `database-password.kvero/k3f9q2`. No kind holds an `@`, so the first `@` always parts the
/// two and no two entries share a name, whatever an owner's name holds. The names stay far
/// below the Credential Manager's limit of 32767 characters.
#[cfg(any(windows, test))]
const CREDENTIAL_DIVIDER: &str = "@";

/// The name the Credential Manager gives the entry of `service` and `user`
/// ([`CREDENTIAL_DIVIDER`]), for the tests to check what the store makes of it.
#[cfg(test)]
fn credential_target(service: &str, user: &str) -> String {
    format!("{user}{CREDENTIAL_DIVIDER}{service}")
}

/// The Credential Manager, naming entries as [`CREDENTIAL_DIVIDER`] says. Opening it contacts
/// nothing; each secret is a generic credential of the user's that stays for the logons that
/// follow (the store's default persistence, "Enterprise": it roams with a roaming profile, as
/// other generic credentials do).
#[cfg(windows)]
fn windows_store() -> keyring_core::Result<Arc<windows_native_keyring_store::Store>> {
    let config = HashMap::from([("prefix", ""), ("divider", CREDENTIAL_DIVIDER), ("suffix", "")]);
    windows_native_keyring_store::Store::new_with_configuration(&config)
}

struct State {
    status: KeyringStatus,
    store: Option<Arc<CredentialStore>>,
    memory: HashMap<SecretKey, Held>,
}

/// This session's copy of a secret, and the target it was given for. `None` is what the record
/// says at each lookup: a copy put here without a target ([`Secrets::set`]).
struct Held {
    secret: Secret,
    target: Option<Target>,
}

/// What a login that goes to a target finds kept for it ([`Secrets::lookup`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// Nothing is kept.
    Nothing,
    /// The secret, given for that target.
    Fits(Secret),
    /// One is kept, for another target: it is not to be used.
    Moved(Moved),
}

/// The secrets of this session: the keyring where there is one, memory always.
pub struct Secrets {
    state: Mutex<State>,
    /// For which target each credential of the keyring was given.
    record: Mutex<Arc<Record>>,
    /// Never touch the keyring (tests, or a user who turned it off).
    keyring_allowed: bool,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.lock();
        f.debug_struct("Secrets").field("status", &s.status).field("in_memory", &s.memory.len()).finish()
    }
}

impl Default for Secrets {
    fn default() -> Secrets {
        Secrets::new()
    }
}

impl Secrets {
    /// Uses the system keyring, contacted on first use.
    pub fn new() -> Secrets {
        Secrets {
            state: Mutex::new(State { status: KeyringStatus::Unknown, store: None, memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: true,
        }
    }

    /// Keeps secrets in memory only, for `reason`.
    pub fn session_only(reason: impl Into<String>) -> Secrets {
        Secrets {
            state: Mutex::new(State { status: KeyringStatus::SessionOnly(reason.into()), store: None, memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: false,
        }
    }

    /// A keyring in memory, for tests (core's `testing` feature): it says it is
    /// [`KeyringStatus::Available`], so the app offers "Remember" as it does with the system's
    /// keyring, and what is remembered goes into a store of its own that lives as long as these
    /// secrets. The desktop's keyring is never contacted.
    #[cfg(any(test, feature = "testing"))]
    pub fn memory_keyring() -> Secrets {
        let store: Arc<CredentialStore> = keyring_core::mock::Store::new().expect("an in-memory keyring");
        Secrets {
            state: Mutex::new(State { status: KeyringStatus::Available, store: Some(store), memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: true,
        }
    }

    /// As [`Secrets::memory_keyring`], but every call to the keyring takes `delay` first, as a
    /// keyring waiting for the desktop to unlock it does: for the tests of the order in which
    /// changes reach it.
    #[cfg(any(test, feature = "testing"))]
    pub fn slow_keyring(delay: std::time::Duration) -> Secrets {
        let store: Arc<CredentialStore> = Arc::new(Slow { inner: keyring_core::mock::Store::new().expect("an in-memory keyring"), delay });
        Secrets {
            state: Mutex::new(State { status: KeyringStatus::Available, store: Some(store), memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: true,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> KeyringStatus {
        self.lock().status.clone()
    }

    /// The store, opening it on first use; `None` once the keyring is known to be missing.
    ///
    /// Opening talks D-Bus, so it happens without the lock held, as every keyring call does:
    /// the UI thread takes the lock for [`Secrets::status`] whenever it asks for a secret, and
    /// must not wait while the keyring waits for the user to unlock it.
    fn store(&self) -> Option<Arc<CredentialStore>> {
        if !self.keyring_allowed {
            return None;
        }
        {
            let s = self.lock();
            if s.status != KeyringStatus::Unknown {
                return s.store.clone();
            }
        }
        let opened = open_store();
        let mut s = self.lock();
        // Another thread may have opened it meanwhile; the first one to finish counts.
        if s.status == KeyringStatus::Unknown {
            match opened {
                Ok(store) => {
                    s.store = Some(store);
                    s.status = KeyringStatus::Available;
                }
                Err(reason) => s.status = KeyringStatus::SessionOnly(reason),
            }
        }
        s.store.clone()
    }

    /// The keyring stopped working mid-session: carry on in memory and say so.
    fn degrade(s: &mut State, e: &KeyringError) {
        if matches!(e, KeyringError::PlatformFailure(_) | KeyringError::NoStorageAccess(_) | KeyringError::NoDefaultStore) {
            s.store = None;
            s.status = KeyringStatus::SessionOnly(describe(e));
        }
    }

    /// Keeps the record of the targets at `path` from now on ([`Record::at`]), and takes those
    /// of `connections` and `ssh` for it when there is none yet ([`Secrets::first_targets`]).
    pub fn record_at(&self, path: Option<std::path::PathBuf>, connections: &[Connection], ssh: &[SshProfile]) -> std::io::Result<()> {
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(Record::at(path));
        self.first_targets(connections, ssh)
    }

    /// Takes the targets `connections` and `ssh` name as those of the kept credentials, at the
    /// first start with a record ([`Record::seed`]).
    pub fn first_targets(&self, connections: &[Connection], ssh: &[SshProfile]) -> std::io::Result<()> {
        self.record().seed(connections, ssh)
    }

    /// For which target each credential of the keyring was given, and each login that needs no
    /// secret of Kvero's.
    pub fn record(&self) -> Arc<Record> {
        self.record.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The secret for `key`, for a login that goes to `now`: this session's, else the keyring's.
    /// One that was given for another target is not handed out. The passphrase of a key file is
    /// wherever the login goes: it opens the file on this machine and is sent nowhere.
    pub fn lookup(&self, key: &SecretKey, now: &Target) -> Lookup {
        if key.kind == SecretKind::KeyPassphrase {
            return self.find(key, &None).map_or(Lookup::Nothing, |(secret, _)| Lookup::Fits(secret));
        }
        // Read before the keyring is: when another Kvero changes both meanwhile, a password is
        // taken for the target it was given for before, never an old one for the new target.
        let recorded = self.record().get(&Credential::Secret(key.clone()));
        let Some((secret, mut target)) = self.find(key, &recorded) else { return Lookup::Nothing };
        if target.is_none() {
            target = recorded;
        } else if !target.as_ref().is_some_and(|t| t.fits(now)) && recorded.as_ref().is_some_and(|t| t.fits(now)) {
            // This session's copy is for elsewhere, the keyring's for here: the user answered
            // another Kvero (`--exec`), or came back from a target answered without "Remember".
            self.forget_session(key);
            return self.find(key, &recorded).map_or(Lookup::Nothing, |(secret, _)| Lookup::Fits(secret));
        }
        match target {
            Some(t) if t.fits(now) => Lookup::Fits(secret),
            from => Lookup::Moved(Moved { from }),
        }
    }

    /// The secret for `key`, whatever target it was given for: for tests that look at what is
    /// kept. A login asks [`Secrets::lookup`].
    #[cfg(any(test, feature = "testing"))]
    pub fn get(&self, key: &SecretKey) -> Option<Secret> {
        self.find(key, &None).map(|(secret, _)| secret)
    }

    /// The secret for `key` with its target: from this session's memory, else from the keyring,
    /// whose copy `recorded` is the target of.
    fn find(&self, key: &SecretKey, recorded: &Option<Target>) -> Option<(Secret, Option<Target>)> {
        let both = |h: &Held| (h.secret.clone(), h.target.clone());
        if let Some(h) = self.lock().memory.get(key) {
            return Some(both(h));
        }
        let store = self.store()?;
        // The keyring's answer becomes a `Secret` at once, so that it is wiped also when it loses
        // to one typed meanwhile.
        let found = store.build(&key.service(), key.kind.key(), None).and_then(|entry| entry.get_password()).map(Secret::new);
        let mut s = self.lock();
        match found {
            // A secret the user gave while the keyring was being asked is newer: it wins.
            Ok(p) => Some(both(s.memory.entry(key.clone()).or_insert(Held { secret: p, target: recorded.clone() }))),
            Err(e) => {
                Self::degrade(&mut s, &e);
                s.memory.get(key).map(both)
            }
        }
    }

    /// Keeps `secret`, given for `target`, for this session.
    pub fn hold(&self, key: &SecretKey, secret: Secret, target: Option<Target>) {
        self.lock().memory.insert(key.clone(), Held { secret, target });
    }

    /// Keeps `secret` for this session, and in the keyring too when `remember` is set and there
    /// is one, for the target the record has for `key`. Returns whether it went into the keyring.
    pub fn set(&self, key: &SecretKey, secret: Secret, remember: bool) -> Result<bool, SecretError> {
        let for_keyring = remember.then(|| secret.clone());
        self.hold(key, secret, None);
        match for_keyring {
            Some(secret) => self.save(key, secret),
            None => Ok(false),
        }
    }

    /// Writes `secret` into the keyring, when there is one, and leaves this session's copy as it
    /// is. Returns whether it went into the keyring.
    fn save(&self, key: &SecretKey, secret: Secret) -> Result<bool, SecretError> {
        let Some(store) = self.store() else { return Ok(false) };
        let result = store.build(&key.service(), key.kind.key(), None).and_then(|entry| entry.set_password(secret.expose()));
        match result {
            Ok(()) => Ok(true),
            Err(e) => {
                Self::degrade(&mut self.lock(), &e);
                Err(SecretError(format!("not saved in the keyring: {}", describe(&e))))
            }
        }
    }

    /// Forgets the secret for this session and removes it from the keyring.
    pub fn delete(&self, key: &SecretKey) -> Result<(), SecretError> {
        self.forget_session(key);
        self.unsave(key)
    }

    /// Removes the secret from the keyring, when there is one.
    fn unsave(&self, key: &SecretKey) -> Result<(), SecretError> {
        let Some(store) = self.store() else { return Ok(()) };
        match store.build(&key.service(), key.kind.key(), None).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(e) => {
                Self::degrade(&mut self.lock(), &e);
                Err(SecretError(format!("not removed from the keyring: {}", describe(&e))))
            }
        }
    }

    /// Forgets only this session's copy, e.g. after a login failed with it, so the user is asked
    /// again; the keyring entry stays until replaced.
    pub fn forget_session(&self, key: &SecretKey) {
        self.lock().memory.remove(key);
    }

    /// Removes every kind of secret of an owner, when its connection or SSH profile is deleted.
    pub fn forget_owner(&self, owner: &str) -> Result<(), SecretError> {
        self.lock().memory.retain(|k, _| k.owner != owner);
        self.unsave_owner(owner)
    }

    /// Removes every kind of secret of an owner from the keyring.
    fn unsave_owner(&self, owner: &str) -> Result<(), SecretError> {
        let mut first_error = None;
        for kind in SecretKind::ALL {
            if let Err(e) = self.unsave(&SecretKey { owner: owner.to_string(), kind }) {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Moves a secret to a new owner, when its SSH profile is renamed. What `to` had (left by a
    /// deleted profile of that name) is not inherited. The secret stays where it was kept: only
    /// a keyring entry becomes a keyring entry again, and a copy kept for this session only stays
    /// in memory. The old entry is removed only once the new one is stored, so a keyring that
    /// fails halfway leaves the secret under its old owner instead of losing it.
    pub fn rename(&self, from: &SecretKey, to: &SecretKey) -> Result<(), SecretError> {
        self.move_session(from, to);
        self.move_saved(from, to)
    }

    /// The session's part of [`Secrets::rename`]: this session's copy goes to `to`, or `to` has
    /// none when `from` had none.
    fn move_session(&self, from: &SecretKey, to: &SecretKey) {
        if from == to {
            return;
        }
        let mut s = self.lock();
        match s.memory.remove(from) {
            Some(secret) => s.memory.insert(to.clone(), secret),
            None => s.memory.remove(to),
        };
    }

    /// The session's part of [`SecretOp::Follow`]: this session's copies are for the targets the
    /// user changed their profiles to.
    fn follow_session(&self, changes: &[Follow]) {
        let mut s = self.lock();
        for Follow { credential, from, to } in changes {
            if let Credential::Secret(key) = credential
                && let Some(from) = from
                && let Some(held) = s.memory.get_mut(key)
                && held.target.as_ref().is_some_and(|t| t.fits(from))
            {
                held.target = Some(to.clone());
            }
        }
    }

    /// The keyring's part of [`Secrets::rename`].
    fn move_saved(&self, from: &SecretKey, to: &SecretKey) -> Result<(), SecretError> {
        if from == to {
            return Ok(());
        }
        let Some(store) = self.store() else { return Ok(()) };
        let entry = |key: &SecretKey| store.build(&key.service(), key.kind.key(), None);
        let failed = |e: KeyringError| {
            Self::degrade(&mut self.lock(), &e);
            SecretError(format!("not moved in the keyring: {}", describe(&e)))
        };
        match entry(from).and_then(|e| e.get_password()) {
            Ok(p) => {
                let secret = Secret::new(p);
                entry(to).and_then(|e| e.set_password(secret.expose())).map_err(failed)?;
            }
            Err(KeyringError::NoEntry) => match entry(to).and_then(|e| e.delete_credential()) {
                Ok(()) | Err(KeyringError::NoEntry) => {}
                Err(e) => return Err(failed(e)),
            },
            Err(e) => return Err(failed(e)),
        }
        self.unsave(from)
    }
}

/// A keyring in memory that takes its time over every call ([`Secrets::slow_keyring`]).
#[cfg(any(test, feature = "testing"))]
struct Slow {
    inner: Arc<CredentialStore>,
    delay: std::time::Duration,
}

#[cfg(any(test, feature = "testing"))]
impl keyring_core::api::CredentialStoreApi for Slow {
    fn vendor(&self) -> String {
        "test".into()
    }

    fn id(&self) -> String {
        "slow".into()
    }

    fn build(&self, service: &str, user: &str, modifiers: Option<&HashMap<&str, &str>>) -> keyring_core::Result<keyring_core::Entry> {
        std::thread::sleep(self.delay);
        self.inner.build(service, user, modifiers)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_print() {
        let s = Secret::new("hunter2");
        assert_eq!(format!("{s:?}"), "Secret(***)");
        let store = Secrets::session_only("tests");
        store.set(&SecretKey::database("k3f9q2"), s, true).unwrap();
        let shown = format!("{store:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("in_memory: 1"));
    }

    #[test]
    fn session_only_keeps_secrets_in_memory() {
        let store = Secrets::session_only("no keyring service");
        assert_eq!(store.status(), KeyringStatus::SessionOnly("no keyring service".into()));
        let db = SecretKey::database("k3f9q2");
        let ssh = SecretKey::ssh_password("acme-jump");
        let pass = SecretKey::key_passphrase("acme-jump");
        assert_eq!(store.get(&db), None);
        assert_eq!(store.set(&db, Secret::new("a"), true), Ok(false));
        assert_eq!(store.set(&ssh, Secret::new("b"), false), Ok(false));
        store.set(&pass, Secret::new("c"), true).unwrap();
        assert_eq!(store.get(&db).unwrap().expose(), "a");
        assert_eq!(store.get(&ssh).unwrap().expose(), "b");
        store.forget_session(&db);
        assert_eq!(store.get(&db), None);
        store.forget_owner("ssh/acme-jump").unwrap();
        assert_eq!(store.get(&ssh), None);
        assert_eq!(store.get(&pass), None);
    }

    #[test]
    fn entries_are_named_by_owner_and_kind() {
        assert_eq!(SecretKey::database("k3f9q2").service(), "kvero/k3f9q2");
        let k = SecretKey::key_passphrase("acme-jump");
        assert_eq!(k.service(), "kvero/ssh/acme-jump");
        assert_eq!(k.kind.key(), "key-passphrase");
        assert_eq!(credential_target(&k.service(), k.kind.key()), "key-passphrase@kvero/ssh/acme-jump");
    }

    /// The Credential Manager's entries are named as [`credential_target`] says, and a secret
    /// longer than a credential holds is refused in words of its own. Building an entry and
    /// checking a password's length contact nothing, so no entry of the user's is touched.
    #[cfg(windows)]
    #[test]
    fn credential_manager_entries_are_named_by_kind_and_owner() {
        let store: Arc<CredentialStore> = windows_store().unwrap();
        let key = SecretKey::ssh_password("acme@jump");
        let entry = store.build(&key.service(), key.kind.key(), None).unwrap();
        let shown = format!("{entry:?}");
        let name = credential_target(&key.service(), key.kind.key());
        assert_eq!(name, "ssh-password@kvero/ssh/acme@jump");
        assert!(shown.contains(&format!("{name:?}")), "{shown}");
        let e = entry.set_password(&"x".repeat(1281)).unwrap_err();
        assert!(matches!(e, KeyringError::TooLong(..)), "{e:?}");
        assert_eq!(describe(&e), "the secret is longer than the keyring takes");
    }

    /// A store that answers only when the test lets it, as a keyring waiting for the user to
    /// unlock it does.
    struct Held {
        inner: Arc<CredentialStore>,
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl keyring_core::api::CredentialStoreApi for Held {
        fn vendor(&self) -> String {
            "test".into()
        }

        fn id(&self) -> String {
            "held".into()
        }

        fn build(&self, service: &str, user: &str, modifiers: Option<&HashMap<&str, &str>>) -> keyring_core::Result<keyring_core::Entry> {
            let _ = self.gate.lock().unwrap().recv();
            self.inner.build(service, user, modifiers)
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// A keyring call that waits does not hold the lock the UI thread takes for the status and
    /// for secrets typed in the meantime.
    #[test]
    fn keyring_calls_do_not_hold_the_lock() {
        let (release, gate) = std::sync::mpsc::channel();
        let held: Arc<CredentialStore> = Arc::new(Held { inner: keyring_core::mock::Store::new().unwrap(), gate: Mutex::new(gate) });
        let secrets = Arc::new(Secrets {
            state: Mutex::new(State { status: KeyringStatus::Available, store: Some(held), memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: true,
        });
        let key = SecretKey::database("k3f9q2");
        let looking = {
            let (secrets, key) = (secrets.clone(), key.clone());
            std::thread::spawn(move || secrets.get(&key))
        };
        // The lookup is now waiting in the store, or about to.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (done, finished) = std::sync::mpsc::channel();
        {
            let secrets = secrets.clone();
            let key = key.clone();
            std::thread::spawn(move || {
                let status = secrets.status();
                secrets.set(&key, Secret::new("typed"), false).unwrap();
                let _ = done.send(status);
            });
        }
        let status = finished.recv_timeout(std::time::Duration::from_secs(5)).expect("the lock was free");
        assert_eq!(status, KeyringStatus::Available);
        release.send(()).unwrap();
        // The secret typed meanwhile wins over what the keyring has (here: nothing).
        assert_eq!(looking.join().unwrap().unwrap().expose(), "typed");
        assert_eq!(secrets.get(&key).unwrap().expose(), "typed");
    }

    /// Secrets over an in-memory keyring, and that keyring, to look at what it holds.
    fn over_mock_keyring() -> (Secrets, Arc<CredentialStore>) {
        let store: Arc<CredentialStore> = keyring_core::mock::Store::new().unwrap();
        let secrets = Secrets {
            state: Mutex::new(State { status: KeyringStatus::Available, store: Some(store.clone()), memory: HashMap::new() }),
            record: Mutex::default(),
            keyring_allowed: true,
        };
        (secrets, store)
    }

    fn in_keyring(store: &Arc<CredentialStore>, key: &SecretKey) -> Option<String> {
        store.build(&key.service(), key.kind.key(), None).unwrap().get_password().ok()
    }

    /// A renamed profile takes its keyring entry along, and the name it took over gives it
    /// nothing of the deleted profile's. A secret kept for the session only does not reach the
    /// keyring by being renamed.
    #[test]
    fn a_rename_moves_the_secret_as_it_was_kept() {
        let (secrets, store) = over_mock_keyring();
        let (from, to) = (SecretKey::ssh_password("jump"), SecretKey::ssh_password("gateway"));
        secrets.set(&from, Secret::new("kept"), true).unwrap();
        secrets.set(&to, Secret::new("a deleted profile's"), true).unwrap();
        secrets.rename(&from, &to).unwrap();
        assert_eq!(in_keyring(&store, &to).as_deref(), Some("kept"));
        assert_eq!(in_keyring(&store, &from), None);
        assert_eq!(secrets.get(&to).unwrap().expose(), "kept");
        assert_eq!(secrets.get(&from), None);
        secrets.rename(&to, &to).unwrap();
        assert_eq!(in_keyring(&store, &to).as_deref(), Some("kept"), "a rename onto itself keeps it");

        let (from, to) = (SecretKey::key_passphrase("jump"), SecretKey::key_passphrase("gateway"));
        secrets.set(&to, Secret::new("a deleted profile's"), true).unwrap();
        secrets.set(&from, Secret::new("this session's"), false).unwrap();
        secrets.rename(&from, &to).unwrap();
        assert_eq!(in_keyring(&store, &to), None, "neither inherited nor written");
        assert_eq!(secrets.get(&to).unwrap().expose(), "this session's");
        assert_eq!(secrets.get(&from), None);
    }

    /// A keyring that refuses the new entry leaves the old one as it was: the secret is not lost.
    #[test]
    fn a_rename_the_keyring_refuses_keeps_the_old_entry() {
        let (secrets, store) = over_mock_keyring();
        let (from, to) = (SecretKey::ssh_password("jump"), SecretKey::ssh_password("gateway"));
        secrets.set(&from, Secret::new("kept"), true).unwrap();
        let entry = store.build(&to.service(), to.kind.key(), None).unwrap();
        let cred: &keyring_core::mock::Cred = entry.as_any().downcast_ref().unwrap();
        cred.set_error(KeyringError::Invalid("test".into(), "refused".into()));
        assert!(secrets.rename(&from, &to).is_err());
        assert_eq!(in_keyring(&store, &from).as_deref(), Some("kept"));
        assert_eq!(in_keyring(&store, &to), None);
    }

    /// A change's part in this session's copies holds at once, and its keyring part waits for
    /// `apply`: a renamed secret is found under its new name before the keyring moved it, and the
    /// keyring's part of a Remember leaves a copy the session took since as it is.
    #[test]
    fn a_change_holds_for_the_session_before_the_keyring_follows() {
        let (secrets, store) = over_mock_keyring();
        let (from, to) = (SecretKey::ssh_password("jump"), SecretKey::ssh_password("gateway"));
        secrets.set(&from, Secret::new("kept"), true).unwrap();
        let rename = SecretOp::Rename { from: from.clone(), to: to.clone() };
        rename.hold(&secrets);
        assert!(secrets.lock().memory.get(&to).is_some_and(|h| h.secret.expose() == "kept"), "under the new name at once");
        assert!(!secrets.lock().memory.contains_key(&from));
        assert_eq!(in_keyring(&store, &from).as_deref(), Some("kept"), "the keyring not yet");
        rename.apply(&secrets).unwrap();
        assert_eq!(in_keyring(&store, &to).as_deref(), Some("kept"));
        assert_eq!(in_keyring(&store, &from), None);

        let remember = SecretOp::Remember { key: from.clone(), secret: Secret::new("older"), target: None };
        remember.hold(&secrets);
        secrets.set(&from, Secret::new("newer"), false).unwrap();
        remember.apply(&secrets).unwrap();
        assert_eq!(secrets.get(&from).unwrap().expose(), "newer", "the session's newer copy stays");
        assert_eq!(in_keyring(&store, &from).as_deref(), Some("older"));

        let delete = SecretOp::Delete(to.clone());
        delete.hold(&secrets);
        assert!(!secrets.lock().memory.contains_key(&to), "forgotten for the session at once");
        delete.apply(&secrets).unwrap();
        assert_eq!(secrets.get(&to), None);

        let forget = SecretOp::ForgetOwner("ssh/jump".into());
        forget.hold(&secrets);
        assert!(secrets.lock().memory.is_empty());
        forget.apply(&secrets).unwrap();
        assert_eq!(in_keyring(&store, &from), None);
    }

    /// A secret that is kept only later (once its login worked) ends as if it had been kept
    /// before the changes asked meanwhile: it follows a rename, and goes with a delete, with its
    /// owner, or when a newer one or another's is put in its place.
    #[test]
    fn a_secret_kept_later_follows_the_changes_asked_meanwhile() {
        let (a, b) = (SecretKey::ssh_password("a"), SecretKey::ssh_password("b"));
        let phrase = SecretKey::key_passphrase("a");
        let rename = SecretOp::Rename { from: a.clone(), to: b.clone() };
        assert_eq!(rename.follow(&a), Some(b.clone()), "to the new name");
        assert_eq!(rename.follow(&b), None, "another's moved onto it");
        assert_eq!(rename.follow(&phrase), Some(phrase.clone()), "another kind of the owner stays");
        assert_eq!(SecretOp::Rename { from: a.clone(), to: a.clone() }.follow(&a), Some(a.clone()), "a rename onto itself");
        assert_eq!(SecretOp::Delete(a.clone()).follow(&a), None);
        assert_eq!(SecretOp::Delete(a.clone()).follow(&phrase), Some(phrase.clone()));
        assert_eq!(SecretOp::ForgetOwner("ssh/a".into()).follow(&phrase), None);
        assert_eq!(SecretOp::ForgetOwner("ssh/b".into()).follow(&phrase), Some(phrase.clone()));
        assert_eq!(SecretOp::Remember { key: a.clone(), secret: Secret::new("newer"), target: None }.follow(&a), None, "a newer one");
    }

    /// A password goes only where it was given for, also across the two copies: one answered for
    /// another place without "Remember" is this session's alone, and the keyring's old one does
    /// not go there once that is gone.
    #[test]
    fn a_secret_is_handed_out_for_its_target_only() {
        let (secrets, store) = over_mock_keyring();
        let key = SecretKey::database("k3f9q2");
        let at = |host: &str| Target { host: host.into(), ..Target::default() };
        let remember = |s: &str, host: &str| {
            let op = SecretOp::Remember { key: key.clone(), secret: Secret::new(s), target: Some(at(host)) };
            op.hold(&secrets);
            op.apply(&secrets).unwrap();
        };
        let fits = |host: &str| match secrets.lookup(&key, &at(host)) {
            Lookup::Fits(s) => Some(s.expose().to_string()),
            _ => None,
        };
        let moved = |host: &str, from: Option<&str>| secrets.lookup(&key, &at(host)) == Lookup::Moved(Moved { from: from.map(at) });
        assert_eq!(secrets.lookup(&key, &at("old")), Lookup::Nothing);
        remember("first", "old");
        for _restarted in [false, true] {
            assert!(fits("old").as_deref() == Some("first"));
            assert!(moved("new", Some("old")));
            secrets.lock().memory.clear();
        }

        secrets.hold(&key, Secret::new("session's"), Some(at("new")));
        assert!(fits("new").as_deref() == Some("session's"));
        assert!(fits("old").as_deref() == Some("first"), "back at the old place: the keyring's");
        secrets.hold(&key, Secret::new("session's"), Some(at("new")));
        secrets.forget_session(&key);
        assert!(moved("new", Some("old")), "the keyring's own is still for the old place");

        // A form's change takes both copies along, and a Remember still waiting for the keyring.
        let follow = SecretOp::Follow(vec![Follow { credential: Credential::Secret(key.clone()), from: Some(at("old")), to: at("new") }]);
        let waiting = SecretOp::Remember { key: key.clone(), secret: Secret::new("second"), target: Some(at("old")) };
        waiting.hold(&secrets);
        follow.hold(&secrets);
        assert!(fits("new").as_deref() == Some("second"));
        waiting.apply(&secrets).unwrap();
        follow.apply(&secrets).unwrap();
        secrets.lock().memory.clear();
        assert!(fits("new").as_deref() == Some("second"));
        assert!(moved("old", Some("new")));

        // A keyring that takes no new password keeps the old one, and what that is for.
        let entry = store.build(&key.service(), key.kind.key(), None).unwrap();
        let cred: &keyring_core::mock::Cred = entry.as_any().downcast_ref().unwrap();
        cred.set_error(KeyringError::Invalid("test".into(), "refused".into()));
        let third = SecretOp::Remember { key: key.clone(), secret: Secret::new("third"), target: Some(at("third")) };
        third.hold(&secrets);
        assert!(third.apply(&secrets).is_err());
        assert!(fits("third").as_deref() == Some("third"), "this session's");
        secrets.lock().memory.clear();
        assert!(moved("third", Some("new")));

        SecretOp::Delete(key.clone()).apply(&secrets).unwrap();
        assert_eq!(secrets.record().get(&Credential::Secret(key)), None);
    }

    /// Talks to the real Secret Service of the desktop session. It runs only when asked for twice:
    /// with `--ignored`, and with `KVERO_TEST_KEYRING=1`, so that running the Docker tests
    /// with `--ignored` never touches the keyring of the person at the machine.
    #[test]
    #[ignore = "uses the desktop keyring; also needs KVERO_TEST_KEYRING=1"]
    fn keyring_round_trip() {
        if std::env::var_os("KVERO_TEST_KEYRING").is_none_or(|v| v != "1") {
            eprintln!("skipped: set KVERO_TEST_KEYRING=1 to use the desktop keyring");
            return;
        }
        let store = Secrets::new();
        let key = SecretKey { owner: "test-entry".into(), kind: SecretKind::DatabasePassword };
        match store.set(&key, Secret::new("round-trip"), true) {
            Ok(true) => {
                store.forget_session(&key);
                assert_eq!(store.get(&key).unwrap().expose(), "round-trip");
                store.delete(&key).unwrap();
                assert_eq!(store.get(&key), None);
            }
            other => eprintln!("no keyring: {other:?}, status {:?}", store.status()),
        }
    }
}

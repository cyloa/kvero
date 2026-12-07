//! The SSH secrets the engine keeps (quality review Q2): a password or key passphrase answered
//! with "Remember" goes into the secrets store under the SSH profile its question names, once
//! that profile's login worked, and the next connect takes it from there without asking.
//!
//! Checked against SSH servers that run inside the test (russh's server, on loopback ports; no
//! Docker): a password and a key passphrase, a login the server refuses, an answer without
//! "Remember", a question that is not the profile's own secret, each hop of a jump chain on its
//! own (B15), and two profiles of one host, port and user (B16).
//!
//! Every connect is the connection form's staged test of a PostgreSQL connection behind an SSH
//! profile. The servers refuse every channel except one to `inner.test:22`, on which a jump host
//! runs its inner server, so a test ends at its channel stage, after the SSH logins that are the
//! subject here. The secrets live in memory only (`Secrets::session_only`), shared between the
//! engines of a test as the app's run shares them, except where a test is about the order in
//! which changes reach the keyring (B27): those keep them in a slow keyring of their own
//! (`Secrets::slow_keyring`). No secret is ever printed, only compared.

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Harness, options, rand_suffix};
use kvero_core::config::{Connection, SshAuth, SshProfile};
use kvero_core::driver::{DbError, Engine as Kind, Stage};
use kvero_core::secrets::{Secret, SecretKey, SecretOp, Secrets};
use kvero_engine::{Answer, Command, Event, HostKeyDecision, PromptKind, SessionInfo};

use common::ssh_server::{self as server, INNER, Login, Server};

const T: Duration = Duration::from_secs(30);

/// A server where `tester` logs in with `login`.
fn serve(login: Login) -> Server {
    Server::start(server::Spec::new(login))
}

/// An SSH profile `name` for `tester` on the loopback server at `port`.
fn profile(name: &str, port: u16, auth: SshAuth) -> SshProfile {
    SshProfile {
        name: name.into(),
        host: "127.0.0.1".into(),
        user: Some("tester".into()),
        port: Some(port),
        auth,
        key: None,
        jump: None,
        via: Default::default(),
        before: None,
    }
}

/// A PostgreSQL connection behind the SSH profile `ssh`; the server refuses the channel to it.
fn connection(ssh: &str) -> Connection {
    let mut c = Connection::new(Kind::Postgres);
    c.id = format!("pg-{ssh}");
    c.name = format!("PG via {ssh}");
    c.ssh = Some(ssh.into());
    c.host = Some("db.test".into());
    c.port = Some(5432);
    c.user = Some("u".into());
    c
}

/// A key pair from `seed`, its private half written to `path` encrypted with `passphrase`; the
/// public half, for the server.
fn encrypted_key(path: &Path, seed: u8, passphrase: &str) -> russh::keys::PublicKey {
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::keys::ssh_key::{Cipher, Kdf, LineEnding};
    let key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
    let kdf = Kdf::Bcrypt { salt: vec![1; 16], rounds: 1 };
    let encrypted = key.encrypt_with(Cipher::Aes256Ctr, kdf, 0x5eed_5eed, passphrase).unwrap();
    std::fs::write(path, encrypted.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    key.public_key().clone()
}

/// What the user types for each profile's question: the secret and whether "Remember" is
/// ticked. A question for a profile not listed is cancelled; host keys are trusted once.
type Typed<'a> = &'a [(&'a str, &'a str, bool)];

/// A question the engine asked: `password` or `passphrase`, the profile it names, and whether
/// it offers "Remember".
#[derive(Debug, PartialEq, Eq)]
struct Asked {
    what: &'static str,
    profile: String,
    can_remember: bool,
}

fn asked(what: &'static str, profile: &str, can_remember: bool) -> Asked {
    Asked { what, profile: profile.into(), can_remember }
}

/// What a connection test showed.
struct Tested {
    asked: Vec<Asked>,
    /// The SSH stage passed: every hop logged in.
    ssh_login: bool,
    result: Result<SessionInfo, DbError>,
}

/// An engine with the SSH profiles `ssh` and the connections behind them, keeping its secrets
/// in `secrets`, its files in `dir`. The harness's pump takes its events and answers its
/// questions as each test says.
struct Rig {
    h: Harness,
    ssh: Vec<SshProfile>,
    next_test: u64,
}

impl Rig {
    fn start(dir: &Path, ssh: Vec<SshProfile>, secrets: &Arc<Secrets>) -> Rig {
        let dir = dir.join(format!("engine-{}", rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut o = options(&dir, ssh.iter().map(|p| connection(&p.name)).collect(), ssh.clone());
        o.secrets = secrets.clone();
        o.history = None;
        Rig { h: Harness::start(o, Box::new(|_| Answer::Cancel)), ssh, next_test: 0 }
    }

    /// The staged test of the connection behind SSH profile `name`, the user answering as
    /// `typed` says.
    fn test(&mut self, name: &str, typed: Typed<'_>) -> Tested {
        self.test_then(name, typed, None)
    }

    /// [`Rig::test`], with `then` sent right after the answer to the first password question,
    /// while the server still checks that password: as the window sends a change of the kept
    /// secrets the user made just after answering.
    fn test_then(&mut self, name: &str, typed: Typed<'_>, mut then: Option<Command>) -> Tested {
        self.next_test += 1;
        let test = self.next_test;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let typed: Vec<(String, String, bool)> = typed.iter().map(|(p, secret, remember)| (p.to_string(), secret.to_string(), *remember)).collect();
        let log = asked.clone();
        self.h.answer = Box::new(move |kind| {
            let (what, profile, can_remember) = match kind {
                PromptKind::HostKey(_) => return Answer::HostKey(HostKeyDecision::AcceptOnce),
                PromptKind::SshPassword { target, can_remember } => ("password", target.profile.clone(), *can_remember),
                PromptKind::KeyPassphrase { target, can_remember, .. } => ("passphrase", target.profile.clone(), *can_remember),
                other => panic!("unexpected question {other:?}"),
            };
            let answer = match typed.iter().find(|(p, ..)| *p == profile) {
                Some((_, secret, remember)) => Answer::Secret { secret: Secret::new(secret.as_str()), remember: *remember },
                None => Answer::Cancel,
            };
            log.lock().unwrap().push(Asked { what, profile, can_remember });
            answer
        });
        self.h.seen.clear();
        self.h.send(Command::Test { test, connection: Box::new(connection(name)), ssh: self.ssh.clone(), scripts: Vec::new(), password: None });
        let done = if then.is_none() {
            self.h.wait_for(T, |e| matches!(e, Event::TestDone { test: t, .. } if *t == test))
        } else {
            // The harness answers questions on its own; here the answer and what follows it go
            // one right after the other.
            let deadline = std::time::Instant::now() + T;
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match self.h.events.recv_timeout(left).expect("the test ends in time") {
                    Event::Prompt { prompt, kind } => {
                        let password = matches!(kind, PromptKind::SshPassword { .. });
                        let answer = (self.h.answer)(&kind);
                        self.h.send(Command::Answer { prompt, answer });
                        if let Some(cmd) = then.take_if(|_| password) {
                            self.h.send(cmd);
                        }
                    }
                    e @ Event::TestDone { test: t, .. } if t == test => break e,
                    e => self.h.seen.push(e),
                }
            }
        };
        let Event::TestDone { result, .. } = done else { unreachable!() };
        let ssh_login = self.h.seen.iter().any(|e| matches!(e, Event::TestStep { test: t, passed: Stage::SshAuth } if *t == test));
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        Tested { asked, ssh_login, result }
    }
}

/// Whether `secrets` holds exactly `want` under `key`. The secret itself is never printed.
fn holds(secrets: &Secrets, key: &SecretKey, want: &str) -> bool {
    secrets.get(key).is_some_and(|s| s.expose() == want)
}

fn has(secrets: &Secrets, key: &SecretKey) -> bool {
    secrets.get(key).is_some()
}

/// Whether the keyring, not this session's copy, holds `want` under `key` (`None`: nothing). The
/// session's copy is forgotten for the look.
fn keyring_holds(secrets: &Secrets, key: &SecretKey, want: Option<&str>) -> bool {
    secrets.forget_session(key);
    secrets.get(key).map(|s| s.expose().to_string()).as_deref() == want
}

/// The test reached the channel to the database, which the server refuses: the SSH logins
/// before it worked.
fn logged_in(t: &Tested) -> bool {
    t.ssh_login && matches!(&t.result, Err(e) if e.stage == Stage::Channel)
}

/// The SSH login was refused.
fn refused(t: &Tested) -> bool {
    !t.ssh_login && matches!(&t.result, Err(e) if e.stage == Stage::SshAuth)
}

/// A password typed with "Remember" is kept under the profile whose question it answered, once
/// that profile's login worked; the next connect, of a new engine on the same store, logs in
/// with it without asking.
#[test]
fn a_password_is_remembered_under_its_profile_once_its_login_worked() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("pw-bastion"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let ssh = vec![profile("bastion", srv.port, SshAuth::Password)];
    let mut rig = Rig::start(dir.path(), ssh.clone(), &secrets);
    let t = rig.test("bastion", &[("bastion", "pw-bastion", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "bastion", true)]);
    assert!(holds(&secrets, &SecretKey::ssh_password("bastion"), "pw-bastion"), "kept under bastion");
    assert!(!has(&secrets, &SecretKey::key_passphrase("bastion")), "as a password, not a passphrase");
    drop(rig);

    let mut rig = Rig::start(dir.path(), ssh, &secrets);
    let t = rig.test("bastion", &[]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(t.asked.is_empty(), "nothing is asked again: {:?}", t.asked);
}

/// A password the server refused is not kept, though typed with "Remember"; the next connect
/// asks again, and the one that works then is kept.
#[test]
fn a_refused_password_is_not_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("pw-bastion"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let mut rig = Rig::start(dir.path(), vec![profile("bastion", srv.port, SshAuth::Password)], &secrets);
    let t = rig.test("bastion", &[("bastion", "typo", true)]);
    assert!(refused(&t), "{:?}", t.result);
    assert!(!has(&secrets, &SecretKey::ssh_password("bastion")), "a refused password is not kept");

    let t = rig.test("bastion", &[("bastion", "pw-bastion", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "bastion", true)], "asked again");
    assert!(holds(&secrets, &SecretKey::ssh_password("bastion"), "pw-bastion"));
}

/// A remembered password the server refuses (changed since) is asked for once; the one typed
/// then with "Remember" replaces it once it worked.
#[test]
fn a_remembered_password_the_server_refuses_is_replaced_by_the_one_that_worked() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("new-pw"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    secrets.set(&SecretKey::ssh_password("bastion"), Secret::new("old-pw"), true).unwrap();
    let mut rig = Rig::start(dir.path(), vec![profile("bastion", srv.port, SshAuth::Password)], &secrets);
    let t = rig.test("bastion", &[("bastion", "new-pw", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "bastion", true)]);
    assert!(holds(&secrets, &SecretKey::ssh_password("bastion"), "new-pw"), "the one that worked replaced the old one");
}

/// A password typed without "Remember" is not kept; the next connect asks again.
#[test]
fn a_password_typed_without_remember_is_not_kept() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("pw-bastion"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let mut rig = Rig::start(dir.path(), vec![profile("bastion", srv.port, SshAuth::Password)], &secrets);
    let t = rig.test("bastion", &[("bastion", "pw-bastion", false)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(!has(&secrets, &SecretKey::ssh_password("bastion")), "not kept without Remember");
    drop(rig);

    let mut rig = Rig::start(dir.path(), vec![profile("bastion", srv.port, SshAuth::Password)], &secrets);
    let t = rig.test("bastion", &[("bastion", "pw-bastion", false)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "bastion", true)], "asked again");
}

/// A key file's passphrase typed with "Remember" is kept under the profile that logged in with
/// it, once the login worked, and not under another profile that uses the same key file. A
/// wrong one is not kept. The next connect unlocks the key without asking.
#[test]
fn a_passphrase_is_remembered_under_the_profile_that_logged_in_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("id_shared");
    let public = encrypted_key(&key, 3, "phrase");
    let srv = serve(Login::Key(public));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let by_key = |name: &str| SshProfile { key: Some(key.display().to_string()), ..profile(name, srv.port, SshAuth::Key) };
    let ssh = vec![by_key("keyed"), by_key("keyed2")];
    let mut rig = Rig::start(dir.path(), ssh.clone(), &secrets);

    let t = rig.test("keyed", &[("keyed", "wrong-phrase", true)]);
    assert!(refused(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("passphrase", "keyed", true)]);
    assert!(!has(&secrets, &SecretKey::key_passphrase("keyed")), "a passphrase that did not open the key is not kept");

    let t = rig.test("keyed", &[("keyed", "phrase", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(holds(&secrets, &SecretKey::key_passphrase("keyed"), "phrase"), "kept under keyed");
    assert!(!has(&secrets, &SecretKey::key_passphrase("keyed2")), "not under the other profile of the key file");
    assert!(!has(&secrets, &SecretKey::ssh_password("keyed")), "as a passphrase, not a password");
    drop(rig);

    let mut rig = Rig::start(dir.path(), ssh, &secrets);
    let t = rig.test("keyed", &[]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(t.asked.is_empty(), "nothing is asked again: {:?}", t.asked);
}

/// A password the profile does not log in with by itself (it has no key file, so the login
/// goes on as `ssh` would, to a password) cannot be looked up again: the question offers no
/// "Remember", and an answer with it is not kept.
#[test]
fn a_password_that_is_not_the_profiles_own_is_not_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("pw-default"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let mut rig = Rig::start(dir.path(), vec![profile("plain", srv.port, SshAuth::Key)], &secrets);
    let t = rig.test("plain", &[("plain", "pw-default", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "plain", false)]);
    assert!(!has(&secrets, &SecretKey::ssh_password("plain")) && !has(&secrets, &SecretKey::key_passphrase("plain")));
}

/// A jump chain of two servers, each asking for its own password: each question names its
/// own profile, and each password is kept under it.
#[test]
fn each_hop_of_a_jump_chain_keeps_its_own_password() {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, ssh, _srv) = chain();
    let mut rig = Rig::start(dir.path(), ssh.clone(), &secrets);
    let t = rig.test("inner", &[("outer", "pw-outer", true), ("inner", "pw-inner", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "outer", true), asked("password", "inner", true)]);
    assert!(holds(&secrets, &SecretKey::ssh_password("outer"), "pw-outer"), "the outer hop's under outer");
    assert!(holds(&secrets, &SecretKey::ssh_password("inner"), "pw-inner"), "the inner hop's under inner");
    drop(rig);

    let mut rig = Rig::start(dir.path(), ssh, &secrets);
    let t = rig.test("inner", &[]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(t.asked.is_empty(), "nothing is asked again: {:?}", t.asked);
}

/// B15: the outer hop logged in and the inner one was refused. The outer hop's password, which
/// worked, is kept; the inner one's is not. The next connect asks for the inner one only.
#[test]
fn a_hop_that_logged_in_keeps_its_password_when_the_next_one_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (secrets, ssh, _srv) = chain();
    let mut rig = Rig::start(dir.path(), ssh.clone(), &secrets);
    let t = rig.test("inner", &[("outer", "pw-outer", true), ("inner", "typo", true)]);
    assert!(refused(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "outer", true), asked("password", "inner", true)]);
    assert!(holds(&secrets, &SecretKey::ssh_password("outer"), "pw-outer"), "the hop that logged in keeps its password");
    assert!(!has(&secrets, &SecretKey::ssh_password("inner")), "the refused one is not kept");
    drop(rig);

    let mut rig = Rig::start(dir.path(), ssh, &secrets);
    let t = rig.test("inner", &[("inner", "pw-inner", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "inner", true)], "only the inner hop is asked");
    assert!(holds(&secrets, &SecretKey::ssh_password("inner"), "pw-inner"));
}

/// A jump chain: `outer`, a server on a loopback port with the password `pw-outer`, and
/// `inner`, reached through it, with `pw-inner`. The store, the profiles, and the server.
fn chain() -> (Arc<Secrets>, Vec<SshProfile>, Server) {
    let inner = server::Spec::new(Login::Password("pw-inner"));
    let srv = Server::start(server::Spec::new(Login::Password("pw-outer")).through(inner));
    let outer = profile("outer", srv.port, SshAuth::Password);
    let inner = SshProfile { host: INNER.into(), port: Some(22), jump: Some("outer".into()), ..profile("inner", 0, SshAuth::Password) };
    (Arc::new(Secrets::session_only("tests")), vec![outer, inner], srv)
}

/// B16: two profiles log in to the same host, port and user. The question names the one of the
/// connection that asked, and its password is kept under that one alone; the other profile's
/// connect asks under its own name.
#[test]
fn a_password_for_a_host_two_profiles_share_is_kept_under_the_one_that_asked() {
    let dir = tempfile::tempdir().unwrap();
    let srv = serve(Login::Password("pw-twin"));
    let secrets = Arc::new(Secrets::session_only("tests"));
    let ssh = vec![profile("twin1", srv.port, SshAuth::Password), profile("twin2", srv.port, SshAuth::Password)];
    let mut rig = Rig::start(dir.path(), ssh, &secrets);
    let t = rig.test("twin1", &[("twin1", "pw-twin", true)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "twin1", true)]);
    assert!(holds(&secrets, &SecretKey::ssh_password("twin1"), "pw-twin"), "kept under twin1");
    assert!(!has(&secrets, &SecretKey::ssh_password("twin2")), "not under twin2");

    let t = rig.test("twin2", &[("twin2", "pw-twin", false)]);
    assert!(logged_in(&t), "{:?}", t.result);
    assert_eq!(t.asked, [asked("password", "twin2", true)], "twin2 asks under its own name");
    assert!(!has(&secrets, &SecretKey::ssh_password("twin2")));
}

/// A server that takes its time over the password, and a slow keyring (as one waiting for the
/// desktop to unlock it), with an engine for the SSH profile `bastion` on that server.
fn slow_bastion(dir: &Path) -> (Server, Arc<Secrets>, Rig) {
    let srv = Server::start(server::Spec { checks_for: Duration::from_millis(600), ..server::Spec::new(Login::Password("pw-bastion")) });
    let secrets = Arc::new(Secrets::slow_keyring(Duration::from_millis(150)));
    let rig = Rig::start(dir, vec![profile("bastion", srv.port, SshAuth::Password)], &secrets);
    (srv, secrets, rig)
}

/// B27 for the engine's own "Remember": a password answered with it during a login, and the
/// profile renamed right after, while the server still checks the password and the keyring
/// takes its time. Once the login worked, the password is under the new name, in the keyring and
/// for the session, and nothing is left under the old one. Kept on a way of its own, the
/// password went in under the old name after the rename had found nothing to move.
#[test]
fn a_password_remembered_during_a_login_follows_a_rename_made_right_after() {
    let dir = tempfile::tempdir().unwrap();
    let (_srv, secrets, mut rig) = slow_bastion(dir.path());
    let (from, to) = (SecretKey::ssh_password("bastion"), SecretKey::ssh_password("gateway"));
    let rename = Command::Secret(SecretOp::Rename { from: from.clone(), to: to.clone() });
    let t = rig.test_then("bastion", &[("bastion", "pw-bastion", true)], Some(rename));
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(holds(&secrets, &to, "pw-bastion"), "the session's copy is under the new name");
    // The engine makes the keyring's changes before it stops.
    drop(rig);
    assert!(keyring_holds(&secrets, &to, Some("pw-bastion")), "the keyring holds it under the new name");
    assert!(keyring_holds(&secrets, &from, None), "and nothing under the old one");
}

/// As above, with the profile's password deleted right after the answer (its host changed): once
/// the login worked, nothing is kept, in the keyring or for the session.
#[test]
fn a_password_remembered_during_a_login_goes_with_a_delete_made_right_after() {
    let dir = tempfile::tempdir().unwrap();
    let (_srv, secrets, mut rig) = slow_bastion(dir.path());
    let key = SecretKey::ssh_password("bastion");
    let t = rig.test_then("bastion", &[("bastion", "pw-bastion", true)], Some(Command::Secret(SecretOp::Delete(key.clone()))));
    assert!(logged_in(&t), "{:?}", t.result);
    assert!(!has(&secrets, &key), "nothing for the session");
    drop(rig);
    assert!(keyring_holds(&secrets, &key, None), "nothing in the keyring");
}

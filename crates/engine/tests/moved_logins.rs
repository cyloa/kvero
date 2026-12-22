//! A kept password goes only where it was given for (`kvero_core::targets`): once
//! `connections.toml` names another server for a connection or an SSH profile, the user is
//! asked, and the question says where the kept one was given for and where the login goes now.
//!
//! The servers run inside the test, on loopback ports (no Docker): a PostgreSQL server that only
//! takes logins and writes down the passwords it is sent, and the SSH servers of
//! `common/ssh_server.rs`. Each test's keyring is one in memory. No password is ever printed,
//! only compared.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::ssh_server::{Login, Server, Spec};
use common::{Harness, options};
use kvero_core::assist::check::Purpose;
use kvero_core::config::{Connection, DbAuth, McpAccess, SshAuth, SshProfile, TlsMode};
use kvero_core::driver::{DbError, Engine as Kind, Obstacle, Stage};
use kvero_core::secrets::{Secret, SecretKey, Secrets};
use kvero_engine::{Answer, Command, Event, HistorySource, HostKeyDecision, PromptKind, ssh_place};

const T: Duration = Duration::from_secs(30);

/// A server that speaks as much of PostgreSQL's protocol as a login by password takes: it lets
/// in `right`, and closes the connection right after. Without TLS.
struct Postgres {
    port: u16,
    got: Arc<Mutex<Vec<String>>>,
}

impl Postgres {
    fn start(right: &'static str) -> Postgres {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = Arc::new(Mutex::new(Vec::new()));
        let log = got.clone();
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || Postgres::login(s, right, &log));
            }
        });
        Postgres { port, got }
    }

    fn login(mut s: TcpStream, right: &str, log: &Mutex<Vec<String>>) -> std::io::Result<()> {
        let body = |s: &mut TcpStream| {
            let mut len = [0; 4];
            s.read_exact(&mut len)?;
            let mut body = vec![0; u32::from_be_bytes(len) as usize - 4];
            s.read_exact(&mut body).map(|()| body)
        };
        // The client asks for TLS first, unless its mode is `off`.
        if body(&mut s)? == 80_877_103u32.to_be_bytes() {
            s.write_all(b"N")?;
            body(&mut s)?;
        }
        s.write_all(b"R\0\0\0\x08\0\0\0\x03")?;
        let mut kind = [0];
        s.read_exact(&mut kind)?;
        let password = String::from_utf8(body(&mut s)?).unwrap().trim_end_matches('\0').to_string();
        let ok = password == right;
        log.lock().unwrap().push(password);
        if ok {
            s.write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
        } else {
            let error = b"SFATAL\0C28P01\0Mpassword authentication failed\0\0";
            s.write_all(&[b"E", &(error.len() as u32 + 4).to_be_bytes()[..], error].concat())
        }
    }

    /// Whether every password sent since the last look was `want` (`None`: none was sent).
    fn got_only(&self, want: Option<&str>) -> bool {
        let got = std::mem::take(&mut *self.got.lock().unwrap());
        got.is_empty() == want.is_none() && got.iter().all(|p| Some(p.as_str()) == want)
    }
}

/// The connection `shop` to the server at `port`.
fn shop(port: u16) -> Connection {
    let mut c = Connection::new(Kind::Postgres);
    (c.id, c.name, c.host, c.port, c.user) = ("shop".into(), "Shop".into(), Some("127.0.0.1".into()), Some(port), Some("app".into()));
    (c.tls, c.mcp) = (Some(TlsMode::Off), McpAccess::Run);
    c
}

/// An engine with its files in `dir`, and what the user answers and is told.
struct Kvero {
    h: Harness,
    tab: u64,
    /// Of each password question, why the kept password was not used.
    said: Arc<Mutex<Vec<Option<String>>>>,
    /// What the user types, and whether "Remember" is ticked; none cancels.
    typed: Arc<Mutex<Option<(&'static str, bool)>>>,
}

impl Kvero {
    fn start(dir: &Path, connections: Vec<Connection>, ssh: Vec<SshProfile>, secrets: &Arc<Secrets>) -> Kvero {
        let mut o = options(dir, connections, ssh);
        (o.secrets, o.history) = (secrets.clone(), None);
        let (said, typed) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(None)));
        let (log, answer) = (said.clone(), typed.clone());
        let answers = move |kind: &PromptKind| {
            log.lock().unwrap().push(match kind {
                PromptKind::HostKey(_) => return Answer::HostKey(HostKeyDecision::AcceptOnce),
                PromptKind::DatabasePassword { place, .. } => place.moved_text("saved password"),
                PromptKind::SshPassword { target, .. } => ssh_place(target).expect("the profile's own password").moved_text("saved SSH password"),
                other => panic!("unexpected question {other:?}"),
            });
            match *answer.lock().unwrap() {
                Some((secret, remember)) => Answer::Secret { secret: Secret::new(secret), remember },
                None => Answer::Cancel,
            }
        };
        Kvero { h: Harness::start(o, Box::new(answers)), tab: 0, said, typed }
    }

    /// The file changed: the app tells the engine of the profiles as they are now.
    fn file(&self, connections: Vec<Connection>, ssh: Vec<SshProfile>) {
        let settings = self.h.default_settings();
        self.h.send(Command::SetConfig { connections, ssh, scripts: Vec::new(), settings, script_scopes: Vec::new() });
    }

    fn types(&self, answer: Option<(&'static str, bool)>) {
        *self.typed.lock().unwrap() = answer;
    }

    /// Connects `id` in a new tab: the questions' notes, and the error, as no session here lasts.
    fn connect(&mut self, id: &str) -> (Vec<Option<String>>, DbError) {
        self.tab += 1;
        self.h.open(self.tab, id);
        let e = self.h.run(self.tab, "SELECT 1", false).summary.error.expect("no session lasts");
        (std::mem::take(&mut *self.said.lock().unwrap()), e)
    }

    /// The same for an MCP tab.
    fn connect_mcp(&mut self, id: &str) -> (Vec<Option<String>>, DbError) {
        self.tab += 1;
        let (tab, run) = (self.tab, self.h.run_id());
        self.h.send(Command::OpenMcp { tab, session: 0, connection: id.into() });
        self.h.send(Command::McpRun { tab, run, sql: "SELECT 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
        let e = self.h.collect(tab, false, T).summary.error.expect("no session lasts");
        (std::mem::take(&mut *self.said.lock().unwrap()), e)
    }
}

/// Secrets with `password` in the keyring under `key`, from before there was a record of the
/// servers they are for.
fn keyring(key: &SecretKey, password: &str) -> Arc<Secrets> {
    let secrets = Arc::new(Secrets::memory_keyring());
    secrets.set(key, Secret::new(password), true).unwrap();
    secrets.forget_session(key);
    secrets
}

fn given(from: u16, to: u16) -> Option<String> {
    Some(format!("The saved password was given for app@127.0.0.1:{from}, and the login now goes to app@127.0.0.1:{to}. It was not sent there."))
}

/// The first start takes over the passwords kept before there was a record: nobody is asked.
/// Once the file names another server, that one does not get the kept password, whether the
/// file changed while Kvero runs or before it started; the one answered there is that server's.
#[test]
fn a_kept_password_goes_only_to_the_server_it_was_given_for() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (Postgres::start("kept"), Postgres::start("theirs"));
    let key = SecretKey::database("shop");
    let secrets = keyring(&key, "kept");
    let mut k = Kvero::start(dir.path(), vec![shop(old.port)], Vec::new(), &secrets);
    assert_eq!(k.connect("shop").0, [], "the upgrade asks nothing");
    assert!(old.got_only(Some("kept")));

    k.file(vec![shop(new.port)], Vec::new());
    let (said, e) = k.connect("shop");
    assert_eq!(said, [given(old.port, new.port)]);
    assert_eq!(e.message, "no password was given");
    assert!(new.got_only(None), "the kept password stays here");
    drop(k);

    secrets.forget_session(&key);
    let mut k = Kvero::start(dir.path(), vec![shop(new.port)], Vec::new(), &secrets);
    assert_eq!(k.connect("shop").0, [given(old.port, new.port)], "nor after a restart");
    k.types(Some(("theirs", false)));
    assert_eq!(k.connect("shop").0, [given(old.port, new.port)]);
    assert!(new.got_only(Some("theirs")));
    assert_eq!(k.connect("shop").0, [], "answered for this session");
    drop(k);

    secrets.forget_session(&key);
    let mut k = Kvero::start(dir.path(), vec![shop(new.port)], Vec::new(), &secrets);
    k.types(Some(("theirs", true)));
    assert_eq!(k.connect("shop").0, [given(old.port, new.port)], "the keyring's was not replaced, and is still the old server's");
    drop(k);

    secrets.forget_session(&key);
    let mut k = Kvero::start(dir.path(), vec![shop(new.port)], Vec::new(), &secrets);
    assert_eq!(k.connect("shop").0, [], "remembered for the new server");
    assert!(new.got_only(Some("theirs")));
    assert!(old.got_only(None));
    k.file(vec![shop(old.port)], Vec::new());
    k.types(None);
    assert_eq!(k.connect("shop").0, [given(new.port, old.port)]);
    assert!(old.got_only(None));
}

/// A stricter TLS mode asks nothing, and is what the password is for from then on. A connection
/// that came with the file later has no password it was given for: one kept under its id asks.
#[test]
fn stricter_tls_asks_nothing_and_a_password_without_a_server_does() {
    let dir = tempfile::tempdir().unwrap();
    let server = Postgres::start("kept");
    let key = SecretKey::database("shop");
    let secrets = keyring(&key, "kept");
    let with = |tls| Connection { tls: Some(tls), ..shop(server.port) };
    let mut k = Kvero::start(dir.path(), vec![with(TlsMode::Off)], Vec::new(), &secrets);
    k.file(vec![with(TlsMode::Prefer)], Vec::new());
    assert_eq!(k.connect("shop").0, []);
    assert!(server.got_only(Some("kept")));
    k.file(vec![with(TlsMode::Off)], Vec::new());
    let said = k.connect("shop").0;
    let text = said[0].as_deref().unwrap();
    assert!(said.len() == 1 && text.contains(" with TLS mode prefer, and ") && text.contains(" with TLS mode off. "), "{said:?}");
    assert!(server.got_only(None));

    secrets.set(&SecretKey::database("late"), Secret::new("kept"), true).unwrap();
    k.file(vec![Connection { id: "late".into(), ..shop(server.port) }], Vec::new());
    let said = k.connect("late").0;
    assert_eq!(said, [Some(format!("Kvero has no record of the server the saved password was given for. It was not sent to 127.0.0.1:{}.", server.port))]);
    assert!(server.got_only(None));
}

/// An MCP tab's connect asks nothing about it: it is refused, in words that name both servers,
/// until the user answered in a tab of their own.
#[test]
fn an_mcp_tab_is_refused_until_the_user_logged_in_there() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (Postgres::start("kept"), Postgres::start("theirs"));
    let secrets = keyring(&SecretKey::database("shop"), "kept");
    let mut k = Kvero::start(dir.path(), vec![shop(old.port)], Vec::new(), &secrets);
    k.file(vec![shop(new.port)], Vec::new());
    k.types(Some(("theirs", false)));
    let (said, e) = k.connect_mcp("shop");
    assert_eq!(said, []);
    let why = format!("{} Open the connection in Kvero once to log in there.", given(old.port, new.port).unwrap());
    assert_eq!((e.stage, e.message.as_str(), e.obstacle), (Stage::Login, why.as_str(), Some(Obstacle::GivenElsewhere)));
    assert!(new.got_only(None));

    assert_eq!(k.connect("shop").0.len(), 1);
    assert_eq!(k.connect_mcp("shop").0, []);
    assert!(new.got_only(Some("theirs")));
}

/// The test of a connection's form goes where the user typed, with the password kept for the
/// connection as it is saved; not when the file moved that connection before the form opened.
#[test]
fn a_forms_test_takes_the_password_kept_for_the_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (Postgres::start("kept"), Postgres::start("kept"));
    let secrets = keyring(&SecretKey::database("shop"), "kept");
    let mut k = Kvero::start(dir.path(), vec![shop(old.port)], Vec::new(), &secrets);
    let test = |k: &mut Kvero, test: u64| {
        k.h.send(Command::Test { test, connection: Box::new(shop(new.port)), ssh: Vec::new(), scripts: Vec::new(), password: None });
        k.h.wait_for(T, |e| matches!(e, Event::TestDone { .. }));
        std::mem::take(&mut *k.said.lock().unwrap())
    };
    assert_eq!(test(&mut k, 1), []);
    assert!(new.got_only(Some("kept")));
    k.file(vec![shop(new.port)], Vec::new());
    assert_eq!(test(&mut k, 2), [given(old.port, new.port)]);
    assert!(new.got_only(None));
}

/// An SSH profile's password too, also when only a host on the way to it changed. Every server
/// here would let the kept password in, so a login nobody was asked about would be one with it.
#[test]
fn a_kept_ssh_password_goes_only_to_the_host_it_was_given_for() {
    let dir = tempfile::tempdir().unwrap();
    let server = || Server::start(Spec::new(Login::Password("kept")).through(Spec::new(Login::Password("inner"))));
    let (old, new) = (server(), server());
    let profile = |name: &str, host: &str, port, jump: Option<&str>| SshProfile {
        name: name.into(),
        host: host.into(),
        user: Some("tester".into()),
        port: Some(port),
        auth: SshAuth::Password,
        jump: jump.map(Into::into),
        ..SshProfile::default()
    };
    let ssh = |port| vec![profile("jump", "127.0.0.1", port, None), profile("inner", common::ssh_server::INNER, 22, Some("jump"))];
    let through = |id: &str| Connection { id: id.into(), ssh: Some(id.into()), ..shop(5432) };
    let connections = vec![through("jump"), through("inner")];
    let (jump, inner) = (SecretKey::ssh_password("jump"), SecretKey::ssh_password("inner"));
    let secrets = keyring(&jump, "kept");
    secrets.set(&inner, Secret::new("inner"), true).unwrap();
    secrets.forget_session(&inner);
    let start = |port| Kvero::start(dir.path(), connections.clone(), ssh(port), &secrets);
    let mut k = start(old.port);
    let (said, e) = k.connect("inner");
    assert_eq!((said, e.stage), (Vec::new(), Stage::Channel), "both hosts let it in: {}", e.message);
    drop(k);

    let mut k = start(new.port);
    let (said, e) = k.connect_mcp("jump");
    assert_eq!((said, e.stage, e.obstacle), (Vec::new(), Stage::SshAuth, Some(Obstacle::GivenElsewhere)), "{}", e.message);
    let moved = format!(
        "The saved SSH password was given for tester@127.0.0.1:{}, and the login now goes to tester@127.0.0.1:{}. It was not sent there.",
        old.port, new.port
    );
    let (said, e) = k.connect("jump");
    assert_eq!((said, e.stage), (vec![Some(moved.clone())], Stage::SshAuth), "{}", e.message);

    k.types(Some(("kept", true)));
    let (said, e) = k.connect("jump");
    assert_eq!((said, e.stage), (vec![Some(moved)], Stage::Channel), "{}", e.message);
    k.types(None);
    let (said, e) = k.connect("inner");
    let way = |port| format!("tester@inner.test:22 through tester@127.0.0.1:{port}");
    let moved = format!("The saved SSH password was given for {}, and the login now goes to {}. It was not sent there.", way(old.port), way(new.port));
    assert_eq!((said, e.stage), (vec![Some(moved)], Stage::SshAuth), "{}", e.message);
    drop(k);

    secrets.forget_session(&jump);
    let (said, e) = start(new.port).connect_mcp("jump");
    assert_eq!((said, e.stage), (Vec::new(), Stage::Channel), "remembered for the new host: {}", e.message);
}

/// An Entra ID token for a server that is not one of Azure SQL's own: neither does the Azure CLI
/// run nor does anything go to the server before the user said yes, and an MCP tab is refused.
/// "Yes" holds for the next start too. (A Windows login's question is in `src/handover.rs`: the
/// login itself is made on Windows only.)
#[cfg(unix)]
#[test]
fn an_entra_token_goes_to_another_server_only_with_the_users_word() {
    let dir = tempfile::tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let called = || server.accept().is_ok();
    let (az, runs) = (dir.path().join("az"), dir.path().join("az-runs"));
    let script = format!("#!/bin/sh\necho run >> '{}'\necho '{{\"accessToken\": \"a.b.c\", \"tokenType\": \"Bearer\"}}'\n", runs.display());
    std::fs::write(&az, script).unwrap();
    kvero_platform::process::make_executable(&az).unwrap();
    let mut c = Connection::new(Kind::Mssql);
    (c.id, c.name, c.host, c.port) = ("erp".into(), "ERP".into(), Some("localhost".into()), Some(server.local_addr().unwrap().port()));
    (c.auth, c.mcp) = (DbAuth::EntraCli, McpAccess::Run);
    let start = |allow: bool| {
        let mut o = options(dir.path(), vec![c.clone()], Vec::new());
        o.settings.azure_cli = Some(az.display().to_string());
        let answers = move |kind: &PromptKind| match kind {
            PromptKind::HandOver { .. } if allow => Answer::Allow { remember: false },
            _ => Answer::Cancel,
        };
        Harness::start(o, Box::new(answers))
    };
    let asked = |h: &Harness| h.asked.iter().filter(|a| *a == "entra-cli login of ERP at localhost").count();

    let mut h = start(false);
    h.open(1, "erp");
    let e = h.run(1, "SELECT 1", false).summary.error.expect("not allowed");
    assert_eq!((e.stage, e.message.as_str(), asked(&h)), (Stage::Token, "the login was not allowed to go to localhost", 1));
    let run = h.run_id();
    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "erp".into() });
    h.send(Command::McpRun { tab: 7, run, sql: "SELECT 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
    let e = h.collect(7, false, T).summary.error.expect("not allowed");
    assert_eq!((e.stage, e.obstacle, asked(&h)), (Stage::Token, Some(Obstacle::GivenElsewhere), 1), "{}", e.message);
    assert!(!runs.exists() && !called(), "no token was asked for, and nobody called");
    drop(h);

    for questions in [1, 0] {
        let mut h = start(true);
        h.open(1, "erp");
        // The server here never answers: given up once it was called.
        h.send_run(1, "SELECT 1");
        let deadline = Instant::now() + T;
        while !called() {
            assert!(Instant::now() < deadline, "the login goes on");
            h.next(Duration::from_millis(10));
        }
        assert_eq!((runs.exists(), asked(&h)), (true, questions));
        std::fs::remove_file(&runs).unwrap();
    }
}

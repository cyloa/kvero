//! What the engine's SSH questions show of where they are asked (S26, S27): every question
//! carries the whole way of the connection that asks, from the first jump host to the
//! database, the asking host marked; and a host key that changed says when the app trusted the
//! key on record, from the record the app keeps of the keys the user trusted and saved.
//!
//! Checked against SSH servers that run inside the test (`common::ssh_server`, on loopback
//! ports; no Docker): a bastion, a jump host behind it and the SSH host behind that, two jumps
//! deep. Every connect is the connection form's staged test of a PostgreSQL connection behind
//! the innermost host, which refuses the channel to the database, so a test ends at its channel
//! stage once every login worked, or at the host key stage. Secrets live in memory only.

mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::ssh_server::{Login, Server, Spec};
use common::{Harness, options};
use kvero_core::assist::shape::DescribeScope;
use kvero_core::config::{Connection, SshAuth, SshProfile};
use kvero_core::driver::{DbError, Engine as Kind, HostKeyFailure, Stage};
use kvero_core::schema::SchemaRequest;
use kvero_core::secrets::{Secret, Secrets};
use kvero_engine::{Answer, ChainHop, Command, Destination, Event, HopChain, HostKeyDecision, PromptKind, SessionInfo};

const T: Duration = Duration::from_secs(30);

/// The chain of servers: `bastion` on a loopback port, `mid.test` behind it, `target.test`
/// behind that, each with its own password. `target_key` is the seed of the innermost host's
/// key: another seed is that host reinstalled.
fn servers(target_key: u8) -> Server {
    let target = Spec { name: "target.test", host_key: target_key, ..Spec::new(Login::Password("pw-target")) };
    let mid = Spec { name: "mid.test", ..Spec::new(Login::Password("pw-mid")) }.through(target);
    Server::start(Spec::new(Login::Password("pw-bastion")).through(mid))
}

/// The SSH profiles of [`servers`] listening at `port`: `target` jumps through `mid`, which
/// jumps through `bastion`.
fn profiles(port: u16) -> Vec<SshProfile> {
    let p = |name: &str, host: &str, port: u16, jump: Option<&str>| SshProfile {
        name: name.into(),
        host: host.into(),
        user: Some("tester".into()),
        port: Some(port),
        auth: SshAuth::Password,
        key: None,
        jump: jump.map(str::to_string),
        via: Default::default(),
        before: None,
    };
    vec![p("bastion", "127.0.0.1", port, None), p("mid", "mid.test", 22, Some("bastion")), p("target", "target.test", 22, Some("mid"))]
}

/// The PostgreSQL connection "Shop" behind `target`; the server refuses the channel to it.
fn shop() -> Connection {
    let mut c = Connection::new(Kind::Postgres);
    c.id = "shop".into();
    c.name = "Shop".into();
    c.ssh = Some("target".into());
    c.host = Some("db.test".into());
    c.port = Some(5432);
    c.user = Some("u".into());
    c
}

/// Runs the staged test of [`shop`] on an engine with its files in `dir` and the profiles of
/// servers at `port`, answering every host key with `host_key` and every password with the
/// right one. The questions asked, in order, and how the test ended.
fn test_shop(dir: &Path, port: u16, host_key: HostKeyDecision) -> (Vec<PromptKind>, Result<SessionInfo, DbError>) {
    let ssh = profiles(port);
    let mut o = options(dir, vec![shop()], ssh.clone());
    o.secrets = Arc::new(Secrets::session_only("tests"));
    o.history = None;
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let mut h = Harness::start(
        o,
        Box::new(move |kind| {
            log.lock().unwrap().push(kind.clone());
            match kind {
                PromptKind::HostKey(_) => Answer::HostKey(host_key),
                PromptKind::SshPassword { target, .. } => Answer::Secret { secret: Secret::new(format!("pw-{}", target.profile).as_str()), remember: false },
                other => panic!("unexpected question {other:?}"),
            }
        }),
    );
    h.send(Command::Test { test: 1, connection: Box::new(shop()), ssh, scripts: Vec::new(), password: None });
    let Event::TestDone { result, .. } = h.wait_for(T, |e| matches!(e, Event::TestDone { test: 1, .. })) else { unreachable!() };
    drop(h);
    let asked = std::mem::take(&mut *asked.lock().unwrap());
    (asked, result)
}

/// What the user is asked, each question with the MCP client it names, when the connection's
/// schema session opens for `client`'s request, or for the user's own load without one. The
/// session never opens: the server refuses the channel to the database.
fn asked_for(client: Option<&str>) -> Vec<(Option<String>, PromptKind)> {
    let dir = tempfile::tempdir().unwrap();
    let srv = servers(7);
    let mut o = options(dir.path(), vec![shop()], profiles(srv.port));
    o.secrets = Arc::new(Secrets::session_only("tests"));
    o.history = None;
    let answer = |kind: &PromptKind| match kind {
        PromptKind::HostKey(_) => Answer::HostKey(HostKeyDecision::AcceptOnce),
        PromptKind::SshPassword { target, .. } => Answer::Secret { secret: Secret::new(format!("pw-{}", target.profile).as_str()), remember: false },
        other => panic!("unexpected question {other:?}"),
    };
    let own = Arc::new(Mutex::new(Vec::new()));
    let log = own.clone();
    let mut h = Harness::start(
        o,
        Box::new(move |kind| {
            log.lock().unwrap().push((None, kind.clone()));
            answer(kind)
        }),
    );
    let connection = "shop".to_string();
    match client {
        Some(client) => {
            let command = Box::new(Command::Describe { job: 1, connection, scope: DescribeScope::new(&shop(), None, 0) });
            h.send(Command::ForClient { client: client.into(), command });
        }
        None => h.send(Command::LoadSchema { connection, request: SchemaRequest::Databases }),
    }
    let mut asked = Vec::new();
    loop {
        match h.next(T).expect("the connect ends") {
            Event::ClientPrompt { client, prompt, kind } => {
                h.send(Command::Answer { prompt, answer: answer(&kind) });
                asked.push((Some(client), kind));
            }
            Event::Described { result: Err(e), .. } | Event::Schema { result: Err(e), .. } => {
                assert_eq!(e.stage, Stage::Channel, "every login worked: {e:?}");
                break;
            }
            _ => {}
        }
    }
    drop(h);
    asked.append(&mut own.lock().unwrap());
    asked
}

/// The connect a request of an MCP client opens asks what any connect does, and each question,
/// the SSH hosts' too, names the client. A connect of the user's names none.
#[test]
fn a_connect_for_an_mcp_client_says_so_in_every_question() {
    let what = ["host key", "password", "host key", "password", "host key", "password"];
    for client in [Some("claude-code"), None] {
        let asked = asked_for(client);
        assert_eq!(asked.iter().map(|(_, kind)| shown(kind).0).collect::<Vec<_>>(), what);
        assert!(asked.iter().all(|(named, _)| named.as_deref() == client), "{:?}", asked.iter().map(|(c, _)| c).collect::<Vec<_>>());
    }
}

/// The SSH hosts of the chain of [`profiles`] as the questions show them.
fn hops(port: u16) -> Vec<ChainHop> {
    let hop = |profile: &str, host: &str, port: u16| ChainHop { profile: profile.into(), user: "tester".into(), host: host.into(), port };
    vec![hop("bastion", "127.0.0.1", port), hop("mid", "mid.test", 22), hop("target", "target.test", 22)]
}

/// A question as the test compares it: what it asks, of which profile, and its chain without
/// the engine's own note.
fn shown(kind: &PromptKind) -> (&'static str, String, HopChain) {
    let chain = |c: &HopChain| HopChain { note: None, ..c.clone() };
    match kind {
        PromptKind::HostKey(k) => ("host key", k.chain.asking_hop().map(|h| h.profile.clone()).unwrap_or_default(), chain(&k.chain)),
        PromptKind::SshPassword { target, .. } => ("password", target.profile.clone(), chain(&target.chain)),
        other => panic!("unexpected question {other:?}"),
    }
}

/// S26: every question of a connection two jumps deep shows the whole way, from the bastion
/// through the jump host to the SSH host and the database behind it by the connection's name,
/// the host that asks marked: the bastion's questions first, the innermost host's host key
/// question two jumps deep last but one. Before, a question named only the host that asked.
#[test]
fn every_question_two_jumps_deep_shows_the_whole_chain() {
    let dir = tempfile::tempdir().unwrap();
    let srv = servers(7);
    let (asked, result) = test_shop(dir.path(), srv.port, HostKeyDecision::AcceptOnce);
    assert!(matches!(&result, Err(e) if e.stage == Stage::Channel), "every login worked: {result:?}");
    let to = Some(Destination { host: "db.test".into(), port: 5432, name: "Shop".into() });
    let chain = |asking| HopChain { hops: hops(srv.port), asking, to: to.clone(), note: None };
    let want = [
        ("host key", "bastion".to_string(), chain(0)),
        ("password", "bastion".to_string(), chain(0)),
        ("host key", "mid".to_string(), chain(1)),
        ("password", "mid".to_string(), chain(1)),
        ("host key", "target".to_string(), chain(2)),
        ("password", "target".to_string(), chain(2)),
    ];
    assert_eq!(asked.iter().map(shown).collect::<Vec<_>>(), want);
    // The host key question names the host whose key it is, the one its chain marks.
    let PromptKind::HostKey(deep) = &asked[4] else { unreachable!() };
    assert_eq!((deep.host.as_str(), deep.port), ("target.test", 22));
}

/// S27: a key the user trusts and saves in the app is noted with the time. When the innermost
/// host, two jumps deep, is reinstalled, the connection fails at its host key, and the error
/// says when the key on record was trusted, next to that key's fingerprint.
#[test]
fn a_changed_key_two_jumps_deep_says_when_the_app_trusted_the_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let before = now();
    {
        let srv = servers(7);
        let (asked, result) = test_shop(dir.path(), srv.port, HostKeyDecision::AcceptAndSave);
        assert!(matches!(&result, Err(e) if e.stage == Stage::Channel), "{result:?}");
        assert_eq!(asked.iter().filter(|k| matches!(k, PromptKind::HostKey(_))).count(), 3);
    }
    let after = now();
    let record = std::fs::read_to_string(dir.path().join("trusted-host-keys")).expect("the record is written");
    assert_eq!(record.lines().count(), 3, "one line a key saved: {record}");
    assert!(record.lines().any(|l| l.contains(" target.test SHA256:")), "{record}");

    let srv = servers(9);
    let (asked, result) = test_shop(dir.path(), srv.port, HostKeyDecision::AcceptAndSave);
    // The bastion listens on a new port, so its key is asked about again; the jump host is
    // known, and the reinstalled host fails.
    assert_eq!(asked.iter().filter(|k| matches!(k, PromptKind::HostKey(_))).count(), 1);
    let e = result.expect_err("the changed key stops the connection");
    assert_eq!(e.stage, Stage::HostKey, "{e:?}");
    let old = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
    let old = old.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string();
    match e.host_key.as_deref() {
        Some(HostKeyFailure::Changed { host, trusted, trusted_added: Some(added), .. }) => {
            assert_eq!((host.as_str(), trusted.as_deref()), ("target.test", Some(old.as_str())));
            assert!((before..=after).contains(added), "{before} <= {added} <= {after}");
        }
        other => panic!("{other:?}"),
    }
}

//! Tests of the session manager's slots that need no SSH server.

use std::path::Path;
use std::sync::Arc;

use super::*;
use crate::prompt::HostKeyDecision;
use crate::testing::ScriptedPrompter;

fn manager() -> SshManager {
    let env = SshEnv { local_user: "tester".into(), ..SshEnv::isolated(Path::new("/nonexistent")) };
    // These tests open no session, so nothing is ever asked.
    SshManager::new(env, SshOptions::default(), Arc::new(ScriptedPrompter::new(HostKeyDecision::Reject)))
}

/// B7: a lease takes its profile's slot out of the map and then waits for the slot's lock;
/// once connected, it puts the new session in that slot. A `disconnect` (or `close_all`) in
/// between empties the slot and leaves it in the map, as the reaper and the lease do. Taken out
/// of the map, the slot would get the session where `disconnect`, `close_all`, `is_open` and
/// the next lease never look: it would stay open while its streams last, and the next lease
/// would open a second one.
#[tokio::test(flavor = "current_thread")]
async fn disconnect_leaves_the_slot_that_a_lease_holds_in_the_map() {
    let m = manager();
    let held = m.slot("main");
    m.disconnect("main").await;
    assert!(Arc::ptr_eq(&held, &m.slot("main")), "disconnect took the slot out of the map");
    m.close_all().await;
    assert!(Arc::ptr_eq(&held, &m.slot("main")), "close_all took the slot out of the map");
    assert!(!m.is_open("main").await);
}

/// Profiles named `names`, each jumping through the next: the first is the target.
fn chain(names: &[&str]) -> SshProfile {
    let mut built: Option<SshProfile> = None;
    for n in names.iter().rev() {
        let mut p = SshProfile::new(*n, format!("{n}.invalid"), crate::SshAuth::Agent);
        p.jump = built.take().map(Box::new);
        built = Some(p);
    }
    built.expect("at least one name")
}

/// Q13: a jump chain longer than the manager follows, without a profile in it twice, is
/// refused as too long, not as a loop; one that comes back to a profile still is a loop.
/// Neither opens a connection: the chain is checked before its first hop is reached.
#[tokio::test(flavor = "current_thread")]
async fn a_long_jump_chain_is_too_long_and_not_a_loop() {
    let m = manager();
    let names: Vec<String> = (1..=MAX_HOPS + 1).map(|i| format!("p{i}")).collect();
    let long = chain(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let e = m.open_stream(&long, "db", 1).await.err().expect("refused");
    assert_eq!(e.stage(), crate::Stage::Config, "{e}");
    assert_eq!(e.to_string(), format!("Configuration of SSH profile \"p1\": more than {MAX_HOPS} hosts in the jump chain: {}", names.join(" → ")));

    let looped = chain(&["a", "b", "a"]);
    let e = m.open_stream(&looped, "db", 1).await.err().expect("refused");
    assert_eq!(e.to_string(), "Configuration of SSH profile \"a\": jump hosts form a loop: a → b → a");
}

/// A stream through the system ssh names its hosts with ssh_config applied, from this machine
/// on, as the built-in client names its own: a chain that mixes the two shows each host alike.
#[test]
fn system_hops_follow_ssh_config() {
    let cfg = SshConfig::parse("Host bastion\n HostName 10.0.0.5\n Port 2222\n User ops\n ProxyJump edge\n", Path::new("/"));
    let env = SshEnv { local_user: "tester".into(), ..SshEnv::isolated(Path::new("/nonexistent")) };
    let p = SshProfile::new("bastion-profile", "bastion", profile::SshAuth::Agent);
    let hops: Vec<_> = system_hops(&cfg, &env, &p).into_iter().map(|h| (h.profile, h.user, h.host, h.port)).collect();
    assert_eq!(
        hops,
        [
            ("ssh_config jump edge".to_owned(), "tester".to_owned(), "edge".to_owned(), 22),
            ("bastion-profile".to_owned(), "ops".to_owned(), "10.0.0.5".to_owned(), 2222),
        ]
    );
}

/// `${…}` in ssh_config's `Include` comes from the session's variables, as it does for
/// `IdentityFile` and the other options that expand them: not from this process's environment.
#[test]
fn include_takes_the_sessions_variables() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("extra.conf"), "Host extra\n  Port 2201\n").unwrap();
    let config = dir.path().join("config");
    std::fs::write(&config, "Include ${KVERO_TEST_CONF}/extra.conf\n").unwrap();
    let vars = vec![("KVERO_TEST_CONF".to_owned(), dir.path().display().to_string())];
    let env = SshEnv { ssh_config: Some(config), vars, ..SshEnv::isolated(dir.path()) };
    let m = SshManager::new(env, SshOptions::default(), Arc::new(ScriptedPrompter::new(HostKeyDecision::Reject)));
    assert_eq!(m.config().unwrap().resolve("extra").port, Some(2201));
}

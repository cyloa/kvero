//! SSH logins, driven by scripted engine questions.
//!
//! The engine keeps a remembered SSH secret itself, under the profile its question names, once
//! that profile's login worked (quality review Q2). What it keeps, and when, is checked where
//! that code lives: `crates/engine/tests/ssh_secrets.rs`, with an SSH server inside the test,
//! jump chains (B15) and two profiles of one host (B16) included. These tests check what the
//! app does: the question it shows names the profile, the answer it sends carries the secret
//! and "Remember" as ticked, the app keeps nothing itself, and a refused login shows as one and
//! is asked again. `a_jump_chain_asks_each_hop_once_and_remembers_it` checks app and engine end
//! to end.

use super::*;

/// Postgres behind SSH profiles: `direct` through one profile with a password, `chained`
/// through a jump chain of two (each asks for its password), `bykey` through a key file that
/// two profiles share, and `twin` through a profile whose host, port and user another one has.
fn ssh_connections() -> String {
    "[ssh.bastion]\nhost = \"bastion.example\"\nuser = \"ops\"\nauth = \"password\"\n\n\
[ssh.inner]\nhost = \"10.0.0.5\"\nuser = \"deploy\"\nauth = \"password\"\njump = \"bastion\"\n\n\
[ssh.keyed]\nhost = \"web.example\"\nuser = \"ops\"\nauth = \"key\"\nkey = \"$DIR/id_shared\"\n\n\
[ssh.keyed2]\nhost = \"web2.example\"\nuser = \"ops\"\nauth = \"key\"\nkey = \"$DIR/id_shared\"\n\n\
[ssh.twin1]\nhost = \"gw.example\"\nuser = \"root\"\nauth = \"password\"\n\n\
[ssh.twin2]\nhost = \"gw.example\"\nuser = \"root\"\nauth = \"password\"\n\n\
[[connection]]\nid = \"direct\"\nname = \"Direct\"\nengine = \"postgres\"\nssh = \"bastion\"\nhost = \"db\"\nuser = \"u\"\n\n\
[[connection]]\nid = \"chained\"\nname = \"Chained\"\nengine = \"postgres\"\nssh = \"inner\"\nhost = \"db\"\nuser = \"u\"\n\n\
[[connection]]\nid = \"bykey\"\nname = \"By key\"\nengine = \"postgres\"\nssh = \"keyed\"\nhost = \"db\"\nuser = \"u\"\n\n\
[[connection]]\nid = \"twin\"\nname = \"Twin\"\nengine = \"postgres\"\nssh = \"twin1\"\nhost = \"db\"\nuser = \"u\"\n\n"
        .to_string()
}

/// The engine's question for the password of `profile`'s login as `user` on `host`, which it
/// can remember (the profile logs in by password).
fn password_of(profile: &str, user: &str, host: &str) -> PromptKind {
    let target = LoginTarget { profile: profile.into(), user: user.into(), host: host.into(), port: 22, chain: Default::default() };
    PromptKind::SshPassword { target, can_remember: true }
}

fn ssh_password(profile: &str) -> SecretKey {
    SecretKey::ssh_password(profile)
}

/// The app on [`ssh_connections`], the active tab on `name`'s connection, a run sent there and
/// started, its session connecting.
fn connecting(name: &str) -> Option<(Rig, Run)> {
    let mut r = Rig::builder().connections(&ssh_connections()).keyring().scripted()?;
    if r.tab().connection().name != name {
        r.switch_to(name);
    }
    assert_eq!(r.tab().connection().name, name);
    let tab = r.tab_id();
    r.run_all("SELECT 1");
    let run = r.begin(tab);
    r.tab_state(tab, TabState::Connecting);
    Some((r, run))
}

/// Whether the app answered `prompt` with `secret` and the given "Remember".
fn answered(r: &Rig, prompt: u64, secret: &str, remember: bool) -> bool {
    matches!(r.answer_sent(prompt), Some(Answer::Secret { secret: s, remember: m }) if s.expose() == secret && m == remember)
}

/// Whether the app wrote anything under any of `profiles`' SSH secrets: it never does, the
/// engine keeps them. The store is shared with the engine in the binary; here no engine runs.
fn app_kept_any(r: &Rig, profiles: &[&str]) -> bool {
    // Time for a keyring thread to write, had the app started one.
    std::thread::sleep(Duration::from_millis(100));
    profiles.iter().any(|p| r.secrets.get(&ssh_password(p)).is_some() || r.secrets.get(&SecretKey::key_passphrase(p)).is_some())
}

/// An SSH password question shows the profile that logs in; the password typed with "Remember"
/// goes to the engine with the answer, and the app keeps nothing itself.
#[test]
fn an_ssh_password_goes_to_the_engine_with_remember() {
    let Some((mut r, run)) = connecting("Direct") else { return };
    let p = r.ask(password_of("bastion", "ops", "bastion.example"));
    assert!(r.question().contains("bastion") && r.question().contains("ops@bastion.example"), "{}", r.question());
    r.answer_secret("pw-bastion", true);
    assert!(answered(&r, p, "pw-bastion", true), "the answer carries the password and Remember");
    r.login_ok(run.tab);
    assert!(!app_kept_any(&r, &["bastion", "inner", "twin1", "twin2"]), "the app keeps nothing itself");
    r.tab_state(run.tab, TabState::Running);
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    assert!(r.status().iter().any(|s| s == "via bastion") && !r.status().iter().any(|s| s == "connecting…"), "{:?}", r.status());
}

/// A refused SSH login shows as one, and the next run's question is answered on its own.
#[test]
fn a_refused_ssh_password_is_asked_again() {
    let Some((mut r, run)) = connecting("Direct") else { return };
    let first = r.ask(password_of("bastion", "ops", "bastion.example"));
    r.answer_secret("typo", true);
    assert!(answered(&r, first, "typo", true));
    r.login_failed(&run, DbError::new(Stage::SshAuth, "SSH authentication as ops@bastion.example:22 failed."));
    assert!(r.status().iter().any(|s| s == "via bastion") && r.status().iter().any(|s| s == "not connected"), "{:?}", r.status());
    assert!(r.messages(run.tab).iter().any(|m| m.contains("SSH authentication as ops@bastion.example:22 failed")), "{:?}", r.messages(run.tab));
    assert!(!app_kept_any(&r, &["bastion"]), "the app keeps nothing itself");

    r.run_all("SELECT 1");
    let run = r.begin(run.tab);
    r.tab_state(run.tab, TabState::Connecting);
    let second = r.ask(password_of("bastion", "ops", "bastion.example"));
    assert_ne!(first, second);
    r.answer_secret("right", true);
    assert!(answered(&r, second, "right", true), "the second answer is sent as typed");
    r.login_ok(run.tab);
    r.tab_state(run.tab, TabState::Running);
    run.done(&mut r);
    assert!(r.status().iter().any(|s| s == "via bastion") && !r.status().iter().any(|s| s == "connecting…"), "{:?}", r.status());
}

/// A password typed without "Remember" goes to the engine without it.
#[test]
fn an_ssh_password_typed_without_remember_is_sent_without_it() {
    let Some((mut r, run)) = connecting("Direct") else { return };
    let p = r.ask(password_of("bastion", "ops", "bastion.example"));
    r.answer_secret("once", false);
    assert!(answered(&r, p, "once", false));
    r.login_ok(run.tab);
    assert!(!app_kept_any(&r, &["bastion"]));
}

/// Both hops of a jump chain ask for their passwords in one connect: each question names its
/// own profile, and each answer goes with its own "Remember".
#[test]
fn each_hop_of_a_jump_chain_is_asked_under_its_own_profile() {
    let Some((mut r, run)) = connecting("Chained") else { return };
    let outer = r.ask(password_of("bastion", "ops", "bastion.example"));
    assert!(r.question().contains("bastion"), "{}", r.question());
    r.answer_secret("pw-bastion", true);
    let inner = r.ask(password_of("inner", "deploy", "10.0.0.5"));
    assert!(r.question().contains("inner") && !r.question().contains("bastion"), "{}", r.question());
    r.answer_secret("pw-inner", false);
    assert!(answered(&r, outer, "pw-bastion", true) && answered(&r, inner, "pw-inner", false));
    r.login_ok(run.tab);
    assert!(!app_kept_any(&r, &["bastion", "inner"]));
}

/// The first hop of a chain logged in and the second was refused: the run ends with the inner
/// hop's error and the chain shows as not connected. B15, that the first hop keeps its
/// password, is the engine's: `ssh_secrets::a_hop_that_logged_in_keeps_its_password_when_the_next_one_is_refused`.
#[test]
fn a_refused_inner_hop_ends_the_run_with_its_error() {
    let Some((mut r, run)) = connecting("Chained") else { return };
    let outer = r.ask(password_of("bastion", "ops", "bastion.example"));
    r.answer_secret("pw-bastion", true);
    let inner = r.ask(password_of("inner", "deploy", "10.0.0.5"));
    r.answer_secret("typo", true);
    assert!(answered(&r, outer, "pw-bastion", true) && answered(&r, inner, "typo", true));
    r.login_failed(&run, DbError::new(Stage::SshAuth, "SSH authentication as deploy@10.0.0.5:22 failed."));
    assert!(r.status().iter().any(|s| s == "via inner") && r.status().iter().any(|s| s == "not connected"), "{:?}", r.status());
    assert!(r.messages(run.tab).iter().any(|m| m.contains("deploy@10.0.0.5")), "{:?}", r.messages(run.tab));
    assert!(!app_kept_any(&r, &["bastion", "inner"]), "the app keeps nothing itself");
}

/// A key file's passphrase question names the profile that logs in with it, not the other
/// profile that uses the same key file; the answer goes with "Remember".
#[test]
fn a_passphrase_question_names_the_profile_that_logs_in() {
    let Some((mut r, run)) = connecting("By key") else { return };
    let key = r.dir.path().join("id_shared");
    let target = LoginTarget { profile: "keyed".into(), user: "ops".into(), host: "web.example".into(), port: 22, chain: Default::default() };
    let p = r.ask(PromptKind::KeyPassphrase { target, key, can_remember: true });
    assert!(r.question().contains("id_shared") && r.question().contains("keyed") && !r.question().contains("keyed2"), "{}", r.question());
    r.answer_secret("phrase", true);
    assert!(answered(&r, p, "phrase", true));
    r.login_ok(run.tab);
    assert!(!app_kept_any(&r, &["keyed", "keyed2"]));
}

/// B16: two profiles log in to the same host, port and user. The question names the one of the
/// connection that asked, so the user knows which password is meant, and the answer goes with
/// "Remember" (the app used to give up on it). That the engine keeps it under that profile is
/// `ssh_secrets::a_password_for_a_host_two_profiles_share_is_kept_under_the_one_that_asked`.
#[test]
fn a_password_for_a_host_two_profiles_share_is_asked_under_the_one_that_logs_in() {
    let Some((mut r, run)) = connecting("Twin") else { return };
    let p = r.ask(password_of("twin1", "root", "gw.example"));
    assert!(r.question().contains("twin1") && !r.question().contains("twin2"), "{}", r.question());
    r.answer_secret("pw-twin", true);
    assert!(answered(&r, p, "pw-twin", true));
    r.login_ok(run.tab);
    assert!(r.notice().unwrap_or_default().is_empty(), "nothing to say: {}", r.notice().unwrap_or_default());
    assert!(!app_kept_any(&r, &["twin1", "twin2"]));
}

/// A password asked while the schema session connects (the tree, F5) is answered as any; the
/// tree loads once the engine answers.
#[test]
fn an_ssh_password_asked_for_the_schema_goes_to_the_engine() {
    let Some(mut r) = Rig::builder().connections(&ssh_connections()).keyring().scripted() else { return };
    assert_eq!(r.tab().connection().id, "direct");
    r.key(NamedKey::F5, NONE);
    assert!(r.schema_loads("direct") > 0, "F5 asks for the schema");
    let p = r.ask(password_of("bastion", "ops", "bastion.example"));
    r.answer_secret("pw-bastion", true);
    assert!(answered(&r, p, "pw-bastion", true));
    r.schema_loaded("direct");
    assert!(!app_kept_any(&r, &["bastion"]));
}

mod chain {
    //! An outer sshd whose port 22 is published on 127.0.0.1, an inner sshd on port 2222 in
    //! the outer one's network namespace, and PostgreSQL on 5433 there, which only the inner
    //! sshd's tunnel reaches here. The outer sshd takes a key with a passphrase, the inner one
    //! a password of its own. Containers are named `kvero-test-protocol-…` and removed on drop;
    //! the sshd image is the one every Docker suite shares (`kvero_testkit::sshd_image`).

    use std::path::PathBuf;
    use std::time::Duration;

    use kvero_testkit::{Containers, PG_DB, PG_IMAGE, PG_PASSWORD, PG_USER, keygen, listening, sshd_image};

    pub const PASSPHRASE: &str = "outer-phrase";
    pub const INNER_PASSWORD: &str = "inner-pass";
    pub const INNER_PORT: u16 = 2222;
    pub const PG_PORT: u16 = 5433;

    pub struct Chain {
        /// First, so the containers go before the folder.
        _containers: Containers,
        /// Holds the key file.
        _dir: tempfile::TempDir,
        pub key: PathBuf,
        pub outer_port: u16,
    }

    impl Chain {
        pub fn start() -> Chain {
            let image = sshd_image();
            kvero_testkit::hide(INNER_PASSWORD);
            let id = std::process::id();
            let dir = tempfile::tempdir().unwrap();
            let key = dir.path().join("id_outer");
            let public = keygen(&key, PASSPHRASE);
            let mut containers = Containers::new();
            let outer = format!("kvero-test-protocol-outer-{id}");
            let auth = format!("AUTHORIZED_KEYS={public}");
            let outer_port = containers.run(&outer, &["-p", "127.0.0.1::22", "-e", &auth], image, &[]).published(22);
            let net = format!("container:{outer}");

            let port = format!("SSHD_PORT={INNER_PORT}");
            let inner = containers.run(format!("kvero-test-protocol-inner-{id}"), &["--network", &net, "-e", "AUTHORIZED_KEYS=", "-e", &port], image, &[]);
            inner.exec(&["sh", "-c", &format!("echo 'tester:{INNER_PASSWORD}' | chpasswd")]);

            let env = [format!("POSTGRES_USER={PG_USER}"), format!("POSTGRES_PASSWORD={PG_PASSWORD}"), format!("POSTGRES_DB={PG_DB}")];
            let pg_port = format!("port={PG_PORT}");
            let pg = containers.run(
                format!("kvero-test-protocol-pg-{id}"),
                &["--network", &net, "-e", &env[0], "-e", &env[1], "-e", &env[2]],
                PG_IMAGE,
                &["-c", &pg_port],
            );
            let pg_port = PG_PORT.to_string();
            for _ in 0..240 {
                let pg_ready = pg.exec_ok(&["pg_isready", "-q", "-h", "127.0.0.1", "-p", &pg_port, "-U", PG_USER]);
                if pg_ready && listening(&outer, INNER_PORT) && listening(&outer, 22) {
                    return Chain { _containers: containers, _dir: dir, key, outer_port };
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            // PostgreSQL logs to stderr: both streams, with the passwords taken out.
            panic!("the chain did not come up: {}", pg.logs());
        }

        /// `connections.toml`: the outer profile by key, the inner one by password through it,
        /// and PostgreSQL through the inner one.
        pub fn connections(&self) -> String {
            format!(
                "[ssh.outer]\nhost = \"127.0.0.1\"\nport = {}\nuser = \"tester\"\nauth = \"key\"\nkey = \"{}\"\n\n\
[ssh.inner]\nhost = \"127.0.0.1\"\nport = {INNER_PORT}\nuser = \"tester\"\nauth = \"password\"\njump = \"outer\"\n\n\
[[connection]]\nid = \"pg\"\nname = \"Chain PG\"\nengine = \"postgres\"\nssh = \"inner\"\nhost = \"127.0.0.1\"\nport = {PG_PORT}\ndatabase = \"app\"\nuser = \"tester\"\n",
                self.outer_port,
                self.key.display()
            )
        }
    }
}

/// A connection through a jump chain whose outer hop takes a key with a passphrase and whose
/// inner hop a password: each is asked once, kept under its own profile (and nothing under the
/// other's), and the next start of the app with the same secrets connects without asking.
#[test]
#[ignore = "needs Docker: two sshds and PostgreSQL 17 (kvero-test-protocol-… containers)"]
fn a_jump_chain_asks_each_hop_once_and_remembers_it() {
    let chain = chain::Chain::start();
    // As a person answers: host keys trusted and saved, the passphrase and the inner password
    // typed with "Remember".
    let replies = [Reply::Passphrase("outer", chain::PASSPHRASE), Reply::SshPassword("inner", chain::INNER_PASSWORD)];
    let secrets = Arc::new(Secrets::memory_keyring());
    let Some(mut live) = Rig::builder().connections(&chain.connections()).secrets(secrets.clone()).start() else { return };
    assert_eq!(live.tab().connection().id, "pg");
    run_through(&mut live, &replies, "SELECT 1");
    assert_eq!(live.asked, ["host key", "passphrase", "host key", "ssh password"]);
    let holds = |key: &SecretKey, want: &str| secrets.get(key).is_some_and(|s| s.expose() == want);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(holds(&SecretKey::key_passphrase("outer"), chain::PASSPHRASE) && holds(&SecretKey::ssh_password("inner"), chain::INNER_PASSWORD)) {
        assert!(Instant::now() < deadline, "the passphrase is kept under outer and the password under inner");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        secrets.get(&SecretKey::ssh_password("outer")).is_none() && secrets.get(&SecretKey::key_passphrase("inner")).is_none(),
        "nothing under the other profile"
    );
    let home = live.dir.clone();
    drop(live);

    // The next start, on the same folder: the host keys are known, the secrets remembered.
    let Some(mut live) = Rig::builder().folder(home).secrets(secrets).start() else { return };
    run_through(&mut live, &replies, "SELECT 2");
    assert!(live.asked.is_empty(), "nothing is asked again: {:?}", live.asked);
    drop(live);
    drop(chain);
}

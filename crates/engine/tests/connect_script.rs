//! The scripts run before connecting (PLAN-CONNECT-SCRIPT section 4) against real servers in
//! Docker: a server or an SSH host that refuses this machine until the script, run again for
//! the refusal, lets it in.
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test connect_script -- --ignored --test-threads=3
//! ```
//!
//! Each test starts its own containers (`kvero-test-engine-…`, see `common/mod.rs`), removed
//! when it ends. The scripts are small `sh` scripts that change a container with `docker exec`,
//! as a user's script would change a firewall. They run with the test's own `HOME`, so they are
//! told the Docker endpoint the test uses.
//!
//! In each, the first connect runs the script (`when = "first"`), which does nothing yet: the
//! connect fails, and says that the script ran. The next connect runs it again for the refusal,
//! and the script lets it in.
//!
//! The tests of the MCP client's connects and of "Run now" need no Docker and are not ignored.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Harness, MY_PASSWORD, Other, PG_PASSWORD, PgTls, Rig, answers};
use kvero_core::assist::check::Purpose;
use kvero_core::config::{Connection, McpAccess, Script, SshAuth, SshProfile};
use kvero_core::driver::{Blocked, DbError, Engine, Stage};
use kvero_core::schema::SchemaRequest;
use kvero_engine::{Answer, Command, Event, HistorySource, PromptKind, ScriptEvent, ScriptReason};
use kvero_testkit::{MY_ROOT_PASSWORD, docker};

/// The Docker endpoint of this test, for its scripts, which do not see the user's Docker
/// settings under the test's own `HOME`.
fn docker_host() -> String {
    std::env::var("DOCKER_HOST").unwrap_or_else(|_| docker(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).trim().to_string())
}

/// A script `name` that runs `sh -c code` with `args` after it (`$0`, `$1`, …): it notes each
/// run in `log` as "reason failed-stage seen-address", and on a retry only goes on.
fn script(name: &str, log: &Path, code: &str, args: &[&str]) -> Script {
    let code = format!("echo \"$KVERO_REASON $KVERO_FAILED_STAGE $KVERO_SEEN_ADDRESS\" >> \"$0\"; [ \"$KVERO_REASON\" = retry ] || exit 0\n{code}");
    let mut run = vec!["sh".to_string(), "-c".to_string(), code, log.display().to_string()];
    run.extend(args.iter().map(|a| a.to_string()));
    Script { name: name.into(), run, timeout: Some(60), ..Script::default() }
}

fn engine(rig: &Rig, conns: Vec<Connection>, ssh: Vec<SshProfile>, scripts: Vec<Script>, password: &'static str) -> Harness {
    let host = docker_host();
    common::engine_in(rig.dir.path(), conns, ssh, password, |o| {
        o.scripts = scripts;
        o.script_env.push(("DOCKER_HOST".into(), host.into()));
    })
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
}

/// The error of `SELECT 1` in `tab` of `connection`, `None` when it ran.
fn select_1(h: &mut Harness, tab: u64, connection: &str) -> Option<DbError> {
    h.open(tab, connection);
    let o = h.run(tab, "SELECT 1", false);
    o.summary.error
}

/// The first connect fails where the script that ran for it did not help, and says so; the
/// next runs it again for `blocked` and gets through.
fn refused_then_let_in(h: &mut Harness, connection: &str, log: &Path, stage: Stage, blocked: fn(&Blocked) -> bool) -> Vec<String> {
    let e = select_1(h, 1, connection).expect("the first connect is refused");
    println!("refused: {}", e.message);
    assert_eq!(e.stage, stage, "{e:?}");
    assert!(e.blocked.as_deref().is_some_and(blocked), "{e:?}");
    assert!(e.message.ends_with("\nScript allow ran before connecting, and the connect still failed."), "{}", e.message);
    assert_eq!(lines(log), ["first  "], "the script ran for the first connect");
    assert_eq!(select_1(h, 2, connection), None, "the retry got through");
    lines(log)
}

/// PostgreSQL without SSH: `pg_hba.conf` has no entry for this machine's address (as Docker's
/// published port forwards it), and refuses it before the login. The script is told the
/// address the server named, and adds an entry for it.
#[test]
#[ignore = "needs Docker; see the file header"]
fn postgres_lets_in_the_address_the_script_allows() {
    let rig = Rig::start(&[PgTls::Off]);
    let pg = &rig.pgs[0];
    // `pg_hba.conf` is in the container's `$PGDATA`, which moved in PostgreSQL 18's image.
    docker(&["exec", &pg.container, "sh", "-c", r#"sed -i -E '/^host\s+all\s+all\s+all\s/d' "$PGDATA/pg_hba.conf""#]);
    rig.psql(0, "SELECT pg_reload_conf()");
    let log = rig.dir.path().join("allow.log");
    let allow = script(
        "allow",
        &log,
        // The seen address is filled in here, `$PGDATA` inside the container.
        "docker exec \"$1\" sh -c \"echo 'host all all $KVERO_SEEN_ADDRESS/32 scram-sha-256' >> \\\"\\$PGDATA/pg_hba.conf\\\"\" && \
         docker exec \"$1\" psql -X -q -U tester -d app -p \"$2\" -c 'SELECT pg_reload_conf()'",
        &[&pg.container, &pg.port.to_string()],
    );
    let mut c = rig.direct("pg1", 0);
    c.before = Some("allow".into());
    let mut h = engine(&rig, vec![c], Vec::new(), vec![allow], PG_PASSWORD);
    let log = refused_then_let_in(&mut h, "pg1", &log, Stage::Login, |b| matches!(b, Blocked::Login { seen: Some(_) }));
    assert!(log[1].starts_with("retry login ") && log[1].len() > "retry login ".len(), "{log:?}");
}

/// MySQL without SSH: no account is for this machine's address, which the server refuses
/// before the handshake (1130). The script is told the address and makes the account for it.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql_lets_in_the_address_the_script_allows() {
    let rig = Rig::start_with(&[], &[Other::Mysql]);
    let s = rig.other(Other::Mysql);
    // Root and the test's user only from inside the container, as on a server that lists the
    // addresses of its clients. The server's quick check of a client's host (1130) still lets
    // every host by after the last account for `%` went, until the privileges are reloaded.
    rig.mysql(
        Other::Mysql,
        &format!(
            "CREATE USER 'root'@'127.0.0.1' IDENTIFIED BY '{MY_ROOT_PASSWORD}'; GRANT ALL ON *.* TO 'root'@'127.0.0.1' WITH GRANT OPTION; \
             DROP USER 'root'@'%'; RENAME USER 'tester'@'%' TO 'tester'@'127.0.0.1'; FLUSH PRIVILEGES;"
        ),
    );
    let log = rig.dir.path().join("allow.log");
    let allow = script(
        "allow",
        &log,
        &format!(
            "docker exec \"$1\" mysql -h127.0.0.1 -P\"$2\" -uroot -p'{MY_ROOT_PASSWORD}' -e \
             \"CREATE USER 'tester'@'$KVERO_SEEN_ADDRESS' IDENTIFIED BY '{MY_PASSWORD}'; GRANT ALL ON app.* TO 'tester'@'$KVERO_SEEN_ADDRESS'; FLUSH PRIVILEGES;\""
        ),
        &[&s.container, &s.port.to_string()],
    );
    let mut c = rig.other_direct("my1", Other::Mysql);
    c.before = Some("allow".into());
    let mut h = engine(&rig, vec![c], Vec::new(), vec![allow], MY_PASSWORD);
    let log = refused_then_let_in(&mut h, "my1", &log, Stage::Login, |b| matches!(b, Blocked::Login { seen: Some(_) }));
    assert!(log[1].starts_with("retry login ") && log[1].len() > "retry login ".len(), "{log:?}");
}

/// An inner jump host that its jump host cannot reach: nothing listens on its port yet. The
/// failure names the inner host's profile, whose script starts its sshd.
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_inner_jump_host_the_script_starts() {
    const INNER_PORT: u16 = 2222;
    let rig = Rig::start(&[PgTls::Off]);
    let log = rig.dir.path().join("allow.log");
    let allow = script(
        "allow",
        &log,
        &format!(
            "docker exec \"$1\" /usr/sbin/sshd.pam -f /etc/ssh/sshd_config_test -p {INNER_PORT} && \
             until docker exec \"$1\" sh -c 'netstat -ltn | grep -q \":{INNER_PORT} \"'; do sleep 0.2; done"
        ),
        &[&rig.sshd],
    );
    let inner = SshProfile {
        name: "inner".into(),
        host: "127.0.0.1".into(),
        user: Some("tester".into()),
        port: Some(INNER_PORT),
        auth: SshAuth::Key,
        key: Some(rig.key.display().to_string()),
        jump: Some("jump".into()),
        via: Default::default(),
        before: Some("allow".into()),
    };
    let mut c = rig.connection("pg1", 0);
    c.ssh = Some("inner".into());
    let mut h = engine(&rig, vec![c], vec![rig.ssh_profile(), inner], vec![allow], PG_PASSWORD);
    let log = refused_then_let_in(&mut h, "pg1", &log, Stage::Channel, |b| *b == Blocked::Ssh("inner".into()));
    assert_eq!(log[1], "retry ssh ");
}

/// PLAN-CONNECT-SCRIPT section 7, through the engine: an MCP tab's connect is refused a script
/// the user has not let run yet, and nobody is asked; once the user's own tab ran it (asked,
/// "Run"), the MCP tab runs it too. Nothing listens on the database's port, so each connect
/// that gets past its script fails there.
#[test]
fn an_mcp_tab_runs_a_script_only_once_the_user_let_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("fw.log");
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut c = Connection::new(Engine::Postgres);
    (c.id, c.name, c.host, c.port, c.user) = ("pg".into(), "PG".into(), Some("127.0.0.1".into()), Some(port), Some("app".into()));
    (c.before, c.mcp) = (Some("fw".into()), McpAccess::Run);
    let fw = Script {
        name: "fw".into(),
        run: vec!["sh".into(), "-c".into(), "echo \"$KVERO_REASON\" >> \"$0\"".into(), log.display().to_string()],
        ..Script::default()
    };
    let mut o = common::options(dir.path(), vec![c], Vec::new());
    o.scripts = vec![fw];
    let mut h = Harness::start(o, answers("unused"));
    let asked = |h: &Harness| h.asked.iter().filter(|q| q.starts_with("run script fw for PG")).count();
    let mcp_select = |h: &mut Harness| {
        let run = h.run_id();
        h.send(Command::McpRun { tab: 7, run, sql: "SELECT 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
        h.collect(7, false, Duration::from_secs(30)).summary.error.expect("the connect fails")
    };

    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "pg".into() });
    let e = mcp_select(&mut h);
    assert_eq!((e.stage, e.message.as_str()), (Stage::Script, "script fw has not been allowed to run yet: open the connection in Kvero once to allow it"));
    assert_eq!((asked(&h), lines(&log).len()), (0, 0), "nobody asked, nothing ran");

    assert_eq!(select_1(&mut h, 1, "pg").map(|e| e.stage), Some(Stage::Tcp));
    assert_eq!((asked(&h), lines(&log)), (1, vec!["first".to_string()]), "the user was asked, and it ran");
    assert!(dir.path().join("state").join("trusted-scripts").exists(), "and the answer is kept");

    // Past its script, which had worked, the MCP tab is refused by the port, and runs the
    // script again for that: without a question.
    let e = mcp_select(&mut h);
    assert_eq!(e.stage, Stage::Tcp, "{e:?}");
    assert_eq!((asked(&h), lines(&log)), (1, vec!["first".to_string(), "retry".to_string()]));
}

/// The schema session that a request of the MCP client opens asks whether the script may run, as
/// any connect does, and the question names the client; the next one, for the user, does not.
#[test]
fn a_schema_session_opened_for_an_mcp_client_asks_in_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = Connection::new(Engine::Postgres);
    (c.id, c.name, c.host, c.port, c.user) = ("pg".into(), "PG".into(), Some("127.0.0.1".into()), Some(1), Some("app".into()));
    (c.before, c.mcp) = (Some("fw".into()), McpAccess::Schema);
    let mut o = common::options(dir.path(), vec![c], Vec::new());
    o.scripts = vec![Script { name: "fw".into(), run: vec!["true".into()], ..Script::default() }];
    let mut h = Harness::start(o, Box::new(|_| Answer::Cancel));

    let check = Command::Check { job: 1, connection: "pg".into(), sql: "SELECT 1".into() };
    h.send(Command::ForClient { client: "claude-code".into(), command: Box::new(check) });
    let Event::ClientPrompt { client, prompt, kind } = h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::ClientPrompt { .. })) else { unreachable!() };
    assert_eq!(client, "claude-code");
    assert!(matches!(kind, PromptKind::RunScript { .. }), "{kind:?}");
    h.send(Command::Answer { prompt, answer: Answer::Cancel });
    let e = h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::Checked { job: 1, .. }));
    assert!(matches!(&e, Event::Checked { result: Err(e), .. } if e.stage == Stage::Script), "{e:?}");
    assert!(h.asked.is_empty(), "{:?}", h.asked);

    h.send(Command::LoadSchema { connection: "pg".into(), request: SchemaRequest::Databases });
    h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::Schema { result: Err(_), .. }));
    assert_eq!(h.asked, ["run script fw for PG"], "the user's own load asks in nobody's name");
}

/// "Run now" (PLAN-CONNECT-SCRIPT section 3) runs one of the scripts a connect of the connection
/// runs, whatever its `when`, asked as before a connect and told as any run is. A script the
/// connection does not run, or a connection that is gone, is refused, naming the script.
#[test]
fn a_script_runs_now_when_the_user_asks() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("fw.log");
    let mut c = Connection::new(Engine::Postgres);
    (c.id, c.name, c.host, c.port, c.before) = ("pg".into(), "PG".into(), Some("127.0.0.1".into()), Some(1), Some("fw".into()));
    let fw = Script {
        name: "fw".into(),
        run: vec!["sh".into(), "-c".into(), "echo \"$KVERO_REASON $KVERO_CONNECTION_NAME\" >> \"$0\"".into(), log.display().to_string()],
        ..Script::default()
    };
    let mut o = common::options(dir.path(), vec![c], Vec::new());
    o.scripts = vec![fw];
    let mut h = Harness::start(o, answers("unused"));
    let ended = |h: &mut Harness| h.wait_for(Duration::from_secs(30), |e| matches!(e, Event::Script(ScriptEvent::Ended { reason: ScriptReason::Manual, .. })));

    h.send(Command::RunScript { connection: "pg".into(), script: "fw".into() });
    let Event::Script(ScriptEvent::Ended { script, result, .. }) = ended(&mut h) else { unreachable!() };
    assert_eq!((script.as_str(), result), ("fw", Ok(())));
    assert_eq!(lines(&log), ["manual PG"]);
    assert_eq!(h.asked.iter().filter(|q| q.starts_with("run script fw for PG")).count(), 1, "asked as before a connect");

    for (connection, script, said) in
        [("pg", "other", "connection \"PG\" runs no script other before connecting"), ("gone", "fw", "script fw: the connection is gone from connections.toml")]
    {
        h.send(Command::RunScript { connection: connection.into(), script: script.into() });
        let refused = h.wait_for(Duration::from_secs(10), |e| matches!(e, Event::Script(ScriptEvent::Refused { .. })));
        let Event::Script(ScriptEvent::Refused { script: name, error: e }) = refused else { unreachable!() };
        assert_eq!((name.as_str(), e.stage, e.message.as_str()), (script, Stage::Script, said));
    }
    assert_eq!(lines(&log).len(), 1);
}

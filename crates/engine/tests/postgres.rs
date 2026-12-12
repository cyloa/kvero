//! The PostgreSQL driver and Local against real servers behind an sshd, in Docker.
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test postgres -- --ignored --test-threads=3
//! ```
//!
//! Each test starts its own containers (`kvero-test-engine-…`, see `common/mod.rs`): an sshd
//! publishing port 22 on a loopback port Docker picks, and `postgres:17-alpine` servers in the
//! sshd's network namespace on ports 5433, 5434, reachable through the tunnel as
//! `localhost:5433`. The servers' ports are also published on loopback for the tests without SSH.
//! Everything is removed when a test ends, also when it fails.

mod common;
#[path = "postgres/local.rs"]
mod local;

use std::time::{Duration, Instant};

use common::{Harness, PG_PASSWORD, PgTls, Rig, Target, answers, options, tab_state, tx_state};
use kvero_core::assist::check::Purpose;
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{ColumnKind, MessageLevel, SqlPosition, Stage};
use kvero_core::schema::{KeyKind, RoutineKind, SchemaPart, SchemaPath, SchemaRequest, TableKind, TriggerInfo};
use kvero_core::secrets::{Secret, SecretKey, Secrets};
use kvero_core::value::Cell;
use kvero_engine::{Command, Delivery, EngineOptions, Event, HistorySource, JobEnd, LOCAL_CONNECTION_ID, RunEvent, Split, TabEvent, TabState, TxState};
use kvero_testkit::Container;

const T: Duration = Duration::from_secs(30);

/// An engine with `conns` and the rig's SSH profile, answering with the rig's password.
fn engine(rig: &Rig, conns: Vec<Connection>, tweak: impl FnOnce(&mut EngineOptions)) -> Harness {
    common::engine(rig, conns, PG_PASSWORD, tweak)
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn types_batches_errors_notices_transactions_prompts() {
    let rig = Rig::start(&[PgTls::On]);
    rig.psql(0, "CREATE TYPE mood AS ENUM ('happy', 'sad'); CREATE DOMAIN short_text AS varchar(10);");
    let pg = rig.connection("pg1", 0);
    let mut bad = rig.connection("pgbad", 0);
    bad.name = "PG with a wrong stored password".into();
    let secrets = std::sync::Arc::new(Secrets::session_only("tests"));
    secrets.set(&SecretKey::database("pgbad"), Secret::new("wrong"), false).unwrap();
    let mut h = engine(&rig, vec![pg, bad], |o| o.secrets = secrets.clone());
    h.open(1, "pg1");

    let types = "SET TimeZone = 'UTC';
        CREATE TEMP TABLE types (
          i2 smallint, i4 integer, i8 bigint, n numeric(10,2), r real, d double precision, b boolean,
          t text, vc varchar(20), c char(5), u uuid, j jsonb, js json, by bytea, dt date, tm time,
          ttz timetz, ts timestamp(3), tstz timestamptz, iv interval, ia integer[], ip inet, x xml,
          mood mood, money money, bits bit(4), dom short_text);
        INSERT INTO types VALUES (-2, 2147483647, 9223372036854775807, 12345678.90, 1.5, 3.141592653589793,
          true, 'grüße ''x''', 'abc', 'ab', 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', '{\"b\": 1, \"a\": [1, 2]}',
          '{\"b\":1}', '\\x00ff', '2024-02-29', '13:45:00', '13:45:00+02', '2024-02-29 13:45:01.123',
          '2024-02-29 13:45:01+00', '1 day 02:03:04', '{1,2,3}', '10.0.0.1/24', '<a>1</a>', 'happy', 12.34,
          B'1010', 'short');
        INSERT INTO types (i4) VALUES (NULL);
        SELECT * FROM types ORDER BY i4 NULLS LAST;";
    let o = h.run(1, types, false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.sets.len(), 1);
    let cols: Vec<(&str, &str, ColumnKind)> = o.sets[0].columns().iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind)).collect();
    use ColumnKind as K;
    let want: Vec<(&str, &str, ColumnKind, &str)> = vec![
        ("i2", "int2", K::Integer, "-2"),
        ("i4", "int4", K::Integer, "2147483647"),
        ("i8", "int8", K::Integer, "9223372036854775807"),
        ("n", "numeric(10,2)", K::Decimal, "12345678.90"),
        ("r", "float4", K::Float, "1.5"),
        ("d", "float8", K::Float, "3.141592653589793"),
        ("b", "bool", K::Bool, "true"),
        ("t", "text", K::Text, "grüße 'x'"),
        ("vc", "varchar(20)", K::Text, "abc"),
        ("c", "bpchar(5)", K::Text, "ab   "),
        ("u", "uuid", K::Uuid, "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
        ("j", "jsonb", K::Json, "{\"a\": [1, 2], \"b\": 1}"),
        ("js", "json", K::Json, "{\"b\":1}"),
        ("by", "bytea", K::Binary, "0x00FF"),
        ("dt", "date", K::Date, "2024-02-29"),
        ("tm", "time", K::Time, "13:45:00"),
        ("ttz", "timetz", K::Time, "13:45:00+02"),
        ("ts", "timestamp(3)", K::Timestamp, "2024-02-29 13:45:01.123"),
        ("tstz", "timestamptz", K::TimestampTz, "2024-02-29 13:45:01+00"),
        ("iv", "interval", K::Interval, "1 day 02:03:04"),
        ("ia", "_int4", K::Other, "{1,2,3}"),
        ("ip", "inet", K::Other, "10.0.0.1/24"),
        ("x", "xml", K::Other, "<a>1</a>"),
        ("mood", "mood", K::Text, "happy"),
        ("money", "money", K::Decimal, "12.34"),
        ("bits", "bit(4)", K::Other, "1010"),
        // The server describes a domain column by its base type.
        ("dom", "varchar(10)", K::Text, "short"),
    ];
    for (i, (name, type_name, kind, text)) in want.iter().enumerate() {
        assert_eq!(cols[i], (*name, *type_name, *kind), "column {i}");
        assert_eq!(o.text(0, 0, i), *text, "value of {name}");
        assert_eq!(o.text(0, 1, i), "NULL", "NULL of {name}");
    }
    assert_eq!(o.sets[0].cell(0, 0), Some(Cell::Int(-2)));
    assert_eq!(o.sets[0].cell(0, 6), Some(Cell::Bool(true)));
    assert_eq!(o.sets[0].cell(0, 13), Some(Cell::Bytes(&[0, 255])));

    let info = h.seen.iter().find_map(|e| match e {
        Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } => Some(info.clone()),
        _ => None,
    });
    let info = info.expect("connected");
    assert!(info.tls, "prefer uses the server's TLS");
    assert!(info.server_version.as_deref().unwrap_or("").starts_with("17"), "{info:?}");
    assert_eq!(info.database.as_deref(), Some("app"));

    // A batch of statements; the temp table stays for the next run in the same tab.
    let o = h.run(
        1,
        "CREATE TEMP TABLE tt (id int); INSERT INTO tt VALUES (1), (2), (3); SELECT * FROM tt ORDER BY id;\n\
         UPDATE tt SET id = id + 10 WHERE id > 1; SELECT count(*) AS n FROM tt",
        false,
    );
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 5);
    assert_eq!(o.sets.len(), 2);
    assert_eq!(o.rows(0), [["1"], ["2"], ["3"]]);
    let texts: Vec<&str> = o.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["CREATE TABLE", "3 rows affected", "2 rows affected"]);
    assert_eq!(o.summary.rows_affected, Some(5));
    assert_eq!(h.run(1, "SELECT max(id) FROM tt", false).text(0, 0, 0), "13");

    // An error with its position in the run's text.
    let o = h.run(1, "SELECT 1;\nSELECT nope FROM tt;\nSELECT 3", false);
    let e = o.summary.error.clone().expect("error");
    assert_eq!((e.stage, e.server_code().as_deref()), (Stage::Query, Some("42703")), "{e:?}");
    assert_eq!(e.position, Some(SqlPosition::Offset(17)));
    assert_eq!(o.statements.len(), 2);

    // Notices and warnings arrive as messages.
    let o = h.run(1, "DO $$ BEGIN RAISE NOTICE 'hello %', 42; RAISE WARNING 'careful'; END $$", false);
    let m: Vec<(MessageLevel, &str)> = o.messages.iter().map(|m| (m.level, m.text.as_str())).collect();
    assert_eq!(m, [(MessageLevel::Info, "hello 42"), (MessageLevel::Warning, "careful"), (MessageLevel::Info, "DO")]);

    // Transaction state follows the server's ReadyForQuery.
    h.seen.clear();
    h.run(1, "BEGIN", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Open));
    let o = h.run(1, "SELECT 1/0", false);
    assert_eq!(o.summary.error.unwrap().server_code().as_deref(), Some("22012"));
    h.wait_for(T, |e| tx_state(e, 1, TxState::Failed));
    h.run(1, "ROLLBACK", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Idle));

    // A second tab and the schema session share the SSH session (one host key question with
    // "trust once") and the password given once.
    h.open(2, "pg1");
    assert_eq!(h.run(2, "SELECT 2", false).text(0, 0, 0), "2");
    h.send(Command::LoadSchema { connection: "pg1".into(), request: SchemaRequest::Databases });
    h.wait_for(T, |e| matches!(e, Event::Schema { result: Ok(_), .. }));
    assert_eq!(h.asked, ["host key", "database password pg1 retry=false"]);

    // A wrong stored password is asked again.
    h.open(3, "pgbad");
    assert_eq!(h.run(3, "SELECT 3", false).text(0, 0, 0), "3");
    assert_eq!(h.asked.last().map(String::as_str), Some("database password pgbad retry=true"));
}

/// The connection form's test with a typed password (`Command::Test`'s `password`) logs in with
/// it and keeps it nowhere: the password this session has for the connection stays as it was.
/// A wrong one typed is asked for again, and the answer is not kept either, though given with
/// "Remember": the test runs under no connection id. A test without a typed password is a
/// connect as any other, with the password stored for the connection.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_tests_password_is_kept_nowhere() {
    use kvero_engine::{Answer, HostKeyDecision, PromptKind};
    let rig = Rig::start(&[PgTls::Off]);
    let pg = rig.connection("pg1", 0);
    let secrets = std::sync::Arc::new(Secrets::session_only("tests"));
    let mine = SecretKey::database("pg1");
    secrets.set(&mine, Secret::new(PG_PASSWORD), false).unwrap();
    let dir = rig.dir.path().join("typed-test");
    std::fs::create_dir_all(&dir).unwrap();
    let mut o = options(&dir, vec![pg.clone()], vec![rig.ssh_profile()]);
    o.secrets = secrets.clone();
    let mut h = Harness::start(
        o,
        Box::new(|k| match k {
            PromptKind::HostKey(_) => Answer::HostKey(HostKeyDecision::AcceptOnce),
            PromptKind::DatabasePassword { .. } => Answer::Secret { secret: Secret::new(PG_PASSWORD), remember: true },
            _ => Answer::Cancel,
        }),
    );
    let holds_mine = |secrets: &Secrets| secrets.get(&mine).is_some_and(|s| s.expose() == PG_PASSWORD);
    let test = |h: &mut Harness, id: u64, password: Option<&str>| {
        h.send(Command::Test {
            test: id,
            connection: Box::new(pg.clone()),
            ssh: vec![rig.ssh_profile()],
            scripts: Vec::new(),
            password: password.map(Secret::new),
        });
        let done = h.wait_for(T, |e| matches!(e, Event::TestDone { test, .. } if *test == id));
        let Event::TestDone { result, .. } = done else { unreachable!() };
        result
    };
    let questions = |h: &Harness| h.asked.iter().filter(|a| a.starts_with("database password")).count();

    // The right one typed: no question, the session's own password untouched.
    let result = test(&mut h, 1, Some(PG_PASSWORD));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(questions(&h), 0);
    assert!(holds_mine(&secrets), "the session's password for the connection stays");
    assert!(secrets.get(&SecretKey::database("")).is_none(), "nothing under no id");

    // A wrong one typed: asked again, and the answer, with Remember, is not kept anywhere.
    secrets.forget_session(&mine);
    let result = test(&mut h, 2, Some("wrong-typed"));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(questions(&h), 1, "{:?}", h.asked);
    assert!(h.asked.iter().any(|a| a.ends_with("retry=true")), "{:?}", h.asked);
    assert!(secrets.get(&mine).is_none(), "the answer to a test's question is not kept under the connection");
    assert!(secrets.get(&SecretKey::database("")).is_none(), "nor under no id");

    // No password typed: the connection's own, asked for and kept as on any connect.
    let result = test(&mut h, 3, None);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(questions(&h), 2, "{:?}", h.asked);
    assert!(holds_mine(&secrets), "kept under the connection");
}

/// See [`common::cancel_and_reconnect`].
#[test]
#[ignore = "needs Docker; see the file header"]
fn cancel_and_reconnect() {
    let rig = Rig::start(&[PgTls::Off]);
    common::cancel_and_reconnect(&Target::postgres(&rig, 0));
}

/// See [`common::paused_cancel_is_isolated`]; with TLS, so that the cancel request takes long to
/// set up.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_cancel_for_a_paused_result_does_not_hit_the_next_query() {
    let rig = Rig::start(&[PgTls::On]);
    common::paused_cancel_is_isolated(&Target::postgres(&rig, 0));
}

/// The client's cancel of an MCP run that comes while its statement waits in the prepare (for a
/// lock another session holds) stops the statement: it does not run once the prepare is done.
/// Before, the cancel found no run to stop, and the statement ran in full.
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_mcp_cancel_during_the_prepare_stops_the_statement() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(0, "CREATE TABLE t (x int); INSERT INTO t VALUES (1), (2);");
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    h.send(Command::OpenMcp { tab: 1, session: 0, connection: "pg1".into() });
    let mcp =
        |sql: &str, token: u64| Command::McpRun { tab: 1, run: token, sql: sql.into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None };
    h.send(mcp("SELECT 1", 1));
    let o = h.collect(1, false, T);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);

    std::thread::scope(|s| {
        let locker = s.spawn(|| rig.psql(0, "BEGIN; LOCK TABLE t IN ACCESS EXCLUSIVE MODE; SELECT pg_sleep(3); COMMIT;"));
        let held = "SELECT count(*) FROM pg_locks WHERE mode = 'AccessExclusiveLock' AND relation = 't'::regclass";
        let t0 = Instant::now();
        while rig.psql(0, held).trim() != "1" {
            assert!(t0.elapsed() < T, "the lock was never taken");
            std::thread::sleep(Duration::from_millis(50));
        }
        h.seen.clear();
        h.send(mcp("SELECT pg_sleep(2), count(*) FROM t", 2));
        h.wait_for(T, |e| tab_state(e, 1, TabState::Running));
        std::thread::sleep(Duration::from_millis(500));
        h.send(Command::CancelMcp { tab: 1, run: 2 });
        let o = h.collect(1, false, T);
        assert!(o.summary.cancelled && o.summary.error.is_none(), "{:?}", o.summary);
        assert!(o.sets.is_empty(), "the statement ran: {:?} rows", o.sets.iter().map(|s| s.rows()).collect::<Vec<_>>());
        locker.join().unwrap();
    });

    // The session goes on working.
    h.send(mcp("SELECT 3", 3));
    let o = h.collect(1, false, T);
    assert!(o.summary.error.is_none() && !o.summary.cancelled, "{:?}", o.summary);
    assert_eq!(o.text(0, 0, 0), "3");
}

/// Notices arrive while the statement that raises them still runs, and a run keeps a bounded
/// number of them.
#[test]
#[ignore = "needs Docker; see the file header"]
fn notices_come_while_a_statement_runs_and_are_capped() {
    let rig = Rig::start(&[PgTls::Off]);
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    h.open(1, "pg1");
    assert_eq!(h.run(1, "SELECT 1", false).text(0, 0, 0), "1");
    h.seen.clear();
    let t0 = Instant::now();
    h.send_run(1, "DO $$ BEGIN RAISE NOTICE 'started'; PERFORM pg_sleep(3); END $$");
    h.wait_for(T, |e| matches!(e.run(), Some((1, _, RunEvent::Message(message))) if message.text == "started"));
    assert!(t0.elapsed() < Duration::from_secs(2), "the notice came after {:?}, at the end of the block", t0.elapsed());
    assert!(h.collect(1, false, T).summary.error.is_none());

    let o = h.run(1, "DO $$ BEGIN FOR i IN 1..5000 LOOP RAISE NOTICE 'n %', i; END LOOP; END $$", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let texts: Vec<&str> = o.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts.len(), 1000 + 1 + 100);
    assert_eq!((texts[0], texts[999]), ("n 1", "n 1000"));
    assert_eq!(texts[1000], "3901 more messages were left out; the last 100 follow.");
    assert_eq!((texts[1001], texts[1099], texts[1100]), ("n 4902", "n 5000", "DO"));
}

/// What the driver asks the server on its own between the user's runs (the session's settings
/// after a SET, the read of a type made in the open transaction) leaves nothing for the next
/// run: its column types, its command tags and its notices are the run's own. Under the user's
/// `log_statement` the server sends a log line for every statement it gets, the driver's too;
/// only those of the user's statements reach a run. Before, the log line of the settings asked
/// after a SET came with the next run. The login's notices (here a login event trigger's) still
/// come with the session's first run.
#[test]
#[ignore = "needs Docker; see the file header"]
fn the_drivers_own_requests_leave_nothing_for_the_next_run() {
    use common::{Outcome, orders_of};
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(
        0,
        "CREATE FUNCTION greet() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'welcome'; END $$;
         CREATE EVENT TRIGGER greet ON login EXECUTE FUNCTION greet();",
    );
    let mut h = engine(&rig, vec![rig.direct("pg", 0)], |_| {});
    h.open(1, "pg");
    let texts = |o: &Outcome| o.messages.iter().map(|m| m.text.clone()).collect::<Vec<_>>();
    let types = |o: &Outcome| o.sets[0].columns().iter().map(|c| c.type_name.clone()).collect::<Vec<_>>();
    let ok = |h: &mut Harness, sql: &str| {
        let o = h.run(1, sql, false);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        o
    };

    let o = ok(&mut h, "SET client_min_messages = log; SET log_statement = 'all'");
    assert_eq!(texts(&o), ["welcome", "SET", "SET"], "the login's notice comes with the first run");
    // The SET has the driver ask for the session's settings after the run.
    let sql = "SELECT 1::int2 AS a";
    let o = ok(&mut h, sql);
    assert_eq!(texts(&o), [format!("statement: {sql}")]);
    assert_eq!(types(&o), ["int2"]);

    // A type made in the open transaction is read after the run, in a savepoint.
    ok(&mut h, "BEGIN; CREATE TYPE feel AS ENUM ('low', 'high'); CREATE TEMP TABLE f (v feel); INSERT INTO f VALUES ('high')");
    let sql = "SELECT v, 2::int8 AS n FROM f";
    let o = ok(&mut h, sql);
    assert_eq!(texts(&o), [format!("statement: {sql}")]);
    assert_eq!(types(&o)[1], "int8");
    let run = h.last_run[&1];
    assert!(orders_of(&mut h, 1, run, 0)[0].is_some(), "the type was read");
    let o = ok(&mut h, "SELECT 'x'::text AS t, 3::int2 AS s; UPDATE f SET v = 'low'");
    assert_eq!(texts(&o), ["statement: SELECT 'x'::text AS t, 3::int2 AS s", "statement: UPDATE f SET v = 'low'", "1 row affected"]);
    assert_eq!(types(&o), ["text", "int2"]);
    ok(&mut h, "ROLLBACK");
}

/// A run that `tokio-postgres` gives up on a message it does not take fails only once it has
/// been read to its end, so nothing of it comes with the next run. `COPY … TO STDOUT` answers
/// with a copy, which a simple query cannot read; before, the server was still sending it when
/// the next run began, and its `COPY n` tag was taken for that run's own statement.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_run_given_up_on_leaves_nothing_for_the_next_one() {
    let rig = Rig::start(&[PgTls::Off]);
    let mut h = engine(&rig, vec![rig.direct("pg", 0)], |_| {});
    h.open(1, "pg");
    let o = h.run(1, "COPY (SELECT g FROM generate_series(1, 3000000) g) TO STDOUT", false);
    assert!(o.summary.error.is_some(), "a copy to the client is not read");
    let o = h.run(1, "CREATE TEMP TABLE after_copy (x int)", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let texts: Vec<_> = o.messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["CREATE TABLE"]);
}

/// A paused result of some 600 MB through SSH: see [`common::paused_big_result`].
#[test]
#[ignore = "needs Docker; see the file header"]
fn paused_big_result_through_ssh_holds_nothing_up() {
    let _alone = common::alone();
    let rig = Rig::start(&[PgTls::On]);
    common::paused_big_result(&Target::postgres(&rig, 0), 5_000_000);
}

/// See [`common::paging`] and [`common::memory_budget_and_paused_timeout`].
#[test]
#[ignore = "needs Docker; see the file header"]
fn paging_pauses_reading_budget_and_timeout() {
    let rig = Rig::start(&[PgTls::Off]);
    let t = Target::postgres(&rig, 0);
    common::paging(&t);
    common::memory_budget_and_paused_timeout(&t);
}

/// See [`common::cancel_while_rows_stream_counts_the_rows_delivered`]: the cancel ends the query
/// with the server's "canceling statement" error, and the rows read since the last full chunk
/// are dropped then.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_cancel_while_rows_stream_counts_the_rows_delivered() {
    let rig = Rig::start(&[PgTls::Off]);
    common::cancel_while_rows_stream_counts_the_rows_delivered(&Target::postgres(&rig, 0));
}

/// See [`common::error_while_rows_stream_counts_the_rows_delivered`]: the server sends the rows
/// before the one that fails and then its error, which ends the stream; the rows read since the
/// last full chunk never reach the sink, and are not counted.
#[test]
#[ignore = "needs Docker; see the file header"]
fn an_error_while_rows_stream_counts_the_rows_delivered() {
    let rig = Rig::start(&[PgTls::Off]);
    common::error_while_rows_stream_counts_the_rows_delivered(&Target::postgres(&rig, 0));
}

/// See [`common::staged_tls`]: server 0 has TLS, server 1 has none.
#[test]
#[ignore = "needs Docker; see the file header"]
fn tls_modes_and_staged_test() {
    let rig = Rig::start(&[PgTls::On, PgTls::Off]);
    common::staged_tls(&Target::postgres(&rig, 0), Some(&Target::postgres(&rig, 1)));
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn schema_introspection() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(
        0,
        "CREATE SCHEMA crm;
         CREATE TABLE crm.customers (id int PRIMARY KEY, email text UNIQUE, name text NOT NULL, code text, region text, note text);
         CREATE UNIQUE INDEX customers_code ON crm.customers (code) INCLUDE (note);
         CREATE UNIQUE INDEX customers_region ON crm.customers (region) WHERE region IS NOT NULL;
         CREATE TABLE crm.orders (id serial PRIMARY KEY, customer_id int REFERENCES crm.customers (id), total numeric(10,2), flags bit(8));
         CREATE VIEW crm.big AS SELECT * FROM crm.orders WHERE total > 100;
         CREATE MATERIALIZED VIEW crm.m AS SELECT 1 AS one;
         CREATE FUNCTION crm.vat(x numeric) RETURNS numeric LANGUAGE sql AS 'SELECT x * 0.19';
         CREATE FUNCTION crm.vat(x numeric, rate numeric) RETURNS numeric LANGUAGE sql AS 'SELECT x * rate';
         CREATE PROCEDURE crm.close_month() LANGUAGE sql AS 'SELECT 1';
         CREATE FUNCTION crm.touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END';
         CREATE TRIGGER orders_touch BEFORE INSERT OR UPDATE ON crm.orders FOR EACH ROW EXECUTE FUNCTION crm.touch();
         CLUSTER crm.orders USING orders_pkey;
         CREATE EXTENSION IF NOT EXISTS pgcrypto SCHEMA crm;",
    );
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    let load = |h: &mut Harness, request: SchemaRequest| common::schema(h, "pg1", request);
    let SchemaPart::Databases(dbs) = load(&mut h, SchemaRequest::Databases) else { panic!() };
    assert!(dbs.contains(&"app".to_string()) && dbs.contains(&"postgres".to_string()), "{dbs:?}");
    let SchemaPart::Schemas(schemas) = load(&mut h, SchemaRequest::Schemas { database: None }) else { panic!() };
    for s in ["crm", "public", "pg_catalog", "information_schema"] {
        assert!(schemas.contains(&s.to_string()), "{schemas:?}");
    }
    let crm = SchemaPath::new(None, Some("crm"));
    let SchemaPart::Tables(tables) = load(&mut h, SchemaRequest::Tables { path: crm.clone() }) else { panic!() };
    let t: Vec<(&str, TableKind)> = tables.iter().map(|t| (t.name.as_str(), t.kind)).collect();
    assert_eq!(t, [("big", TableKind::View), ("customers", TableKind::Table), ("m", TableKind::MaterializedView), ("orders", TableKind::Table)]);
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: crm.clone(), table: "orders".into() }) else { panic!() };
    let c: Vec<(&str, &str, ColumnKind, bool, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.kind, c.nullable, c.key)).collect();
    assert_eq!(
        c,
        [
            ("id", "integer", ColumnKind::Integer, false, KeyKind::Primary),
            ("customer_id", "integer", ColumnKind::Integer, true, KeyKind::Foreign),
            ("total", "numeric(10,2)", ColumnKind::Decimal, true, KeyKind::None),
            // A bit string is not a number, as in a result (B29).
            ("flags", "bit(8)", ColumnKind::Other, true, KeyKind::None),
        ]
    );
    let SchemaPart::Columns(columns) = load(&mut h, SchemaRequest::Columns { path: crm, table: "customers".into() }) else { panic!() };
    // A unique index is a unique key too (B68), not a partial one or its included columns.
    let c: Vec<(&str, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.key)).collect();
    assert_eq!(
        c,
        [
            ("id", KeyKind::Primary),
            ("email", KeyKind::Unique),
            ("name", KeyKind::None),
            ("code", KeyKind::Unique),
            ("region", KeyKind::None),
            ("note", KeyKind::None),
        ]
    );

    // The tree's levels: the schema's own routines, overloads told apart by their arguments,
    // not an extension's; a table's indexes and its triggers, not the foreign key's own.
    let crm = SchemaPath::new(None, Some("crm"));
    let SchemaPart::Routines(routines) = load(&mut h, SchemaRequest::Routines { path: crm.clone() }) else { panic!() };
    let r: Vec<(&str, RoutineKind, Option<&str>)> = routines.iter().map(|r| (r.name.as_str(), r.kind, r.arguments.as_deref())).collect();
    assert_eq!(
        r,
        [
            ("close_month", RoutineKind::Procedure, Some("")),
            ("touch", RoutineKind::Function, Some("")),
            ("vat", RoutineKind::Function, Some("x numeric")),
            ("vat", RoutineKind::Function, Some("x numeric, rate numeric")),
        ]
    );
    let SchemaPart::TableObjects(objects) = load(&mut h, SchemaRequest::TableObjects { path: crm, table: "orders".into() }) else { panic!() };
    let ix: Vec<(&str, bool, bool)> = objects.indexes.iter().map(|i| (i.name.as_str(), i.primary, i.clustered)).collect();
    assert_eq!(ix, [("orders_pkey", true, true)]);
    assert_eq!(objects.triggers, [TriggerInfo { name: "orders_touch".into(), fires: "before insert, update".into() }]);
}

/// The schema a tab's session looks unqualified names up in follows its `search_path` (B31): the
/// tab tells it once connected, and again after a SET changes it; a SET in a transaction is told
/// once the transaction ends.
#[test]
#[ignore = "needs Docker; see the file header"]
fn the_session_schema_follows_search_path() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(0, "CREATE SCHEMA sales;");
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    h.open(1, "pg1");
    let told = |h: &Harness| {
        h.seen.iter().rev().find_map(|e| match e {
            Event::Tab { tab: 1, event: TabEvent::Connected(info), .. } => Some(info.schema.clone()),
            _ => None,
        })
    };
    assert_eq!(h.run(1, "SELECT 1", false).text(0, 0, 0), "1");
    assert_eq!(told(&h), Some(Some("public".to_string())));
    assert!(h.run(1, "SET search_path = sales, public", false).summary.error.is_none());
    assert_eq!(told(&h), Some(Some("sales".to_string())));
    assert!(h.run(1, "BEGIN; SET search_path = public", false).summary.error.is_none());
    assert_eq!(told(&h), Some(Some("sales".to_string())), "not asked inside the transaction");
    assert!(h.run(1, "COMMIT", false).summary.error.is_none());
    assert_eq!(told(&h), Some(Some("public".to_string())));
}

/// A schema session that the server ended is opened again: the job that finds it gone fails as
/// disconnected, or runs on a new session where the driver already knew, and the next job runs.
#[test]
#[ignore = "needs Docker; see the file header"]
fn a_schema_session_the_server_ended_opens_again() {
    let rig = Rig::start(&[PgTls::Off]);
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    let load = |h: &mut Harness| {
        h.send(Command::LoadSchema { connection: "pg1".into(), request: SchemaRequest::Databases });
        match h.wait_for(T, |e| matches!(e, Event::Schema { .. })) {
            Event::Schema { result, .. } => result,
            _ => unreachable!(),
        }
    };
    assert!(load(&mut h).is_ok());
    let ended = rig.psql(
        0,
        "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
         WHERE usename = current_user AND backend_type = 'client backend' AND pid <> pg_backend_pid()",
    );
    assert_eq!(ended.trim(), "1", "the schema session is the engine's only one");
    std::thread::sleep(Duration::from_millis(500));
    if let Err(e) = load(&mut h) {
        assert_eq!(e.stage, Stage::Disconnected, "{e:?}");
    }
    let r = load(&mut h);
    assert!(r.is_ok(), "{r:?}");
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn local_joins_two_servers() {
    let rig = Rig::start(&[PgTls::Off, PgTls::Off]);
    rig.psql(
        0,
        "CREATE TABLE orders (id int, customer_id uuid, total numeric(20,4), code char(6));
         INSERT INTO orders VALUES
           (1, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 10.50, 'ab'),
           (2, 'b0eebc99-9c0b-4ef8-bb6d-6bb9bd380a12', 1234567890123.4567, 'cd'),
           (3, 'c0eebc99-9c0b-4ef8-bb6d-6bb9bd380a13', 1, 'zz');",
    );
    rig.psql(
        1,
        "CREATE TABLE customers (id uuid PRIMARY KEY, name text, code varchar(6));
         INSERT INTO customers VALUES
           ('A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 'Alice', 'ab'),
           ('B0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A12', 'Bob', 'cd');",
    );
    let mut h = engine(&rig, vec![rig.connection("one", 0), rig.connection("two", 1)], |_| {});
    let pin = |h: &mut Harness, name: &str, conn: &str, sql: &str, trim: bool| common::done(common::pin(h, name, conn, sql, trim));
    assert_eq!(pin(&mut h, "orders", "one", "SELECT * FROM orders", true), 3);
    assert_eq!(pin(&mut h, "customers", "two", "SELECT * FROM customers", false), 2);
    let pins = h.wait_for(T, |e| matches!(e, Event::Pins(p) if p.len() == 2));
    let Event::Pins(pins) = pins else { unreachable!() };
    assert_eq!(pins[0].connection, "one");
    assert_eq!(pins[0].connection_name, "PG one");
    assert_eq!(pins[1].sql, "SELECT * FROM customers");

    h.open(9, LOCAL_CONNECTION_ID);
    let join = "SELECT o.id, c.name, o.total, typeof(o.total) FROM orders o JOIN customers c ON c.id = o.customer_id ORDER BY o.id";
    let o = h.run(9, join, false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.rows(0), [["1", "Alice", "10.5", "text"], ["2", "Bob", "1234567890123.4567", "text"]]);
    // 17 digits are more than SQLite's numbers hold: the column is exact text, and still a
    // number to compare with.
    let o = h.run(9, "SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total > 5 ORDER BY total DESC)", false);
    assert_eq!(o.text(0, 0, 0), "2,1");

    // The type mapping, and padded char keys trimmed.
    let o = h.run(9, "SELECT name, type FROM pragma_table_info('orders')", false);
    assert_eq!(o.rows(0), [["id", "INTEGER"], ["customer_id", "TEXT"], ["total", "DECIMAL TEXT"], ["code", "TEXT"]]);
    let o = h.run(9, "SELECT count(*) FROM orders o JOIN customers c ON c.code = o.code", false);
    assert_eq!(o.text(0, 0, 0), "2");

    // Refresh all re-runs the sources; the Local query run after it reads them as they are now.
    // That the app sends it once the refresh worked is the app's (gui/pins.rs).
    rig.psql(1, "UPDATE customers SET name = 'Robert' WHERE name = 'Bob'");
    h.send(Command::RefreshPins { refresh: 0, names: Vec::new() });
    let done = h.wait_for(T, |e| matches!(e, Event::RefreshDone { .. }));
    assert!(matches!(done, Event::RefreshDone { end: JobEnd::Done(()), .. }), "{done:?}");
    let o = h.run(9, join, false);
    assert_eq!(o.rows(0)[1], ["2", "Robert", "1234567890123.4567", "text"]);

    // Refresh one.
    rig.psql(0, "DELETE FROM orders WHERE id = 1");
    h.send(Command::RefreshPins { refresh: 0, names: vec!["orders".into()] });
    h.wait_for(T, |e| matches!(e, Event::RefreshDone { end: JobEnd::Done(()), .. }));
    assert_eq!(h.run(9, "SELECT count(*) FROM orders", false).text(0, 0, 0), "2");

    let scratch = h.scratch.clone();
    h.stop();
    let left: Vec<_> = std::fs::read_dir(&scratch).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the scratch database is deleted on exit: {left:?}");
}

/// B38: `money`, which the server writes for its `lc_monetary` (`$1,234.50`), comes as a plain
/// number: exact over the whole int8 range, negative values included, so it sorts and exports
/// as a number. That holds after a SET, and after a failed transaction.
#[test]
#[ignore = "needs Docker; see the file header"]
fn money_sorts_and_exports_as_a_number() {
    let rig = Rig::start(&[PgTls::Off]);
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    h.open(1, "pg1");
    let setup = h.run(
        1,
        "CREATE TABLE m (id int, v money);
         INSERT INTO m VALUES (1, '$1,234.50'), (2, '$999.00'), (3, '-$5.25'), (4, '-92233720368547758.08'),
           (5, '92233720368547758.07'), (6, NULL), (7, 0)",
        false,
    );
    assert!(setup.summary.error.is_none(), "{:?}", setup.summary.error);
    let server: Vec<String> = rig.psql(0, "SELECT v FROM m ORDER BY id").lines().map(str::to_string).collect();
    assert_eq!(server[0], "$1,234.50", "the server's own text, which is not a number");

    let want = [["1234.50"], ["999.00"], ["-5.25"], ["-92233720368547758.08"], ["92233720368547758.07"], ["NULL"], ["0.00"]];
    let check = |h: &mut Harness| {
        let o = h.run(1, "SELECT v FROM m ORDER BY id", false);
        assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
        let c = &o.sets[0].columns()[0];
        assert_eq!((c.type_name.as_str(), c.kind), ("money", ColumnKind::Decimal));
        assert_eq!(o.rows(0), want);
        let sorted: Vec<String> = o.sets[0].sort(0, false).unwrap().iter().map(|&r| o.text(0, u64::from(r), 0)).collect();
        assert_eq!(sorted, ["-92233720368547758.08", "-5.25", "0.00", "999.00", "1234.50", "92233720368547758.07", "NULL"]);
        let json = kvero_core::export::copy_selection(&o.sets[0], 0..3, 0..1, &kvero_core::export::RowFormat::JsonArray);
        assert!(json.contains("\"v\": 1234.50}") && json.contains("\"v\": -5.25}"), "{json}");
    };
    check(&mut h);
    assert!(h.run(1, "SET lc_monetary = 'C'", false).summary.error.is_none());
    check(&mut h);
    let o = h.run(1, "BEGIN; SET LOCAL lc_monetary = 'C'; SELECT 1 / 0", false);
    assert!(o.summary.error.is_some());
    assert!(h.run(1, "SELECT v FROM m", false).summary.error.is_some(), "the transaction failed");
    assert!(h.run(1, "ROLLBACK", false).summary.error.is_none());
    check(&mut h);
}

/// A PostgreSQL 17 server on Debian with the `ja_JP` and `ar_KW` locales generated, which the
/// alpine image of the rig cannot have. It publishes its port on 127.0.0.1 and is removed on
/// drop, also when the test fails.
struct LocalePg {
    container: Container,
    port: u16,
}

impl LocalePg {
    fn start() -> LocalePg {
        let name = format!("kvero-test-engine-pglocale-{}-{}", std::process::id(), common::rand_suffix());
        let user = format!("POSTGRES_USER={}", common::PG_USER);
        let pass = format!("POSTGRES_PASSWORD={PG_PASSWORD}");
        let db = format!("POSTGRES_DB={}", common::PG_DB);
        let script = "localedef -i ja_JP -f UTF-8 ja_JP.UTF-8 && localedef -i ar_KW -f UTF-8 ar_KW.UTF-8 \
                      && exec docker-entrypoint.sh postgres";
        let options = ["-p", "127.0.0.1::5432", "-e", &user, "-e", &pass, "-e", &db, "--entrypoint", "bash"];
        let container = Container::run(name, &options, "postgres:17", &["-c", script]);
        let port = container.published(5432);
        let pg = LocalePg { container, port };
        // The image's first start runs a server on its socket only; the TCP one is the real one.
        for _ in 0..600 {
            if pg.container.exec_ok(&["pg_isready", "-q", "-h", "127.0.0.1", "-U", common::PG_USER]) {
                return pg;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("PostgreSQL did not come up: {}", pg.container.logs());
    }

    fn psql(&self, sql: &str) -> String {
        self.container.exec(&["psql", "-X", "-q", "-At", "-U", common::PG_USER, "-d", common::PG_DB, "-c", sql])
    }

    fn connection(&self) -> Connection {
        let mut c = Connection::new(kvero_core::driver::Engine::Postgres);
        c.id = "pgl".into();
        c.name = "PG locales".into();
        c.host = Some("127.0.0.1".into());
        c.port = Some(self.port);
        c.database = Some(common::PG_DB.into());
        c.user = Some(common::PG_USER.into());
        c.tls = Some(TlsMode::Off);
        c
    }
}

/// R7: after a SET of `lc_monetary` to a locale with other decimals, money is never read with
/// the old ones, which made `1234.567` (ar_KW, 3 decimals) come out as `1234567`, and the
/// reverse from ja_JP (no decimals). The decimals come from each value's text; until the
/// locale is known again, outside the transaction, a text that does not tell them (`￥1,234,567`)
/// stays the server's text; also when the SET is in the same batch as the query (a single-mode
/// run).
#[test]
#[ignore = "needs Docker; see the file header"]
fn money_after_a_set_of_lc_monetary_is_never_a_wrong_number() {
    let pg = LocalePg::start();
    pg.psql("CREATE TABLE mm (v money); INSERT INTO mm VALUES (12345.67)");
    let text_in = |locale: &str| pg.psql(&format!("SET lc_monetary = '{locale}'; SELECT v FROM mm"));
    let (us, kw, jp) = (text_in("en_US.utf8"), text_in("ar_KW.utf8"), text_in("ja_JP.utf8"));
    assert_eq!(us, "$12,345.67", "the server's default locale");
    assert!(kw.contains("1,234.567") && jp.contains("1,234,567"), "{kw} {jp}");

    let dir = tempfile::tempdir().unwrap();
    let o = options(dir.path(), vec![pg.connection()], vec![]);
    let mut h = Harness::start(o, answers(PG_PASSWORD));
    h.open(1, "pgl");
    // The last result's value; a run without one gives "".
    let value = |h: &mut Harness, sql: &str, single: bool| -> String {
        let run = h.run_id();
        let split = if single { Split::whole(sql) } else { Split::Batches };
        h.send(Command::Run { tab: 1, run, sql: sql.into(), delivery: Delivery::Grid, split, range: None, history: true });
        let o = h.collect(1, false, T);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        if o.sets.is_empty() { String::new() } else { o.rows(o.sets.len() - 1)[0][0].clone() }
    };
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "12345.67");

    // The report's sequence: SET LOCAL in a transaction, statement by statement.
    assert_eq!(value(&mut h, "BEGIN; SET LOCAL lc_monetary = 'ar_KW.utf8'; SELECT v FROM mm", false), "1234.567");
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "1234.567", "still in the transaction");
    assert_eq!(value(&mut h, "ROLLBACK; SELECT v FROM mm", false), "12345.67");
    // The other way: from ja_JP, which has no decimals, to ar_KW and back.
    assert_eq!(value(&mut h, "SET lc_monetary = 'ja_JP.utf8'", false), "");
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "1234567");
    assert_eq!(value(&mut h, "BEGIN; SET LOCAL lc_monetary = 'ar_KW.utf8'; SELECT v FROM mm", false), "1234.567");
    assert_eq!(value(&mut h, "COMMIT; SELECT v FROM mm", false), "1234567");

    // A single-mode run sends the SET and the query as one batch.
    assert_eq!(value(&mut h, "SET lc_monetary = 'en_US.utf8'; SELECT v FROM mm", true), "12345.67");
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "12345.67");
    assert_eq!(value(&mut h, "BEGIN; SET LOCAL lc_monetary = 'ja_JP.utf8'; SELECT v FROM mm; COMMIT", true), jp);
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "12345.67");
    assert_eq!(value(&mut h, "SET lc_monetary = 'ar_KW.utf8'", false), "");
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "1234.567");
    assert_eq!(value(&mut h, "RESET lc_monetary; SELECT v FROM mm", true), "12345.67");
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "12345.67");
    assert_eq!(value(&mut h, "SET lc_monetary = 'ja_JP.utf8'; SELECT v FROM mm", true), jp);
    assert_eq!(value(&mut h, "SELECT v FROM mm", false), "1234567");
}

/// R7: `set_config('lc_monetary', …)` changes the locale in the middle of a statement, directly
/// or in a function, for all rows or only some, and no command tag shows it. Each value is read
/// with the decimals its own text shows; a text that fits more than one number of decimals is a
/// number only when it is exactly what the session's known locale writes, and otherwise stays
/// the server's text. Afterwards the decimals are asked again.
#[test]
#[ignore = "needs Docker; see the file header"]
fn money_after_set_config_in_a_statement_is_never_a_wrong_number() {
    let pg = LocalePg::start();
    pg.psql(
        "CREATE TABLE mm (id int, v money); INSERT INTO mm VALUES (1, 12345.67), (2, 12.34), (3, -0.05);
         CREATE FUNCTION kw() RETURNS text LANGUAGE sql AS $$ SELECT set_config('lc_monetary', 'ar_KW.utf8', false) $$;
         CREATE FUNCTION jp() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN set_config('lc_monetary', 'ja_JP.utf8', false); END $$",
    );
    let texts =
        |locale: &str| -> Vec<String> { pg.psql(&format!("SET lc_monetary = '{locale}'; SELECT v FROM mm ORDER BY id")).lines().map(str::to_string).collect() };
    let (kw, jp) = (texts("ar_KW.utf8"), texts("ja_JP.utf8"));
    assert!(kw[0].contains("1,234.567") && kw[1].contains("1.234") && jp[0].contains("1,234,567"), "{kw:?} {jp:?}");

    let dir = tempfile::tempdir().unwrap();
    let o = options(dir.path(), vec![pg.connection()], vec![]);
    let mut h = Harness::start(o, answers(PG_PASSWORD));
    h.open(1, "pgl");
    // The money column of the last result.
    let values = |h: &mut Harness, sql: &str| -> Vec<String> {
        let o = h.run(1, sql, false);
        assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
        let set = o.sets.len() - 1;
        let col = o.sets[set].columns().iter().position(|c| c.type_name == "money").unwrap();
        o.rows(set).into_iter().map(|r| r[col].clone()).collect()
    };
    let in_kw = ["1234.567".to_string(), kw[1].clone(), "-0.005".to_string()];
    let in_jp = [jp[0].clone(), jp[1].clone(), "-5".to_string()];
    let jp_numbers = ["1234567", "1234", "-5"];
    let kw_numbers = ["1234.567", "1.234", "-0.005"];

    assert!(h.run(1, "SET lc_monetary = 'ja_JP.utf8'", false).summary.error.is_none());
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), jp_numbers);
    // From no decimals to three, in the statement itself.
    assert_eq!(values(&mut h, "SELECT set_config('lc_monetary', 'ar_KW.utf8', false), v FROM mm ORDER BY id"), in_kw);
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), kw_numbers, "the decimals were asked again");
    // From three to none, through a function.
    assert_eq!(values(&mut h, "SELECT jp(), v FROM mm ORDER BY id"), in_jp);
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), jp_numbers);
    // Through a function, for one row only.
    assert_eq!(values(&mut h, "SELECT CASE WHEN id = 2 THEN kw() END, v FROM mm ORDER BY id"), ["1234567".to_string(), kw[1].clone(), "-0.005".to_string()]);
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), kw_numbers);
    // For the statement only (`is_local` outside a transaction), and in a transaction.
    assert_eq!(values(&mut h, "SELECT v, set_config('lc_monetary', 'ja_JP.utf8', true) FROM mm ORDER BY id"), in_jp);
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), kw_numbers);
    assert_eq!(values(&mut h, "BEGIN; SELECT set_config('lc_monetary', 'ja_JP.utf8', true), v FROM mm ORDER BY id"), in_jp);
    assert_eq!(values(&mut h, "SELECT v FROM mm ORDER BY id"), in_jp, "not asked again in the transaction");
    assert_eq!(values(&mut h, "ROLLBACK; SELECT v FROM mm ORDER BY id"), kw_numbers);
}

/// B52: from PostgreSQL 15 on a numeric's scale may be negative, or larger than its precision.
#[test]
#[ignore = "needs Docker; see the file header"]
fn numeric_with_a_negative_scale_is_named_so() {
    let rig = Rig::start(&[PgTls::Off]);
    let mut h = engine(&rig, vec![rig.connection("pg1", 0)], |_| {});
    h.open(1, "pg1");
    let o = h.run(1, "SELECT 12345::numeric(5,-1) AS a, 0.00123::numeric(3,5) AS b, 1.5::numeric(4,1) AS c", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let cols: Vec<&str> = o.sets[0].columns().iter().map(|c| c.type_name.as_str()).collect();
    assert_eq!(cols, ["numeric(5,-1)", "numeric(3,5)", "numeric(4,1)"]);
    assert_eq!(o.rows(0), [["12350", "0.00123", "1.5"]]);
}

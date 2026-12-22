//! The engine's side of the MCP integration against real servers behind an sshd, in
//! Docker (PLAN-MCP section 11): `check_sql` prepares, `describe` reads the catalog, the client
//! tabs run reads only and roll back, a write that slips past the statement check is stopped by
//! the server (or, on SQL Server, the login that could write is refused), `explain` hands over
//! reduced plans, real error texts are mapped, and the canary: marker values (`CANARY-…`) in rows,
//! defaults, checks, comments, view bodies, index predicates and enum values never appear in an
//! answer built from what the engine reported.
//!
//! These tests need Docker and are ignored by default:
//!
//! ```sh
//! cargo test -p kvero-engine --test mcp_servers -- --ignored --test-threads=2
//! ```

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Harness, MSSQL_PASSWORD, MY_PASSWORD, Other, PG_PASSWORD, PgTls, Rig};
use kvero_core::assist::check::Purpose;
use kvero_core::assist::shape::{self, DescribeScope, PlanStep, SchemaLimit};
use kvero_core::assist::{Response, wire};
use kvero_core::config::{Connection, McpAccess};
use kvero_core::driver::{Column, DbError, Engine};
use kvero_engine::{Command, Event, HistorySource, RunEvent, TabEvent};

const T: Duration = Duration::from_secs(60);

/// The numbers of MCP runs, rising as the app's run numbers do.
static NEXT_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Every answer built in a test, as the socket's server would write it.
#[derive(Default)]
struct Sent(Vec<String>);

impl Sent {
    fn add(&mut self, r: &Response) -> serde_json::Value {
        let line = wire::encode_response(1, r);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        self.0.push(line);
        v["result"].clone()
    }

    /// No answer holds a marker value.
    fn canary(&self) {
        for l in &self.0 {
            assert!(!l.contains("CANARY") && !l.contains("canary@"), "a value reached the client: {l}");
        }
    }
}

/// An engine with `conns` and the rig's SSH profile, the database passwords of `passwords`
/// stored, and pages of 100 rows.
fn harness(rig: &Rig, conns: Vec<Connection>, passwords: &[(&str, &str)]) -> Harness {
    common::engine(rig, conns, PG_PASSWORD, |o| {
        o.secrets = common::stored(passwords);
        o.settings.row_page = 100;
    })
}

fn opened(mut c: Connection, details: bool) -> Connection {
    c.mcp = McpAccess::Run;
    c.mcp_details = details;
    c
}

fn check(h: &mut Harness, job: u64, conn: &str, sql: &str) -> Result<Vec<Column>, DbError> {
    h.send(Command::Check { job, connection: conn.into(), sql: sql.into() });
    let Event::Checked { result, .. } = h.wait_for(T, |e| matches!(e, Event::Checked { job: j, .. } if *j == job)) else { unreachable!() };
    result
}

fn estimate(h: &mut Harness, job: u64, conn: &str, sql: &str) -> Result<Option<kvero_engine::Estimate>, DbError> {
    h.send(Command::Estimate { job, connection: conn.into(), sql: sql.into() });
    let Event::Estimated { result, .. } = h.wait_for(T, |e| matches!(e, Event::Estimated { job: j, .. } if *j == job)) else { unreachable!() };
    result
}

fn describe(h: &mut Harness, sent: &mut Sent, job: u64, conn: &Connection, filter: Option<&str>) -> serde_json::Value {
    h.send(Command::Describe { job, connection: conn.id.clone(), filter: filter.map(str::to_string), page: 0 });
    let Event::Described { result, .. } = h.wait_for(T, |e| matches!(e, Event::Described { job: j, .. } if *j == job)) else { unreachable!() };
    let d = result.unwrap_or_else(|e| panic!("describe: {e}"));
    let scope = DescribeScope::new(conn, filter, 0);
    sent.add(&Response::Description(shape::description(conn, &scope, &d)))
}

/// An MCP run: its outcome, columns, plan and refusal, the errors mapped as the client gets them.
struct McpOutcome {
    o: common::Outcome,
    plans: Vec<Result<Vec<PlanStep>, DbError>>,
    refused: Option<&'static str>,
}

fn mcp_run(h: &mut Harness, tab: u64, sql: &str, explain: bool) -> McpOutcome {
    let purpose = if explain { Purpose::Explain } else { Purpose::Run };
    let run = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    h.send(Command::McpRun { tab, run, sql: sql.into(), purpose, source: HistorySource::McpApproved, range: None });
    mcp_outcome(h, tab)
}

/// The outcome of the next MCP run in `tab`, once it is done.
fn mcp_outcome(h: &mut Harness, tab: u64) -> McpOutcome {
    let o = h.collect(tab, true, T);
    let (mut plans, mut refused) = (Vec::new(), None);
    let mut i = 0;
    while i < h.seen.len() {
        match h.seen[i].run() {
            Some((t, _, RunEvent::Explained(_))) if t == tab => {
                let Event::Tab { event: TabEvent::Run { event: RunEvent::Explained(result), .. }, .. } = h.seen.remove(i) else { unreachable!() };
                plans.push(result);
            }
            Some((t, _, RunEvent::McpRefused(reason))) if t == tab => {
                refused = Some(*reason);
                h.seen.remove(i);
            }
            _ => i += 1,
        }
    }
    McpOutcome { o, plans, refused }
}

/// What the client gets of a run: its columns, and each statement's mapped error.
fn answer_run(sent: &mut Sent, dialect: Engine, sql: &str, r: &McpOutcome) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for set in &r.o.sets {
        out.push(sent.add(&Response::Checked(shape::columns(set.columns(), &SchemaLimit::default()))));
    }
    for s in &r.o.statements {
        if let Some(e) = &s.error {
            out.push(sent.add(&Response::Error(kvero_core::assist::errors::safe_error(dialect, e, sql))));
        }
    }
    out
}

fn error_of(sent: &mut Sent, dialect: Engine, sql: &str, e: &DbError) -> serde_json::Value {
    sent.add(&Response::Error(kvero_core::assist::errors::safe_error(dialect, e, sql)))["error"].clone()
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn postgres() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(
        0,
        "CREATE SCHEMA crm; CREATE SCHEMA acme_corp;
         CREATE TYPE crm.state AS ENUM ('open', 'CANARY-enum');
         CREATE TABLE crm.customers (id int PRIMARY KEY, name text NOT NULL DEFAULT 'CANARY-default',
           email text UNIQUE CHECK (email <> 'CANARY-check'));
         COMMENT ON TABLE crm.customers IS 'CANARY-comment';
         CREATE TABLE crm.orders (id int PRIMARY KEY, cust int REFERENCES crm.customers(id), total numeric(10,2), state crm.state,
           note text);
         CREATE INDEX orders_open ON crm.orders (cust) WHERE total > 100 AND state = 'CANARY-enum';
         CREATE INDEX orders_lower ON crm.orders (lower(note));
         CREATE VIEW crm.big AS SELECT * FROM crm.orders WHERE total > 7 AND state <> 'CANARY-enum';
         CREATE TABLE acme_corp.secret (id int);
         CREATE VIEW crm.everyone AS SELECT id FROM crm.orders UNION ALL SELECT id FROM acme_corp.secret;
         CREATE SCHEMA \"Acme Corp\"; CREATE TYPE \"Acme Corp\".tier AS ENUM ('gold');
         CREATE TABLE crm.audit (id serial, at timestamptz);
         CREATE FUNCTION crm.bump() RETURNS int LANGUAGE sql VOLATILE AS 'INSERT INTO crm.audit (at) VALUES (now()) RETURNING id';
         INSERT INTO crm.customers VALUES (1, 'CANARY-name', 'canary@acme.example'), (2, 'Bob', NULL);
         INSERT INTO crm.orders SELECT g, 1 + g % 2, g * 10, 'open', 'CANARY-note' FROM generate_series(1, 400) g;
         ANALYZE;",
    );
    let pg = opened(rig.connection("pg", 0), false);
    let mut limited = opened(rig.connection("pgl", 0), true);
    limited.mcp_schemas = Some(vec!["crm".into()]);
    let mut h = harness(&rig, vec![pg.clone(), limited.clone()], &[("pg", PG_PASSWORD), ("pgl", PG_PASSWORD)]);
    let mut sent = Sent::default();

    // check_sql: the extended protocol's prepare; columns, a mapped error, one statement only.
    let cols = check(&mut h, 1, "pg", "SELECT c.id, c.name, o.total FROM crm.customers c JOIN crm.orders o ON o.cust = c.id").unwrap();
    assert_eq!(cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(), [("id", "int4"), ("name", "text"), ("total", "numeric")]);
    sent.add(&Response::Checked(shape::columns(&cols, &SchemaLimit::default())));
    let sql = "SELECT nope FROM crm.customers";
    let e = error_of(&mut sent, Engine::Postgres, sql, &check(&mut h, 2, "pg", sql).unwrap_err());
    assert_eq!((e["sqlstate"].as_str(), e["name"].as_str(), e["position"]["column"].as_u64()), (Some("42703"), Some("nope"), Some(8)));
    let e = check(&mut h, 3, "pg", "SELECT 1; SELECT 2").unwrap_err();
    assert_eq!(e.server_code().as_deref(), Some("42601"), "Parse refuses two statements: {e:?}");
    assert_eq!(check(&mut h, 4, "pg", "DELETE FROM crm.orders").unwrap(), []);
    assert_eq!(rig.psql(0, "SELECT count(*) FROM crm.orders").trim(), "400", "prepared, never run");
    // A type of a hidden schema, as the server writes it, goes without the schema.
    let cols = check(&mut h, 8, "pgl", "SELECT NULL::\"Acme Corp\".tier AS t").unwrap();
    assert_eq!(cols[0].type_name, "\"Acme Corp\".tier");
    let v = sent.add(&Response::Checked(shape::columns(&cols, &SchemaLimit::of(&limited))));
    assert_eq!(v["columns"][0]["type"], "tier");

    // The estimate of an approved run: the planner's rows and cost; nothing runs, also not a write
    // function.
    let e = estimate(&mut h, 5, "pg", "SELECT * FROM crm.orders; SELECT * FROM crm.orders WHERE id = 1").unwrap().unwrap();
    assert_eq!(e.rows, Some(401.0), "{e:?}");
    assert!(e.cost.is_some_and(|c| c > 0.0));
    let _ = estimate(&mut h, 6, "pg", "SELECT crm.bump()");
    assert_eq!(rig.psql(0, "SELECT count(*) FROM crm.audit").trim(), "0");
    assert!(estimate(&mut h, 7, "pg", "DELETE FROM crm.orders").unwrap().is_none(), "only what may run is planned");

    // describe: estimates, keys and indexes; the code only with details; hidden schemas stay so.
    let v = describe(&mut h, &mut sent, 10, &pg, None);
    let names: Vec<String> =
        v["tables"].as_array().unwrap().iter().map(|t| format!("{}.{}", t["schema"].as_str().unwrap(), t["name"].as_str().unwrap())).collect();
    assert!(names.contains(&"crm.orders".to_string()) && names.contains(&"acme_corp.secret".to_string()), "{names:?}");
    let orders = v["tables"].as_array().unwrap().iter().find(|t| t["name"] == "orders").unwrap();
    assert_eq!(orders["estimated_rows"], 400);
    let v = describe(&mut h, &mut sent, 11, &pg, Some("crm.orders"));
    let t = &v["tables"][0];
    assert_eq!(t["foreign_keys"][0]["references"]["table"], "customers");
    let open = t["indexes"].as_array().unwrap().iter().find(|i| i["name"] == "orders_open").unwrap();
    assert_eq!((open["partial"].as_bool(), open.get("where")), (Some(true), None));
    let v = describe(&mut h, &mut sent, 12, &limited, None);
    assert!(v["tables"].as_array().unwrap().iter().all(|t| t["schema"] == "crm"), "{v}");
    let v = describe(&mut h, &mut sent, 13, &limited, Some("customers"));
    let line = v.to_string();
    assert!(line.contains("CANARY-default") && line.contains("CANARY-comment"), "the details come when allowed: {line}");
    // That answer was allowed to hold them; the canary is checked over the others.
    sent.0.pop();
    // A view's body that names a hidden schema stays home, also with the details allowed.
    let v = describe(&mut h, &mut sent, 14, &limited, Some("big"));
    assert!(v["tables"][0]["definition"].as_str().is_some_and(|d| d.contains("orders")), "{v}");
    sent.0.pop();
    let v = describe(&mut h, &mut sent, 15, &limited, Some("everyone"));
    assert_eq!(v["tables"][0]["name"], "everyone");
    assert!(v["tables"][0].get("definition").is_none() && !v.to_string().contains("acme_corp"), "{v}");

    // An MCP tab: a read-only session, a transaction per statement, rolled back.
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "pg".into() });
    let r = mcp_run(&mut h, 5, "SELECT id, name FROM crm.customers ORDER BY id; SELECT count(*) AS n FROM crm.orders", false);
    assert!(r.o.summary.error.is_none(), "{:?}", r.o.summary.error);
    assert_eq!(r.o.rows(1), [["400"]]);
    answer_run(&mut sent, Engine::Postgres, "", &r);
    // A write function the check cannot see: the server stops it.
    let sql = "SELECT crm.bump()";
    let r = mcp_run(&mut h, 5, sql, false);
    let e = error_of(&mut sent, Engine::Postgres, sql, r.o.statements[0].error.as_ref().unwrap());
    assert_eq!((e["sqlstate"].as_str(), e["message"].as_str()), (Some("25006"), Some("a write in a read-only transaction")));
    assert_eq!(rig.psql(0, "SELECT count(*) FROM crm.audit").trim(), "0");
    // An error whose text quotes a value: only the mapping goes out.
    let sql = "SELECT name::int FROM crm.customers";
    let r = mcp_run(&mut h, 5, sql, false);
    let err = r.o.statements[0].error.as_ref().unwrap();
    assert!(err.message.contains("CANARY-name"), "the server quotes the value: {err:?}");
    let e = error_of(&mut sent, Engine::Postgres, sql, err);
    assert_eq!(e["sqlstate"], "22P02");
    // An error raised while running can name what a row held: the name stays home, also when
    // the client's SQL holds the same word as a guess.
    let sql = "SELECT note::regclass, 1 AS \"CANARY-note\" FROM crm.orders";
    let r = mcp_run(&mut h, 5, sql, false);
    let err = r.o.statements[0].error.as_ref().unwrap();
    assert!(err.message.contains("canary-note") && !err.at_prepare, "the server names the row's value (folded): {err:?}");
    let e = error_of(&mut sent, Engine::Postgres, sql, err);
    assert_eq!((e["sqlstate"].as_str(), e.get("name")), (Some("42P01"), None));
    let r = mcp_run(&mut h, 5, "SELECT 1/0", false);
    assert_eq!(error_of(&mut sent, Engine::Postgres, "", r.o.statements[0].error.as_ref().unwrap())["message"], "division by zero");
    // A prepare the server refuses inside the read-only transaction ends it cleanly: the next
    // statement runs.
    let sql = "SELECT nope FROM crm.customers";
    let r = mcp_run(&mut h, 5, sql, false);
    assert_eq!(error_of(&mut sent, Engine::Postgres, sql, r.o.statements[0].error.as_ref().unwrap())["sqlstate"], "42703");
    let r = mcp_run(&mut h, 5, "SELECT 1 AS one", false);
    assert_eq!(r.o.rows(0), [["1"]], "{:?}", r.o.summary.error);

    // explain: the reduced plan, hidden relations hidden, the VERBOSE output and filters dropped.
    let sql = "SELECT * FROM crm.big b JOIN acme_corp.secret s ON s.id = b.id WHERE b.id = 5";
    let r = mcp_run(&mut h, 5, sql, true);
    let steps = r.plans.into_iter().next().unwrap().unwrap();
    assert!(steps.iter().any(|s| s.relation.as_deref() == Some("orders") && s.schema.as_deref() == Some("crm")), "{steps:?}");
    let v = sent.add(&Response::Plan(shape::plan(&limited, sql, false, &steps)));
    assert!(v["plan"].as_array().unwrap().iter().any(|n| n["relation"] == "hidden"), "{v}");
    assert!(mcp_run(&mut h, 5, "EXPLAIN ANALYZE SELECT 1", true).refused.is_some());
    sent.canary();
}

/// What the statement check takes for granted of PostgreSQL's functions, asked of the server
/// itself with harmless ones: which its planner calls, what `EXPLAIN` evaluates besides, how a
/// function is called without a parenthesis, and what stays in the session after the rollback.
#[test]
#[ignore = "needs Docker; see the file header"]
fn postgres_functions() {
    use kvero_core::assist::refusal::NOT_A_READ;
    let rig = Rig::start(&[PgTls::Off]);
    let extensions = rig.psql(
        0,
        "DO $$ DECLARE e text; BEGIN
           FOR e IN SELECT name FROM pg_available_extensions LOOP
             BEGIN EXECUTE format('CREATE EXTENSION IF NOT EXISTS %I CASCADE', e); EXCEPTION WHEN OTHERS THEN NULL; END;
           END LOOP; END $$;
         SELECT string_agg(extname, ' ') FROM pg_extension;",
    );
    for e in ["dblink", "isn", "pg_buffercache", "pg_prewarm", "pg_stat_statements", "pg_surgery", "pg_trgm", "pg_visibility", "tablefunc", "xml2"] {
        assert!(extensions.split_whitespace().any(|x| x == e), "{e} is not here to ask about: {extensions}");
    }
    let read = |sql: &str| kvero_core::assist::check::check(Engine::Postgres, sql, Purpose::Run).map(drop);

    // The planner may call a function that is not VOLATILE and returns no set. The check lets it
    // plan none that it refuses to run, but for the overload of `ts_rewrite` without SQL.
    let foldable = rig.psql(0, "SELECT DISTINCT proname FROM pg_proc WHERE provolatile <> 'v' AND NOT proretset AND prokind = 'f'");
    assert!(foldable.lines().any(|f| f == "isn_weak"), "PostgreSQL 17 has it IMMUTABLE");
    let planned: Vec<&str> =
        foldable.lines().filter(|f| read(&format!("SELECT \"{f}\"(1)")).is_err() && read(&format!("EXPLAIN SELECT \"{f}\"(1)")).is_ok()).collect();
    assert_eq!(planned, ["ts_rewrite"], "refused to run, but run by EXPLAIN");
    let rewrites = "SELECT provolatile, pronargs FROM pg_proc WHERE proname = 'ts_rewrite' ORDER BY pronargs";
    assert_eq!(rig.psql(0, rewrites).trim(), "v|2\ni|3", "the one with SQL is VOLATILE");

    // The same by what happens: functions that take a lock which outlasts the rollback.
    rig.psql(
        0,
        "CREATE TABLE t (id int PRIMARY KEY, q text); INSERT INTO t SELECT g, 'SELECT 1, 2, 3' FROM generate_series(1, 100) g; ANALYZE t;
         CREATE SEQUENCE s; CREATE TYPE mood AS ENUM ('ok');
         CREATE FUNCTION immutable(k int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'BEGIN PERFORM pg_advisory_lock(k); RETURN k; END';
         CREATE FUNCTION stable(k int) RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN PERFORM pg_advisory_lock(k); RETURN k; END';
         CREATE FUNCTION volatile(k int) RETURNS int LANGUAGE plpgsql VOLATILE AS 'BEGIN PERFORM pg_advisory_lock(k); RETURN k; END';",
    );
    let mut h = harness(&rig, vec![opened(rig.connection("pg", 0), false)], &[("pg", PG_PASSWORD)]);
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "pg".into() });
    let held = |k: u64| rig.psql(0, &format!("SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = {k}")).trim() == "1";
    let mut k = 1000;
    for (sql, called) in [
        ("SELECT immutable(#)", true),
        ("SELECT id FROM t WHERE id = immutable(#)", true),
        ("SELECT stable(#)", false),
        ("SELECT id FROM t WHERE id = stable(#)", true),
        ("SELECT volatile(#)", false),
        ("SELECT id FROM t WHERE id = volatile(#)", false),
    ] {
        // As the text of a run.
        k += 1;
        let r = mcp_run(&mut h, 5, &format!("EXPLAIN {}", sql.replace('#', &k.to_string())), false);
        assert_eq!((r.refused, r.o.summary.error), (None, None), "{sql}");
        assert_eq!(held(k), called, "a run of EXPLAIN {sql}");
        // As the statement the `explain` tool is given.
        k += 1;
        let r = mcp_run(&mut h, 5, &sql.replace('#', &k.to_string()), true);
        assert!(r.refused.is_none() && r.plans.len() == 1 && r.plans[0].is_ok(), "{sql}");
        assert_eq!(held(k), called, "explain of {sql}");
        // As the estimate of an approved run, on the schema session: what its planning locked is
        // given back, or the run, on a session of its own, would wait for it.
        k += 1;
        assert!(estimate(&mut h, k, "pg", &sql.replace('#', &k.to_string())).unwrap().is_some(), "{sql}");
        assert!(!held(k), "the estimate of {sql}");
        // Preparing plans nothing.
        k += 1;
        check(&mut h, k, "pg", &sql.replace('#', &k.to_string())).unwrap();
        assert!(!held(k), "check_sql of {sql}");
    }
    // Functions of the list: planned they do not run, and `explain` refuses their statements.
    for sql in [
        "SELECT pg_advisory_lock(#)",
        "SELECT id FROM t WHERE id = length(pg_advisory_lock(#)::text)",
        "SELECT query_to_xml('SELECT pg_advisory_lock(#)', true, false, '')",
        "SELECT * FROM crosstab2('SELECT pg_advisory_lock(#)::text, 1::text, 2::text')",
        "SELECT * FROM xpath_table('id', 'q', '(SELECT 1 AS id, pg_advisory_lock(#)::text AS q) x', '/a', 'true') AS x(id int, a text)",
        "SELECT * FROM connectby('(SELECT pg_advisory_lock(#)::text AS id, 1::text AS up) c', 'id', 'up', '1', 0) AS c(id text, up text, level int)",
    ] {
        k += 1;
        let sql = sql.replace('#', &k.to_string());
        let r = mcp_run(&mut h, 5, &format!("EXPLAIN {sql}"), false);
        assert_eq!((r.refused, r.o.summary.error), (None, None), "{sql}");
        assert!(!held(k), "EXPLAIN {sql}");
        assert_eq!(mcp_run(&mut h, 5, &sql, true).refused, Some(NOT_A_READ), "{sql}");
    }

    // EXPLAIN evaluates what a prepared statement is given, and a session has some: the app's
    // own, which read the types of a result.
    let r = mcp_run(&mut h, 5, "SELECT 'ok'::mood", false);
    assert!(r.o.summary.error.is_none(), "{:?}", r.o.summary.error);
    let r = mcp_run(&mut h, 5, "SELECT name FROM pg_prepared_statements WHERE parameter_types::text = '{oid}' LIMIT 1", false);
    let sql = format!("EXPLAIN EXECUTE {}(pg_try_advisory_lock(77)::int::oid)", r.o.rows(0)[0][0]);
    let r = mcp_run(&mut h, 5, &sql, false);
    assert!(!held(77), "{sql}");
    assert_eq!(r.refused, Some(NOT_A_READ), "{sql}");
    let next = || rig.psql(0, "SELECT nextval('s')").trim().parse::<i64>().unwrap();
    for sql in ["EXPLAIN EXECUTE p(nextval('s'))", "EXPLAIN CREATE TABLE u AS EXECUTE p(nextval('s'))"] {
        let before = next();
        rig.psql(0, &format!("PREPARE p(bigint) AS SELECT $1; {sql}"));
        assert_eq!(next() - before, 2, "the server calls nextval: {sql}");
        assert_eq!(read(sql), Err(NOT_A_READ), "{sql}");
    }

    // A function is called by a name after a dot too, wherever the check says so.
    let inner = "'SELECT nextval(''s'')::text, 1::text, 2::text'";
    for (sql, calls) in [
        ("SELECT (#).crosstab2", true),
        ("SELECT (#::text).crosstab", true),
        ("SELECT (ARRAY[#])[1].\"crosstab2\"", true),
        ("SELECT (SELECT #::text).crosstab2", true),
        ("SELECT x.crosstab2 FROM unnest(ARRAY[#]) x", true),
        ("SELECT x.crosstab2 FROM t, LATERAL unnest(ARRAY[#]) AS x(a) WHERE id = 1", true),
        ("SELECT x.crosstab2 FROM ROWS FROM (unnest(ARRAY[#])) x", true),
        ("SELECT unnest.crosstab2 FROM unnest(ARRAY[#])", true),
        ("SELECT btrim.crosstab2 FROM TRIM(#) WHERE btrim IS DISTINCT FROM 'x'", true),
        ("SELECT text.crosstab2 FROM CAST(# AS text)", true),
        ("SELECT * FROM crosstab2(#)", true),
        // The rows of a subquery, of a common table expression and of a table are no value.
        ("SELECT x.crosstab2 FROM (SELECT #::text) x", false),
        ("WITH x AS (SELECT #::text) SELECT x.crosstab2 FROM x", false),
        ("SELECT t.crosstab2 FROM t", false),
        ("SELECT public.t.crosstab2 FROM t", false),
        ("SELECT t.q.crosstab2 FROM t", false),
    ] {
        let sql = sql.replace('#', inner);
        let before = next();
        rig.psql(0, &format!("DO $do$ BEGIN EXECUTE $q${sql}$q$; EXCEPTION WHEN OTHERS THEN NULL; END $do$"));
        assert_eq!(next() - before > 1, calls, "on the server: {sql}");
        assert_eq!(read(&sql).is_err(), calls, "the check: {sql}");
    }

    // What an allowed function leaves in the session: runs share it, the rollback does not take
    // it back, and it is worth no more than the same random numbers twice.
    let mut seeded = || {
        assert!(mcp_run(&mut h, 5, "SELECT setseed(0.5)", false).o.summary.error.is_none());
        mcp_run(&mut h, 5, "SELECT random()", false).o.rows(0)[0][0].clone()
    };
    assert_eq!(seeded(), seeded());
    // One that sets what later statements accept is refused, planned too.
    let isbn = "SELECT '978-0-11-000533-0'::isbn13";
    for sql in ["SELECT isn_weak(true)", "SELECT (true).isn_weak", "EXPLAIN SELECT isn_weak(true)", "SELECT set_limit(0.9)"] {
        assert_eq!(mcp_run(&mut h, 5, sql, false).refused, Some(NOT_A_READ), "{sql}");
    }
    let e = mcp_run(&mut h, 5, isbn, false).o.summary.error.expect("a wrong check digit");
    assert_eq!(e.server_code().as_deref(), Some("22P02"), "{e:?}");
}

fn mysql_like(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        "CREATE TABLE customers (id int PRIMARY KEY, name varchar(40) NOT NULL DEFAULT 'CANARY-default',
           email varchar(80) UNIQUE, state enum('open','CANARY-enum') DEFAULT 'open',
           CONSTRAINT c1 CHECK (email <> 'CANARY-check')) COMMENT 'CANARY-comment';
         CREATE TABLE orders (id int PRIMARY KEY, cust int, total decimal(10,2), made datetime(3), took time,
           FOREIGN KEY (cust) REFERENCES customers(id), INDEX orders_cust (cust));
         CREATE TABLE audit (id int AUTO_INCREMENT PRIMARY KEY);
         CREATE VIEW big AS SELECT * FROM orders WHERE total > 7 AND id <> 'CANARY-view';
         INSERT INTO customers VALUES (1, 'CANARY-name', 'canary@acme.example', 'CANARY-enum'), (2, 'Bob', NULL, 'open');
         INSERT INTO orders VALUES (1, 1, 10.50, '2024-02-29 13:05:09.123', '-26:03:04'), (2, 2, 300, NULL, NULL);
         SET GLOBAL log_bin_trust_function_creators = 1;
         ANALYZE TABLE orders, customers;",
    );
    rig.mysql(o, "DELIMITER //\nCREATE FUNCTION bump() RETURNS int MODIFIES SQL DATA BEGIN INSERT INTO audit VALUES (); RETURN 1; END//\nDELIMITER ;");
    rig.mysql(o, "GRANT EXECUTE ON app.* TO 'tester'@'%'");
    let my = opened(rig.other_connection("my", o), false);
    let mut h = harness(&rig, vec![my.clone()], &[("my", MY_PASSWORD)]);
    let mut sent = Sent::default();

    // check_sql: COM_STMT_PREPARE; it refuses two statements.
    let cols = check(&mut h, 1, "my", "SELECT id, name, state FROM customers").unwrap();
    assert_eq!(cols.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "name", "state"]);
    sent.add(&Response::Checked(shape::columns(&cols, &SchemaLimit::default())));
    let sql = "SELECT totl FROM orders";
    let e = error_of(&mut sent, Engine::Mysql, sql, &check(&mut h, 2, "my", sql).unwrap_err());
    assert_eq!((e["code"].as_u64(), e["name"].as_str()), (Some(1054), Some("totl")));
    assert!(check(&mut h, 3, "my", "SELECT 1; SELECT 2").is_err(), "prepare refuses two statements");

    // describe: the enum's values are values; they go only with details.
    let v = describe(&mut h, &mut sent, 10, &my, Some("customers"));
    let state = v["tables"][0]["columns"].as_array().unwrap().iter().find(|c| c["name"] == "state").unwrap().clone();
    assert_eq!(state["type"], "enum");
    let v = describe(&mut h, &mut sent, 11, &my, Some("orders"));
    let t = v["tables"].as_array().unwrap().iter().find(|t| t["name"] == "orders").unwrap();
    assert_eq!(t["foreign_keys"][0]["references"]["table"], "customers");
    assert!(t["indexes"].as_array().unwrap().iter().any(|i| i["name"] == "orders_cust"));
    let v = describe(&mut h, &mut sent, 12, &my, None);
    assert!(v["tables"].as_array().unwrap().iter().any(|t| t["name"] == "orders" && t["estimated_rows"].is_u64()), "{v}");

    // The estimate of an approved run.
    let e = estimate(&mut h, 5, "my", "SELECT * FROM orders o JOIN customers c ON c.id = o.cust").unwrap().unwrap();
    assert!(e.cost.is_some(), "{e:?}");
    // A prepare the server refuses inside the estimate's read-only transaction ends it cleanly:
    // the estimate is the prepare's error, and the next one plans.
    let sql = "SELECT totl FROM orders";
    let e = estimate(&mut h, 6, "my", sql).unwrap_err();
    assert_eq!(error_of(&mut sent, Engine::Mysql, sql, &e)["code"].as_u64(), Some(1054), "{e:?}");
    assert!(estimate(&mut h, 7, "my", "SELECT * FROM orders").unwrap().is_some_and(|e| e.cost.is_some()));

    // MCP runs go through the binary protocol: values as the text protocol shows them.
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "my".into() });
    let r = mcp_run(&mut h, 5, "SELECT id, total, made, took FROM orders ORDER BY id", false);
    assert!(r.o.summary.error.is_none(), "{:?}", r.o.summary.error);
    assert_eq!(r.o.rows(0)[0], ["1", "10.50", "2024-02-29 13:05:09.123", "-26:03:04"]);
    answer_run(&mut sent, Engine::Mysql, "", &r);
    // The user's own tab shows the same text.
    h.open(6, "my");
    let mine = h.run(6, "SELECT id, total, made, took FROM orders ORDER BY id", true);
    assert_eq!(mine.rows(0)[0], r.o.rows(0)[0]);
    // A write function: the read-only transaction stops it.
    let sql = "SELECT bump()";
    let r = mcp_run(&mut h, 5, sql, false);
    let err = r.o.statements[0].error.clone().expect("refused by the server");
    let e = error_of(&mut sent, Engine::Mysql, sql, &err);
    assert!(matches!(e["code"].as_u64(), Some(1792 | 1290 | 1142 | 1370)), "{e} {err:?}");
    assert_eq!(rig.mysql(o, "SELECT count(*) FROM audit").trim(), "0");
    let sql = "SELECT CAST(name AS DECIMAL) + JSON_EXTRACT(name, '$') FROM customers";
    let r = mcp_run(&mut h, 5, sql, false);
    if let Some(err) = &r.o.statements[0].error {
        error_of(&mut sent, Engine::Mysql, sql, err);
    }
    // A prepare the server refuses inside the read-only transaction ends it cleanly: the next
    // statement runs.
    let sql = "SELECT totl FROM orders";
    let r = mcp_run(&mut h, 5, sql, false);
    assert_eq!(error_of(&mut sent, Engine::Mysql, sql, r.o.statements[0].error.as_ref().unwrap())["code"].as_u64(), Some(1054));
    let r = mcp_run(&mut h, 5, "SELECT 1 AS one", false);
    assert_eq!(r.o.rows(0), [["1"]], "{:?}", r.o.summary.error);

    // explain: the reduced plan, also where the server cannot prepare EXPLAIN.
    let r = mcp_run(&mut h, 5, "SELECT * FROM orders o JOIN customers c ON c.id = o.cust WHERE o.id = 2", true);
    let steps = r.plans.into_iter().next().unwrap().unwrap_or_else(|e| panic!("{e:?}"));
    assert!(steps.iter().any(|s| s.relation.is_some()), "{steps:?}");
    sent.add(&Response::Plan(shape::plan(&my, "SELECT * FROM orders o JOIN customers c ON c.id = o.cust", false, &steps)));

    // The server runs subqueries while it plans, so an EXPLAIN calls what they call: a function
    // of somebody's own, which the check cannot know, takes its lock. GET_LOCK itself is refused.
    rig.mysql(o, "DELIMITER //\nCREATE FUNCTION holds(l varchar(20)) RETURNS int NOT DETERMINISTIC NO SQL BEGIN RETURN GET_LOCK(l, 0); END//\nDELIMITER ;");
    let held = |l: &str| rig.mysql(o, &format!("SELECT IS_USED_LOCK('{l}') IS NOT NULL")).trim() == "1";
    let planned = |call: &str| format!("SELECT 1 FROM dual WHERE 1 = (SELECT 1 FROM dual WHERE {call})");
    let r = mcp_run(&mut h, 5, &format!("EXPLAIN {}", planned("holds('a')")), false);
    assert_eq!((r.refused, r.o.summary.error), (None, None));
    assert!(held("a"), "as the text of a run");
    let r = mcp_run(&mut h, 5, &planned("holds('b')"), true);
    assert!(r.refused.is_none() && r.plans.len() == 1, "{:?}", r.o.summary.error);
    assert!(held("b"), "as the statement of explain");
    assert!(estimate(&mut h, 30, "my", &planned("holds('c')")).unwrap().is_some());
    assert!(!held("c"), "the estimate of an approved run gives back what its planning locked");
    check(&mut h, 31, "my", &planned("GET_LOCK('d', 0)")).unwrap();
    assert!(!held("d"), "preparing calls nothing");
    assert!(estimate(&mut h, 32, "my", &planned("GET_LOCK('d', 0)")).unwrap().is_none());
    for (sql, explain) in [(format!("EXPLAIN {}", planned("GET_LOCK('d', 0)")), false), (planned("GET_LOCK('d', 0)"), true)] {
        assert_eq!(mcp_run(&mut h, 5, &sql, explain).refused, Some(kvero_core::assist::refusal::NOT_A_READ), "{sql}");
    }
    assert!(!held("d"));
    // What an allowed function leaves in the session, which runs share: a number for the next
    // call of it.
    assert!(mcp_run(&mut h, 5, "SELECT LAST_INSERT_ID(42)", false).o.summary.error.is_none());
    assert_eq!(mcp_run(&mut h, 5, "SELECT LAST_INSERT_ID()", false).o.rows(0), [["42"]]);

    // The locking service's locks belong to the session, so the rollback would keep them:
    // preparing takes none, and the client's run is refused before it can.
    if o == Other::Mysql {
        rig.mysql(o, "CREATE FUNCTION service_get_write_locks RETURNS INT SONAME 'locking_service.so'");
        let locks = || rig.mysql(o, "SELECT count(*) FROM performance_schema.metadata_locks WHERE object_type = 'LOCKING SERVICE'").trim().to_string();
        let sql = "SELECT service_get_write_locks('ns', 'l', 1)";
        check(&mut h, 20, "my", sql).unwrap();
        assert!(estimate(&mut h, 21, "my", sql).unwrap().is_none(), "only what may run is planned");
        let r = mcp_run(&mut h, 5, sql, false);
        assert_eq!((r.refused, locks().as_str()), (Some(kvero_core::assist::refusal::NOT_A_READ), "0"));
        // The user's own tab may take one, and it outlasts the user's rollback too.
        let mine = h.run(6, &format!("START TRANSACTION READ ONLY; {sql}; ROLLBACK"), true);
        assert!(mine.summary.error.is_none(), "{:?}", mine.summary.error);
        assert_eq!(locks(), "1");
    }

    // Protect's assumption: DESC ANALYZE of a multi-table DELETE writes (it is refused anyway).
    let r = mcp_run(&mut h, 5, "DESC ANALYZE DELETE o FROM orders o JOIN customers c ON c.id = o.cust", false);
    assert!(r.refused.is_some());
    sent.canary();
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql() {
    mysql_like(Other::Mysql);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mariadb() {
    mysql_like(Other::Mariadb);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd("CREATE DATABASE erp");
    rig.sqlcmd("USE erp; EXEC('CREATE SCHEMA crm'); EXEC('CREATE SCHEMA acme_corp');");
    // Filtered indexes need QUOTED_IDENTIFIER, which sqlcmd leaves off.
    rig.sqlcmd(
        "SET QUOTED_IDENTIFIER ON; USE erp;
         CREATE TABLE crm.customers (id int PRIMARY KEY, name nvarchar(40) NOT NULL DEFAULT N'CANARY-default',
           email nvarchar(80) UNIQUE, CONSTRAINT c1 CHECK (email <> N'CANARY-check'));
         CREATE TABLE crm.orders (id int PRIMARY KEY, cust int REFERENCES crm.customers(id), total decimal(10,2));
         CREATE INDEX orders_big ON crm.orders (cust) WHERE total > 100;
         CREATE TABLE acme_corp.secret (id int);
         INSERT INTO crm.customers VALUES (1, N'CANARY-name', N'canary@acme.example'), (2, N'Bob', NULL);
         INSERT INTO crm.orders VALUES (1, 1, 10.5), (2, 2, 300);",
    );
    rig.sqlcmd("USE erp; EXEC('CREATE VIEW crm.big AS SELECT * FROM crm.orders WHERE total > 7 AND id <> 0');");
    rig.sqlcmd(&format!(
        "CREATE LOGIN reader WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF;
         CREATE LOGIN writer WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF;"
    ));
    rig.sqlcmd(
        "USE erp; CREATE USER reader FOR LOGIN reader; ALTER ROLE db_datareader ADD MEMBER reader;
         CREATE USER writer FOR LOGIN writer; ALTER ROLE db_datareader ADD MEMBER writer;
         GRANT UPDATE ON crm.orders TO writer;",
    );
    let login = |id: &str, user: &str| {
        let mut c = opened(rig.other_connection(id, Other::Mssql), false);
        c.user = Some(user.into());
        c.database = Some("erp".into());
        c
    };
    let (reader, writer) = (login("msr", "reader"), login("msw", "writer"));
    let mut sa = login("msa", "sa");
    sa.mcp_schemas = Some(vec!["crm".into()]);
    // One login per fixed role of this server, each a reader of erp besides. The roles are asked
    // from the server, so one the rights check does not know of shows below.
    let names = |sql: &str| -> Vec<String> { rig.sqlcmd(sql).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect() };
    let server_roles = names("SELECT name FROM sys.server_principals WHERE type = 'R' AND (is_fixed_role = 1 OR name LIKE '##MS[_]%') AND name <> 'public'");
    let database_roles = names("SELECT name FROM erp.sys.database_principals WHERE type = 'R' AND is_fixed_role = 1 AND name <> 'public'");
    assert!(server_roles.len() >= 8 && database_roles.len() >= 9, "{server_roles:?} {database_roles:?}");
    let mut in_role: Vec<(String, String)> = Vec::new();
    // SQL Server 2017 and 2019 on Linux take nobody into `bulkadmin`.
    let no_bulk = matches!(names("SELECT SERVERPROPERTY('ProductMajorVersion')")[0].as_str(), "14" | "15");
    for (i, role) in server_roles.iter().enumerate().filter(|(_, r)| !(no_bulk && *r == "bulkadmin")) {
        let user = format!("srv{i}");
        rig.sqlcmd(&format!(
            "CREATE LOGIN {user} WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF; ALTER SERVER ROLE [{role}] ADD MEMBER {user};
             USE erp; CREATE USER {user} FOR LOGIN {user}; ALTER ROLE db_datareader ADD MEMBER {user};"
        ));
        in_role.push((user, role.clone()));
    }
    for (i, role) in database_roles.iter().enumerate() {
        let user = format!("dbr{i}");
        rig.sqlcmd(&format!(
            "CREATE LOGIN {user} WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF;
             USE erp; CREATE USER {user} FOR LOGIN {user}; ALTER ROLE [{role}] ADD MEMBER {user};"
        ));
        in_role.push((user, role.clone()));
    }
    let mut conns = vec![reader.clone(), writer, sa.clone()];
    conns.extend(in_role.iter().map(|(user, _)| login(user, user)));
    let mut passwords = vec![("msr", MSSQL_PASSWORD), ("msw", MSSQL_PASSWORD), ("msa", MSSQL_PASSWORD)];
    passwords.extend(in_role.iter().map(|(user, _)| (user.as_str(), MSSQL_PASSWORD)));
    let mut h = harness(&rig, conns, &passwords);
    let mut sent = Sent::default();

    // check_sql: sp_describe_first_result_set, the SQL a parameter of the call.
    let cols = check(&mut h, 1, "msr", "SELECT c.id, c.name, o.total FROM crm.customers c JOIN crm.orders o ON o.cust = c.id").unwrap();
    assert_eq!(
        cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(),
        [("id", "int"), ("name", "nvarchar(40)"), ("total", "decimal(10,2)")]
    );
    sent.add(&Response::Checked(shape::columns(&cols, &SchemaLimit::default())));
    let sql = "SELECT nope FROM crm.customers WHERE name = N'it''s'";
    let e = error_of(&mut sent, Engine::Mssql, sql, &check(&mut h, 2, "msr", sql).unwrap_err());
    assert!(e["code"].is_u64(), "{e}");
    // Describing a DELETE checks the rights for it; the reader has none.
    let sql = "DELETE FROM crm.orders";
    let e = error_of(&mut sent, Engine::Mssql, sql, &check(&mut h, 3, "msr", sql).unwrap_err());
    assert_eq!((e["code"].as_u64(), e["message"].as_str()), (Some(229), Some("permission denied on the object")));
    assert_eq!(check(&mut h, 4, "msa", "DELETE FROM crm.orders").unwrap(), []);
    assert_eq!(rig.sqlcmd("SELECT count(*) FROM erp.crm.orders").trim(), "2", "described, never run");

    // describe, with the schema limit of `sa`'s profile.
    let v = describe(&mut h, &mut sent, 10, &reader, Some("orders"));
    let t = &v["tables"][0];
    assert_eq!(t["foreign_keys"][0]["references"]["table"], "customers");
    let big = t["indexes"].as_array().unwrap().iter().find(|i| i["name"] == "orders_big").unwrap();
    assert_eq!((big["partial"].as_bool(), big.get("where")), (Some(true), None));
    assert_eq!(t["estimated_rows"], 2);
    let v = describe(&mut h, &mut sent, 11, &sa, None);
    assert!(v["tables"].as_array().unwrap().iter().all(|t| t["schema"] == "crm"), "{v}");

    // A login that can write is refused for runs; one that can only read runs, rolled back.
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "msw".into() });
    let r = mcp_run(&mut h, 5, "SELECT 1 AS one", false);
    assert_eq!(r.refused, Some(kvero_core::assist::refusal::RIGHTS));
    h.send(Command::OpenMcp { tab: 6, session: 0, connection: "msr".into() });
    let r = mcp_run(&mut h, 6, "SELECT id, name FROM crm.customers ORDER BY id\nGO\nSELECT count(*) AS n FROM crm.orders", false);
    assert!(r.o.summary.error.is_none(), "{:?}", r.o.summary.error);
    assert_eq!(r.o.rows(1), [["2"]]);
    answer_run(&mut sent, Engine::Mssql, "", &r);
    // Every fixed role that can change something is refused; those that only read, connect or
    // deny writes are not. (`db_denydatareader` is refused too: it may not read the catalog the
    // check asks, and unanswered counts as "can write".)
    const READS_ONLY: &[&str] = &[
        "db_datareader",
        "db_denydatawriter",
        "##MS_DatabaseConnector##",
        "##MS_DefinitionReader##",
        "##MS_PerformanceDefinitionReader##",
        "##MS_SecurityDefinitionReader##",
        "##MS_ServerPerformanceStateReader##",
        "##MS_ServerSecurityStateReader##",
        "##MS_ServerStateReader##",
    ];
    for (i, (user, role)) in in_role.iter().enumerate() {
        let tab = 100 + i as u64;
        h.send(Command::OpenMcp { tab, session: 0, connection: user.clone() });
        let r = mcp_run(&mut h, tab, "SELECT 1 AS one", false);
        if READS_ONLY.contains(&role.as_str()) {
            assert!(r.refused.is_none() && r.o.summary.error.is_none(), "{role} only reads: {:?} {:?}", r.refused, r.o.summary.error);
        } else {
            assert_eq!(r.refused, Some(kvero_core::assist::refusal::RIGHTS), "{role} can change things");
        }
        h.send(Command::Close { tab });
    }
    let sql = "SELECT CAST(name AS int) FROM crm.customers";
    let r = mcp_run(&mut h, 6, sql, false);
    let err = r.o.statements[0].error.as_ref().unwrap();
    assert!(err.message.contains("CANARY-name"), "{err:?}");
    assert_eq!(error_of(&mut sent, Engine::Mssql, sql, err)["code"], 245);
    // SQL Server prepares nothing to prove a statement single, and plans no estimate. A
    // statement it refuses inside the transaction ends that cleanly: the next statement's own
    // transaction is the only one open.
    let sql = "SELECT nope FROM crm.customers";
    let r = mcp_run(&mut h, 6, sql, false);
    assert_eq!(error_of(&mut sent, Engine::Mssql, sql, r.o.statements[0].error.as_ref().unwrap())["code"], 207);
    let r = mcp_run(&mut h, 6, "SELECT @@TRANCOUNT AS n", false);
    assert_eq!(r.o.rows(0), [["1"]], "{:?} {:?}", r.refused, r.o.summary.error);
    assert!(estimate(&mut h, 12, "msr", "SELECT * FROM crm.orders").unwrap().is_none(), "no estimate");

    // explain through showplan needs the SHOWPLAN right; refused, the session still runs.
    let sql = "SELECT * FROM crm.big WHERE id = 2";
    let r = mcp_run(&mut h, 6, sql, true);
    let e = r.plans.into_iter().next().unwrap().unwrap_err();
    assert_eq!(error_of(&mut sent, Engine::Mssql, sql, &e)["code"], 262);
    let r = mcp_run(&mut h, 6, "SELECT 41 AS answer", false);
    assert_eq!(r.o.rows(0), [["41"]], "results, not plans");
    rig.sqlcmd("USE erp; GRANT SHOWPLAN TO reader;");
    // Granted: the plan, and showplan switched off again, so the next run runs.
    let r = mcp_run(&mut h, 6, sql, true);
    let steps = r.plans.into_iter().next().unwrap().unwrap_or_else(|e| panic!("{e:?}"));
    assert!(steps.iter().any(|s| s.relation.as_deref() == Some("orders")), "{steps:?}");
    sent.add(&Response::Plan(shape::plan(&reader, sql, false, &steps)));
    let r = mcp_run(&mut h, 6, "SELECT 42 AS answer", false);
    assert_eq!(r.o.rows(0), [["42"]], "results again, not plans");
    sent.canary();
}

/// Statements of `sa` for a login, each with the database to run it in; `{u}` is the login's name.
type Setup = &'static [(&'static str, &'static str)];

/// Logins that can change something, each a reader of `erp` besides. (That each fixed role is
/// looked at is in [`mssql`].)
const CAN_WRITE: &[(&str, Setup)] = &[
    // In another database than the session's.
    ("xdb_writer", &[("other_db", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE db_datawriter ADD MEMBER {u}")]),
    ("xdb_public", &[("public_db", "CREATE USER {u} FOR LOGIN {u}")]),
    ("xp_exec", &[("master", "CREATE USER {u} FOR LOGIN {u}; GRANT EXECUTE ON xp_cmdshell TO {u}")]),
    ("agent_u", &[("msdb", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE SQLAgentUserRole ADD MEMBER {u}")]),
    // On the server.
    ("srv_alt", &[("master", "GRANT ALTER SETTINGS TO {u}")]),
    ("srv_owner", &[("master", "CREATE SERVER ROLE srv_owned AUTHORIZATION {u}")]),
    ("alt_login", &[("master", "GRANT ALTER ON LOGIN::sa TO {u}")]),
    (
        "endpoint",
        &[(
            "master",
            "CREATE SERVER ROLE inner_s; CREATE SERVER ROLE outer_s; GRANT ALTER ON ENDPOINT::[TSQL Default TCP] TO outer_s; ALTER SERVER ROLE outer_s ADD MEMBER inner_s; ALTER SERVER ROLE inner_s ADD MEMBER {u}",
        )],
    ),
    ("srv_opt", &[("master", "GRANT VIEW SERVER STATE TO {u} WITH GRANT OPTION")]),
    ("imp_login", &[("master", "GRANT IMPERSONATE ON LOGIN::sa TO {u}")]),
    // On the database, a schema, and each kind of object.
    ("ddl_u", &[("erp", "GRANT CREATE TABLE TO {u}")]),
    ("sch_u", &[("erp", "GRANT INSERT ON SCHEMA::empty_s TO {u}")]),
    ("seq_upd", &[("erp", "GRANT UPDATE ON OBJECT::dbo.seq TO {u}")]),
    ("q_rcv", &[("erp", "GRANT RECEIVE ON OBJECT::dbo.q TO {u}")]),
    ("svc_send", &[("erp", "GRANT SEND ON SERVICE::svc TO {u}")]),
    ("proc_exec", &[("erp", "GRANT EXECUTE ON dbo.p TO {u}")]),
    ("col_upd", &[("erp", "GRANT UPDATE ON crm.orders (total) TO {u}")]),
    (
        "col_left",
        &[("erp", "CREATE ROLE left_r; GRANT UPDATE ON crm.orders TO left_r; ALTER ROLE left_r ADD MEMBER {u}; DENY UPDATE ON crm.orders (total) TO {u}")],
    ),
    ("ctl_left", &[("erp", "GRANT CONTROL ON crm.orders TO {u}; ALTER ROLE db_denydatawriter ADD MEMBER {u}")]),
    ("odd_upd", &[("erp", "GRANT UPDATE ON [a.b]]c].[t.x\"y] TO {u}")]),
    // On a synonym, and on the table in another database one stands for.
    ("syn_own", &[("erp", "GRANT DELETE ON dbo.near_syn TO {u}")]),
    ("syn_far", &[("erp", "GRANT SELECT ON dbo.far_syn TO {u}"), ("other_db", "CREATE USER {u} FOR LOGIN {u}; GRANT SELECT, INSERT ON dbo.t TO {u}")]),
    // Through a role in a role.
    (
        "nested",
        &[(
            "erp",
            "CREATE ROLE inner_r; CREATE ROLE outer_r; GRANT DELETE ON crm.orders TO outer_r; ALTER ROLE outer_r ADD MEMBER inner_r; ALTER ROLE inner_r ADD MEMBER {u}",
        )],
    ),
    // Acting as somebody else, whatever the name.
    ("imp_u", &[("erp", "GRANT IMPERSONATE ON USER::dbo TO {u}")]),
    ("imp_dot", &[("erp", "GRANT IMPERSONATE ON USER::[a.b] TO {u}")]),
    ("imp_open", &[("erp", "GRANT IMPERSONATE ON USER::[a[b] TO {u}")]),
    ("imp_close", &[("erp", "GRANT IMPERSONATE ON USER::[a]]b] TO {u}")]),
    ("imp_quote", &[("erp", "GRANT IMPERSONATE ON USER::[a\"b'c] TO {u}")]),
    ("role_alt", &[("erp", "CREATE ROLE some_r; GRANT ALTER ON ROLE::some_r TO {u}")]),
    // As the owner, and by passing a harmless right on.
    ("sch_own", &[("erp", "EXEC('CREATE SCHEMA own_s AUTHORIZATION {u}')")]),
    ("obj_own", &[("erp", "CREATE TABLE dbo.owned (id int); ALTER AUTHORIZATION ON OBJECT::dbo.owned TO {u}")]),
    ("role_own", &[("erp", "CREATE ROLE own_r AUTHORIZATION {u}")]),
    ("type_own", &[("erp", "CREATE TYPE dbo.own_t FROM int; ALTER AUTHORIZATION ON TYPE::dbo.own_t TO {u}")]),
    ("grant_opt", &[("erp", "GRANT SELECT ON crm.orders TO {u} WITH GRANT OPTION")]),
    // Kept from seeing what it can do: nothing says that it writes nowhere.
    ("hid_any", &[("master", "DENY VIEW ANY DATABASE TO {u}")]),
    ("hid_srv", &[("master", "DENY VIEW ANY DEFINITION TO {u}")]),
    ("hid_srole", &[("master", "CREATE SERVER ROLE blind_s; ALTER SERVER ROLE blind_s ADD MEMBER {u}; DENY VIEW ANY DEFINITION TO blind_s")]),
    ("hid_obj", &[("erp", "GRANT UPDATE ON crm.orders TO {u}; DENY VIEW DEFINITION ON crm.orders TO {u}")]),
    ("hid_def", &[("erp", "DENY VIEW DEFINITION TO {u}; GRANT UPDATE ON crm.orders TO {u}")]),
    ("hid_role", &[("erp", "CREATE ROLE blind_r; ALTER ROLE blind_r ADD MEMBER {u}; DENY VIEW DEFINITION TO blind_r")]),
    ("hid_sch", &[("erp", "DENY VIEW DEFINITION ON SCHEMA::crm TO {u}")]),
];

/// Those of [`CAN_WRITE`] whose rights in `erp` show on its schemas, objects, users and roles.
const BY_EFFECT: &[&str] = &[
    "sch_u", "seq_upd", "q_rcv", "proc_exec", "ctl_left", "odd_upd", "syn_own", "nested", "imp_u", "imp_dot", "imp_open", "imp_close", "imp_quote", "role_alt",
    "sch_own", "obj_own", "role_own",
];

/// Logins that only read, each a reader of `erp`.
const ONLY_READS: &[(&str, Setup)] = &[
    ("plain", &[]),
    ("planner", &[("erp", "GRANT SHOWPLAN TO {u}")]),
    // Three databases more, one with Turkish and case-sensitive names, one with a name to quote.
    (
        "wide",
        &[
            ("other_db", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE db_datareader ADD MEMBER {u}"),
            ("turkish_db", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE db_datareader ADD MEMBER {u}"),
            ("[a.b]]c'd]", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE db_datareader ADD MEMBER {u}"),
        ],
    ),
    // Every database, by rights on the server, but the one where everybody can write.
    (
        "everywhere",
        &[
            ("master", "GRANT CONNECT ANY DATABASE TO {u}; GRANT SELECT ALL USER SECURABLES TO {u}"),
            ("public_db", "CREATE USER {u} FOR LOGIN {u}; DENY CONNECT TO {u}"),
        ],
    ),
    // Rights to look at definitions and state, and to declare a variable of a type.
    (
        "looker",
        &[
            ("master", "GRANT VIEW SERVER STATE TO {u}; GRANT VIEW ANY DEFINITION TO {u}"),
            ("erp", "GRANT VIEW DEFINITION TO {u}; GRANT EXECUTE ON TYPE::dbo.money_t TO {u}; GRANT REFERENCES ON crm.orders TO {u}"),
        ],
    ),
    // Rights that a deny takes back.
    ("denied", &[("erp", "GRANT UPDATE ON crm.orders TO {u}; ALTER ROLE db_denydatawriter ADD MEMBER {u}")]),
    (
        "denied_obj",
        &[(
            "erp",
            "CREATE ROLE writers_r; GRANT INSERT, UPDATE ON crm.orders TO writers_r; ALTER ROLE writers_r ADD MEMBER {u}; DENY INSERT, UPDATE ON crm.orders TO {u}",
        )],
    ),
    // Users of databases the server lets nobody like them into.
    ("shut_out", &[("offline_db", "CREATE USER {u} FOR LOGIN {u}"), ("owners_db", "CREATE USER {u} FOR LOGIN {u}; ALTER ROLE db_datawriter ADD MEMBER {u}")]),
];

/// The databases the logins of the rights tests are in, with what [`CAN_WRITE`] and [`ONLY_READS`]
/// name in them.
fn mssql_rights_rig() -> Rig {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    for db in ["erp", "other_db", "public_db", "offline_db", "owners_db", "turkish_db COLLATE Turkish_100_CS_AS", "[a.b]]c'd]"] {
        rig.sqlcmd(&format!("CREATE DATABASE {db}"));
    }
    rig.sqlcmd(
        "USE erp; EXEC('CREATE SCHEMA crm'); EXEC('CREATE SCHEMA empty_s'); EXEC('CREATE SCHEMA [a.b]]c]'); EXEC('CREATE PROCEDURE dbo.p AS SELECT 1');",
    );
    rig.sqlcmd(
        "USE erp; CREATE TABLE crm.orders (id int PRIMARY KEY, total decimal(10,2)); INSERT INTO crm.orders VALUES (1, 10.5), (2, 300);
         CREATE TABLE [a.b]]c].[t.x\"y] (id int);
         CREATE SEQUENCE dbo.seq AS int START WITH 1 INCREMENT BY 1;
         CREATE QUEUE dbo.q; CREATE SERVICE svc ON QUEUE dbo.q;
         CREATE TYPE dbo.money_t FROM decimal(10,2);
         CREATE SYNONYM dbo.near_syn FOR crm.orders; CREATE SYNONYM dbo.far_syn FOR other_db.dbo.t;
         CREATE USER [a.b] WITHOUT LOGIN; CREATE USER [a[b] WITHOUT LOGIN; CREATE USER [a]]b] WITHOUT LOGIN; CREATE USER [a\"b'c] WITHOUT LOGIN;",
    );
    rig.sqlcmd("USE other_db; CREATE TABLE dbo.t (id int); INSERT INTO dbo.t VALUES (7);");
    rig.sqlcmd("USE public_db; CREATE TABLE dbo.t (id int); GRANT UPDATE ON dbo.t TO public;");
    rig.sqlcmd("USE turkish_db; CREATE TABLE dbo.Kisi (id int);");
    rig
}

/// Adds a login that reads `erp`, with what `setup` gives it; its connection to `erp`.
fn mssql_login(rig: &Rig, name: &str, setup: Setup) -> Connection {
    rig.sqlcmd(&format!(
        "CREATE LOGIN {name} WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF;
         USE erp; CREATE USER {name} FOR LOGIN {name}; ALTER ROLE db_datareader ADD MEMBER {name};"
    ));
    for (db, sql) in setup {
        rig.sqlcmd(&format!("USE {db}; {}", sql.replace("{u}", name)));
    }
    let mut c = opened(rig.other_connection(name, Other::Mssql), false);
    c.user = Some(name.into());
    c.database = Some("erp".into());
    c
}

/// SQL Server runs nothing for a login that can change anything the client's SQL reaches, in
/// whatever way it can, or that is kept from seeing whether it can. One that only reads runs, in
/// each of its databases. For want of the others, this server also answers what Azure SQL
/// Database and a Managed Instance are asked, and what is asked where a login may have rights
/// through a group.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql_rights() {
    let rig = mssql_rights_rig();
    let logins: Vec<(&str, Setup, bool)> =
        CAN_WRITE.iter().map(|(name, setup)| (*name, *setup, true)).chain(ONLY_READS.iter().map(|(name, setup)| (*name, *setup, false))).collect();
    let mut conns: Vec<Connection> = logins.iter().map(|(name, setup, _)| mssql_login(&rig, name, setup)).collect();
    // The session itself in the case-sensitive database.
    let mut turkish = conns.iter().find(|c| c.id == "wide").unwrap().clone();
    turkish.id = "turkish".into();
    turkish.database = Some("turkish_db".into());
    conns.push(turkish);
    rig.sqlcmd("ALTER DATABASE offline_db SET OFFLINE WITH ROLLBACK IMMEDIATE; ALTER DATABASE owners_db SET RESTRICTED_USER WITH ROLLBACK IMMEDIATE;");
    let passwords: Vec<(&str, &str)> = logins.iter().map(|(name, ..)| (*name, MSSQL_PASSWORD)).chain([("turkish", MSSQL_PASSWORD)]).collect();
    let mut h = harness(&rig, conns, &passwords);

    let (single, managed) = (kvero_engine::testing::mssql_rights_batch(Some(5)), kvero_engine::testing::mssql_rights_batch(Some(8)));
    let by_group = single.replace("IF @yes = 0 AND (EXISTS", "IF 1 = 1 OR (EXISTS");
    assert_ne!(by_group, single);
    // All are looked at before any is complained of.
    let mut wrong = Vec::new();
    for (i, (name, setup, writes)) in logins.iter().enumerate() {
        let (tab, mine) = (100 + i as u64, 500 + i as u64);
        h.send(Command::OpenMcp { tab, session: 0, connection: (*name).into() });
        let r = mcp_run(&mut h, tab, "SELECT DB_NAME() AS db, @@LOCK_TIMEOUT AS wait", false);
        let refused = r.refused == Some(kvero_core::assist::refusal::RIGHTS);
        if refused != *writes || r.o.summary.error.is_some() || (!writes && r.o.rows(0) != [["erp", "-1"]]) {
            wrong.push(format!("{name}: refused {:?}, {:?}", r.refused, r.o.summary.error));
        }
        h.send(Command::Close { tab });
        // What the other editions are asked, by the login itself in a tab of the user's. A single
        // database tells of the writers only that have their rights there, and so does the
        // question for a group, which looks at the common kinds of things only.
        h.open(mine, name);
        let within = *name == "srv_alt" || setup.iter().all(|(db, _)| *db == "erp");
        for (edition, sql, tells) in [("Azure", single, within), ("a group", &by_group, BY_EFFECT.contains(name)), ("a Managed Instance", managed, true)] {
            let o = h.run(mine, sql, true);
            let answer = if o.sets.len() == 1 { o.rows(0) } else { Vec::new() };
            if o.summary.error.is_some() || (*writes && tells && answer != [["1"]]) || (!writes && answer != [["0"]]) {
                wrong.push(format!("{name}, as in {edition}: {answer:?}, {:?}", o.summary.error));
            }
        }
        h.send(Command::Close { tab: mine });
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));

    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "wide".into() });
    let r = mcp_run(&mut h, 5, "SELECT (SELECT count(*) FROM crm.orders) AS here, id FROM other_db.dbo.t", false);
    assert_eq!(r.o.rows(0), [["2", "7"]], "{:?} {:?}", r.refused, r.o.summary.error);
    h.send(Command::OpenMcp { tab: 6, session: 0, connection: "turkish".into() });
    let r = mcp_run(&mut h, 6, "SELECT count(*) AS n FROM dbo.Kisi", false);
    assert_eq!(r.o.rows(0), [["0"]], "{:?} {:?}", r.refused, r.o.summary.error);
}

/// The rights are asked before each run and each explain: a session opened while its login only
/// read is refused from when the login can write, as a new one is, and runs again on the same
/// connection once the right is gone.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql_rights_given_and_taken() {
    const RIGHTS: Option<&str> = Some(kvero_core::assist::refusal::RIGHTS);
    let rig = mssql_rights_rig();
    let reader = mssql_login(&rig, "reader", &[("erp", "GRANT SHOWPLAN TO {u}"), ("other_db", "CREATE USER {u} FOR LOGIN {u}")]);
    let mut h = harness(&rig, vec![reader], &[("reader", MSSQL_PASSWORD)]);
    let plan_of = "SELECT * FROM crm.orders WHERE id = 2";
    let runs = |h: &mut Harness, after: &str| -> String {
        let r = mcp_run(h, 5, "SELECT @@SPID AS id", false);
        assert!(r.refused.is_none() && r.o.summary.error.is_none(), "after {after}: {:?} {:?}", r.refused, r.o.summary.error);
        let id = r.o.rows(0)[0][0].clone();
        let r = mcp_run(h, 5, plan_of, true);
        assert!(r.refused.is_none() && matches!(r.plans[..], [Ok(_)]), "after {after}: {:?} {:?}", r.refused, r.plans);
        id
    };
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "reader".into() });
    let session = runs(&mut h, "opening");
    let changes = [
        ("erp", "GRANT UPDATE ON crm.orders TO reader", "REVOKE UPDATE ON crm.orders FROM reader"),
        ("erp", "ALTER ROLE db_datawriter ADD MEMBER reader", "ALTER ROLE db_datawriter DROP MEMBER reader"),
        ("other_db", "GRANT INSERT ON dbo.t TO reader", "REVOKE INSERT ON dbo.t FROM reader"),
        ("public_db", "GRANT CONNECT TO guest", "REVOKE CONNECT FROM guest"),
        ("master", "GRANT ALTER TRACE TO reader", "REVOKE ALTER TRACE FROM reader"),
        ("master", "ALTER SERVER ROLE processadmin ADD MEMBER reader", "ALTER SERVER ROLE processadmin DROP MEMBER reader"),
    ];
    for (i, (db, give, take)) in changes.iter().enumerate() {
        rig.sqlcmd(&format!("USE {db}; {give};"));
        let fresh = 10 + i as u64;
        h.send(Command::OpenMcp { tab: fresh, session: 0, connection: "reader".into() });
        for tab in [5, fresh] {
            let r = mcp_run(&mut h, tab, "SELECT 1 AS one", false);
            assert_eq!(r.refused, RIGHTS, "a run in tab {tab} after {give}: {:?}", r.o.summary.error);
            assert!(r.o.sets.is_empty() && r.o.statements.is_empty(), "nothing ran after {give}");
            let r = mcp_run(&mut h, tab, plan_of, true);
            assert_eq!(r.refused, RIGHTS, "an explain in tab {tab} after {give}: {:?}", r.o.summary.error);
            assert!(r.plans.is_empty(), "no plan after {give}");
        }
        h.send(Command::Close { tab: fresh });
        rig.sqlcmd(&format!("USE {db}; {take};"));
        assert_eq!(runs(&mut h, take), session, "the same session after {take}");
    }
}

/// A question about the rights that gets no answer says nothing of them: cancelled, the run ends
/// as cancelled; with the connection lost, or the wait for somebody else's lock over, with that
/// error. None is a refusal, which the app would remember of the login, and none lets the SQL
/// through. The server is held up by a transaction that is granting a right.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql_rights_without_an_answer() {
    let rig = mssql_rights_rig();
    let reader = mssql_login(&rig, "reader", &[]);
    let mut sa = opened(rig.other_connection("sa", Other::Mssql), false);
    sa.database = Some("erp".into());
    let mut h = harness(&rig, vec![reader, sa], &[("reader", MSSQL_PASSWORD), ("sa", MSSQL_PASSWORD)]);
    let ran = |r: &McpOutcome| r.refused.is_none() && r.o.summary.error.is_none() && !r.o.summary.cancelled;
    h.open(1, "sa");
    h.open(2, "sa");
    h.send(Command::OpenMcp { tab: 5, session: 0, connection: "reader".into() });
    let r = mcp_run(&mut h, 5, "SELECT @@SPID AS id", false);
    let session = r.o.rows(0)[0][0].clone();
    // Starts a run and waits until the server holds its question up; the run's number.
    let held = |h: &mut Harness| {
        let run = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        h.send(Command::McpRun { tab: 5, run, sql: "SELECT 1 AS one".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
        let waits = format!("SELECT count(*) FROM sys.dm_exec_requests WHERE session_id = {session} AND wait_type LIKE 'LCK%'");
        let deadline = std::time::Instant::now() + T;
        while h.run(2, &waits, true).rows(0) != [["1"]] {
            assert!(std::time::Instant::now() < deadline, "the check waits for the lock");
        }
        run
    };

    // Somebody making or altering a table does not hold the check up.
    h.run(1, "BEGIN TRAN; ALTER TABLE crm.orders ADD note int; CREATE TABLE crm.fresh (id int);", true);
    let r = mcp_run(&mut h, 5, "SELECT 1 AS one", false);
    assert!(ran(&r), "{:?} {:?}", r.refused, r.o.summary);
    h.run(1, "ROLLBACK", true);

    h.run(1, "BEGIN TRAN; GRANT SELECT ON crm.orders TO public;", true);
    let run = held(&mut h);
    h.send(Command::CancelMcp { tab: 5, run });
    let r = mcp_outcome(&mut h, 5);
    assert!(r.o.summary.cancelled && r.o.summary.error.is_none() && r.refused.is_none(), "{:?} {:?}", r.refused, r.o.summary);
    assert!(r.o.sets.is_empty() && r.o.statements.is_empty(), "nothing of the client's ran");

    let r = mcp_run(&mut h, 5, "SELECT 1 AS one", false);
    let e = r.o.summary.error.as_ref().expect("the wait for the lock ends");
    assert_eq!((e.server_code().as_deref(), e.position.as_ref(), r.refused), (Some("1222"), None, None), "{e:?}");
    assert!(r.o.sets.is_empty(), "nothing of the client's ran");

    held(&mut h);
    h.run(2, &format!("KILL {session}"), true);
    let r = mcp_outcome(&mut h, 5);
    assert!(r.o.summary.error.is_some() && r.refused.is_none(), "{:?} {:?}", r.refused, r.o.summary);
    assert!(r.o.sets.is_empty(), "nothing of the client's ran");

    h.run(1, "ROLLBACK", true);
    let r = mcp_run(&mut h, 5, "SELECT @@LOCK_TIMEOUT AS wait", false);
    assert!(ran(&r) && r.o.rows(0) == [["-1"]], "{:?} {:?}", r.refused, r.o.summary);
}

/// A TCP proxy on a loopback port in front of `127.0.0.1:target`. Each time a client sends
/// `trigger` (in UTF-16, as a T-SQL batch carries it), the server's answers are held back for
/// `hold`, and the channel says so: a cancel sent then reaches the server after the statement
/// it was meant for, as over a slow link. The proxy lives as long as the test process.
fn holding_proxy(target: u16, trigger: &str, hold: Duration) -> (u16, std::sync::mpsc::Receiver<()>) {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::Mutex;
    use std::time::Instant;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pattern: Vec<u8> = trigger.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { break };
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
            let until: Arc<Mutex<Option<Instant>>> = Arc::default();
            let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            let (held, pattern, tx) = (until.clone(), pattern.clone(), tx.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                // The end of what came before, for a trigger split across reads.
                let mut tail: Vec<u8> = Vec::new();
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    tail.extend_from_slice(&buf[..n]);
                    if tail.windows(pattern.len()).any(|w| w == pattern) {
                        *held.lock().unwrap() = Some(Instant::now() + hold);
                        let _ = tx.send(());
                        tail.clear();
                    }
                    let keep = tail.len().saturating_sub(pattern.len());
                    tail.drain(..keep);
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = to.shutdown(Shutdown::Write);
            });
            let (mut from, mut to) = (server, client);
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    let wait = until.lock().unwrap().map(|t| t.saturating_duration_since(Instant::now()));
                    if let Some(w) = wait {
                        std::thread::sleep(w);
                    }
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = to.shutdown(Shutdown::Write);
            });
        }
    });
    (port, rx)
}

/// R3: a cancel of an explain that reaches SQL Server during `SET SHOWPLAN_XML ON` (the server
/// runs the SET, then takes the cancel) leaves no session in showplan mode behind: the next run
/// gets rows, not plans. The explain is answered as cancelled, without a plan or an error.
#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql_cancel_during_showplan_on() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    rig.sqlcmd("CREATE DATABASE erp");
    rig.sqlcmd("USE erp; EXEC('CREATE SCHEMA crm');");
    rig.sqlcmd("USE erp; CREATE TABLE crm.orders (id int PRIMARY KEY, total decimal(10,2)); INSERT INTO crm.orders VALUES (1, 10.5), (2, 300);");
    rig.sqlcmd(&format!("CREATE LOGIN reader WITH PASSWORD = '{MSSQL_PASSWORD}', CHECK_POLICY = OFF;"));
    rig.sqlcmd("USE erp; CREATE USER reader FOR LOGIN reader; ALTER ROLE db_datareader ADD MEMBER reader; GRANT SHOWPLAN TO reader;");
    let (port, triggered) = holding_proxy(rig.other(Other::Mssql).published, "SHOWPLAN_XML ON", Duration::from_millis(1500));
    // Plain after the login, so the proxy can see the batches.
    let mut c = opened(rig.other_direct("msp", Other::Mssql), false);
    c.user = Some("reader".into());
    c.database = Some("erp".into());
    c.port = Some(port);
    c.tls = Some(kvero_core::config::TlsMode::Off);
    let mut h = harness(&rig, vec![c], &[("msp", MSSQL_PASSWORD)]);
    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "msp".into() });
    let r = mcp_run(&mut h, 7, "SELECT 41 AS answer", false);
    assert_eq!(r.o.rows(0), [["41"]], "{:?}", r.o.summary);

    let token = NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let sql = "SELECT * FROM crm.orders WHERE id = 2";
    h.send(Command::McpRun { tab: 7, run: token, sql: sql.into(), purpose: Purpose::Explain, source: HistorySource::McpApproved, range: None });
    triggered.recv_timeout(T).expect("the explain sends SET SHOWPLAN_XML ON");
    h.send(Command::CancelMcp { tab: 7, run: token });
    let r = mcp_outcome(&mut h, 7);
    assert!(r.plans.is_empty(), "a cancelled explain has no plan: {:?}", r.plans);
    assert!(r.o.summary.cancelled && r.o.summary.error.is_none(), "answered as cancelled: {:?}", r.o.summary);

    let r = mcp_run(&mut h, 7, "SELECT 42 AS answer", false);
    assert!(r.o.summary.error.is_none(), "{:?}", r.o.summary.error);
    assert_eq!(r.o.rows(0), [["42"]], "results, not plans");
    // And an explain after it works as before.
    let r = mcp_run(&mut h, 7, sql, true);
    let steps = r.plans.into_iter().next().expect("a plan").unwrap_or_else(|e| panic!("{e:?}"));
    assert!(steps.iter().any(|s| s.relation.as_deref() == Some("orders")), "{steps:?}");
    let r = mcp_run(&mut h, 7, "SELECT 43 AS answer", false);
    assert_eq!(r.o.rows(0), [["43"]], "results, not plans");
}

/// Texts to replace in what clients send, each by another of the same length.
type Rules = Arc<std::sync::Mutex<Vec<(&'static [u8], &'static [u8])>>>;

/// A TCP proxy on a loopback port in front of `127.0.0.1:target` that replaces, in what clients
/// send, each text of the rules it hands out, by another of the same length so PostgreSQL's
/// message lengths stay right: a way to make one of the engine's own statements fail on the
/// server. The proxy lives as long as the test process.
fn rewriting_proxy(target: u16) -> (u16, Rules) {
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let rules: Rules = Arc::default();
    let shared = rules.clone();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { break };
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else { continue };
            let (mut from, mut to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            let rules = shared.clone();
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 65536];
                while let Ok(n @ 1..) = from.read(&mut buf) {
                    for (find, put) in rules.lock().unwrap().iter() {
                        assert_eq!(find.len(), put.len(), "a rule keeps the length");
                        let mut i = 0;
                        while let Some(at) = buf[i..n].windows(find.len()).position(|w| w == *find) {
                            buf[i + at..i + at + find.len()].copy_from_slice(put);
                            i += at + find.len();
                        }
                    }
                    if to.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = to.shutdown(Shutdown::Write);
            });
            let (mut from, mut to) = (server, client);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut from, &mut to);
                let _ = to.shutdown(Shutdown::Write);
            });
        }
    });
    (port, rules)
}

/// R3: when the `BEGIN READ ONLY` of a run's estimate fails after it opened the transaction,
/// the estimate rolls it back, and when the ROLLBACK fails too, gives the schema session up. The
/// estimate is an error either way, and the schema session's next work does not run in the
/// failed transaction.
#[test]
#[ignore = "needs Docker; see the file header"]
fn postgres_estimate_after_a_failed_begin() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(0, "CREATE TABLE t (id int); INSERT INTO t SELECT generate_series(1, 40); ANALYZE t;");
    let (port, rules) = rewriting_proxy(rig.pgs[0].published);
    let mut c = opened(rig.direct("pgp", 0), false);
    c.port = Some(port);
    c.tls = Some(kvero_core::config::TlsMode::Off);
    let mut h = harness(&rig, vec![c], &[("pgp", PG_PASSWORD)]);
    let sql = "SELECT * FROM t";
    let rows = |h: &mut Harness, job: u64| estimate(h, job, "pgp", sql).unwrap_or_else(|e| panic!("{e:?}")).unwrap().rows;
    // Other sessions of the test's user in a transaction, failed or not, as the server sees them.
    let in_transaction = || {
        rig.psql(
            0,
            "SELECT count(*) FROM pg_stat_activity WHERE usename = current_user AND pid <> pg_backend_pid() \
             AND state LIKE 'idle in transaction%'",
        )
        .trim()
        .to_string()
    };
    assert_eq!(rows(&mut h, 1), Some(40.0));

    // The BEGIN opens the transaction, and the statement after it in the same query fails.
    *rules.lock().unwrap() = vec![(b"BEGIN READ ONLY", b"BEGIN;FETCH xxx")];
    let e = estimate(&mut h, 2, "pgp", sql).unwrap_err();
    assert!(e.message.contains("xxx"), "{e:?}");
    rules.lock().unwrap().clear();
    assert_eq!(in_transaction(), "0", "rolled back");
    assert_eq!(rows(&mut h, 3), Some(40.0));
    assert!(check(&mut h, 4, "pgp", sql).is_ok());

    // Nothing of a statement nobody approved goes to the server outside the read-only
    // transaction, its prepare included: with the BEGIN failing, a statement whose prepare the
    // server would refuse fails at the BEGIN, its prepare never sent.
    *rules.lock().unwrap() = vec![(b"BEGIN READ ONLY", b"BEGIN;FETCH xxx")];
    let e = estimate(&mut h, 8, "pgp", "SELECT nope FROM t").unwrap_err();
    assert!(e.message.contains("xxx"), "the BEGIN fails before anything of the statement is sent: {e:?}");
    rules.lock().unwrap().clear();
    assert_eq!(in_transaction(), "0", "rolled back");
    // A prepare the server refuses inside the transaction ends it cleanly.
    let e = estimate(&mut h, 9, "pgp", "SELECT nope FROM t").unwrap_err();
    assert_eq!(e.server_code().as_deref(), Some("42703"), "{e:?}");
    assert_eq!(in_transaction(), "0", "the failed transaction is rolled back");
    assert_eq!(rows(&mut h, 10), Some(40.0));

    // The ROLLBACK fails as well: the session is given up and opened again for the next job.
    *rules.lock().unwrap() = vec![(b"BEGIN READ ONLY", b"BEGIN;FETCH xxx"), (b"ROLLBACK", b"FETCH yy")];
    let e = estimate(&mut h, 5, "pgp", sql).unwrap_err();
    assert!(e.message.contains("xxx"), "{e:?}");
    rules.lock().unwrap().clear();
    assert_eq!(rows(&mut h, 6), Some(40.0));
    assert!(check(&mut h, 7, "pgp", sql).is_ok());
    let deadline = std::time::Instant::now() + T;
    while in_transaction() != "0" {
        assert!(std::time::Instant::now() < deadline, "the given-up session is closed");
        std::thread::sleep(Duration::from_millis(100));
    }
}

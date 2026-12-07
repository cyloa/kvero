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

    // The card's estimate: the planner's rows and cost; nothing runs, also not a write function.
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

    // The card's estimate.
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
    for (i, role) in server_roles.iter().enumerate() {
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

/// R3: when the `BEGIN READ ONLY` of the card's estimate fails after it opened the transaction,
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

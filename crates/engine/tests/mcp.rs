//! The engine's side of the MCP integration against SQLite files, without Docker:
//! `check_sql` prepares and runs nothing, `describe` loads what the profile allows, MCP tabs
//! open read-only and run only checked statements, `explain` hands over reduced plans, and the
//! history knows who ran what.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::{Harness, answers, options, tab_state};
use kvero_core::assist::check::Purpose;
use kvero_core::assist::shape::{DescribeScope, PlanStep};
use kvero_core::config::{Connection, McpAccess, TlsMode};
use kvero_core::driver::{Column, DbError, Engine as Kind, Flow, Message, Sink};
use kvero_core::result::{Chunk, ResultState};
use kvero_core::schema::{IndexPart, KeyKind, SchemaRequest, TableKind};
use kvero_engine::testing::{DriverSession, OpenMode, SqliteSession};
use kvero_engine::{Command, Event, History, HistoryLimits, HistorySource, Refusal, RunEvent, TabEvent, TabState};

const T: Duration = Duration::from_secs(20);

fn connection(id: &str, path: &std::path::Path) -> Connection {
    let mut c = Connection::new(Kind::Sqlite);
    c.id = id.into();
    c.name = format!("shop {id}");
    c.database = Some(path.display().to_string());
    c.mcp = McpAccess::Run;
    c
}

/// A shop with marker values in its rows, defaults, checks and a partial index, for what must
/// not reach the client.
fn shop(path: &std::path::Path) {
    rusqlite::Connection::open(path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT UNIQUE);
             CREATE TABLE orders (id INTEGER PRIMARY KEY, cust INTEGER NOT NULL REFERENCES customers(id),
               total NUMERIC(10,2) DEFAULT 0, state TEXT DEFAULT 'CANARY-default' CHECK (state <> 'CANARY-check'));
             CREATE INDEX orders_open ON orders (cust) WHERE state = 'CANARY-partial';
             CREATE INDEX orders_lower ON orders (lower(state));
             CREATE VIEW big_orders AS SELECT * FROM orders WHERE total > 100 AND state <> 'CANARY-view';
             INSERT INTO customers VALUES (1, 'CANARY-name', 'canary@acme.example'), (2, 'Bob', NULL);
             INSERT INTO orders VALUES (1, 1, 150, 'open'), (2, 1, 20, 'closed'), (3, 2, 300, 'open');",
        )
        .unwrap();
}

fn checked(h: &mut Harness, job: u64, sql: &str) -> Result<Vec<Column>, DbError> {
    h.send(Command::Check { job, connection: "shop".into(), sql: sql.into() });
    let Event::Checked { result, .. } = h.wait_for(T, |e| matches!(e, Event::Checked { job: j, .. } if *j == job)) else { unreachable!() };
    result
}

#[test]
fn check_sql_prepares_and_runs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let mut h = Harness::start(options(dir.path(), vec![connection("shop", &db)], Vec::new()), answers("unused"));

    let cols = checked(&mut h, 1, "SELECT c.id, c.name, o.total FROM customers c JOIN orders o ON o.cust = c.id").unwrap();
    let shown: Vec<(&str, &str)> = cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect();
    assert_eq!(shown, [("id", "INTEGER"), ("name", "TEXT"), ("total", "NUMERIC(10,2)")]);

    // A write prepares, and nothing is deleted.
    assert_eq!(checked(&mut h, 2, "DELETE FROM orders").unwrap(), []);
    let count: i64 = rusqlite::Connection::open(&db).unwrap().query_row("SELECT count(*) FROM orders", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 3);

    // The server's error, mapped for the client: the code's message and the name the client wrote.
    let sql = "SELECT nope FROM customers";
    let e = checked(&mut h, 3, sql).unwrap_err();
    let safe = kvero_core::assist::errors::safe_error(Kind::Sqlite, &e, sql);
    assert_eq!((safe.message, safe.ident.as_ref().map(|i| i.as_str())), ("column does not exist", Some("nope")));

    // The server, not only the lexer, refuses two statements.
    let e = checked(&mut h, 4, "SELECT 1; SELECT 2").unwrap_err();
    assert_eq!(kvero_core::assist::errors::safe_error(Kind::Sqlite, &e, "").message, "more than one statement");
}

#[test]
fn describe_loads_what_the_profile_allows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let mut with_details = connection("detailed", &db);
    with_details.mcp_details = true;
    let plain = connection("shop", &db);
    let mut h = Harness::start(options(dir.path(), vec![plain.clone(), with_details.clone()], Vec::new()), answers("unused"));
    let describe = |h: &mut Harness, job: u64, conn: &str, filter: Option<&str>| {
        let profile = if conn == "shop" { &plain } else { &with_details };
        h.send(Command::Describe { job, connection: conn.into(), scope: DescribeScope::new(profile, filter, 0) });
        let Event::Described { result, .. } = h.wait_for(T, |e| matches!(e, Event::Described { job: j, .. } if *j == job)) else { unreachable!() };
        result.unwrap()
    };

    // The listing: every table and view, nothing in full.
    let d = describe(&mut h, 1, "shop", None);
    let names: Vec<(&str, TableKind)> = d.tables.iter().map(|t| (t.info.name.as_str(), t.info.kind)).collect();
    assert_eq!(names, [("big_orders", TableKind::View), ("customers", TableKind::Table), ("orders", TableKind::Table)]);
    assert!(d.tables.iter().all(|t| t.columns.is_none() && t.details.is_none()));
    assert_eq!((d.total, d.next_page), (3, None));

    // A filter: the table in full, keys and indexes, without the code around it.
    let d = describe(&mut h, 2, "shop", Some("orders"));
    assert_eq!(d.tables.len(), 2, "orders and big_orders");
    let o = d.tables.iter().find(|t| t.info.name == "orders").unwrap();
    let cols = o.columns.as_ref().unwrap();
    assert_eq!(
        cols.iter().map(|c| (c.name.as_str(), c.key)).collect::<Vec<_>>(),
        [("id", KeyKind::Primary), ("cust", KeyKind::Foreign), ("total", KeyKind::None), ("state", KeyKind::None)]
    );
    let det = o.details.as_ref().unwrap();
    assert_eq!(det.foreign_keys[0].target_table, "customers");
    assert_eq!(det.foreign_keys[0].columns, ["cust"]);
    let open = det.indexes.iter().find(|i| i.name == "orders_open").unwrap();
    assert!(open.partial && open.predicate.is_none());
    let lower = det.indexes.iter().find(|i| i.name == "orders_lower").unwrap();
    assert_eq!(lower.parts, [IndexPart::Expression(None)]);
    assert!(det.extra.is_none());

    // With the details allowed, the code comes too.
    let d = describe(&mut h, 3, "detailed", Some("orders"));
    let o = d.tables.iter().find(|t| t.info.name == "orders").unwrap();
    let det = o.details.as_ref().unwrap();
    assert_eq!(det.indexes.iter().find(|i| i.name == "orders_open").unwrap().predicate.as_deref(), Some("state = 'CANARY-partial'"));
    let extra = det.extra.as_ref().unwrap();
    assert!(extra.columns.iter().any(|c| c.default.as_deref() == Some("'CANARY-default'")));
    let v = d.tables.iter().find(|t| t.info.name == "big_orders").unwrap();
    assert!(v.details.as_ref().unwrap().extra.as_ref().unwrap().definition.as_deref().unwrap().contains("CANARY-view"));
}

/// A `describe` shows what the profile let the client see when the call came, not what it says by
/// the time the engine gets to it: the app compares the profile of then with the one at the
/// answer, and one changed and changed back between the two would pass.
#[test]
fn describe_goes_by_the_limits_the_call_came_with() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let asked = connection("shop", &db);
    let mut now = asked.clone();
    now.mcp_details = true;
    let mut h = Harness::start(options(dir.path(), vec![now], Vec::new()), answers("unused"));
    h.send(Command::Describe { job: 1, connection: "shop".into(), scope: DescribeScope::new(&asked, Some("orders"), 0) });
    let Event::Described { result, .. } = h.wait_for(T, |e| matches!(e, Event::Described { .. })) else { unreachable!() };
    let d = result.unwrap();
    assert_eq!(d.tables.len(), 2);
    assert!(d.tables.iter().all(|t| t.details.as_ref().unwrap().extra.is_none()), "{:?}", d.tables);
}

/// A server that takes connections and says nothing on them, until it is told to close them.
/// Counts them.
fn silent_server() -> (u16, Arc<AtomicU64>, std::sync::mpsc::Sender<()>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let taken = Arc::new(AtomicU64::new(0));
    let (close, closed) = std::sync::mpsc::channel::<()>();
    let count = taken.clone();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        l.set_nonblocking(true).unwrap();
        loop {
            if let Ok((s, _)) = l.accept() {
                count.fetch_add(1, Ordering::SeqCst);
                held.push(s);
            }
            match closed.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => std::thread::sleep(Duration::from_millis(5)),
                _ => return,
            }
        }
    });
    (port, taken, close)
}

/// The estimate of a run waits behind a load whose server does not answer, and the profile goes to
/// another server meanwhile. What the user approved for the one is not planned on the other: a
/// plan can call functions.
#[test]
fn an_estimate_is_not_planned_at_another_place() {
    let dir = tempfile::tempdir().unwrap();
    let ((old, at_old, close_old), (new, at_new, close_new)) = (silent_server(), silent_server());
    let on = |port: u16| {
        let mut c = Connection::new(Kind::Postgres);
        (c.id, c.name, c.mcp) = ("shop".into(), "shop".into(), McpAccess::Run);
        (c.host, c.port, c.user, c.tls) = (Some("127.0.0.1".into()), Some(port), Some("reader".into()), Some(TlsMode::Off));
        c
    };
    let mut h = Harness::start(options(dir.path(), vec![on(old)], Vec::new()), answers("unused"));
    let target = h.targets["shop"];
    h.send(Command::LoadSchema { connection: "shop".into(), request: SchemaRequest::Schemas { database: None } });
    let deadline = Instant::now() + T;
    while at_old.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < deadline, "the load connects");
        std::thread::sleep(Duration::from_millis(5));
    }
    h.send(Command::Estimate { job: 1, connection: "shop".into(), sql: "SELECT 1".into(), target });
    h.send(Command::SetConfig { connections: vec![on(new)], ssh: Vec::new(), scripts: Vec::new(), settings: h.default_settings(), script_scopes: Vec::new() });
    drop(close_old);
    // The new server ends what reaches it a little later, so that an estimate sent there fails.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        drop(close_new);
    });
    let Event::Estimated { result, .. } = h.wait_for(T, |e| matches!(e, Event::Estimated { .. })) else { unreachable!() };
    assert_eq!(at_new.load(Ordering::SeqCst), 0, "nothing connects there for it");
    assert_eq!(result.unwrap(), None);
}

/// A number for an MCP run, rising as the app's run numbers do.
fn token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

/// An MCP run's events, its plans, and the engine's refusal.
type McpOutcome = (common::Outcome, Vec<Result<Vec<PlanStep>, DbError>>, Option<&'static str>);

fn mcp_run(h: &mut Harness, tab: u64, sql: &str, explain: bool, source: HistorySource) -> McpOutcome {
    let purpose = if explain { Purpose::Explain } else { Purpose::Run };
    h.send(Command::McpRun { tab, run: token(), sql: sql.into(), purpose, source, range: None });
    let o = h.collect(tab, false, T);
    let mut plans = Vec::new();
    let mut refused = None;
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
    (o, plans, refused)
}

#[test]
fn mcp_tabs_run_checked_reads_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let mut opts = options(dir.path(), vec![connection("shop", &db)], Vec::new());
    opts.settings.row_page = 100;
    let history = dir.path().join("history.db");
    opts.history = Some(history.clone());
    let mut h = Harness::start(opts, answers("unused"));
    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "shop".into() });
    h.open(8, "shop");

    let (o, _, refused) = mcp_run(&mut h, 7, "SELECT id, name FROM customers ORDER BY id; SELECT count(*) AS n FROM orders", false, HistorySource::McpApproved);
    assert_eq!(refused, None);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 2);
    assert_eq!(o.rows(1), [["3"]]);

    // What the check refuses never reaches the file.
    let (o, _, refused) = mcp_run(&mut h, 7, "DELETE FROM orders", false, HistorySource::McpGranted);
    assert_eq!(refused, Some(kvero_core::assist::refusal::NOT_A_READ));
    assert!(o.statements.is_empty());
    let (_, _, refused) = mcp_run(&mut h, 7, "EXPLAIN ANALYZE SELECT 1", false, HistorySource::McpGranted);
    assert_eq!(refused, Some(kvero_core::assist::refusal::ANALYZE));

    // Earlier statements stop at their first page; the last one pauses.
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x FROM c";
    h.send(Command::McpRun { tab: 7, run: token(), sql: format!("{many}; {many}"), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
    let stopped = h.wait_for(T, |e| matches!(e.run(), Some((7, _, RunEvent::ResultState { set: 0, state: ResultState::Truncated, .. }))));
    let Some((_, _, RunEvent::ResultState { note, .. })) = stopped.run() else { unreachable!() };
    assert!(note.as_deref().is_some_and(|n| n.contains("first page")));
    h.wait_for(T, |e| matches!(e.run(), Some((7, _, RunEvent::ResultState { set: 1, state: ResultState::Paused, .. }))));
    h.send(Command::Cancel { tab: 7 });
    let o = h.collect(7, false, T);
    assert_eq!(o.statements.len(), 2);
    assert!(!o.statements[0].cancelled, "stopped by the engine for the next statement, not cancelled");
    assert!(o.statements[1].cancelled, "the user's cancel");

    // Explain: the reduced plan, and the plan rows in the tab.
    let (o, plans, _) = mcp_run(&mut h, 7, "SELECT * FROM orders WHERE id = 1", true, HistorySource::McpApproved);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let plan = plans.into_iter().next().unwrap().unwrap();
    assert!(plan.iter().any(|s| s.op == "search" && s.relation.as_deref() == Some("orders")), "{plan:?}");
    assert_eq!(o.sets.len(), 1, "the user sees the plan rows");

    // MCP runs only in MCP tabs, and the user's only in the others.
    h.send_run(7, "SELECT 1");
    h.wait_for(T, |e| matches!(e, Event::RunRefused { tab: 7, why: Refusal::McpTab, .. }));
    h.send(Command::McpRun { tab: 8, run: token(), sql: "SELECT 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
    h.wait_for(T, |e| matches!(e, Event::RunRefused { tab: 8, why: Refusal::NotMcpTab, .. }));

    // A rejected request is recorded with its SQL.
    h.send(Command::RecordRejected { connection: "shop".into(), engine: Kind::Postgres, sql: "SELECT secret FROM customers".into() });
    h.send(Command::Close { tab: 7 });
    h.wait_for(T, |e| tab_state(e, 7, TabState::Closed));
    h.stop();
    let hist = History::open(&history, HistoryLimits::default()).unwrap();
    let all = hist.search("", None, 50).unwrap();
    let find = |sql: &str| all.iter().find(|e| e.sql.contains(sql)).map(|e| e.source);
    assert_eq!(find("SELECT secret"), Some(HistorySource::McpRejected));
    assert_eq!(find("count(*) AS n"), Some(HistorySource::McpApproved));
    assert_eq!(find("DELETE FROM orders"), None, "a refused request never ran");
}

/// The client's cancel names its run. One that comes after the run was sent but before the tab
/// took it up (the tab was still ending the result before it) stops that run before anything
/// reaches the server: it ends cancelled, with no statement, and the history has none of it.
/// It stops nothing else the tab does, and the user's cancel stops no MCP run still to come.
#[test]
fn a_run_cancelled_before_it_starts_runs_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let mut opts = options(dir.path(), vec![connection("shop", &db)], Vec::new());
    opts.settings.row_page = 100;
    let history = dir.path().join("history.db");
    opts.history = Some(history.clone());
    let mut h = Harness::start(opts, answers("unused"));
    h.send(Command::OpenMcp { tab: 7, session: 0, connection: "shop".into() });

    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x FROM c";
    let run = |h: &mut Harness, sql: &str, token: u64| {
        h.send(Command::McpRun { tab: 7, run: token, sql: sql.into(), purpose: Purpose::Run, source: HistorySource::McpGranted, range: None });
    };
    let paused = |e: &Event| matches!(e.run(), Some((7, _, RunEvent::ResultState { set: 0, state: ResultState::Paused, .. })));
    run(&mut h, many, token());
    h.wait_for(T, paused);
    // The next run gives the paused result up and waits for its end; the client's cancel of
    // it comes then.
    let second = token();
    run(&mut h, "SELECT 'CANARY-second' AS s", second);
    h.send(Command::CancelMcp { tab: 7, run: second });
    h.collect(7, false, T);
    let o = h.collect(7, false, T);
    assert!(o.summary.cancelled);
    assert!(o.statements.is_empty(), "nothing of it ran: {:?}", o.statements);

    // The user's cancel, sent after the next run but meant for the paused result, leaves that
    // run alone.
    run(&mut h, many, token());
    h.wait_for(T, paused);
    run(&mut h, "SELECT 'third' AS s", token());
    h.send(Command::Cancel { tab: 7 });
    h.collect(7, false, T);
    let o = h.collect(7, false, T);
    assert_eq!((o.statements.len(), o.summary.cancelled), (1, false));

    // The client cancels a run the engine refused because the user fetches on the result
    // before it: the fetch goes on.
    run(&mut h, many, token());
    h.wait_for(T, paused);
    h.send(Command::FetchMore { tab: 7 });
    let refused = token();
    run(&mut h, "SELECT 'refused' AS s", refused);
    h.wait_for(T, |e| matches!(e, Event::RunRefused { tab: 7, run, why: Refusal::Busy } if *run == refused));
    h.send(Command::CancelMcp { tab: 7, run: refused });
    h.wait_for(T, paused);
    h.send(Command::Cancel { tab: 7 });
    h.collect(7, false, T);

    // A run sent after the cancels runs as usual.
    let (o, _, refused) = mcp_run(&mut h, 7, "SELECT 1 AS one", false, HistorySource::McpGranted);
    assert_eq!((refused, o.statements.len(), o.summary.cancelled), (None, 1, false));
    h.send(Command::Close { tab: 7 });
    h.wait_for(T, |e| tab_state(e, 7, TabState::Closed));
    h.stop();
    let hist = History::open(&history, HistoryLimits::default()).unwrap();
    let all = hist.search("", None, 50).unwrap();
    assert!(all.iter().all(|e| !e.sql.contains("CANARY-second")), "the cancelled run is not in the history");
    assert!(all.iter().any(|e| e.sql.contains("SELECT 1 AS one")));
}

/// Drops what a session sends.
struct Last;

impl Sink for Last {
    fn columns(&mut self, _: &[Column]) {}
    fn rows(&mut self, _: Chunk) -> Flow {
        Flow::Continue
    }
    fn message(&mut self, _: Message) {}
}

/// The backstop under the check: a session opened for the client cannot write, whatever reaches it.
#[tokio::test(flavor = "current_thread")]
async fn a_read_only_session_cannot_write() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    let mut s = DriverSession::Sqlite(SqliteSession::open(db.clone(), OpenMode::ReadOnly).await.unwrap());
    let mut sink = Last;
    let r = s.run("DELETE FROM orders", &mut sink).await;
    let e = r.error.unwrap();
    assert_eq!(kvero_core::assist::errors::safe_error(Kind::Sqlite, &e, "").message, "a write on a read-only connection");
    let r = s.run("CREATE TABLE x (a)", &mut sink).await;
    assert!(r.error.is_some());
    let count: i64 = rusqlite::Connection::open(&db).unwrap().query_row("SELECT count(*) FROM orders", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 3);
}

/// The same backstop for a pragma that SQLite also runs as a table: `pragma_optimize` writes
/// statistics of a table whose index the session has used. The check refuses the text, so this
/// asks the sessions themselves: the client's is stopped by its read-only file, and one that may
/// write, after the same lookup, shows that there was something to write.
#[tokio::test(flavor = "current_thread")]
async fn a_read_only_session_writes_no_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    shop(&db);
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE INDEX orders_total ON orders (total)").unwrap();
    let statistics = || {
        let file = rusqlite::Connection::open(&db).unwrap();
        file.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'sqlite_stat1'", [], |r| r.get::<_, i64>(0)).unwrap()
    };
    assert_eq!(statistics(), 0);
    let mut sink = Last;
    for sql in ["SELECT * FROM pragma_optimize", "SELECT * FROM 'pragma_optimize'(0x10002)"] {
        assert_eq!(kvero_core::assist::check::check(Kind::Sqlite, sql, Purpose::Run), Err(kvero_core::assist::refusal::NOT_A_READ), "{sql}");
        let mut s = DriverSession::Sqlite(SqliteSession::open(db.clone(), OpenMode::ReadOnly).await.unwrap());
        let r = s.run("SELECT id FROM orders WHERE total = 20", &mut sink).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        let e = s.run(sql, &mut sink).await.error.expect("stopped by SQLite");
        assert_eq!(kvero_core::assist::errors::safe_error(Kind::Sqlite, &e, "").message, "a write on a read-only connection", "{sql}");
        assert_eq!(statistics(), 0, "{sql}");
    }
    let mut s = DriverSession::Sqlite(SqliteSession::open(db.clone(), OpenMode::Existing).await.unwrap());
    for sql in ["SELECT id FROM orders WHERE total = 20", "SELECT * FROM pragma_optimize"] {
        let r = s.run(sql, &mut sink).await;
        assert!(r.error.is_none(), "{sql}: {:?}", r.error);
    }
    assert_eq!(statistics(), 1, "a session that may write writes them");
}

/// Where SQLite itself runs `pragma_optimize` named in a SELECT, and where the word is a value
/// or a name: the check refuses exactly the first. Each statement has a file of its own, in
/// which the pragma has statistics to write.
#[test]
fn where_sqlite_runs_a_pragma_named_in_a_select() {
    let runs = |sql: &str| {
        let file = rusqlite::Connection::open_in_memory().unwrap();
        let sum = "SELECT sum(id) FROM t WHERE total = 20";
        file.execute_batch(&format!(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, total INT); CREATE INDEX t_total ON t (total);
             INSERT INTO t VALUES (1, 'pragma_optimize', 10), (2, 'x', 20); {sum};"
        ))
        .unwrap();
        file.query_row(sum, [], |_| Ok(())).unwrap();
        let mut statement = file.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let mut rows = statement.query([]).unwrap();
        while rows.next().unwrap_or_else(|e| panic!("{sql}: {e}")).is_some() {}
        file.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'sqlite_stat1'", [], |r| r.get::<_, i64>(0)).unwrap() == 1
    };
    let refused = |sql: &str| kvero_core::assist::check::check(Kind::Sqlite, sql, Purpose::Run).is_err();
    for sql in [
        "SELECT * FROM pragma_optimize",
        "SELECT * FROM 'pragma_optimize'(0x10002)",
        "SELECT * FROM \"pragma_optimize\"",
        "SELECT * FROM [pragma_optimize]",
        "SELECT * FROM `pragma_optimize`",
        "SELECT * FROM main . 'pragma_optimize'",
        "SELECT * FROM 'main'.'pragma_optimize'",
        "SELECT * FROM ('pragma_optimize')",
        "SELECT * FROM t, ((t AS a, 'pragma_optimize'))",
        "SELECT * FROM t AS a JOIN t AS b ON a.id = b.id, 'pragma_optimize'",
        "SELECT * FROM t AS a JOIN t AS b USING (id), pragma_optimize",
        "SELECT * FROM t LEFT JOIN 'pragma_optimize' ON 1",
        "SELECT * FROM t NATURAL JOIN 'pragma_optimize'",
        "SELECT 1 IN 'pragma_optimize'",
        "SELECT 1 NOT IN main.pragma_optimize",
        "SELECT 1 IN 'pragma_optimize'(2)",
        "SELECT (SELECT count(*) FROM 'pragma_optimize')",
        "SELECT * FROM t WHERE EXISTS (SELECT 1 FROM t, 'pragma_optimize')",
        "SELECT id FROM t UNION SELECT * FROM 'pragma_optimize'",
        "WITH o AS (SELECT * FROM 'pragma_optimize') SELECT * FROM o",
    ] {
        assert!(runs(sql), "SQLite: {sql}");
        assert!(refused(sql), "the check: {sql}");
    }
    for sql in [
        "SELECT * FROM t WHERE name = 'pragma_optimize'",
        "SELECT * FROM t WHERE name = \"pragma_optimize\"",
        "SELECT * FROM t WHERE name IS NOT DISTINCT FROM 'pragma_optimize'",
        "SELECT * FROM t WHERE name IN ('pragma_optimize')",
        "SELECT * FROM t WHERE name IN ('x', 'pragma_optimize')",
        "SELECT * FROM t WHERE (id, name) IN (VALUES (1, 'x'), (1, 'pragma_optimize'))",
        "SELECT * FROM t AS a JOIN t AS b ON (a.id, b.name) = (1, 'pragma_optimize')",
        "SELECT id, 'pragma_optimize', coalesce(name, 'pragma_optimize') FROM t",
        "SELECT count(*) FROM t GROUP BY id, 'pragma_optimize' ORDER BY id, 'pragma_optimize'",
        "SELECT * FROM (SELECT id, 'pragma_optimize' FROM t)",
        "SELECT * FROM pragma_table_info('pragma_optimize')",
        "SELECT * FROM t, pragma_table_info('pragma_optimize', 'main')",
        "SELECT id AS 'pragma_optimize' FROM t AS \"pragma_optimize\"",
        "SELECT pragma_optimize, a.pragma_optimize FROM (SELECT id AS pragma_optimize FROM t) AS a",
        "VALUES (1, 'pragma_optimize')",
        "EXPLAIN SELECT * FROM 'pragma_optimize'",
        "EXPLAIN QUERY PLAN SELECT 1 IN 'pragma_optimize'",
    ] {
        assert!(!runs(sql), "SQLite: {sql}");
        // A bare VALUES is no SELECT, which the check asks for.
        assert_eq!(refused(sql), sql.starts_with("VALUES"), "the check: {sql}");
    }
}

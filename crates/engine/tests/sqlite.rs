//! The runtime with the SQLite driver and Local, without Docker: batches, errors with positions,
//! transactions, paging, cancel, schema, cleanup. Pins into Local, exports and the history the
//! runtime records are in `pins.rs`, `export.rs` and `history.rs`. Also what a server profile is
//! refused before any network traffic.

mod common;

use std::time::Duration;

use common::{Harness, answers, options, sqlite_connection, tab_state, tx_state};
use kvero_core::assist::check::Purpose;
use kvero_core::assist::refusal;
use kvero_core::config::{Connection, TlsMode};
use kvero_core::driver::{Engine as Kind, SqlPosition, Stage};
use kvero_core::result::ResultState;
use kvero_core::schema::{KeyKind, SchemaPart, SchemaPath, SchemaRequest};
use kvero_core::value::Cell;
use kvero_engine::{
    Command, Event, History, HistoryLimits, HistorySource, JobEnd, LOCAL_CONNECTION_ID, PinRequest, RunEvent, TabEvent, TabState, TxState, local_connection,
};

const T: Duration = Duration::from_secs(20);

/// B39: a SQLite profile marked read-only (by hand: the form hides the box for SQLite) opens the
/// file read-only in a user's tab too, as an MCP tab does. It reads, and nothing it runs writes.
#[test]
fn a_read_only_sqlite_profile_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);").unwrap();
    let mut lite = sqlite_connection("lite", &db);
    lite.read_only = true;
    let mut h = Harness::start(options(dir.path(), vec![lite], Vec::new()), answers("unused"));
    h.open(1, "lite");
    for sql in ["INSERT INTO t VALUES (2)", "CREATE TABLE u (b)"] {
        assert!(h.run(1, sql, false).summary.error.is_some(), "{sql} ran on a read-only profile");
    }
    assert_eq!(h.run(1, "SELECT count(*) FROM t", false).rows(0), [["1"]]);
}

#[test]
fn sqlite_through_the_runtime() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 1;").unwrap();
    let mut ms = Connection::new(Kind::Mssql);
    ms.id = "ms".into();
    ms.name = "SQL Server".into();
    ms.host = Some("db".into());
    let mut opts = options(dir.path(), vec![sqlite_connection("lite", &db), ms], Vec::new());
    opts.settings.row_page = 100;
    let mut h = Harness::start(opts, answers("unused"));
    h.open(1, "lite");

    // A batch: several statements, two result sets, messages, native types.
    let o = h.run(
        1,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE, amount NUMERIC(10,2), data BLOB, \
           parent INTEGER REFERENCES t(id));\n\
         INSERT INTO t (id, name, amount, data) VALUES (1, 'a', 1.5, x'0102'), (2, 'b', NULL, NULL);\n\
         SELECT id, name, amount, data FROM t ORDER BY id;\n\
         SELECT count(*) AS n FROM t;",
        false,
    );
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 4);
    assert_eq!(o.sets.len(), 2);
    assert_eq!(o.summary.rows_affected, Some(2));
    assert!(o.messages.iter().any(|m| m.text == "2 rows affected"), "{:?}", o.messages);
    let set = &o.sets[0];
    assert_eq!(set.columns().iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["INTEGER", "TEXT", "NUMERIC(10,2)", "BLOB"]);
    assert_eq!(set.cell(0, 0), Some(Cell::Int(1)));
    assert_eq!(set.cell(0, 1), Some(Cell::Text("a")));
    assert_eq!(set.cell(0, 2), Some(Cell::Float(1.5)));
    assert_eq!(set.cell(0, 3), Some(Cell::Bytes(&[1, 2])));
    assert_eq!(set.cell(1, 2), Some(Cell::Null));
    assert_eq!(o.sets[1].state(), ResultState::Complete);
    assert_eq!(o.text(1, 0, 0), "2");

    // An error stops the batch and points into the run's text.
    let o = h.run(1, "SELECT 1;\nSELECT nope FROM t;\nSELECT 3", false);
    let e = o.summary.error.clone().expect("an error");
    assert_eq!(e.stage, Stage::Query);
    assert!(e.message.contains("nope"), "{e:?}");
    assert_eq!(e.position, Some(SqlPosition::Offset(17)), "{e:?}");
    assert_eq!(o.statements.len(), 2, "the third statement does not run");

    // Transactions are reported.
    h.run(1, "BEGIN", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Open));
    h.run(1, "COMMIT", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Idle));

    // Paging: the first page, then more on request.
    let big = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c";
    let o = h.run(1, big, true);
    assert_eq!(o.sets[0].rows(), 5000);
    assert!(o.states.contains(&ResultState::Paused));
    assert_eq!(o.sets[0].state(), ResultState::Complete);

    // A paused result is given up when something else runs in the tab.
    h.seen.clear();
    h.send_run(1, big);
    h.wait_for(T, |e| tab_state(e, 1, TabState::Paused));
    h.send_run(1, "SELECT 'next'");
    let first = h.collect(1, false, T);
    assert!(first.summary.cancelled, "{:?}", first.summary);
    assert_eq!(first.sets[0].state(), ResultState::Truncated);
    let second = h.collect(1, false, T);
    assert_eq!(second.text(0, 0, 0), "next");

    // Cancel a statement that never ends; the session is usable afterwards.
    h.seen.clear();
    h.send_run(1, "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c");
    h.wait_for(T, |e| tab_state(e, 1, TabState::Running));
    std::thread::sleep(Duration::from_millis(300));
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled && o.summary.error.is_none(), "{:?}", o.summary);
    assert_eq!(h.run(1, "SELECT 42", false).text(0, 0, 0), "42");

    // Schema, through the connection's own schema session.
    h.send(Command::LoadSchema { connection: "lite".into(), request: SchemaRequest::Tables { path: SchemaPath::default() } });
    let tables = h.wait_for(T, |e| matches!(e, Event::Schema { .. }));
    let Event::Schema { result: Ok(SchemaPart::Tables(tables)), .. } = tables else { panic!("{tables:?}") };
    assert_eq!(tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["t"]);
    h.send(Command::LoadSchema { connection: "lite".into(), request: SchemaRequest::Columns { path: SchemaPath::default(), table: "t".into() } });
    let cols = h.wait_for(T, |e| matches!(e, Event::Schema { .. }));
    let Event::Schema { request: SchemaRequest::Columns { path, .. }, result: Ok(SchemaPart::Columns(columns)), .. } = cols else { panic!("{cols:?}") };
    assert_eq!(path, SchemaPath::default(), "the answer comes with the request it answers");
    let keys: Vec<(&str, KeyKind, bool)> = columns.iter().map(|c| (c.name.as_str(), c.key, c.nullable)).collect();
    assert_eq!(
        keys,
        [
            ("id", KeyKind::Primary, false),
            ("name", KeyKind::Unique, false),
            ("amount", KeyKind::None, true),
            ("data", KeyKind::None, true),
            ("parent", KeyKind::Foreign, true)
        ]
    );

    // Pin into Local and query it there.
    h.send(Command::Pin {
        pin: PinRequest { name: "items".into(), connection: "lite".into(), sql: "SELECT id, name FROM t".into(), trim_trailing_spaces: false, range: None },
        tab: Some(1),
    });
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { .. }));
    assert!(matches!(&done, Event::PinDone { end: JobEnd::Done(2), .. }), "{done:?}");
    h.open(2, LOCAL_CONNECTION_ID);
    let o = h.run(2, "SELECT name FROM items ORDER BY id", false);
    assert_eq!(o.rows(0), [["a"], ["b"]]);
    h.send(Command::Pin {
        pin: PinRequest { name: "again".into(), connection: LOCAL_CONNECTION_ID.into(), sql: "SELECT 1".into(), trim_trailing_spaces: false, range: None },
        tab: None,
    });
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { .. } | Event::PinRefused { .. }));
    assert!(matches!(&done, Event::PinRefused { name, .. } if name == "again"), "pinning from Local is refused: {done:?}");

    // A SQL Server profile without a user fails before any network traffic, naming what is missing.
    h.open(3, "ms");
    let o = h.run(3, "SELECT 1", false);
    let e = o.summary.error.expect("no user");
    assert!(e.stage == Stage::Login && e.message.contains("no user given"), "{e:?}");

    // The staged test of a SQLite file.
    h.send(Command::Test { test: 9, connection: Box::new(sqlite_connection("lite", &db)), ssh: Vec::new(), scripts: Vec::new(), password: None });
    h.wait_for(T, |e| matches!(e, Event::TestStep { test: 9, passed: Stage::File }));
    let done = h.wait_for(T, |e| matches!(e, Event::TestDone { test: 9, .. }));
    assert!(matches!(done, Event::TestDone { result: Ok(_), .. }), "{done:?}");
    h.send(Command::Test {
        test: 10,
        connection: Box::new(sqlite_connection("x", &dir.path().join("missing.sqlite"))),
        ssh: Vec::new(),
        scripts: Vec::new(),
        password: None,
    });
    let done = h.wait_for(T, |e| matches!(e, Event::TestDone { test: 10, .. }));
    assert!(matches!(&done, Event::TestDone { result: Err(e), .. } if e.stage == Stage::File), "{done:?}");

    // Secrets do not reach the history, also not through an error that quotes the statement.
    h.run(1, "PRAGMA key = 'hunter2'", false);
    let o = h.run(1, "ATTACH 'x.db' AS x KEY 'hunter3' oops", false);
    assert!(o.summary.error.is_some());

    // Closing a tab ends its session.
    h.send(Command::Close { tab: 2 });
    h.wait_for(T, |e| tab_state(e, 2, TabState::Closed));

    let scratch = h.scratch.clone();
    h.stop();
    let left: Vec<_> = std::fs::read_dir(&scratch).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "the scratch database is deleted on exit: {left:?}");

    // History recorded every run.
    let hist = History::open(&dir.path().join("state").join("history.db"), HistoryLimits::default()).unwrap();
    let found = hist.search("nope", Some("lite"), 10).unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].error.as_deref().unwrap_or("").contains("nope"));
    assert!(hist.len().unwrap() >= 8);
    assert!(hist.search("hunter", None, 10).unwrap().is_empty());
    let keyed = hist.search("'***'", Some("lite"), 10).unwrap();
    assert_eq!(keyed.len(), 2, "{keyed:?}");
    assert!(keyed.iter().any(|e| e.sql == "PRAGMA key = '***'"), "{keyed:?}");
    assert!(keyed.iter().all(|e| !e.error.as_deref().unwrap_or("").contains("hunter")), "{keyed:?}");
}

/// A CA file that cannot be read fails `verify` before any network traffic, at the TLS stage and
/// naming the file, in the same words for every server engine. MySQL read it only once its TLS
/// handshake began, so the error came late and in other words.
#[test]
fn a_ca_file_that_cannot_be_read_fails_every_engine_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(options(dir.path(), Vec::new(), Vec::new()), answers("unused"));
    let missing = dir.path().join("missing-ca.pem").display().to_string();
    for (test, engine) in [(1, Kind::Mssql), (2, Kind::Postgres), (3, Kind::Mysql)] {
        let mut c = Connection::new(engine);
        c.id = format!("{engine:?}");
        c.name = c.id.clone();
        c.host = Some("localhost".into());
        // Nothing listens there: a connect that got as far as the network fails at TCP.
        c.port = Some(1);
        c.user = Some("app".into());
        c.tls = Some(TlsMode::Verify);
        c.tls_ca = Some(missing.clone());
        h.seen.clear();
        h.send(Command::Test { test, connection: Box::new(c), ssh: Vec::new(), scripts: Vec::new(), password: None });
        let done = h.wait_for(T, |e| matches!(e, Event::TestDone { test: t, .. } if *t == test));
        let Event::TestDone { result: Err(e), .. } = done else { panic!("{engine:?}: {done:?}") };
        assert!(e.stage == Stage::Tls && e.message.starts_with(&format!("cannot read the CA file {missing}: ")), "{engine:?}: {e:?}");
        let steps: Vec<_> = h.seen.iter().filter(|e| matches!(e, Event::TestStep { test: t, .. } if *t == test)).collect();
        assert!(steps.is_empty(), "{engine:?}: {steps:?}");
    }
}

/// A primary key's column is nullable as SQLite has it, which each table here is asked: in a
/// rowid table a key takes NULL unless it is the rowid (`INTEGER PRIMARY KEY`, but not with
/// DESC in the column) or says NOT NULL; WITHOUT ROWID and STRICT tables refuse it.
#[test]
fn primary_keys_are_nullable_as_sqlite_has_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("keys.sqlite");
    let tables = [
        ("text_key", "id TEXT PRIMARY KEY", "", true),
        ("rowid_key", "id INTEGER PRIMARY KEY", "", false),
        ("rowid_key_lower", "id integer primary key", "", false),
        ("int_key", "id INT PRIMARY KEY", "", true),
        ("desc_key", "id INTEGER PRIMARY KEY DESC", "", true),
        ("table_key", "id INTEGER, PRIMARY KEY (id DESC)", "", false),
        ("pair_key", "id INTEGER, b TEXT, PRIMARY KEY (id, b)", "", true),
        ("not_null_key", "id TEXT NOT NULL PRIMARY KEY", "", false),
        ("no_rowid", "id TEXT PRIMARY KEY", "WITHOUT ROWID", false),
        ("strict_key", "id TEXT PRIMARY KEY", "STRICT", false),
    ];
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (name, def, options, nullable) in tables {
        conn.execute_batch(&format!("CREATE TABLE {name} ({def}) {options};")).unwrap();
        let columns: i64 = conn.query_row(&format!("SELECT count(*) FROM pragma_table_info('{name}')"), [], |r| r.get(0)).unwrap();
        let nulls = vec!["NULL"; columns as usize].join(", ");
        let stored = conn.execute(&format!("INSERT INTO {name} VALUES ({nulls})"), []).is_ok()
            && conn.query_row(&format!("SELECT count(*) FROM {name} WHERE id IS NULL"), [], |r| r.get::<_, i64>(0)).unwrap() == 1;
        assert_eq!(stored, nullable, "{name}: what SQLite does");
    }
    drop(conn);
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    for (name, _, _, nullable) in tables {
        h.send(Command::LoadSchema {
            connection: "lite".into(),
            request: SchemaRequest::Columns { path: SchemaPath::new(None, Some("main")), table: name.into() },
        });
        let e = h.wait_for(T, |e| matches!(e, Event::Schema { request: SchemaRequest::Columns { table, .. }, .. } if table == name));
        let Event::Schema { result: Ok(SchemaPart::Columns(columns)), .. } = e else { panic!("{e:?}") };
        assert_eq!((columns[0].key, columns[0].nullable), (KeyKind::Primary, nullable), "{name}");
    }
    h.stop();
}

/// M11: a column name and a declared type that are not UTF-8, which SQLite takes as they are and
/// rusqlite's `Statement::columns` panicked on, show with U+FFFD in a result, in a check and in
/// the schema tree, and the session goes on.
#[test]
fn names_that_are_not_utf8_show_lossily() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("bytes.sqlite");
    let conn = rusqlite::Connection::open(&db).unwrap();
    // The schema is written with the bytes, as no SQL text in Rust can hold them:
    // CREATE TABLE t ("a\xff" TY\xffPE, b INT, c\xfe)
    let create: &[u8] = b"CREATE TABLE t (\"a\xff\" TY\xffPE, b INT, c\xfe)";
    let hex: String = create.iter().map(|b| format!("{b:02x}")).collect();
    conn.execute_batch(&format!(
        "CREATE TABLE t (a TEXT, b INT, c);
         INSERT INTO t VALUES ('x', 1, 2);
         PRAGMA writable_schema = ON;
         UPDATE sqlite_master SET sql = CAST(x'{hex}' AS TEXT) WHERE name = 't';
         PRAGMA writable_schema = OFF;"
    ))
    .unwrap();
    drop(conn);
    let mut c = sqlite_connection("lite", &db);
    c.mcp = kvero_core::config::McpAccess::Run;
    let mut h = Harness::start(options(dir.path(), vec![c], Vec::new()), answers("unused"));
    h.open(1, "lite");
    let want = [("a\u{fffd}", "TY\u{fffd}PE"), ("b", "INT"), ("c\u{fffd}", "")];

    let o = h.run(1, "SELECT * FROM t", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let cols: Vec<(&str, &str)> = o.sets[0].columns().iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect();
    assert_eq!(cols, want);
    assert_eq!(o.rows(0), [["x", "1", "2"]]);

    h.send(Command::Check { job: 1, connection: "lite".into(), sql: "SELECT * FROM t".into() });
    let e = h.wait_for(T, |e| matches!(e, Event::Checked { job: 1, .. }));
    let Event::Checked { result: Ok(cols), .. } = e else { panic!("{e:?}") };
    assert_eq!(cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(), want);

    let request = SchemaRequest::Columns { path: SchemaPath::new(None, Some("main")), table: "t".into() };
    h.send(Command::LoadSchema { connection: "lite".into(), request: request.clone() });
    let e = h.wait_for(T, |e| matches!(e, Event::Schema { request: r, .. } if *r == request));
    let Event::Schema { result: Ok(SchemaPart::Columns(columns)), .. } = e else { panic!("{e:?}") };
    assert_eq!(columns.iter().map(|c| (c.name.as_str(), c.type_name.as_str())).collect::<Vec<_>>(), want);

    assert_eq!(h.run(1, "SELECT b FROM t", false).rows(0), [["1"]], "the session goes on");
    h.stop();
}

/// A trigger on a table named `begin`, then a statement after it: two statements, as SQLite
/// reads the script, where the trigger's body used to swallow the next one.
#[test]
fn a_trigger_on_a_table_named_begin() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE begin (v); CREATE TABLE audit (v);").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    let o = h.run(1, "CREATE TRIGGER tr AFTER INSERT ON begin\nBEGIN\n    INSERT INTO audit VALUES (new.v);\nEND;\nINSERT INTO begin VALUES (42);", false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 2);
    assert_eq!(h.run(1, "SELECT v FROM audit", false).rows(0), [["42"]]);
    h.stop();
}

/// A script of many statements: its messages are capped (the first ones, a count of those left
/// out, the last ones), and Cancel stops it between two statements too.
#[test]
fn long_scripts_cap_their_messages_and_cancel_between_statements() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("script.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");

    let script: String = (1..=1500).map(|i| format!("INSERT INTO t VALUES ({i});\n")).collect();
    let o = h.run(1, &script, false);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    assert_eq!(o.statements.len(), 1500);
    assert_eq!(o.summary.rows_affected, Some(1500), "the totals count every statement");
    assert_eq!(o.messages.len(), 1000 + 1 + 100);
    assert!(o.messages[..1000].iter().all(|m| m.text == "1 row affected"));
    assert_eq!(o.messages[1000].text, "400 more messages were left out; the last 100 follow.");
    assert!(o.messages[1001..].iter().all(|m| m.text == "1 row affected"));

    // Statements so short that a cancel mostly falls between two of them.
    let script = "SELECT 1;\n".repeat(200_000);
    h.seen.clear();
    h.send_run(1, script);
    h.wait_for(T, |e| matches!(e.run(), Some((1, _, RunEvent::StatementDone { index: 100, .. }))));
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled && o.summary.error.is_none(), "{:?}", o.summary);
    assert!(o.statements.len() < 200_000, "the script ran to its end");
    assert_eq!(h.run(1, "SELECT count(*) FROM t", false).text(0, 0, 0), "1500");
    h.stop();
}

/// Each result set of a run starts a page of its own: the rows of a set that ended short of a
/// page do not count towards the next one's. Before, after a set of 999 rows the next one
/// paused after its first chunk of 512.
#[test]
fn each_result_set_starts_a_page_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("pages.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("PRAGMA user_version = 1;").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    let sql = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 999) SELECT x FROM c;\n\
               WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 5000) SELECT x FROM c;";
    h.seen.clear();
    h.send_run(1, sql);
    h.wait_for(T, |e| matches!(e.run(), Some((1, _, RunEvent::ResultState { set: 1, state: ResultState::Paused, .. }))));
    let rows = |h: &Harness, which: u32| -> u64 {
        h.seen
            .iter()
            .map(|e| match e.run() {
                Some((1, _, RunEvent::Rows { set, chunk })) if *set == which => chunk.rows() as u64,
                _ => 0,
            })
            .sum()
    };
    assert_eq!(rows(&h, 0), 999);
    let second = rows(&h, 1);
    assert!(second >= 1000, "the second set paused after {second} rows, short of a page");
    h.send(Command::Cancel { tab: 1 });
    let o = h.collect(1, false, T);
    assert!(o.summary.cancelled, "{:?}", o.summary);
    h.stop();
}

/// The round trip through Local (see `common::round_trip`) for what a SQLite file holds:
/// integers to the ends of 64 bits, floats with infinities, NUMERIC columns that mix numbers and
/// text (SQLite keeps text it cannot convert), expressions without a declared type (B61), text
/// (also `COLLATE NOCASE`, which folds ASCII letters alone, and `COLLATE RTRIM`) and bytes.
#[test]
fn values_answer_the_same_in_local() {
    use common::{Trip, round_trip, same_number, same_text};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("trip.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE ints (id INTEGER PRIMARY KEY, v INTEGER);
             INSERT INTO ints VALUES (1, NULL), (2, 0), (3, -1), (4, -9223372036854775808), (5, 9223372036854775807), (6, 2), (7, 10), (8, 2);
             CREATE TABLE reals (id INTEGER PRIMARY KEY, v REAL);
             INSERT INTO reals VALUES (1, 1.5), (2, -0.0), (3, 0.0), (4, 1e308), (5, -1e-308), (6, 9e999), (7, -9e999), (8, 0.1), (9, NULL);
             CREATE TABLE nums (id INTEGER PRIMARY KEY, v NUMERIC);
             INSERT INTO nums VALUES (1, '10.50'), (2, 10.5), (3, '12345678901234567890'), (4, 'abc'), (5, -3), (6, NULL), (7, '0.1'), (8, 9), (9, 100), (10, -20);
             CREATE TABLE exprs_src (id INTEGER PRIMARY KEY, n INTEGER);
             INSERT INTO exprs_src VALUES (1, 2), (2, 10), (3, 3), (4, 25);
             CREATE VIEW exprs AS SELECT id, n * 1 AS v FROM exprs_src UNION ALL SELECT 5, 'x' UNION ALL SELECT 6, 2.5;
             CREATE TABLE texts (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO texts VALUES (1, 'a'), (2, 'B'), (3, 'b '), (4, ''), (5, 'ä'), (6, NULL), (7, '10'), (8, '9');
             CREATE TABLE nocase_texts (id INTEGER PRIMARY KEY, v TEXT COLLATE NOCASE);
             INSERT INTO nocase_texts VALUES (1, 'a'), (2, 'A'), (3, 'ä'), (4, 'Ä'), (5, 'b'), (6, '_'), (7, 'Z'), (8, NULL), (9, 'a '), (10, 'é');
             CREATE TABLE rtrim_texts (id INTEGER PRIMARY KEY, v TEXT COLLATE RTRIM);
             INSERT INTO rtrim_texts VALUES (1, 'a'), (2, 'a  '), (3, 'A'), (4, 'b'), (5, NULL), (6, ' a'), (7, 'ä ');
             CREATE TABLE nocase_untyped (id INTEGER PRIMARY KEY, v COLLATE NOCASE);
             INSERT INTO nocase_untyped VALUES (1, 'a'), (2, 'A'), (3, 'b'), (4, 1), (5, 2.5), (6, '10'), (7, NULL), (8, x'01'), (9, 'B'), (10, 10);
             CREATE TABLE blobs (id INTEGER PRIMARY KEY, v BLOB);
             INSERT INTO blobs VALUES (1, x'00'), (2, x''), (3, x'ff10'), (4, x'01');",
        )
        .unwrap();
    let opts = options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new());
    let mut h = Harness::start(opts, answers("unused"));
    h.open(1, "lite");
    h.open(2, LOCAL_CONNECTION_ID);
    let trips = [
        Trip::new("ints", same_number).probes(&["2", "-9223372036854775808", "1.5"]),
        Trip::new("reals", same_number).probes(&["0", "1e308", "0.1"]),
        Trip::new("nums", same_number).probes(&["10.5", "'abc'", "0", "9"]).exact(),
        Trip::new("exprs", same_number).probes(&["3", "'x'"]),
        Trip::new("texts", same_text).probes(&["'b'", "'10'", "9"]),
        Trip::new("nocase_texts", same_text).probes(&["'A'", "'ä'", "'Ä'", "'_'", "'z'"]),
        Trip::new("rtrim_texts", same_text).probes(&["'a'", "'a '", "'ä'"]),
        // No type, but a collation: the rule applies to its text, and its numbers stay numbers.
        Trip::new("nocase_untyped", same_text).probes(&["'A'", "1", "'10'", "10", "x'01'", "'b'"]),
        Trip::new("blobs", same_text).probes(&["x'01'"]),
    ];
    let problems = round_trip(&mut h, "lite", 1, 2, &trips);
    assert!(problems.is_empty(), "{} differences:\n{}", problems.len(), problems.join("\n"));
    h.stop();
}

/// A Local query that compares two pinned columns of different text rules says which rule it
/// compared them by, in the run's messages, before its rows; one that compares columns of one
/// rule says nothing. A SQLite file's `COLLATE NOCASE` comes along with its pin.
#[test]
fn a_join_across_different_text_rules_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("rules.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE named (id INTEGER, code TEXT COLLATE NOCASE); INSERT INTO named VALUES (1, 'A'), (2, 'b');
             CREATE TABLE plain (id INTEGER, code TEXT); INSERT INTO plain VALUES (1, 'a'), (2, 'B');",
        )
        .unwrap();
    let opts = options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new());
    let mut h = Harness::start(opts, answers("unused"));
    h.open(1, LOCAL_CONNECTION_ID);
    common::done(common::pin(&mut h, "named", "lite", "SELECT id, code FROM named", false));
    common::done(common::pin(&mut h, "plain", "lite", "SELECT id, code FROM plain", false));
    let notes = |o: &common::Outcome| o.messages.iter().map(|m| m.text.clone()).collect::<Vec<_>>();

    let o = h.run(1, "SELECT n.id, p.id FROM named n JOIN plain p ON n.code = p.code ORDER BY 1", true);
    assert_eq!(o.rows(0), [["1", "1"], ["2", "2"]]);
    assert_eq!(
        notes(&o),
        ["named.code (COLLATE ci_ascii) is compared with plain.code (COLLATE BINARY) by ci_ascii: SQLite compares two columns by the collation of \
          the one on the left. Write COLLATE BINARY after either column to compare by the other's."]
    );
    let o = h.run(1, "SELECT n.id FROM named n JOIN plain p ON p.code = n.code", true);
    assert!(o.rows(0).is_empty());
    assert!(notes(&o)[0].starts_with("plain.code (COLLATE BINARY) is compared with named.code (COLLATE ci_ascii) by BINARY"), "{:?}", notes(&o));
    let o = h.run(1, "SELECT a.id FROM named a JOIN named b ON a.code = b.code; SELECT id FROM plain WHERE code = 'a'", true);
    assert_eq!(notes(&o), Vec::<String>::new());
    h.stop();
}

/// The shared scenarios that apply to a file: see [`common::paging`],
/// [`common::memory_budget_and_paused_timeout`], [`common::paused_cancel_is_isolated`] and
/// [`common::cancel_while_rows_stream_counts_the_rows_delivered`]. SQLite has no server to ask
/// what a query waits for, no SSH, and no session the server could drop.
#[test]
fn paging_budget_and_timeout_as_every_engine() {
    let dir = tempfile::tempdir().unwrap();
    let t = common::Target::sqlite(dir.path());
    common::paging(&t);
    common::memory_budget_and_paused_timeout(&t);
}

#[test]
fn a_cancel_for_a_paused_result_does_not_hit_the_next_query() {
    let dir = tempfile::tempdir().unwrap();
    common::paused_cancel_is_isolated(&common::Target::sqlite(dir.path()));
}

#[test]
fn a_cancel_while_rows_stream_counts_the_rows_delivered() {
    let dir = tempfile::tempdir().unwrap();
    common::cancel_while_rows_stream_counts_the_rows_delivered(&common::Target::sqlite(dir.path()));
}

#[test]
fn an_error_while_rows_stream_counts_the_rows_delivered() {
    let dir = tempfile::tempdir().unwrap();
    common::error_while_rows_stream_counts_the_rows_delivered(&common::Target::sqlite(dir.path()));
}

/// Local on every path of the runtime that tells it from the user's profiles: a tab on its id
/// opens the scratch file, and so does the connection form's test of it; an MCP tab on it runs
/// nothing, and it is no pin's source. An id that only looks like Local's names no connection.
#[test]
fn local_is_told_apart_on_every_path() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(options(dir.path(), Vec::new(), Vec::new()), answers("unused"));

    h.open(1, LOCAL_CONNECTION_ID);
    assert_eq!(h.run(1, "SELECT 1", false).rows(0), [["1"]]);

    h.send(Command::Test { test: 1, connection: Box::new(local_connection()), ssh: Vec::new(), scripts: Vec::new(), password: None });
    h.wait_for(T, |e| matches!(e, Event::TestStep { test: 1, passed: Stage::File }));
    let done = h.wait_for(T, |e| matches!(e, Event::TestDone { test: 1, .. }));
    assert!(matches!(&done, Event::TestDone { result: Ok(info), .. } if info.engine == Kind::Sqlite), "{done:?}");

    h.send(Command::OpenMcp { tab: 2, session: 0, connection: LOCAL_CONNECTION_ID.into() });
    let run = h.run_id();
    h.send(Command::McpRun { tab: 2, run, sql: "SELECT 1".into(), purpose: Purpose::Run, source: HistorySource::McpApproved, range: None });
    let o = h.collect(2, false, T);
    let e = o.summary.error.clone().expect("an MCP tab on Local runs nothing");
    assert_eq!((e.stage, e.message.as_str()), (Stage::Driver, refusal::NOT_RUNNABLE));
    assert!(o.sets.is_empty() && o.statements.is_empty(), "{o:?}");

    let pin = PinRequest { name: "again".into(), connection: LOCAL_CONNECTION_ID.into(), sql: "SELECT 1".into(), trim_trailing_spaces: false, range: None };
    h.send(Command::Pin { pin, tab: Some(1) });
    let done = h.wait_for(T, |e| matches!(e, Event::PinDone { .. } | Event::PinRefused { .. }));
    assert!(matches!(&done, Event::PinRefused { name, error } if name == "again" && error.message.contains("already in Local")), "{done:?}");

    h.open(3, "Local");
    let failed = h.wait_for(T, |e| matches!(e, Event::Tab { tab: 3, event: TabEvent::OpenFailed(_), .. }));
    assert!(matches!(&failed, Event::Tab { event: TabEvent::OpenFailed(e), .. } if e.message.contains("no connection with id")), "{failed:?}");
    h.stop();
}

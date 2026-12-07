//! Uploads (PLAN-UPLOAD U2) and the VALUES copy (U1a) against PostgreSQL, SQL Server, MySQL and
//! MariaDB behind an sshd, in Docker.
//!
//! These tests need Docker and are ignored by default. Run them with
//!
//! ```sh
//! cargo test -p kvero-engine --test upload_servers -- --ignored --test-threads=2
//! ```
//!
//! Each test starts its own containers (`kvero-test-engine-…`, see `common/mod.rs`), removed when
//! it ends. A table of the server's own types is pinned into Local and uploaded back into a
//! temporary table typed as the table's columns; the server then compares both, column by
//! column. The same table is copied as a VALUES table and joined with it on the server.

mod common;

use std::time::{Duration, Instant};

use common::upload::{columns, prepare, target_table, upload};
use common::{Harness, MSSQL_PASSWORD, MY_PASSWORD, Other, PG_PASSWORD, PgTls, Rig, pin};
use kvero_core::driver::Engine as Kind;
use kvero_core::export::{RowFormat, try_copy_selection};
use kvero_core::upload::Dialect;
use kvero_engine::{Command, Event, JobEnd, LOCAL_CONNECTION_ID, TabEvent, TemporaryEvent, UploadEvent, UploadSpec, UploadStage};

const T: Duration = Duration::from_secs(60);

/// The server's tab and the Local tab.
const SERVER: u64 = 1;
const LOCAL: u64 = 2;

fn one(h: &mut Harness, tab: u64, sql: &str) -> String {
    let o = h.run(tab, sql, false);
    assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
    let set = o.sets.len() - 1;
    o.text(set, 0, 0)
}

fn ok(h: &mut Harness, tab: u64, sql: &str) {
    let o = h.run(tab, sql, false);
    assert!(o.summary.error.is_none(), "{sql}: {:?}", o.summary.error);
}

/// How a server says two values differ (NULL equal to NULL), and how it writes one as text.
struct Compare {
    distinct: fn(&str, &str) -> String,
    text: fn(&str) -> String,
}

const PG: Compare = Compare { distinct: |a, b| format!("{a} IS DISTINCT FROM {b}"), text: |a| format!("{a}::text") };
const MSSQL: Compare = Compare { distinct: |a, b| format!("{a} IS DISTINCT FROM {b}"), text: |a| format!("CONVERT(nvarchar(max), {a}, 1)") };
const MYSQL: Compare = Compare { distinct: |a, b| format!("NOT ({a} <=> {b})"), text: |a| format!("CAST({a} AS CHAR)") };

/// What differs between table `table` and `other` (a table, or a derived table with its alias
/// `u`), as the server compares them: their row counts, and per column the rows whose values
/// differ, matched by `id`.
fn differences(h: &mut Harness, cmp: &Compare, table: &str, other: &str, cols: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    let (a, b) = (one(h, SERVER, &format!("SELECT count(*) FROM {table}")), one(h, SERVER, &format!("SELECT count(*) FROM {other}")));
    if a != b {
        problems.push(format!("{a} rows on the server, {b} uploaded"));
    }
    let other = if other.contains(' ') { other.to_string() } else { format!("{other} u") };
    for c in cols {
        let sql = format!(
            "SELECT s.id, {}, {} FROM {table} s JOIN {other} ON u.id = s.id WHERE {}",
            (cmp.text)(&format!("s.{c}")),
            (cmp.text)(&format!("u.{c}")),
            (cmp.distinct)(&format!("u.{c}"), &format!("s.{c}"))
        );
        let o = h.run(SERVER, &sql, true);
        match o.summary.error {
            Some(e) => problems.push(format!("{c}: {e}")),
            None => {
                for r in o.rows(0) {
                    problems.push(format!("{c} of row {}: {:?} on the server, {:?} uploaded", r[0], r[1], r[2]));
                }
            }
        }
    }
    problems
}

/// The server's version as the tab's session told it.
fn version(h: &Harness, tab: u64) -> Option<String> {
    h.seen.iter().rev().find_map(|e| match e {
        Event::Tab { tab: t, event: TabEvent::Connected(info), .. } if *t == tab => info.server_version.clone(),
        _ => None,
    })
}

/// Pins `table` and uploads the pin back as `uploaded`, typed as `table`'s columns and keyed by
/// `id`, as upload `n`; the table as the user's statements name it.
fn upload_pin(h: &mut Harness, engine: Kind, n: u64, table: &str, uploaded: &str) -> String {
    let pin_name = format!("pin_{uploaded}");
    common::done(pin(h, &pin_name, "srv", &format!("SELECT * FROM {table}"), false));
    let prepared = prepare(h, n, Some(LOCAL), &format!("SELECT * FROM {pin_name} ORDER BY id"), SERVER).unwrap();
    let target = target_table(h, n, table).unwrap();
    let u = upload(h, n, uploaded, columns(engine, &prepared, &target, &["id"])).done();
    assert!(u.key, "{u:?}");
    u.table
}

/// [`upload_pin`], then what the server finds different.
fn upload_back(h: &mut Harness, engine: Kind, cmp: &Compare, n: u64, table: &str, uploaded: &str, cols: &[&str]) -> Vec<String> {
    let u = upload_pin(h, engine, n, table, uploaded);
    differences(h, cmp, table, &u, cols)
}

/// Copies `SELECT * FROM table` as a VALUES table for the session's server and joins it with
/// the table there.
fn values_back(h: &mut Harness, engine: Kind, cmp: &Compare, table: &str, cols: &[&str]) -> Vec<String> {
    let o = h.run(SERVER, &format!("SELECT * FROM {table} ORDER BY id"), true);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let rs = &o.sets[0];
    let dialect = Dialect::for_server(engine.sql_dialect().unwrap(), version(h, SERVER).as_deref());
    let values = try_copy_selection(rs, 0..rs.rows(), 0..rs.columns().len(), &RowFormat::ValuesTable(dialect)).unwrap();
    differences(h, cmp, table, &values, cols)
}

/// How long the server takes to compile a VALUES table of `rows` rows of ten columns, joined
/// (PLAN-UPLOAD section 8's limit).
fn values_compile_time(h: &mut Harness, engine: Kind, rows: u64) -> Duration {
    let sql = format!(
        "WITH c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
         SELECT x AS id, x * 1.5 AS a, 'text ' + CAST(x AS varchar(10)) AS b, x AS c, x AS d, x AS e, x AS f, x AS g, x AS h, x AS i FROM c OPTION (MAXRECURSION 0)"
    );
    let o = h.run(SERVER, &sql, true);
    assert!(o.summary.error.is_none(), "{:?}", o.summary.error);
    let rs = &o.sets[0];
    let values = try_copy_selection(rs, 0..rs.rows(), 0..rs.columns().len(), &RowFormat::ValuesTable(Dialect::of(engine.sql_dialect().unwrap()))).unwrap();
    let t0 = Instant::now();
    assert_eq!(one(h, SERVER, &format!("SELECT count(*) FROM {values}")), rows.to_string());
    t0.elapsed()
}

fn temporary_still(h: &mut Harness, names: &[&str]) -> Vec<String> {
    h.send(Command::CheckTemporary { tab: SERVER, names: names.iter().map(|n| n.to_string()).collect() });
    let e = h.wait_for(T, |e| matches!(e, Event::Tab { tab: SERVER, event: TabEvent::Temporary(TemporaryEvent::Still { .. }), .. }));
    let Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Still { there, .. }), .. } = e else { unreachable!() };
    there.unwrap()
}

/// The rows of 3,000 ids where row 1,500 holds `bad` and every other `good`, as a Local query.
fn one_bad_row(column: &str, good: &str, bad: &str) -> String {
    format!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) \
         SELECT x AS id, CASE WHEN x = 1500 THEN '{bad}' ELSE '{good}' END AS {column} FROM c"
    )
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn postgres_uploads() {
    let rig = Rig::start(&[PgTls::Off]);
    rig.psql(
        0,
        r#"CREATE TYPE mood AS ENUM ('happy', 'sad');
        CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
        CREATE TABLE items (id int PRIMARY KEY, n numeric(12,3), t text, vc varchar(10), d date, ts timestamp(3),
          tstz timestamptz, b boolean, u uuid, j jsonb, by bytea, mood mood, arr int[], f float8, iv interval, tm time,
          ip inet, big bigint, ch char(4));
        INSERT INTO items VALUES
          (1, 12345.678, E'tab\there\nnew line \\ back', 'abc', '2024-02-29', '2024-02-29 13:45:01.123',
           '2024-02-29 13:45:01+02', true, 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '{"a": [1, 2], "b": "x\\y"}', '\x00ff5c0a',
           'happy', '{1,2,3}', 3.141592653589793, '1 day 02:03:04', '13:45:00.5', '10.0.0.1/24', 9223372036854775807, 'ab'),
          (2, -0.001, '\N', '', '0001-01-01', '1999-12-31 23:59:59', '1970-01-01 00:00:00+00', false,
           '00000000-0000-0000-0000-000000000000', '[]', '\x', 'sad', '{}', -1e-300, '-1 mons +3 days', '00:00', '::1',
           -9223372036854775808, ''),
          (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
          (4, 0, 'grüße ''x'' 😀', 'it''s', '9999-12-31', '2000-01-01 00:00:00.001', '2038-01-19 03:14:07.5-08', true,
           'ffffffff-ffff-ffff-ffff-ffffffffffff', 'null', '\x80', 'happy', '{NULL,-1}', 1.7976931348623157e308,
           '00:00:00.000001', '23:59:59.999999', '2001:db8::/32', 0, 'abcd');
        CREATE TABLE taken (x int);
        CREATE TABLE people (name text COLLATE ci, age int);"#,
    );
    let mut h = common::engine(&rig, vec![rig.connection("srv", 0)], PG_PASSWORD, |_| {});
    h.open(SERVER, "srv");
    h.open(LOCAL, LOCAL_CONNECTION_ID);
    ok(&mut h, SERVER, "SELECT 1");
    let cols = ["n", "t", "vc", "d", "ts", "tstz", "b", "u", "j", "by", "mood", "arr", "f", "iv", "tm", "ip", "big", "ch"];
    let problems = upload_back(&mut h, Kind::Postgres, &PG, 1, "items", "u_items", &cols);
    assert!(problems.is_empty(), "{problems:#?}");
    // The columns took the target's types: the user's UPDATE assigns them without a cast.
    ok(&mut h, SERVER, "UPDATE items SET mood = u.mood, j = u.j, ip = u.ip, arr = u.arr, vc = u.vc, iv = u.iv FROM u_items u WHERE u.id = items.id");
    let problems = values_back(&mut h, Kind::Postgres, &PG, "items", &cols);
    assert!(problems.is_empty(), "the VALUES copy: {problems:#?}");
    // With `standard_conforming_strings` off a plain string's backslash is an escape: the copy
    // writes strings and bytes with one as escape strings, which read alike either way.
    ok(&mut h, SERVER, "SET standard_conforming_strings = off");
    let problems = values_back(&mut h, Kind::Postgres, &PG, "items", &cols);
    assert!(problems.is_empty(), "the VALUES copy with standard_conforming_strings off: {problems:#?}");
    ok(&mut h, SERVER, "RESET standard_conforming_strings");

    // A name that would hide a table of the search path.
    let p = prepare(&mut h, 2, Some(LOCAL), "SELECT 1 AS id, 'abcdefghijklmnop' AS vc", SERVER).unwrap();
    let target = target_table(&mut h, 2, "items").unwrap();
    let cols2 = columns(Kind::Postgres, &p, &target, &["id"]);
    let why = upload(&mut h, 2, "taken", cols2.clone()).refused();
    assert!(why.contains("taken already means"), "{why}");
    // A text too long for the target's varchar(10), before anything is made.
    let why = upload(&mut h, 2, "too_long", cols2).refused();
    assert!(why.starts_with("Row 1: vc "), "{why}");
    h.send(Command::CancelUpload { upload: 2 });

    // A value only the server refuses: COPY names its line, the error its row and key.
    let p = prepare(&mut h, 4, Some(LOCAL), &one_bad_row("mood", "happy", "angry"), SERVER).unwrap();
    let why = upload(&mut h, 4, "u_bad", columns(Kind::Postgres, &p, &target, &["id"])).failed();
    assert!(why.starts_with("Row 1,500 (id = 1500): mood: ") && why.contains("angry"), "{why}");
    assert_eq!(one(&mut h, SERVER, "SELECT coalesce(to_regclass('pg_temp.u_bad')::text, 'gone')"), "gone");

    // A key unique in Local collides under the target column's case-insensitive collation.
    let p = prepare(&mut h, 5, Some(LOCAL), "SELECT 'Anna' AS name UNION ALL SELECT 'anna'", SERVER).unwrap();
    let people = target_table(&mut h, 5, "people").unwrap();
    assert_eq!(people[0].collation.as_deref(), Some("public.ci"));
    let why = upload(&mut h, 5, "u_people", columns(Kind::Postgres, &p, &people, &["name"])).failed();
    assert!(why.starts_with("The key (name) is not unique on the server: name = ") && why.contains("(2 rows)"), "{why}");
    assert_eq!(temporary_still(&mut h, &["u_items", "u_people", "u_bad"]), ["u_items"]);

    // The session ends: a new one replaces it, and the table is gone with the old one. The
    // first run after the end may still find the old session and fail.
    let pid = one(&mut h, SERVER, "SELECT pg_backend_pid()");
    h.open(3, "srv");
    ok(&mut h, 3, &format!("SELECT pg_terminate_backend({pid})"));
    let replaced = |e: &Event| matches!(e, Event::Tab { tab: SERVER, event: TabEvent::SessionReplaced, .. });
    for _ in 0..3 {
        h.run(SERVER, "SELECT 1", false);
        if h.seen.iter().any(replaced) {
            break;
        }
    }
    assert!(h.seen.iter().any(replaced), "no SessionReplaced");
    assert!(temporary_still(&mut h, &["u_items"]).is_empty());
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mssql_uploads() {
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    // A type is known to the batches after the one that made it.
    rig.sqlcmd("CREATE TYPE dbo.short_name FROM nvarchar(20);");
    rig.sqlcmd(
        "CREATE TABLE items (id int PRIMARY KEY, n decimal(12,3), t nvarchar(50), vc varchar(10) COLLATE Latin1_General_CI_AS,
          d date, ts datetime2(3), dto datetimeoffset(7), b bit, u uniqueidentifier, bin varbinary(20), f float, tm time(7),
          m money, sn dbo.short_name, big bigint, sm smalldatetime, dt datetime, rv rowversion, ch nchar(4));
        INSERT INTO items (id, n, t, vc, d, ts, dto, b, u, bin, f, tm, m, sn, big, sm, dt, ch) VALUES
          (1, 12345.678, N'tab\there ''x'' ü 😀', 'abc', '2024-02-29', '2024-02-29 13:45:01.123', '2024-02-29 13:45:01.1234567 +02:00',
           1, 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11', 0x00FF5C, 3.141592653589793, '13:45:00.1234567', 922337203685477.5807,
           N'Müller', 9223372036854775807, '2024-02-29 13:45', '2024-02-29 13:45:01.997', N'ab'),
          (2, -0.001, N'', '', '0001-01-01', '0001-01-01 00:00:00', '9999-12-31 23:59:59.9999999 +14:00', 0,
           '00000000-0000-0000-0000-000000000000', 0x, -1e-300, '00:00', -922337203685477.5808, N'', -9223372036854775808,
           '1900-01-01', '1753-01-01', N''),
          (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
        CREATE TABLE docs (id int PRIMARY KEY, x xml);",
    );
    let mut h = common::engine(&rig, vec![rig.other_connection("srv", Other::Mssql)], MSSQL_PASSWORD, |_| {});
    h.open(SERVER, "srv");
    h.open(LOCAL, LOCAL_CONNECTION_ID);
    // Every statement of the upload opens a transaction under this; each is committed at once.
    ok(&mut h, SERVER, "SET IMPLICIT_TRANSACTIONS ON");
    let table = upload_pin(&mut h, Kind::Mssql, 1, "items", "u_items");
    assert_eq!(table, "#u_items");
    assert_eq!(one(&mut h, SERVER, "SELECT @@TRANCOUNT"), "0", "the tab is idle after the upload");
    ok(&mut h, SERVER, "SET IMPLICIT_TRANSACTIONS OFF");
    let cols = ["n", "t", "vc", "d", "ts", "dto", "b", "u", "bin", "f", "tm", "m", "sn", "big", "sm", "dt", "ch"];
    let problems = differences(&mut h, &MSSQL, "items", "#u_items", &cols);
    assert!(problems.is_empty(), "{problems:#?}");
    // The rowversion column is declared binary(8), which the upload can write.
    let rv = "SELECT TYPE_NAME(system_type_id) FROM tempdb.sys.columns WHERE object_id = OBJECT_ID('tempdb..#u_items') AND name = 'rv'";
    assert_eq!(one(&mut h, SERVER, rv), "binary");
    ok(&mut h, SERVER, "UPDATE items SET sn = u.sn, vc = u.vc FROM items JOIN #u_items u ON u.id = items.id");
    let problems = values_back(&mut h, Kind::Mssql, &MSSQL, "items", &cols);
    assert!(problems.is_empty(), "the VALUES copy: {problems:#?}");

    // The session's own `#` table of that name is in the way.
    let p = prepare(&mut h, 2, Some(LOCAL), "SELECT 1 AS id", SERVER).unwrap();
    assert!(upload(&mut h, 2, "u_items", columns(Kind::Mssql, &p, &[], &["id"])).refused().contains("#u_items already"));
    h.send(Command::CancelUpload { upload: 2 });

    // A value only the server refuses, found by halving the rows. Under IMPLICIT_TRANSACTIONS the
    // refused statement rolls back its transaction: the loaded rows were committed before it.
    let p = prepare(&mut h, 3, Some(LOCAL), &one_bad_row("x", "<a/>", "<a>"), SERVER).unwrap();
    let docs = target_table(&mut h, 3, "dbo.docs").unwrap();
    ok(&mut h, SERVER, "SET IMPLICIT_TRANSACTIONS ON");
    let why = upload(&mut h, 3, "u_docs", columns(Kind::Mssql, &p, &docs, &["id"])).failed();
    ok(&mut h, SERVER, "SET IMPLICIT_TRANSACTIONS OFF");
    assert!(why.starts_with("Row 1,500 (id = 1500): ") && why.contains("XML"), "{why}");
    assert_eq!(one(&mut h, SERVER, "SELECT @@TRANCOUNT"), "0", "the tab is idle after the upload");
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM tempdb.sys.objects WHERE object_id = OBJECT_ID('tempdb..#u_docs')"), "0");
    // The bulk load's staging table goes too (PLAN-UPLOAD U5).
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM tempdb.sys.objects WHERE object_id = OBJECT_ID('tempdb..#kvero_upload_rows')"), "0");

    // A key unique in Local collides under the target column's case-insensitive collation.
    let p = prepare(&mut h, 4, Some(LOCAL), "SELECT 'abc' AS vc UNION ALL SELECT 'ABC'", SERVER).unwrap();
    let items = target_table(&mut h, 4, "items").unwrap();
    let why = upload(&mut h, 4, "u_keys", columns(Kind::Mssql, &p, &items, &["vc"])).failed();
    assert!(why.starts_with("The key (vc) is not unique on the server: vc = ") && why.contains("(2 rows)"), "{why}");
    assert_eq!(temporary_still(&mut h, &["u_items", "u_keys", "u_docs"]), ["u_items"]);

    // A uuid from 16 bytes is the one SQL Server's own cast of those bytes gives.
    let p = prepare(&mut h, 6, Some(LOCAL), "SELECT 1 AS id, X'00112233445566778899AABBCCDDEEFF' AS u", SERVER).unwrap();
    let u = upload(&mut h, 6, "u_guid", columns(Kind::Mssql, &p, &items, &["id"])).done();
    assert_eq!(u.table, "#u_guid");
    let same = "SELECT count(*) FROM #u_guid WHERE u = CAST(0x00112233445566778899AABBCCDDEEFF AS uniqueidentifier)";
    assert_eq!(one(&mut h, SERVER, same), "1");
    ok(&mut h, SERVER, "DROP TABLE #u_guid");

    // A cancel while the rows are loaded: the load is finished where it is, without breaking the
    // connection off, and dropped with the table; the session keeps its other tables.
    let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 200000) SELECT x AS id, 'some text ' || x AS t FROM c";
    let p = prepare(&mut h, 5, Some(LOCAL), many, SERVER).unwrap();
    h.send(Command::Upload { upload: 5, spec: UploadSpec { name: "u_cancel".into(), columns: columns(Kind::Mssql, &p, &[], &["id"]) } });
    h.wait_for(T, |e| matches!(e, Event::Upload { upload: 5, event: UploadEvent::Progress(UploadStage::Sending(n)) } if *n > 0));
    h.send(Command::CancelUpload { upload: 5 });
    let Event::Upload { event: UploadEvent::Done(r), .. } = h.wait_for(T, |e| matches!(e, Event::Upload { upload: 5, event: UploadEvent::Done(_) })) else {
        unreachable!()
    };
    assert_eq!(r, JobEnd::Cancelled);
    assert_eq!(temporary_still(&mut h, &["u_items", "u_cancel"]), ["u_items"]);
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM tempdb.sys.objects WHERE object_id = OBJECT_ID('tempdb..#kvero_upload_rows')"), "0");
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM #u_items"), "3");

    // PLAN-UPLOAD section 8's limit: what SQL Server takes to compile a VALUES table.
    for rows in [1000, 5000] {
        eprintln!("SQL Server compiles and runs a VALUES table of {rows} rows of ten columns in {:?}", values_compile_time(&mut h, Kind::Mssql, rows));
    }
}

/// What both MySQL and MariaDB go through: the upload back under the default `sql_mode` and
/// under `NO_BACKSLASH_ESCAPES` with `autocommit = 0`, the name check, a warning, and a key
/// colliding under a case-insensitive collation.
fn mysql_uploads(o: Other) {
    let rig = Rig::start_with(&[], &[o]);
    rig.mysql(
        o,
        r#"CREATE TABLE items (id int PRIMARY KEY, n decimal(12,3), t text, vc varchar(10), d date, dt datetime(6), tm time(6),
          e enum('a', 'b'), j json, bl blob, f double, big bigint, ub bigint unsigned, bt bit(4), y year);
        INSERT INTO items VALUES
          (1, 12345.678, 'tab\there ''x'' C:\\tmp\\it ü 😀', 'abc', '2024-02-29', '2024-02-29 13:45:01.123456', '-838:59:59',
           'a', '{"a": [1, 2], "b": "x\\\\y"}', x'00FF5C27', 3.141592653589793, 9223372036854775807, 18446744073709551615, b'1010', 2024),
          (2, -0.001, '', '\\', '1000-01-01', '1000-01-01 00:00:00', '838:59:59.000000', 'b', '[]', x'', -1e-300,
           -9223372036854775808, 0, b'0', 1901),
          (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
        CREATE TABLE taken (x int);"#,
    );
    let mut h = common::engine(&rig, vec![rig.other_connection("srv", o)], MY_PASSWORD, |_| {});
    h.open(SERVER, "srv");
    h.open(LOCAL, LOCAL_CONNECTION_ID);
    ok(&mut h, SERVER, "SELECT 1");
    let engine = Kind::Mysql;
    let cols = ["n", "t", "vc", "d", "dt", "tm", "e", "j", "bl", "f", "big", "ub", "bt", "y"];
    let problems = upload_back(&mut h, engine, &MYSQL, 1, "items", "u_items", &cols);
    assert!(problems.is_empty(), "{problems:#?}");
    ok(&mut h, SERVER, "UPDATE items JOIN u_items u ON u.id = items.id SET items.e = u.e, items.vc = u.vc, items.j = u.j");
    let problems = values_back(&mut h, engine, &MYSQL, "items", &cols);
    assert!(problems.is_empty(), "the VALUES copy: {problems:#?}");

    // A backslash is a character, and every statement opens a transaction that is committed.
    ok(&mut h, SERVER, "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')");
    ok(&mut h, SERVER, "SET autocommit = 0");
    upload_pin(&mut h, engine, 2, "items", "u_items2");
    ok(&mut h, SERVER, "ROLLBACK");
    let problems = differences(&mut h, &MYSQL, "items", "u_items2", &cols);
    assert!(problems.is_empty(), "under NO_BACKSLASH_ESCAPES: {problems:#?}");
    ok(&mut h, SERVER, "ROLLBACK");
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM u_items2"), "3", "the rows were committed");
    let problems = values_back(&mut h, engine, &MYSQL, "items", &cols);
    assert!(problems.is_empty(), "the VALUES copy under NO_BACKSLASH_ESCAPES: {problems:#?}");
    ok(&mut h, SERVER, "SET autocommit = 1");

    // The temporary table would hide a table of the database.
    let p = prepare(&mut h, 3, Some(LOCAL), "SELECT 1 AS id, 'zzz' AS e", SERVER).unwrap();
    let items = target_table(&mut h, 3, "items").unwrap();
    let cols3 = columns(engine, &p, &items, &["id"]);
    assert!(upload(&mut h, 3, "taken", cols3.clone()).refused().contains("would hide"));
    // Outside strict mode the server changes the value and only warns: the upload fails.
    ok(&mut h, SERVER, "SET SESSION sql_mode = ''");
    let why = upload(&mut h, 3, "u_warned", cols3).failed();
    assert!(why.contains("only warned"), "{why}");

    // A key unique in Local collides under the column's case-insensitive collation.
    let p = prepare(&mut h, 4, Some(LOCAL), "SELECT 'abc' AS vc UNION ALL SELECT 'ABC'", SERVER).unwrap();
    let why = upload(&mut h, 4, "u_keys", columns(engine, &p, &items, &["vc"])).failed();
    assert!(why.starts_with("The key (vc) is not unique on the server: vc = ") && why.contains("(2 rows)"), "{why}");
    let mut still = temporary_still(&mut h, &["u_items", "u_items2", "u_keys", "u_warned"]);
    still.sort();
    assert_eq!(still, ["u_items", "u_items2"]);

    // A NULL stays NULL in a timestamp column, also where the server would store the current
    // time for it (explicit_defaults_for_timestamp off, MariaDB's default before 10.10).
    let _ = h.run(SERVER, "SET SESSION explicit_defaults_for_timestamp = 0", false);
    let p = prepare(&mut h, 5, Some(LOCAL), "SELECT 1 AS id, NULL AS ts", SERVER).unwrap();
    let mut stamped = columns(engine, &p, &[], &["id"]);
    stamped[1].type_sql = "timestamp".into();
    upload(&mut h, 5, "u_ts", stamped).done();
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM u_ts WHERE ts IS NULL"), "1");

    // After a USE of another database the tables are found, and dropped, in their own.
    ok(&mut h, SERVER, "USE information_schema");
    assert_eq!(temporary_still(&mut h, &["u_items"]), ["u_items"]);
    h.send(Command::DropTemporary { tab: SERVER, name: "u_items".into() });
    let e = h.wait_for(T, |e| matches!(e, Event::Tab { tab: SERVER, event: TabEvent::Temporary(TemporaryEvent::Dropped { .. }), .. }));
    assert!(matches!(e, Event::Tab { event: TabEvent::Temporary(TemporaryEvent::Dropped { result: Ok(()), .. }), .. }), "{e:?}");
    assert!(temporary_still(&mut h, &["u_items"]).is_empty());
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql_uploads_on_mysql() {
    mysql_uploads(Other::Mysql);
}

#[test]
#[ignore = "needs Docker; see the file header"]
fn mysql_uploads_on_mariadb() {
    mysql_uploads(Other::Mariadb);
}

/// PLAN-UPLOAD U5: what the upload takes for 100,000 rows of ten columns into SQL Server through
/// the rig's SSH tunnel, against `bcp` loading the same rows into a table of the same columns
/// inside the container, the TDS bulk load without the tunnel and without the conversions. The
/// numbers go to `docs/dev/measurements.md`.
#[test]
#[ignore = "needs Docker; a measurement, see docs/dev/measurements.md"]
fn mssql_upload_speed() {
    const ROWS: u64 = 100_000;
    let rig = Rig::start_with(&[], &[Other::Mssql]);
    let columns = "id bigint, a float, b nvarchar(20), c bigint, d bigint, e bigint, f bigint, g bigint, h bigint, i bigint";
    rig.sqlcmd(&format!("CREATE TABLE dbo.loaded ({columns});"));
    let mut h = common::engine(&rig, vec![rig.other_connection("srv", Other::Mssql)], MSSQL_PASSWORD, |_| {});
    h.open(SERVER, "srv");
    h.open(LOCAL, LOCAL_CONNECTION_ID);
    let sql = format!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {ROWS}) \
         SELECT x AS id, x * 1.5 AS a, 'text ' || x AS b, x AS c, x AS d, x AS e, x AS f, x AS g, x AS h, x AS i FROM c"
    );
    let t0 = Instant::now();
    let p = prepare(&mut h, 1, Some(LOCAL), &sql, SERVER).unwrap();
    let prepared = t0.elapsed();
    // Each stage's time from the progress the upload tells: checked, sent, keyed.
    h.send(Command::Upload { upload: 1, spec: UploadSpec { name: "speed".into(), columns: columns_of(&p) } });
    let t1 = Instant::now();
    let (mut sending, mut key) = (None, None);
    let u = loop {
        match h.wait_for(T, |e| matches!(e, Event::Upload { upload: 1, .. })) {
            Event::Upload { event: UploadEvent::Progress(UploadStage::Sending(_)), .. } => sending = sending.or(Some(t1.elapsed())),
            Event::Upload { event: UploadEvent::Progress(UploadStage::Key), .. } => key = key.or(Some(t1.elapsed())),
            Event::Upload { event: UploadEvent::Done(r), .. } => break common::done(r),
            Event::Upload { event: UploadEvent::Refused(e), .. } => panic!("refused: {e:?}"),
            _ => {}
        }
    };
    let sent = t1.elapsed();
    assert_eq!(u.rows, ROWS);
    let (sending, key) = (sending.unwrap(), key.unwrap());

    // The same rows as a file in the container, bulk loaded with bcp, which reports its own time.
    let s = rig.other(Other::Mssql);
    let awk = r#"{ printf "%d,%s,text %d,%d,%d,%d,%d,%d,%d,%d\n", $1, $1 * 1.5, $1, $1, $1, $1, $1, $1, $1, $1 }"#;
    kvero_testkit::docker(&["exec", &s.container, "bash", "-c", &format!("seq 1 {ROWS} | awk '{awk}' > /tmp/bulk.csv")]);
    let server = format!("127.0.0.1,{}", s.port);
    let out = kvero_testkit::docker(&[
        "exec", &s.container, "/opt/mssql-tools18/bin/bcp", "dbo.loaded", "in", "/tmp/bulk.csv", "-c", "-t,", "-b", "10000", "-S", &server, "-d", "master",
        "-U", "sa", "-P", MSSQL_PASSWORD, "-u",
    ]);
    let clock = out.lines().find(|l| l.contains("Clock Time")).unwrap_or("bcp said no time").trim().to_string();
    assert_eq!(one(&mut h, SERVER, "SELECT count(*) FROM master.dbo.loaded"), ROWS.to_string());
    eprintln!(
        "{ROWS} rows of ten columns: copied and measured in Local in {prepared:?}; checked, sent through SSH and keyed in {sent:?} \
         (checked {sending:?}, sent {:?}, keyed {:?}); bcp in the container: {clock}",
        key - sending,
        sent - key
    );
}

/// The columns as chosen from what Local holds, the first the key.
fn columns_of(p: &kvero_engine::UploadPrepared) -> Vec<kvero_core::upload::UploadColumn> {
    let mut cols = columns(Kind::Mssql, p, &[], &["id"]);
    for c in &mut cols {
        if c.name == "b" {
            c.type_sql = "nvarchar(20)".into();
        }
    }
    cols
}

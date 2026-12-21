use super::*;
use kvero_core::driver::{ColumnKind, SqlPosition, TextRules};
use kvero_core::result::ChunkBuilder;

use crate::sqlite::{OpenMode, SqliteSession};

/// Every keyword of the bundled SQLite, in lower case.
fn sqlite_keywords() -> Vec<String> {
    // SAFETY: no arguments; SQLite counts its own keywords.
    let count = unsafe { rusqlite::ffi::sqlite3_keyword_count() };
    assert!(count > 100, "{count}");
    (0..count)
        .map(|i| {
            let (mut name, mut len) = (std::ptr::null(), 0);
            // SAFETY: `i` is below the count, and SQLite points `name` at `len` bytes of a
            // static ASCII string.
            unsafe {
                assert_eq!(rusqlite::ffi::sqlite3_keyword_name(i, &mut name, &mut len), rusqlite::ffi::SQLITE_OK);
                let bytes = std::slice::from_raw_parts(name.cast::<u8>(), len as usize);
                std::str::from_utf8(bytes).unwrap().to_ascii_lowercase()
            }
        })
        .collect()
}

/// Every keyword of the bundled SQLite, quoted as the generated SQL of a pin quotes names,
/// works as a table and as a column name: the reserved words miss none that SQLite refuses
/// there (`NOTHING` was one).
#[test]
fn generated_sql_survives_every_sqlite_keyword() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA legacy_alter_table = ON;").unwrap();
    let mut refused = Vec::new();
    for word in sqlite_keywords() {
        let q = Engine::Sqlite.quote_ident(&word);
        let sql = format!(
            "CREATE TABLE _kvero_pin_tmp_k ({q} INTEGER); INSERT INTO _kvero_pin_tmp_k VALUES (1); \
             DROP TABLE IF EXISTS {q}; ALTER TABLE _kvero_pin_tmp_k RENAME TO {q};"
        );
        let worked = conn.execute_batch(&sql).and_then(|()| conn.query_row(&format!("SELECT {q} AS {q} FROM {q}"), [], |r| r.get::<_, i64>(0)));
        if worked != Ok(1) {
            refused.push(word.clone());
        }
        conn.execute_batch("DROP TABLE IF EXISTS _kvero_pin_tmp_k").unwrap();
        let _ = conn.execute_batch(&format!("DROP TABLE IF EXISTS {q}"));
    }
    assert!(refused.is_empty(), "SQLite refuses these as names: {refused:?}");
}

/// Quoting a long number never changes what a statement computes, whatever word of the
/// bundled SQLite stands before the minus in front of it (B69): after an operand (`end` of a
/// CASE or a column of that name, `current_date`, `null`) the minus subtracts, after an
/// operator (`not`, `and`, `is`) it is the number's sign. So too for the words SQLite takes as
/// keywords or as names (`by`, `like`, `offset` …), after every keyword, where they are a
/// column, a table (`IN like`), a collation (`COLLATE like`) or a window (`OVER like`), and
/// where they are keywords. Each statement gives the same number as it does as written, or
/// fails both ways.
#[test]
fn quoting_a_long_number_keeps_what_every_keyword_before_it_computes() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let keyword_or_name = ["by", "like", "glob", "regexp", "match", "offset"];
    for word in keyword_or_name {
        let q = Engine::Sqlite.quote_ident(word);
        conn.execute_batch(&format!("CREATE TABLE {q} (x); INSERT INTO {q} VALUES (5)")).unwrap();
        conn.create_collation(word, |a, b| a.cmp(b)).unwrap();
    }
    let run = |sql: &str| -> Result<String, ()> {
        let v = conn.query_row(sql, [], |r| r.get::<_, Value>(0)).map_err(|_| ())?;
        Ok(match v {
            Value::Null => "NULL".to_string(),
            Value::Integer(i) => format!("{:?}", i as f64),
            Value::Real(f) => format!("{f:?}"),
            // A number quoted with its sign comes back as that text.
            Value::Text(t) => t.parse::<f64>().map_or(t, |f| format!("{f:?}")),
            Value::Blob(b) => format!("{b:?}"),
        })
    };
    let quoted = |sql: &str| kvero_core::sql::quote_inexact_numbers(sql).map_or_else(|| sql.to_string(), |q| q.text);
    let mut statements = Vec::new();
    let keywords = sqlite_keywords();
    for word in keywords.iter().map(String::as_str).chain(["true", "false"]) {
        let q = Engine::Sqlite.quote_ident(word);
        statements.push(format!("SELECT {word}-12345678901234567.5 FROM (SELECT 5 AS {q})"));
        statements.push(format!("SELECT 5 {word} -12345678901234567.5 FROM (SELECT 5 AS {q})"));
        // The sign apart from its number, which then moves next to it into the quotes.
        statements.push(format!("SELECT {word} - /* c */ 12345678901234567.5 FROM (SELECT 5 AS {q})"));
        for name in keyword_or_name {
            let n = Engine::Sqlite.quote_ident(name);
            statements.push(format!("SELECT count(*) {word} {name}-12345678901234567.5 FROM (SELECT 5 AS {n}) WINDOW {n} AS ()"));
            // The keyword as a column before the operator.
            statements.push(format!("SELECT {word} {name} -12345678901234567.5 FROM (SELECT 5 AS {q})"));
        }
    }
    statements.extend(
        [
            "SELECT x FROM (SELECT 5 AS x) ORDER BY -12345678901234567.5",
            "SELECT x FROM (SELECT 5 AS x) GROUP BY -12345678901234567.5",
            "SELECT sum(x) OVER (PARTITION BY -12345678901234567.5 ORDER BY -12345678901234567.5) FROM (SELECT 5 AS x)",
            "SELECT x FROM (SELECT 5 AS x UNION ALL SELECT 6) LIMIT 1 OFFSET -12345678901234567.5",
            "SELECT 5 NOT LIKE -12345678901234567.5",
            "SELECT 5 NOT GLOB -12345678901234567.5",
            "SELECT x FROM (SELECT 5 AS x, 7 AS \"by\") ORDER BY by-12345678901234567.5",
            "SELECT NOT like-12345678901234567.5 FROM (SELECT 5 AS \"like\")",
            "SELECT sum(x) OVER (ROWS like-12345678901234567.5 PRECEDING) FROM (SELECT 5 AS x, 1 AS \"like\")",
            "SELECT sum(x) OVER (ORDER BY x RANGE BETWEEN like-12345678901234567.5 PRECEDING AND CURRENT ROW) FROM (SELECT 5 AS x, 1 AS \"like\")",
        ]
        .map(String::from),
    );
    let mut differ = Vec::new();
    for sql in &statements {
        let local = quoted(sql);
        let (written, quoted) = (run(sql), run(&local));
        if written != quoted {
            differ.push(format!("{sql}: {written:?}, as {local}: {quoted:?}"));
        }
    }
    assert!(differ.is_empty(), "{differ:#?}");
    // Before `LIKE`, a keyword that SQLite reads as a column there ends an operand, and so does
    // a postfix operator: the minus after `LIKE` is a sign, and so it is after `NOT` (which an
    // operand stands before). After an operand (`a`), the keywords that an operand follows are
    // the keywords (`OFFSET`, `ROWS`, the operators). Every other keyword is reserved, or one
    // SQLite reads a name after: the minus stays outside. So core knows every keyword of the
    // bundled SQLite, and which of them it takes as a column.
    let keyword_here = ["offset", "like", "glob", "regexp", "match", "rows", "range", "groups"];
    for word in &keywords {
        let column = conn.prepare(&format!("SELECT {word} LIKE 5 FROM (SELECT 5 AS \"{word}\")")).is_ok();
        let postfix = ["isnull", "notnull"].contains(&word.as_str());
        let sql = format!("SELECT a {word} LIKE -12345678901234567.5");
        let sign = (column && !keyword_here.contains(&word.as_str())) || postfix || word == "not";
        assert_eq!(quoted(&sql).contains("'-1"), sign, "{sql}");
        let sql = format!("SELECT {word} LIKE -12345678901234567.5");
        assert_eq!(quoted(&sql).contains("'-1"), column || postfix, "{sql}");
    }
}

/// A run on a SQLite session as the engine makes it, with its end counted (see
/// [`crate::driver::counted`]): its error, if it had one.
async fn run(s: &mut SqliteSession, sql: &str, out: &mut dyn Sink) -> Result<(), DbError> {
    crate::driver::counted(s, crate::driver::Work::Run(sql), out).await.error.map_or(Ok(()), Err)
}

/// The first column of each row, as text.
struct Values(Vec<String>);

impl Sink for Values {
    fn columns(&mut self, _: &[Column]) {}
    fn rows(&mut self, chunk: Chunk) -> Flow {
        for r in 0..chunk.rows() {
            let mut s = String::new();
            kvero_core::value::write_plain(chunk.cell(r, 0), &mut s);
            self.0.push(s);
        }
        Flow::Continue
    }
    fn message(&mut self, _: Message) {}
}

/// Local quotes number literals SQLite would round, so they compare exactly with an exact
/// column; an error further on still points at the text as written. A user's file runs what
/// was written.
#[tokio::test(flavor = "current_thread")]
async fn local_quotes_long_numbers_and_keeps_error_positions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("l.sqlite");
    let mut s = SqliteSession::open_with(path.clone(), OPTIONS).await.unwrap();
    let mut v = Values(Vec::new());
    run(&mut s, "SELECT 12345678901234567890.5; SELECT -0.000000000000000000001234567890123456", &mut v).await.unwrap();
    assert_eq!(v.0, ["12345678901234567890.5", "-0.000000000000000000001234567890123456"]);
    // Integers SQLite holds stay numbers, however long (B66).
    run(&mut s, "CREATE TABLE ids (id INTEGER); INSERT INTO ids VALUES (1234567890123456)", &mut Values(Vec::new())).await.unwrap();
    let mut v = Values(Vec::new());
    let sql = "SELECT count(*) FROM ids WHERE id + 0 = 1234567890123456; SELECT 1234567890123456 < 2000000000000000; \
               SELECT typeof(-9223372036854775808); SELECT typeof(9223372036854775808)";
    run(&mut s, sql, &mut v).await.unwrap();
    assert_eq!(v.0, ["1", "1", "integer", "text"]);
    let sql = "SELECT 1; SELECT 12345678901234567890.5, -12345678901234567890.5 + * 2";
    let e = run(&mut s, sql, &mut Values(Vec::new())).await.unwrap_err();
    assert_eq!(e.position, Some(SqlPosition::Offset(sql.find('*').unwrap())), "{e:?}");
    // Also after a sign apart from its number, which goes into the quotes next to it (B69).
    let sql = "SELECT 1; SELECT - /* sign */ 12345678901234567890.5, -\n 12345678901234567890.5 + * 2";
    let e = run(&mut s, sql, &mut Values(Vec::new())).await.unwrap_err();
    assert_eq!(e.position, Some(SqlPosition::Offset(sql.find("* 2").unwrap())), "{e:?}");
    drop(s);
    let mut s = SqliteSession::open(path, OpenMode::Existing).await.unwrap();
    let mut v = Values(Vec::new());
    run(&mut s, "SELECT 12345678901234567890.5", &mut v).await.unwrap();
    assert_eq!(v.0, ["1.2345678901234567e19"]);
}

/// A long number after a minus that subtracts it from a CASE, a keyword that is a value or a
/// column named like a keyword is still subtracted in Local (B69), where it became a column
/// alias: each statement answers as SQLite answers it as written.
#[tokio::test(flavor = "current_thread")]
async fn local_keeps_a_subtraction_before_a_long_number() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("l.sqlite");
    let statements = [
        "SELECT CASE WHEN 1 THEN 2 END-12345678901234567.5",
        "SELECT (CASE WHEN 1 THEN 2 END -12345678901234567.5) * 2 + 1",
        "SELECT 1 + CASE WHEN 0 THEN 2 ELSE 3 END /* less */ -12345678901234567.5 * 2",
        "SELECT TRUE-12345678901234567.5",
        "SELECT key-12345678901234567.5 FROM (SELECT 5 AS key)",
        "SELECT count(*) FROM (SELECT 1 AS a) WHERE CASE WHEN a THEN 2 END-12345678901234567.5 < 0",
    ];
    let sql = statements.join("; ");
    let mut local = Values(Vec::new());
    run(&mut SqliteSession::open_with(path.clone(), OPTIONS).await.unwrap(), &sql, &mut local).await.unwrap();
    let mut written = Values(Vec::new());
    run(&mut SqliteSession::open(path, OpenMode::Existing).await.unwrap(), &sql, &mut written).await.unwrap();
    assert_eq!(written.0[0], "-1.2345678901234566e16");
    assert_eq!(written.0[5], "1");
    assert_eq!(local.0, written.0);
}

/// A negative long number after `ORDER BY`, `GROUP BY` or `LIKE`, words SQLite also takes as
/// names, is quoted with its sign there (B69), so it compares exactly with an exact column as
/// it does elsewhere, also after a column named like a keyword (`key LIKE`, `by GLOB`). Before,
/// the minus stayed outside the quotes: SQLite negated the number as a double, and neither
/// value of the column matched it.
#[tokio::test(flavor = "current_thread")]
async fn a_negative_long_number_after_by_or_like_compares_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = SqliteSession::open_with(dir.path().join("l.sqlite"), OPTIONS).await.unwrap();
    let setup = format!("CREATE TABLE d (v {LOCAL_EXACT_TYPE}); INSERT INTO d VALUES ('-12345678901234567.5'), ('-12345678901234567.4')");
    run(&mut s, &setup, &mut Values(Vec::new())).await.unwrap();
    let sql = "SELECT v FROM d ORDER BY -12345678901234567.5 = v DESC, v DESC LIMIT 1; \
               SELECT max(n) FROM (SELECT count(*) AS n FROM d GROUP BY -12345678901234567.5 = v); \
               SELECT count(*) FROM d WHERE v LIKE -12345678901234567.5; \
               SELECT count(*) FROM d WHERE v GLOB -12345678901234567.5; \
               SELECT count(*) FROM (SELECT v AS key, v AS \"by\" FROM d) WHERE key LIKE -12345678901234567.5 AND by GLOB -12345678901234567.5; \
               SELECT count(*) FROM d WHERE v = - 12345678901234567.5; \
               SELECT count(*) FROM d WHERE v = -/* sign */ 12345678901234567.5 OR v IN (-\n\t12345678901234567.5)";
    let mut v = Values(Vec::new());
    run(&mut s, sql, &mut v).await.unwrap();
    // The last two: a sign apart from its number is quoted with it too.
    assert_eq!(v.0, ["-12345678901234567.5", "1", "1", "1", "1", "1", "1"]);
}

/// A Local tab's session has the scratch file as the writer has it: in write-ahead-log mode,
/// unsynced, its page cache capped, with the collations of its columns and Local's number
/// quoting, also in a check (a SQLite check prepares the statement).
#[tokio::test(flavor = "current_thread")]
async fn a_local_session_opens_the_file_as_local_has_it() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let mut s = crate::session::open_local(local.path().to_path_buf()).await.unwrap();
    let mut v = Values(Vec::new());
    let sql = "PRAGMA journal_mode; PRAGMA busy_timeout; PRAGMA synchronous; PRAGMA cache_size; PRAGMA journal_size_limit; \
               SELECT '10.50' = '10.5' COLLATE decimal";
    assert_eq!(s.run(sql, &mut v).await.error, None);
    assert_eq!(v.0, ["wal", "10000", "0", "-8192", "16777216", "1"]);
    let sql = "SELECT 12345678901234567890.5 + * 2";
    let e = s.check(sql).await.unwrap_err();
    assert_eq!(e.position, Some(SqlPosition::Offset(sql.find('*').unwrap())), "{e:?}");
}

/// A cancel that lands while Local reads a statement's notices stops the statement. The
/// notices of a `UNION` of 30 joins of columns of different rules take long enough in a debug
/// build for a cancel after 100 ms to land there; the statement then counts for seconds and
/// returns no row before its end, so only SQLite's interrupt can stop it (B86).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_local_reads_the_notices_stops_the_statement() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let mut s = crate::session::open_local(local.path().to_path_buf()).await.unwrap();
    let mut v = Values(Vec::new());
    assert_eq!(s.run("CREATE TABLE o (id INTEGER, code TEXT COLLATE ci); CREATE TABLE c (id INTEGER, code TEXT)", &mut v).await.error, None);
    let arms: Vec<String> = (0..30).map(|k| format!("SELECT o.code FROM o JOIN c ON o.code = c.code WHERE o.id = {k}")).collect();
    let sql = format!(
        "WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM r WHERE x < 5000000) SELECT count(*) FROM r WHERE x NOT IN ({})",
        arms.join(" UNION ")
    );
    let cancel = s.cancel_handle();
    let canceller = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        cancel.cancel();
    });
    let started = std::time::Instant::now();
    let summary = s.run(&sql, &mut v).await;
    canceller.join().unwrap();
    assert_eq!(summary.error, None);
    assert!(summary.cancelled, "the statement ran to its end after {:?}: {:?}", started.elapsed(), v.0);
    assert!(v.0.is_empty(), "{:?}", v.0);
}

/// A connection to Local as a Local session has it, with its collation.
fn reader(path: &Path) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).unwrap();
    register(&conn).unwrap();
    conn
}

fn texts(values: &[&str]) -> Chunk {
    let mut b = ChunkBuilder::new(1);
    for v in values {
        b.push_text(v);
        b.end_row();
    }
    b.take().unwrap()
}

/// What a pin's `finish` returns: its rows, its exact columns and every column with the type
/// its source named.
fn pinned(rows: u64, exact: &[&str], columns: &[(&str, &str)]) -> Pinned {
    Pinned {
        rows,
        exact_columns: exact.iter().map(|c| c.to_string()).collect(),
        columns: columns.iter().map(|(n, t)| PinColumn { name: n.to_string(), type_name: t.to_string() }).collect(),
    }
}

async fn write(sink: &mut PinSink, chunk: Chunk) {
    match sink.rows(chunk) {
        Flow::Pause(r) => assert_eq!(r.await, kvero_core::driver::Resumed::Continue),
        other => panic!("expected a pause for the writer, got {other:?}"),
    }
}

/// What the writer got wrong before: `bit(64)` values beyond `i64::MAX` became one rounded
/// REAL (and then numbers and text in one column), a name SQLite refuses unquoted (`nothing`)
/// failed the pin, and two pins whose names differ only in case wrote into one staging table.
#[tokio::test(flavor = "current_thread")]
async fn big_bits_keyword_names_and_names_that_differ_in_case() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = reader(local.path());

    // MySQL's driver sends bit(64) values up to i64::MAX as numbers and the rest as text.
    let mut sink = local.pin_sink("bits", false).unwrap();
    sink.columns(&[Column::new("id", "bit(64)", ColumnKind::Integer)]);
    let mut b = ChunkBuilder::new(1);
    b.push_i64(i64::MAX);
    b.end_row();
    for v in ["9223372036854775808", "9223372036854775809"] {
        b.push_text(v);
        b.end_row();
    }
    write(&mut sink, b.take().unwrap()).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap(), pinned(3, &["id"], &[("id", "bit(64)")]));
    let mut sink = local.pin_sink("keys", false).unwrap();
    sink.columns(&[Column::new("k", "bigint unsigned", ColumnKind::Integer)]);
    write(&mut sink, texts(&["9223372036854775809"])).await;
    sink.finish(Summary::default()).await.unwrap();
    let (n, kinds): (i64, String) = conn
        .query_row("SELECT count(DISTINCT id), group_concat(typeof(id)) FROM (SELECT id FROM bits ORDER BY rowid)", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!((n, kinds.as_str()), (3, "text,text,text"));
    let sorted: String = conn.query_row("SELECT group_concat(id) FROM (SELECT id FROM bits ORDER BY id DESC)", [], |r| r.get(0)).unwrap();
    assert_eq!(sorted, "9223372036854775809,9223372036854775808,9223372036854775807");
    let joined: String = conn.query_row("SELECT b.id FROM bits b JOIN keys k ON k.k = b.id", [], |r| r.get(0)).unwrap();
    assert_eq!(joined, "9223372036854775809");

    // A keyword SQLite refuses as a name, as the table and as a column.
    let mut sink = local.pin_sink("nothing", false).unwrap();
    sink.columns(&[Column::new("nothing", "text", ColumnKind::Text)]);
    write(&mut sink, texts(&["x"])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().rows, 1);
    let x: String = conn.query_row("SELECT \"nothing\" FROM \"nothing\"", [], |r| r.get(0)).unwrap();
    assert_eq!(x, "x");

    // Two pins whose names differ only in case, their rows interleaved: each writes its own
    // staging table, and the one that finishes last is the table.
    let col = [Column::new("v", "text", ColumnKind::Text)];
    let mut upper = local.pin_sink("Orders", false).unwrap();
    upper.columns(&col);
    write(&mut upper, texts(&["A-before"])).await;
    let mut lower = local.pin_sink("orders", false).unwrap();
    lower.columns(&col);
    write(&mut lower, texts(&["B"])).await;
    write(&mut upper, texts(&["A-after"])).await;
    assert_eq!(upper.finish(Summary::default()).await.unwrap().rows, 2);
    let rows = |conn: &rusqlite::Connection| -> Vec<String> {
        conn.prepare("SELECT v FROM orders ORDER BY rowid").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(rows(&conn), ["A-before", "A-after"]);
    assert_eq!(lower.finish(Summary::default()).await.unwrap().rows, 1);
    assert_eq!(rows(&conn), ["B"]);
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(tables, ["bits", "keys", "nothing", "orders"]);
}

/// Numbers keep comparing as numbers: a SQLite expression without a declared type stays
/// integers rather than text, and a decimal too small for a double stays exact rather than
/// zero (its column exact text).
#[tokio::test(flavor = "current_thread")]
async fn untyped_numbers_and_tiny_decimals_keep_their_value() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = reader(local.path());

    // `SELECT 2 AS v UNION ALL SELECT 10` on SQLite: no declared type, integer cells.
    let mut sink = local.pin_sink("numbers", false).unwrap();
    sink.columns(&[Column::new("v", "", ColumnKind::Other)]);
    let mut b = ChunkBuilder::new(1);
    for v in [2, 10] {
        b.push_i64(v);
        b.end_row();
    }
    write(&mut sink, b.take().unwrap()).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().rows, 2);
    let (kinds, above, sorted): (String, i64, String) = conn
        .query_row(
            "SELECT (SELECT group_concat(typeof(v)) FROM numbers), (SELECT count(*) FROM numbers WHERE v > 2), \
             (SELECT group_concat(v) FROM (SELECT v FROM numbers ORDER BY v))",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((kinds.as_str(), above, sorted.as_str()), ("integer,integer", 1, "2,10"));

    let tiny = format!("0.{}1", "0".repeat(399));
    let mut sink = local.pin_sink("tiny", false).unwrap();
    sink.columns(&[Column::new("d", "numeric", ColumnKind::Decimal)]);
    write(&mut sink, texts(&[&tiny, "0.5"])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().rows, 2);
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT CAST(d AS TEXT), typeof(d) FROM tiny ORDER BY rowid")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows, [(tiny, "text".to_string()), ("0.5".to_string(), "text".to_string())]);
}

/// A decimal column with a value no number holds is exact text whole, and answers as the
/// server would: comparisons with numbers, order, equality, `IN`, `max`, `DISTINCT`, and a
/// join with a column whose decimals all fit and so stay numbers. Before, its wide values
/// were text among numbers: sorted after every number, never less than zero.
#[tokio::test(flavor = "current_thread")]
async fn decimals_too_wide_for_numbers_make_their_column_exact_text() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = reader(local.path());

    let cols = [
        Column::new("id", "int4", ColumnKind::Integer),
        Column::new("total", "numeric", ColumnKind::Decimal),
        Column::new("price", "numeric(10,2)", ColumnKind::Decimal),
    ];
    let mut sink = local.pin_sink("orders", false).unwrap();
    sink.columns(&cols);
    let mut b = ChunkBuilder::new(3);
    let rows: [(i64, Option<&str>, &str); 8] = [
        (1, Some("10.50"), "10.50"),
        (2, Some("-12345678901234567.5"), "2.00"),
        (3, Some("12345678901234567.5"), "3.25"),
        (4, Some("9"), "4.00"),
        (5, None, "5.00"),
        (6, Some("NaN"), "6.00"),
        (7, Some("-Infinity"), "7.00"),
        (8, Some("+010.500"), "8.00"),
    ];
    for (id, total, price) in rows {
        b.push_i64(id);
        match total {
            Some(t) => b.push_text(t),
            None => b.push_null(),
        }
        b.push_text(price);
        b.end_row();
    }
    write(&mut sink, b.take().unwrap()).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap(), pinned(8, &["total"], &[("id", "int4"), ("total", "numeric"), ("price", "numeric(10,2)")]));

    let one = |sql: &str| -> String { conn.query_row(sql, [], |r| r.get::<_, Option<String>>(0)).unwrap().unwrap_or_default() };
    assert_eq!(one("SELECT group_concat(name || ':' || type, ' ') FROM pragma_table_info('orders')"), "id:INTEGER total:DECIMAL TEXT price:NUMERIC");
    assert_eq!(one("SELECT group_concat(DISTINCT typeof(total)) FROM orders WHERE total IS NOT NULL"), "text");
    assert_eq!(one("SELECT group_concat(DISTINCT typeof(price)) FROM orders"), "real,integer");
    // Exact, in their plain form.
    assert_eq!(
        one("SELECT group_concat(total, ' ') FROM (SELECT total FROM orders ORDER BY id)"),
        "10.5 -12345678901234567.5 12345678901234567.5 9 NaN -Infinity 10.5"
    );
    // PostgreSQL's order: -Infinity, the numbers, NaN.
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total IS NOT NULL ORDER BY total, id)"), "7,2,4,1,8,3,6");
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total < 0 ORDER BY id)"), "2,7");
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total > 9.5 ORDER BY id)"), "1,3,6,8");
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total = 10.5 ORDER BY id)"), "1,8");
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total IN (9, 10.50) ORDER BY id)"), "1,4,8");
    assert_eq!(one("SELECT group_concat(id) FROM (SELECT id FROM orders WHERE total BETWEEN -1 AND 1e20 ORDER BY id)"), "1,3,4,8");
    assert_eq!(one("SELECT max(total) || ' ' || min(total) FROM orders WHERE total NOT IN ('NaN', '-Infinity')"), "12345678901234567.5 -12345678901234567.5");
    assert_eq!(one("SELECT CAST(count(DISTINCT total) AS TEXT) FROM orders"), "6");
    // Joined with numbers, either way round.
    assert_eq!(one("SELECT group_concat(a.id || '=' || b.id) FROM orders a JOIN orders b ON a.total = b.price"), "1=1,8=1");
    assert_eq!(one("SELECT group_concat(b.id || '=' || a.id) FROM orders a JOIN orders b ON b.price = a.total"), "1=1,1=8");

    // A literal SQLite writes with an exponent (`1.0e-05`, `1.0e+20`) for the comparison
    // still equals the value (B67).
    let mut sink = local.pin_sink("amounts", false).unwrap();
    sink.columns(&[Column::new("v", "numeric", ColumnKind::Decimal)]);
    write(&mut sink, texts(&["0.00001", "12345678901234567.5", "100000000000000000000"])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().exact_columns, ["v"]);
    assert_eq!(one("SELECT CAST(0.00001 AS TEXT) || ' ' || CAST(100000000000000000000.0 AS TEXT)"), "1.0e-05 1.0e+20");
    assert_eq!(one("SELECT group_concat(rowid) FROM amounts WHERE v = 0.00001 OR v = 100000000000000000000.0"), "1,3");
    assert_eq!(one("SELECT group_concat(rowid) FROM amounts WHERE v > 0.000001 AND v < 1e21"), "1,2,3");

    // Pinned again from Local, it stays what it is.
    let mut sink = local.pin_sink("again", false).unwrap();
    sink.columns(&[Column::new("total", "DECIMAL TEXT", ColumnKind::from_type_name(Engine::Sqlite, "DECIMAL TEXT"))]);
    write(&mut sink, texts(&["12345678901234567.5", "1"])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().exact_columns, ["total"]);
    // A column whose values all fit stays numbers, and tells of nothing.
    let mut sink = local.pin_sink("small", false).unwrap();
    sink.columns(&[Column::new("d", "numeric", ColumnKind::Decimal)]);
    write(&mut sink, texts(&["0.10", "123456789012345", "-7"])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap(), pinned(3, &[], &[("d", "numeric")]));
    assert_eq!(one("SELECT group_concat(typeof(d)) FROM small"), "real,integer,integer");

    // The value that does not fit comes later: the rows written before it are rewritten.
    let mut sink = local.pin_sink("late", false).unwrap();
    sink.columns(&[Column::new("d", "numeric", ColumnKind::Decimal), Column::new("t", "text", ColumnKind::Text)]);
    let chunk = |rows: &[(&str, &str)]| {
        let mut b = ChunkBuilder::new(2);
        for (d, t) in rows {
            b.push_text(d);
            b.push_text(t);
            b.end_row();
        }
        b.take().unwrap()
    };
    write(&mut sink, chunk(&[("1.50", "a"), ("0.000000000000000000001", "b")])).await;
    // In the middle of a chunk: the row before it in that chunk is rewritten too.
    write(&mut sink, chunk(&[("-3", "c"), ("99999999999999999999.5", "d")])).await;
    write(&mut sink, chunk(&[("2", "e")])).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap(), pinned(5, &["d"], &[("d", "numeric"), ("t", "text")]));
    assert_eq!(
        one("SELECT group_concat(typeof(d) || ':' || d || ':' || t, ' ') FROM (SELECT * FROM late ORDER BY rowid)"),
        "text:1.5:a text:0.000000000000000000001:b text:-3:c text:99999999999999999999.5:d text:2:e"
    );
    assert_eq!(one("SELECT group_concat(t, '') FROM (SELECT t FROM late ORDER BY d)"), "cbaed");
    assert_eq!(one("SELECT CAST(count(*) AS TEXT) FROM sqlite_master WHERE name LIKE '_kvero%'"), "0");
}

/// Dates, times, intervals and text whose server ignores case keep the text the server sent
/// and compare as what they mean: their declared types say so and read back as their kinds.
#[tokio::test(flavor = "current_thread")]
async fn times_intervals_and_text_compare_as_on_their_server() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = reader(local.path());
    let ci_pad = TextRules { case: true, trailing_spaces: true, ..TextRules::EXACT };
    let cols = [
        Column::new("id", "int4", ColumnKind::Integer),
        Column::new("at", "datetimeoffset(0)", ColumnKind::TimestampTz),
        Column::new("day", "date", ColumnKind::Date),
        Column::new("span", "interval", ColumnKind::Interval),
        Column::new("name", "nvarchar(10)", ColumnKind::Text).with_text(ci_pad),
        Column::new("code", "text", ColumnKind::Text),
    ];
    let mut sink = local.pin_sink("events", false).unwrap();
    sink.columns(&cols);
    let mut b = ChunkBuilder::new(cols.len());
    for (id, at, day, span, name, code) in [
        (1, "2024-02-29 12:00:00 +02:00", "2024-02-29", "1 mon", "Alice", "a"),
        (2, "2024-02-29 11:00:00 +00:00", "2024-03-01", "2 days", "alice ", "A"),
        (3, "2024-02-29 10:00:00 +00:00", "2023-12-31", "30 days", "Bob", "b"),
    ] {
        b.push_i64(id);
        for t in [at, day, span, name, code] {
            b.push_text(t);
        }
        b.end_row();
    }
    write(&mut sink, b.take().unwrap()).await;
    assert_eq!(sink.finish(Summary::default()).await.unwrap().rows, 3);

    let one = |sql: &str| -> String { conn.query_row(sql, [], |r| r.get::<_, Option<String>>(0)).unwrap().unwrap_or_default() };
    assert_eq!(
        one("SELECT group_concat(name || ':' || type, ' ') FROM pragma_table_info('events')"),
        "id:INTEGER at:TIMESTAMPTZ TEXT day:DATE TEXT span:DURATION TEXT name:TEXT code:TEXT"
    );
    let kinds: Vec<ColumnKind> = ["TIMESTAMPTZ TEXT", "DATE TEXT", "DURATION TEXT"].iter().map(|t| ColumnKind::from_type_name(Engine::Sqlite, t)).collect();
    assert_eq!(kinds, [ColumnKind::TimestampTz, ColumnKind::Date, ColumnKind::Interval]);
    // The values stay as sent.
    assert_eq!(one("SELECT at FROM events WHERE id = 1"), "2024-02-29 12:00:00 +02:00");
    let ids = |sql: &str| one(&format!("SELECT group_concat(id) FROM ({sql})"));
    assert_eq!(ids("SELECT id FROM events ORDER BY at, id"), "1,3,2");
    assert_eq!(ids("SELECT id FROM events WHERE at = '2024-02-29 10:00:00Z' ORDER BY id"), "1,3");
    assert_eq!(ids("SELECT id FROM events WHERE day > '2024-02-29 08:00' ORDER BY id"), "2");
    assert_eq!(ids("SELECT id FROM events WHERE span = '30 days' ORDER BY id"), "1,3");
    assert_eq!(ids("SELECT id FROM events ORDER BY span DESC, id"), "1,3,2");
    // Without case and trailing spaces where the server said so, exactly where it did not.
    assert_eq!(ids("SELECT id FROM events WHERE name = 'ALICE' ORDER BY id"), "1,2");
    assert_eq!(ids("SELECT id FROM events WHERE code = 'a' ORDER BY id"), "1");
    assert_eq!(one("SELECT CAST(count(DISTINCT name) AS TEXT) FROM events"), "2");
}

/// A pin whose table cannot be put in place (a view has its name, and `DROP TABLE` refuses
/// it) fails and leaves nothing behind: the view stays, and its staging table goes.
#[tokio::test(flavor = "current_thread")]
async fn a_pin_that_cannot_take_its_name_leaves_no_staging_table() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = reader(local.path());
    conn.execute_batch("CREATE VIEW v AS SELECT 1 AS one").unwrap();
    let mut sink = local.pin_sink("v", false).unwrap();
    sink.columns(&[Column::new("t", "text", ColumnKind::Text)]);
    write(&mut sink, texts(&["x"])).await;
    let e = sink.finish(Summary::default()).await.unwrap_err();
    assert!(e.message.contains("view"), "{e:?}");
    let left: Vec<(String, String)> = conn
        .prepare("SELECT type, name FROM sqlite_master ORDER BY name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(left, [("view".to_string(), "v".to_string())]);
}

#[test]
fn duplicate_and_empty_names_are_made_unique() {
    let cols = [
        Column::new("id", "int4", ColumnKind::Integer),
        Column::new("ID", "int4", ColumnKind::Integer),
        Column::new("", "text", ColumnKind::Text),
        Column::new("id_2", "text", ColumnKind::Text),
    ];
    assert_eq!(unique_names(&cols), ["id", "ID_2", "column3", "id_2_2"]);
}

fn chunk(rows: &[(i64, &str, &str)]) -> Chunk {
    let mut b = ChunkBuilder::new(3);
    for (a, t, d) in rows {
        b.push_i64(*a);
        b.push_text(t);
        b.push_text(d);
        b.end_row();
    }
    b.take().unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn pins_map_types_replace_tables_and_clean_up() {
    let dir = tempfile::tempdir().unwrap();
    let stale = dir.path().join("local-999999999-0.sqlite");
    std::fs::write(&stale, b"old").unwrap();
    // Its log, and one whose scratch file went before a crash.
    let stale_logs = [dir.path().join("local-999999999-0.sqlite-wal"), dir.path().join("local-999999999-1.sqlite-shm")];
    for log in &stale_logs {
        std::fs::write(log, b"old").unwrap();
    }
    let local = Local::create(dir.path()).unwrap();
    assert!(!stale.exists(), "a stale scratch file from a dead process is removed");
    assert!(stale_logs.iter().all(|l| !l.exists()), "and so are its logs");
    let path = local.path().to_path_buf();
    if let Some(m) = kvero_platform::paths::mode(&path) {
        assert_eq!(m, 0o600);
        assert_eq!(kvero_platform::paths::mode(dir.path()), Some(0o700));
    }

    let cols =
        [Column::new("id", "int4", ColumnKind::Integer), Column::new("key", "uuid", ColumnKind::Uuid), Column::new("amount", "numeric", ColumnKind::Decimal)];
    let mut sink = local.pin_sink("orders", true).unwrap();
    sink.columns(&cols);
    match sink.rows(chunk(&[(1, "6F9619FF-8B86-D011-B42D-00C04FC964FF", "12.50"), (2, "ab  ", "1234567890.123456")])) {
        Flow::Pause(r) => assert_eq!(r.await, kvero_core::driver::Resumed::Continue),
        other => panic!("expected a pause for the writer, got {other:?}"),
    }
    assert_eq!(sink.finish(Summary::default()).await.unwrap().rows, 2);
    // The log files hold the pinned rows too.
    for ext in ["-wal", "-shm"] {
        let mut p = path.clone().into_os_string();
        p.push(ext);
        let p = std::path::PathBuf::from(p);
        assert!(p.exists(), "{ext}");
        if let Some(m) = kvero_platform::paths::mode(&p) {
            assert_eq!(m, 0o600, "{ext}");
        }
    }

    let conn = reader(&path);
    let decl: Vec<(String, String)> = conn
        .prepare("SELECT name, type FROM pragma_table_info('orders')")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(decl, [("id".into(), "INTEGER".into()), ("key".into(), "TEXT".into()), ("amount".into(), "DECIMAL TEXT".into())]);
    let rows: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, key, typeof(amount) || ':' || amount FROM orders ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(rows[0], (1, "6f9619ff-8b86-d011-b42d-00c04fc964ff".into(), "text:12.5".into()));
    assert_eq!(rows[1], (2, "ab".into(), "text:1234567890.123456".into()));

    // A cancelled refresh keeps the old table.
    let mut sink = local.pin_sink("orders", false).unwrap();
    sink.columns(&cols);
    assert!(sink.finish(Summary { cancelled: true, ..Summary::default() }).await.is_err());
    let n: i64 = conn.query_row("SELECT count(*) FROM orders", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2);
    let tmp: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE name LIKE '_kvero%'", [], |r| r.get(0)).unwrap();
    assert_eq!(tmp, 0);

    // Two pins at once, their chunks interleaved, each end up in their own table.
    let two = [Column::new("id", "int4", ColumnKind::Integer), Column::new("t", "text", ColumnKind::Text), Column::new("d", "text", ColumnKind::Text)];
    let mut a = local.pin_sink("a", false).unwrap();
    let mut b = local.pin_sink("b", false).unwrap();
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let s = seen.clone();
    a.on_progress(move |n| s.set(n));
    a.columns(&two);
    b.columns(&two);
    for (first, row) in [(true, (1, "a1", "")), (false, (2, "b1", "")), (true, (3, "a2", ""))] {
        let sink = if first { &mut a } else { &mut b };
        match sink.rows(chunk(&[row])) {
            Flow::Pause(r) => assert_eq!(r.await, kvero_core::driver::Resumed::Continue),
            other => panic!("expected a pause for the writer, got {other:?}"),
        }
    }
    assert_eq!(seen.get(), 2);
    assert_eq!(b.finish(Summary::default()).await.unwrap().rows, 1);
    assert_eq!(a.finish(Summary::default()).await.unwrap().rows, 2);
    let names = |t: &str| -> Vec<String> {
        conn.prepare(&format!("SELECT t FROM {t} ORDER BY id")).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(names("a"), ["a1", "a2"]);
    assert_eq!(names("b"), ["b1"]);

    assert!(local.pin_sink("sqlite_x", false).is_err());
    local.drop_tables(vec!["orders".into()]).await.unwrap();
    drop(conn);
    drop(local);
    assert!(!path.exists(), "the scratch file is removed with the engine");
    let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "its log files too: {left:?}");
}

/// A watch's two tables: named by the first number that is free, also of a table of the user's
/// and of a pin that has no table yet; a statement written once, and its query once it is known,
/// for what was seen before as well; and the two queries that read them.
#[tokio::test]
async fn a_watch_keeps_what_it_saw() {
    use kvero_core::query_store::watch::{in_total_text, over_time_text};
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let conn = open_connection(local.path(), &OPTIONS).unwrap();
    conn.execute_batch("CREATE TABLE Watch_Shop_1 (x); CREATE TABLE watch_shop_2_texts (x); CREATE INDEX Watch_Shop_3_statement ON Watch_Shop_1 (x)").unwrap();
    let table = local.begin_watch("shop", vec!["watch_shop_4".into()]).await.unwrap();
    assert_eq!(table, "watch_shop_5");
    assert_eq!(local.begin_watch("my shop", vec![]).await.unwrap(), "watch_my_shop_1");

    let seen = |login: &str| Seen {
        login: login.into(),
        original_login: None,
        computer: Some("PC-7".into()),
        program: Some("it's.exe".into()),
        address: None,
        context: None,
        session: 61,
        request_ms: 1500,
        wait: Some("LCK_M_X".into()),
        blocked_by: Some("batch".into()),
        key: None,
        statement: "SELECT 1".into(),
    };
    let look = |time: &str, seconds: f64, seen: Vec<(Seen, i64, Option<i64>)>| Look { time_utc: time.into(), seconds, seen, ..Look::default() };
    let first = Look {
        statements: vec![(1, "SELECT 1".into()), (2, "SELECT 2".into())],
        ..look("2026-12-18 09:30:59", 1.0, vec![(seen("web"), 1, None), (seen("jobs"), 2, None)])
    };
    let wait = Duration::from_millis(50);
    assert!(local.keep_watched(&table, vec![first], wait).await.unwrap().is_empty());

    // While another session writes into Local, what was seen comes back, and is written with
    // what is seen next once that session is done, in its order.
    conn.execute_batch("BEGIN IMMEDIATE; CREATE TABLE held (x)").unwrap();
    let later = vec![Look { queries: vec![(1, 42)], ..Look::default() }, look("2026-12-18 09:31:00", 2.0, vec![(seen("web"), 1, Some(42))])];
    let left = local.keep_watched(&table, later, wait).await.unwrap();
    assert_eq!((left.len(), left[0].queries.len(), left[1].seen.len()), (2, 1, 1));
    conn.execute_batch("COMMIT").unwrap();
    assert!(local.keep_watched(&table, left, wait).await.unwrap().is_empty());

    let rows = |sql: &str| -> Vec<String> {
        let mut st = conn.prepare(sql).unwrap();
        let n = st.column_count();
        let row = |r: &rusqlite::Row<'_>| (0..n).map(|i| r.get::<_, Value>(i).map(|v| format!("{v:?}"))).collect::<Result<Vec<_>, _>>();
        st.query_map([], row).unwrap().map(|r| r.unwrap().join(" ")).collect()
    };
    let time = rows(&over_time_text(&table));
    assert_eq!(time.len(), 3, "{time:?}");
    assert!(time.contains(&r#"Text("2026-12-18 09:31:00") Text("web") Real(2.0)"#.to_string()), "{time:?}");
    let total = rows(&in_total_text(&table));
    assert_eq!(total.len(), 2, "one line for both looks at the same query: {total:?}");
    assert!(total[0].starts_with(r#"Text("web") Text("it's.exe") Null Integer(42) Real(3.0) Real(75.0) Integer(2)"#), "{}", total[0]);
    assert_eq!(
        rows("SELECT statement, query_id, text FROM watch_shop_5_texts"),
        [r#"Integer(1) Integer(42) Text("SELECT 1")"#, r#"Integer(2) Null Text("SELECT 2")"#]
    );

    // Nothing of a look that does not fit is kept: the statement is there already.
    let twice = Look { statements: vec![(1, "again".into())], ..look("2026-12-18 09:31:01", 1.0, vec![(seen("web"), 1, None)]) };
    assert!(local.keep_watched(&table, vec![twice], wait).await.is_err());
    assert_eq!(rows("SELECT COUNT(*) FROM watch_shop_5"), ["Integer(3)"]);
    local.drop_tables(vec![table.clone(), format!("{table}_texts")]).await.unwrap();
    assert_eq!(rows("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'watch_shop_5%'"), ["Integer(0)"], "its index too");
}

/// A watch that cannot make its tables, as another session writes into Local, leaves the writer
/// as it was: no transaction is open that its next pin would fail in, or its next drop be undone
/// with. A watch's short wait for such a session is not the writer's from then on.
#[test]
fn a_watch_that_does_not_start_leaves_no_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local.db");
    let open = || open_connection(&path, &OPTIONS).unwrap();
    let other = open();
    let mut writer = Writer { conn: open(), current: HashMap::new() };
    let wait = Duration::from_millis(20);
    writer.conn.busy_timeout(wait).unwrap();
    other.execute_batch("BEGIN IMMEDIATE; CREATE TABLE held (x)").unwrap();
    assert!(is_busy(&writer.begin_watch("shop", &[]).unwrap_err()));
    assert!(writer.conn.is_autocommit());
    other.execute_batch("COMMIT").unwrap();

    let table = writer.begin_watch("shop", &[]).unwrap();
    assert!(writer.conn.is_autocommit());
    writer.keep_watched(&table, &[Look::default()], Duration::ZERO).unwrap();
    let usual: i64 = writer.conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0)).unwrap();
    assert_eq!(usual, 20);
}

/// Local is told by its id alone, exactly as written: the connection the list shows for it is
/// Local, and a profile whose id only looks like Local's is not.
#[test]
fn local_is_told_by_its_id() {
    assert!(is_local(LOCAL_CONNECTION_ID));
    assert!(is_local(&local_connection().id));
    for id in ["Local", "LOCAL", " local", "local ", "", "k3f9q2"] {
        assert!(!is_local(id), "{id:?}");
    }
}

/// Columns whose order their type defines (an enum, an address, an array) are pinned with a
/// collation whose name holds that order, and a connection that knows nothing of the pin
/// registers it when SQLite first meets it: the order, equality and comparisons with literals
/// follow the server's. The order the schema session gives on the pin's request
/// ([`PinSink::ask_schema`]) is the one an enum column takes, also when it comes after the
/// columns.
#[tokio::test(flavor = "current_thread")]
async fn enums_addresses_and_arrays_compare_by_what_they_hold() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let mood = Order::enumeration(["sad", "ok", "happy"].map(String::from).to_vec(), TextRules::EXACT);
    let mut sink = local.pin_sink("t", false).unwrap();
    let answer = mood.clone();
    sink.ask_schema(move |columns| {
        assert_eq!(columns.len(), 3);
        let (tx, rx) = std::sync::mpsc::channel();
        // The schema session answers on its own time, after the table was asked for.
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let ordered = FromSchema { order: Some(answer), ..FromSchema::default() };
            tx.send(vec![ordered, FromSchema::default(), FromSchema::default()]).unwrap();
        });
        Some(rx)
    });
    sink.columns(&[
        Column::new("m", "mood", ColumnKind::Text),
        Column::new("a", "inet", ColumnKind::Other).with_order(Some(Order::Network)),
        Column::new("l", "_int4", ColumnKind::Other).with_order(Some(Order::array(Order::Collate(Collate::Decimal)))),
    ]);
    let mut b = ChunkBuilder::new(3);
    for (m, a, l) in [("happy", "10.0.0.1", "{10}"), ("sad", "::1", "{9}"), ("ok", "9.0.0.1", "{1,NULL}"), ("sad", "10.0.0.0/8", "{1,2,3}")] {
        b.push_text(m);
        b.push_text(a);
        b.push_text(l);
        b.end_row();
    }
    write(&mut sink, b.take().unwrap()).await;
    sink.finish(Summary::default()).await.unwrap();

    let conn = reader(local.path());
    let declared: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name = 't'", [], |r| r.get(0)).unwrap();
    assert!(declared.contains(&format!("m ENUM TEXT COLLATE {}", mood.name())), "{declared}");
    assert!(declared.contains("INET TEXT COLLATE inet") && declared.contains("ARRAY TEXT COLLATE array_decimal"), "{declared}");
    let all = |sql: &str| -> String { conn.query_row(&format!("SELECT group_concat(x, ' ') FROM ({sql})"), [], |r| r.get(0)).unwrap() };
    assert_eq!(all("SELECT m AS x FROM t ORDER BY m, rowid"), "sad sad ok happy");
    assert_eq!(all("SELECT a AS x FROM t ORDER BY a"), "9.0.0.1 10.0.0.0/8 10.0.0.1 ::1");
    assert_eq!(all("SELECT l AS x FROM t ORDER BY l"), "{1,2,3} {1,NULL} {9} {10}");
    assert_eq!(all("SELECT m AS x FROM t WHERE m > 'sad' ORDER BY rowid"), "happy ok");
    assert_eq!(all("SELECT l AS x FROM t WHERE l < '{9.0}' ORDER BY rowid"), "{1,NULL} {1,2,3}");
    let n: i64 = conn.query_row("SELECT count(DISTINCT m) FROM t", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 3);
    // A name that is no such collation stays unknown.
    let e = conn.prepare("SELECT m FROM t ORDER BY m COLLATE enum_q_61").unwrap_err();
    assert!(e.to_string().contains("no such collation"), "{e}");
}

/// SQL Server's keys and PostgreSQL's boxes, ranges and `jsonb` compare as on their servers: a
/// `uniqueidentifier` by SQL Server's byte order, a box by its area, a range by its bounds,
/// `jsonb` by its own order. A pinned `uniqueidentifier` is lower-cased, so it equals a
/// PostgreSQL `uuid` whichever side of `=` each stands on.
#[tokio::test(flavor = "current_thread")]
async fn keys_boxes_ranges_and_jsonb_compare_by_what_they_hold() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let mut sink = local.pin_sink("k", false).unwrap();
    let columns = [
        Column::new("g", "uniqueidentifier", ColumnKind::Uuid).with_order(Some(Order::Guid)),
        Column::new("x", "box", ColumnKind::Other).with_order(Some(Order::Box)),
        Column::new("r", "int4range", ColumnKind::Other).with_order(Some(Order::range(Order::Collate(Collate::Decimal)))),
        Column::new("j", "jsonb", ColumnKind::Json).with_order(Some(Order::Jsonb)),
    ];
    sink.columns(&columns);
    let mut c = ChunkBuilder::new(columns.len());
    for (g, x, r, j) in [
        ("00000000-0000-0000-0000-00000000000A", "(2,2),(0,0)", "[1,5)", "{\"a\": 1}"),
        ("01000000-0000-0000-0000-000000000000", "(1,1),(0,0)", "empty", "[]"),
        ("00000000-0000-0000-0001-000000000000", "(4,1),(0,0)", "(,5)", "5"),
    ] {
        for t in [g, x, r, j] {
            c.push_text(t);
        }
        c.end_row();
    }
    write(&mut sink, c.take().unwrap()).await;
    sink.finish(Summary::default()).await.unwrap();
    // PostgreSQL's uuids, as its driver sends them: lower case.
    let mut sink = local.pin_sink("u", false).unwrap();
    sink.columns(&[Column::new("id", "uuid", ColumnKind::Uuid)]);
    write(&mut sink, texts(&["00000000-0000-0000-0000-00000000000a", "01000000-0000-0000-0000-000000000000"])).await;
    sink.finish(Summary::default()).await.unwrap();

    let conn = reader(local.path());
    let all = |sql: &str| -> String { conn.query_row(&format!("SELECT group_concat(x, ' ') FROM ({sql})"), [], |r| r.get(0)).unwrap() };
    assert_eq!(all("SELECT name || ':' || type AS x FROM pragma_table_info('k')"), "g:GUID TEXT x:BOX TEXT r:RANGE TEXT j:JSONB TEXT");
    assert_eq!(all("SELECT rowid AS x FROM k ORDER BY g"), "2 3 1");
    assert_eq!(all("SELECT rowid AS x FROM k WHERE g = '00000000-0000-0000-0000-00000000000A' ORDER BY rowid"), "1");
    assert_eq!(all("SELECT k.rowid AS x FROM k JOIN u ON k.g = u.id ORDER BY 1"), "1 2");
    assert_eq!(all("SELECT k.rowid AS x FROM k JOIN u ON u.id = k.g ORDER BY 1"), "1 2");
    assert_eq!(all("SELECT rowid AS x FROM k WHERE x = '(1,4),(0,0)' ORDER BY rowid"), "1 3");
    assert_eq!(all("SELECT rowid AS x FROM k ORDER BY r"), "2 3 1");
    assert_eq!(all("SELECT rowid AS x FROM k ORDER BY j"), "2 3 1");

    // A Local run says the two columns have different collations: they find the same keys
    // equal, but `<` and `ORDER BY` differ between them.
    struct Said(Vec<String>);
    impl Sink for Said {
        fn columns(&mut self, _: &[Column]) {}
        fn rows(&mut self, _: Chunk) -> Flow {
            Flow::Continue
        }
        fn message(&mut self, m: Message) {
            self.0.push(m.text);
        }
    }
    let mut s = crate::session::open_local(local.path().to_path_buf()).await.unwrap();
    let mut said = Said(Vec::new());
    assert_eq!(s.run("SELECT k.rowid FROM k JOIN u ON k.g = u.id", &mut said).await.error, None);
    assert_eq!(said.0.len(), 1, "{:?}", said.0);
    assert!(said.0[0].starts_with("k.g (COLLATE guid) is compared with u.id (COLLATE BINARY) by guid"), "{:?}", said.0);
}

/// A MySQL enum of a `utf8mb4_0900_as_cs` column pins and sorts in its declared order: its rules
/// keep Unicode's forms and alphabet, which do not apply where neither case nor accents are
/// ignored, and the collation's name once had no rules SQLite could read back.
#[tokio::test(flavor = "current_thread")]
async fn an_enum_of_an_as_cs_column_pins_in_its_order() {
    use kvero_core::driver::{Alphabet, Forms};
    let dir = tempfile::tempdir().unwrap();
    let local = Local::create(dir.path()).unwrap();
    let as_cs = TextRules { forms: Forms::Compatible, alphabet: Alphabet::Unicode, ..TextRules::EXACT };
    let mood = Order::enumeration(["sad", "ok", "happy"].map(String::from).to_vec(), as_cs);
    let mut sink = local.pin_sink("t", false).unwrap();
    sink.columns(&[Column::new("m", "enum", ColumnKind::Text).with_text(as_cs).with_order(Some(mood))]);
    write(&mut sink, texts(&["happy", "sad", "ok"])).await;
    sink.finish(Summary::default()).await.unwrap();
    let conn = reader(local.path());
    let sorted: String = conn.query_row("SELECT group_concat(m, ' ') FROM (SELECT m FROM t ORDER BY m)", [], |r| r.get(0)).unwrap();
    assert_eq!(sorted, "sad ok happy");
}

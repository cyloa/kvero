//! Exports through the runtime, on a SQLite file, without Docker: a full export runs its SQL
//! again on a session of its own and writes a file private to the user, tells its progress, and
//! keeps the old file when it is cancelled or fails; loaded rows are written in the grid's order;
//! the engine stopping removes the file it was writing.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Harness, answers, options, sqlite_connection, tx_state};
use kvero_core::driver::{Column, ColumnKind};
use kvero_core::export::{CsvOptions, ExportFile, RowFormat, TsvOptions, copy_selection, part_files};
use kvero_core::result::{ChunkBuilder, ResultSet, ResultState};
use kvero_core::sql::Dialect;
use kvero_engine::{Command, Event, ExportId, ExportSource, History, HistoryLimits, HistorySource, JobEnd, TxState};

const T: Duration = Duration::from_secs(20);

/// The query run again for a full export, on connection `lite`.
fn full(sql: &str) -> ExportSource {
    ExportSource::Full { connection: "lite".into(), sql: sql.into(), range: None }
}

/// Starts export `export` of `source` as `format` to `target`; the temporary file it writes.
fn start_export(h: &Harness, export: ExportId, source: ExportSource, format: RowFormat, target: &Path) -> std::path::PathBuf {
    let file = ExportFile::create(target).unwrap();
    let part = file.part().to_path_buf();
    h.send(Command::Export { export, source, format, file });
    part
}

/// How export `export` ended.
fn export_end(h: &mut Harness, export: ExportId) -> JobEnd<u64> {
    match h.wait_for(T, |e| matches!(e, Event::ExportDone { export: x, .. } if *x == export)) {
        Event::ExportDone { end, .. } => end,
        _ => unreachable!(),
    }
}

/// Exports `source` as `format` to `target`, and how that ended.
fn export(h: &mut Harness, export: ExportId, source: ExportSource, format: RowFormat, target: &Path) -> JobEnd<u64> {
    start_export(h, export, source, format, target);
    export_end(h, export)
}

/// The rows export `export` tells it has written, until it has told `n` times.
fn progress(h: &mut Harness, export: ExportId, n: usize) -> Vec<u64> {
    let mut told = Vec::new();
    while told.len() < n {
        match h.wait_for(T, |e| matches!(e, Event::ExportProgress { export: x, .. } | Event::ExportDone { export: x, .. } if *x == export)) {
            Event::ExportProgress { rows, .. } => told.push(rows),
            e => panic!("the export ended: {e:?}"),
        }
    }
    told
}

/// A file the export wrote is the user's alone: it holds customer data.
fn assert_private(path: &Path) {
    if let Some(m) = kvero_platform::paths::mode(path) {
        assert_eq!(m, 0o600, "{}", path.display());
    }
}

const ENDLESS: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x, 'some text ' || x AS label FROM c";

/// A full export runs its SQL again on a session of its own and writes its first result set
/// into the target once it is complete, private to the user, in every format as a copy of those
/// rows reads. Only the first result set is exported: the batches after it do not run.
#[test]
fn full_exports_write_the_first_result_set_in_every_format() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("shop.sqlite");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE t (id INTEGER, name TEXT, amount NUMERIC(10,2), data BLOB);
             INSERT INTO t VALUES (1, 'plain', 12.5, x'CAFE'), (2, 'a,\"quoted\"' || char(10) || 'line', NULL, NULL), (3, 'it''s', -3, x'');
             CREATE TABLE log (n INTEGER);",
        )
        .unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    let query = "SELECT id, name, amount, data FROM t ORDER BY id";
    let shown = h.run(1, query, true).sets.remove(0);
    let formats = [
        RowFormat::Csv(CsvOptions { delimiter: ';', bom: true, ..CsvOptions::default() }),
        RowFormat::JsonLines,
        RowFormat::Tsv(TsvOptions::default()),
        RowFormat::SpreadsheetTsv { header: true },
        RowFormat::JsonArray,
        RowFormat::SqlList(Dialect::Sqlite),
    ];
    for (i, format) in formats.into_iter().enumerate() {
        let target = dir.path().join(format!("out-{i}"));
        let sql = format!("{query};\nINSERT INTO log VALUES ({i});\nSELECT 'second' AS x");
        assert_eq!(export(&mut h, i as u64, full(&sql), format.clone(), &target), JobEnd::Done(3), "{format:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), copy_selection(&shown, 0..3, 0..4, &format), "{format:?}");
        assert_private(&target);
        assert!(part_files(&target).is_empty());
    }
    assert_eq!(h.run(1, "SELECT count(*) FROM log", false).text(0, 0, 0), "0", "the batches after the first result set did not run");
    h.stop();
}

/// A full export tells the rows it has written while they come, and a cancel stops it: its
/// temporary file goes and a file that was at the target stays as it was. The next export to
/// the target replaces it.
#[test]
fn a_full_export_tells_its_progress_and_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("big.sqlite");
    std::fs::write(&db, b"").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    let target = dir.path().join("keep.tsv");
    std::fs::write(&target, "the old export\n").unwrap();
    let part = start_export(&h, 7, full(ENDLESS), RowFormat::Tsv(TsvOptions::default()), &target);
    let told = progress(&mut h, 7, 3);
    assert!(told.windows(2).all(|w| w[0] < w[1]) && told[0] > 0, "the rows written rise: {told:?}");
    assert_eq!(part_files(&target), std::slice::from_ref(&part), "the rows go to a temporary file of the export's own");
    assert_private(&part);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "the old export\n");
    h.send(Command::CancelExport { export: 7 });
    assert_eq!(export_end(&mut h, 7), JobEnd::Cancelled);
    assert!(!part.exists() && part_files(&target).is_empty(), "the temporary file is gone");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "the old export\n", "the target is as it was");

    // A cancel of an export that has ended does nothing; the next one replaces the file.
    h.send(Command::CancelExport { export: 7 });
    assert_eq!(export(&mut h, 8, full("SELECT 1 AS n"), RowFormat::Tsv(TsvOptions::default()), &target), JobEnd::Done(1));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "n\n1\n");
    assert_private(&target);
    h.stop();
}

/// A full export whose query fails after rows were written, or that cannot run at all, says
/// why; its temporary file goes and the target stays as it was.
#[test]
fn a_full_export_that_fails_keeps_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.sqlite");
    std::fs::write(&db, b"").unwrap();
    let gone = sqlite_connection("gone", &dir.path().join("no such folder").join("x.sqlite"));
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db), gone], Vec::new()), answers("unused"));
    let target = dir.path().join("keep.csv");
    std::fs::write(&target, "the old export\n").unwrap();
    let csv = || RowFormat::Csv(CsvOptions::default());
    // Fails on row 2001, after chunks of the rows before it went into the file.
    let fails = "WITH RECURSIVE c(g) AS (SELECT 1 UNION ALL SELECT g + 1 FROM c WHERE g <= 2000) \
                 SELECT CASE WHEN g <= 2000 THEN g ELSE abs(-9223372036854775807 - 1) END AS g FROM c";
    let end = export(&mut h, 1, full(fails), csv(), &target);
    assert!(matches!(&end, JobEnd::Failed(why) if why.message.contains("integer overflow")), "{end:?}");
    let end = export(&mut h, 2, ExportSource::Full { connection: "nope".into(), sql: "SELECT 1".into(), range: None }, csv(), &target);
    assert!(matches!(&end, JobEnd::Failed(why) if why.message.contains("no connection")), "{end:?}");
    let end = export(&mut h, 3, ExportSource::Full { connection: "gone".into(), sql: "SELECT 1".into(), range: None }, csv(), &target);
    assert!(matches!(&end, JobEnd::Failed(_)), "{end:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "the old export\n");
    assert!(part_files(&target).is_empty());
    h.stop();
}

/// The loaded rows, in the grid's order and in each format with the CSV options applied, are
/// written by the engine without a session.
#[test]
fn loaded_rows_export_in_the_grids_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(options(dir.path(), Vec::new(), Vec::new()), answers("unused"));
    let mut set = ResultSet::new(vec![Column::new("id", "int", ColumnKind::Integer), Column::new("name", "text", ColumnKind::Text)]);
    let mut b = ChunkBuilder::new(2);
    for (i, n) in [(1, "a;b"), (2, "Müller"), (3, "c\"d")] {
        b.push_i64(i);
        b.push_text(n);
        b.end_row();
    }
    b.push_null();
    b.push_null();
    b.end_row();
    set.push(b.take().unwrap());
    set.set_state(ResultState::Complete);
    let loaded = |order: Option<Vec<u32>>| ExportSource::Loaded { set: set.clone(), order };

    let csv = RowFormat::Csv(CsvOptions { delimiter: ';', bom: true, ..CsvOptions::default() });
    let path = dir.path().join("x.csv");
    assert_eq!(export(&mut h, 1, loaded(Some(vec![2, 0, 3])), csv, &path), JobEnd::Done(3));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "\u{feff}id;name\r\n3;\"c\"\"d\"\r\n1;\"a;b\"\r\n;\r\n");
    assert_private(&path);
    let path = dir.path().join("x.jsonl");
    assert_eq!(export(&mut h, 2, loaded(None), RowFormat::JsonLines, &path), JobEnd::Done(4));
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().next(), Some(r#"{"id":1,"name":"a;b"}"#));
    assert_eq!(text.lines().last(), Some(r#"{"id":null,"name":null}"#));
    let path = dir.path().join("x.tsv");
    assert_eq!(export(&mut h, 3, loaded(None), RowFormat::Tsv(TsvOptions::default()), &path), JobEnd::Done(4));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "id\tname\n1\ta;b\n2\tMüller\n3\tc\"d\nNULL\tNULL\n");
    assert!(part_files(&path).is_empty());
    h.stop();
}

/// A full export runs on a session of its own, as the hidden tab it replaces did: it does not
/// see what a tab's open transaction changed (the app offers only the loaded rows then). Its run
/// is in the history as the user's, as that tab's run was.
#[test]
fn a_full_export_runs_on_a_session_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("a.sqlite");
    rusqlite::Connection::open(&db).unwrap().execute_batch("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1);").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    h.open(1, "lite");
    h.run(1, "BEGIN;\nINSERT INTO t VALUES (2)", false);
    h.wait_for(T, |e| tx_state(e, 1, TxState::Open));
    assert_eq!(h.run(1, "SELECT count(*) FROM t", false).text(0, 0, 0), "2", "the tab sees its own change");
    let target = dir.path().join("n.tsv");
    assert_eq!(export(&mut h, 1, full("SELECT count(*) AS n FROM t"), RowFormat::Tsv(TsvOptions::default()), &target), JobEnd::Done(1));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "n\n1\n", "the export sees what was committed");
    h.run(1, "ROLLBACK", false);
    h.stop();
    let hist = History::open(&dir.path().join("state").join("history.db"), HistoryLimits::default()).unwrap();
    let entry = hist.search("count(*) AS n", None, 10).unwrap().into_iter().next().expect("the export's run is in the history");
    assert_eq!((entry.sql.as_str(), entry.connection.as_str(), entry.source, entry.rows), ("SELECT count(*) AS n FROM t", "lite", HistorySource::User, 1));
}

/// The engine stopping during an export (the window closing) stops it, and its temporary file is
/// gone once the engine has stopped.
#[test]
fn stopping_the_engine_during_an_export_removes_its_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("big.sqlite");
    std::fs::write(&db, b"").unwrap();
    let mut h = Harness::start(options(dir.path(), vec![sqlite_connection("lite", &db)], Vec::new()), answers("unused"));
    let target = dir.path().join("all.csv");
    let part = start_export(&h, 1, full(ENDLESS), RowFormat::Csv(CsvOptions::default()), &target);
    progress(&mut h, 1, 1);
    assert!(part.exists());
    h.stop();
    assert!(!part.exists() && part_files(&target).is_empty() && !target.exists());
}

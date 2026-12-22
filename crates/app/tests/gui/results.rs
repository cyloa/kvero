//! Runs and what they show: paging and cancel, Protect, a paused result given up, the statement
//! each result came from, the grid's column widths, the cell viewer, sort and filter, copies, and
//! the messages.

use super::*;

/// A large result pages in as the grid scrolls near its end, and a running query cancels.
#[test]
fn paging_and_cancel() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    assert_eq!(r.tab().connection().id, "lite");
    let big = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x, 'row ' || x AS label FROM c";
    r.editor_mut(0).set_text(big);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    let rows = r.tab().results()[0].set.rows();
    assert!((200..3000).contains(&rows), "{rows}");
    assert_eq!(r.tab().results()[0].set.state(), ResultState::Paused);
    // Not near the end: nothing more is asked for.
    assert!(!r.tab().fetch_pending());
    // To the last row: the next page comes, and again, until all are there.
    r.focus(Focus::Results);
    for _ in 0..40 {
        if r.tab().results()[0].set.state() == ResultState::Complete {
            break;
        }
        r.key(NamedKey::End, M::CONTROL);
        r.pump_until("a page", |a| !a.tabs()[0].fetch_pending());
    }
    assert_eq!(r.tab().results()[0].set.rows(), 3000);
    assert_eq!(r.tab().results()[0].set.state(), ResultState::Complete);

    // A query that never ends, cancelled with Esc; the session is usable afterwards.
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("running", |a| a.tabs()[0].activity().running() && a.tabs()[0].session_state() == TabState::Running);
    // The window sleeps until the app's next deadline: the status bar's clock is one, each
    // time it shows another second.
    let kvero::tab::Activity::Running { since: started } = r.tab().activity() else { panic!("the query runs") };
    r.wake(started);
    assert!(r.wake_deadline().is_some_and(|d| d <= started + Duration::from_secs(1)));
    assert!(r.wake(started + Duration::from_secs(1)));
    assert!(r.status_at(started + Duration::from_millis(2500)).contains(&"running 2 s".to_string()));
    std::thread::sleep(Duration::from_millis(200));
    r.key(NamedKey::Escape, NONE);
    r.pump_until("cancelled", |a| !a.tabs()[0].busy());
    assert!(r.tab().summary().unwrap().cancelled);
    assert!(r.tab().messages().lines.iter().any(|l| l.text == "Cancelled."));
    r.run_to_end("SELECT 42 AS answer");
    assert_eq!(r.tab().results()[0].set.rows(), 1);
}

/// Running something in a tab whose result is paused gives the paused one up and runs.
#[test]
fn run_while_paused() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 50000) SELECT x FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    let paused = r.tab().run_id();
    assert!(r.tab().busy());
    r.editor_mut(0).set_text("SELECT 42 AS answer");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert!(r.notice().is_none_or(|n| !n.contains("running")), "{:?}", r.notice());
    r.pump_until("the new run", move |a| a.tabs()[0].run_id() != paused && !a.tabs()[0].busy());
    let t = r.tab();
    assert!(t.summary().unwrap().error.is_none(), "{:?}", t.messages().lines);
    assert_eq!(t.results().len(), 1);
    assert_eq!(t.results()[0].set.rows(), 1);
    assert_eq!(t.results()[0].set.columns()[0].name, "answer");
}

/// On a prod connection, a statement that is not a plain read asks first, naming the
/// connection; a read does not.
#[test]
fn protect_on_prod() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("p", "ACME ERP prod", "prod.sqlite", "env = \"prod\"")).start() else { return };
    sqlite_file(r.dir.path(), "prod.sqlite");
    r.run_to_end("SELECT 1");
    assert!(r.no_modal(), "a read runs at once");
    let before = r.tab().run_id();
    r.editor_mut(0).set_text("CREATE TABLE x (a INTEGER)");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert!(r.top::<Confirm>().is_some());
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    std::thread::sleep(Duration::from_millis(100));
    r.pump_now();
    assert_eq!(r.tab().run_id(), before, "not run");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    // Cancel has the focus, so a stray Enter runs nothing: Right to the run button, then Enter
    // once the question has been up a moment.
    r.key(NamedKey::ArrowRight, NONE);
    r.wait_armed();
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the confirmed run", move |a| a.tabs()[0].run_id() != before && !a.tabs()[0].busy());
    assert!(r.tab().summary().unwrap().error.is_none());
}

/// B24: the safety question on a production SQL Server counts T-SQL statements, which need no
/// `;` between them: an `UPDATE` and a `DELETE` on the next line are two writes, and the
/// verdict names both verbs. It asked about one write, counting the text's pieces cut at `;`.
#[test]
fn protect_counts_tsql_statements_without_semicolons() {
    let conn = "[[connection]]\nid = \"ms\"\nname = \"ERP\"\nenv = \"prod\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n";
    let Some(mut r) = Rig::builder().connections(conn).scripted() else { return };
    r.editor_mut(0).set_text("UPDATE a SET n = 1\nDELETE FROM b");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let d = r.safety_card();
    assert_eq!(d.title, "Run 2 writes on ERP?");
    assert_eq!(d.verdict.as_ref().map(|v| v.detail.as_str()), Some("UPDATE, DELETE, 2 statements"));
    assert_eq!(d.code.iter().map(|l| l.part).collect::<Vec<_>>(), [Some(0), Some(1)], "each statement numbered");
    r.key(NamedKey::Escape, NONE);
    // Two on one line show as two, and the count goes on after them. A table named as a word
    // that is a keyword elsewhere hides no statement.
    r.editor_mut(0).set_text("DELETE FROM first DELETE FROM a\nDELETE FROM b");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let d = r.safety_card();
    assert_eq!(d.title, "Run 3 writes on ERP?");
    assert_eq!(d.warnings[0], "The DELETE in statement 1 has no WHERE: it deletes every row of first");
    assert_eq!(d.code.iter().map(|l| l.mark()).collect::<Vec<_>>(), ["1–2", "3"]);
    r.key(NamedKey::Escape, NONE);
    // A read beside them is no write.
    r.editor_mut(0).set_text("SELECT * FROM a\nDELETE FROM b");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert_eq!(r.safety_card().title, "Run 1 write on ERP?");
}

/// The safety question on a production SQL Server looks through T-SQL's `IF`, `WHILE` and
/// blocks to the statements they run, at every depth: an `IF` whose block updates and deletes
/// is two writes, and the verdict names both verbs. It asked about one write, and the verdict
/// read "IF, 1 statement". The card still numbers its lines by the statements as written, and a
/// batch that creates a procedure stays one write: creating it runs none of its body.
#[test]
fn protect_looks_through_tsql_blocks() {
    let conn = "[[connection]]\nid = \"ms\"\nname = \"ERP\"\nenv = \"prod\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n";
    let Some(mut r) = Rig::builder().connections(conn).scripted() else { return };
    let ask = |r: &mut Rig, sql: &str| {
        r.editor_mut(0).set_text(sql);
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        let d = r.safety_card();
        let got = (d.title.clone(), d.verdict.as_ref().map(|v| v.detail.clone()).unwrap_or_default(), d.code.iter().map(|l| l.part).collect::<Vec<_>>());
        r.key(NamedKey::Escape, NONE);
        got
    };
    let (title, detail, lines) = ask(&mut r, "IF @x = 1 BEGIN UPDATE t SET a = 1; DELETE FROM u END\nSELECT 1");
    assert_eq!((title.as_str(), detail.as_str()), ("Run 2 writes on ERP?", "UPDATE, DELETE, SELECT, 3 statements"));
    assert_eq!(lines, [Some(0), Some(1)], "the IF is one statement on the card");
    let (title, detail, _) = ask(&mut r, "WHILE @i < 3\nBEGIN\n  SET @i += 1;\n  IF @i = 2 BEGIN SELECT 1; DELETE FROM u; END\nEND");
    assert_eq!((title.as_str(), detail.as_str()), ("Run 2 writes on ERP?", "SET, SELECT, DELETE, 3 statements"));
    let (title, detail, _) = ask(&mut r, "CREATE PROCEDURE p AS\nBEGIN\n  UPDATE t SET a = 1;\n  DELETE FROM u;\nEND\nGO\n");
    assert_eq!((title.as_str(), detail.as_str()), ("Run 1 write on ERP?", "CREATE, 1 statement"));
}

/// H7: a run the engine refused, a Local query a failed refresh never ran, and a run sent to a
/// session that was replaced never start: the next run's results carry their own SQL.
#[test]
fn results_carry_their_own_sql() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    r.editor_mut(0).set_text("DELETE FROM t WHERE n = 1");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.event(Event::RunRefused { tab, run: last_run(&rec, tab), why: Refusal::Busy });
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.last_run(tab).one_row(&mut r, true);
    assert_eq!(r.tab().results()[0].sql, "SELECT n FROM t");

    // Sent to the old session, then the connection switched: it never starts.
    r.editor_mut(0).set_text("DELETE FROM t WHERE n = 1");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().connection().id, kvero_engine::LOCAL_CONNECTION_ID);
    r.editor_mut(0).set_text("SELECT 2 AS n");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.last_run(tab).one_row(&mut r, true);
    assert_eq!(r.tab().results()[0].sql, "SELECT 2 AS n");

    // "Refresh all" from the Local tab, which fails: its Local query never runs.
    let pin = kvero_engine::PinInfo {
        name: "orders".into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: "SELECT * FROM orders".into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    r.event(Event::Pins(vec![pin]));
    r.editor_mut(0).set_text("SELECT * FROM orders o JOIN x ON x.id = o.id");
    r.sidebar_select(kvero::sidebar::Row::Local);
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(commands(&rec, "RefreshPins").len(), 1, "a pin that only reads refreshes without a question");
    r.event(Event::RefreshDone { refresh: last_refresh(&rec), end: JobEnd::Failed(DbError::new(Stage::Tcp, "connection refused")) });
    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("SELECT 3 AS n");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.last_run(tab).one_row(&mut r, true);
    assert_eq!(r.tab().results()[0].sql, "SELECT 3 AS n");
    // With the refresh working, the Local query is what the engine runs next.
    r.focus(Focus::Sidebar);
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    r.event(Event::RefreshDone { refresh: last_refresh(&rec), end: JobEnd::Done(()) });
    r.last_run(tab).one_row(&mut r, true);
    assert_eq!(r.tab().results()[0].sql, "SELECT 3 AS n");
}

/// H1: an SQL Server batch of reads gives each result its own statement, so a pin of the
/// second runs only that; a later result of a batch that cannot be told apart is not pinned.
#[test]
fn batch_results_know_their_statement() {
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let batch = "SELECT * FROM a; SELECT * FROM b";
    r.editor_mut(0).set_text(batch);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let cols: Arc<[kvero_core::driver::Column]> = vec![kvero_core::driver::Column::new("n", "int", kvero_core::driver::ColumnKind::Integer)].into();
    let run = last_run(&rec, tab);
    r.run_of(tab, run).send(&mut r, RunEvent::Started);
    r.run_of(tab, run).send(&mut r, RunEvent::StatementStarted { index: 0, range: 0..batch.len() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 0, columns: cols.clone() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 1, columns: cols.clone() });
    assert_eq!(r.tab().results()[1].rerun, None, "not known yet");
    r.run_of(tab, run).send(&mut r, RunEvent::StatementDone { index: 0, summary: Summary { result_sets: 2, ..Summary::default() } });
    r.run_of(tab, run).send(&mut r, RunEvent::Done { summary: Summary { result_sets: 2, ..Summary::default() }, recorded: true });
    let t = r.tab();
    assert_eq!((t.results()[0].sql.as_str(), t.results()[1].sql.as_str()), ("SELECT * FROM a", "SELECT * FROM b"));
    assert_eq!((t.results()[0].name.as_str(), t.results()[1].name.as_str()), ("a", "b"));
    assert_eq!(t.results()[1].rerun.as_deref(), Some("SELECT * FROM b"));
    // With a write in the batch, the second result keeps the batch and cannot be pinned.
    let batch = "UPDATE c SET x = 1 WHERE y = 2; SELECT * FROM a; SELECT * FROM b";
    r.editor_mut(0).set_text(batch);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = last_run(&rec, tab);
    r.run_of(tab, run).send(&mut r, RunEvent::Started);
    r.run_of(tab, run).send(&mut r, RunEvent::StatementStarted { index: 0, range: 0..batch.len() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 0, columns: cols.clone() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 1, columns: cols });
    r.run_of(tab, run).send(&mut r, RunEvent::StatementDone { index: 0, summary: Summary { result_sets: 2, ..Summary::default() } });
    r.run_of(tab, run).send(&mut r, RunEvent::Done { summary: Summary { result_sets: 2, ..Summary::default() }, recorded: true });
    assert_eq!(r.tab().results()[0].rerun.as_deref(), Some(batch), "the batch gives it first, writes and all");
    r.show_result(1);
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.no_modal());
    assert!(r.notice().unwrap().contains("on its own"), "{:?}", r.notice());
}

/// T-SQL needs no `;` between statements: a batch of reads without one gives each result its
/// own statement too, with the comment on the line before it, as Ctrl+Enter would run it.
#[test]
fn batch_results_know_their_statement_without_semicolons() {
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    let batch = "SELECT * FROM a\n-- the second\nSELECT * FROM b";
    r.editor_mut(0).set_text(batch);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let cols: Arc<[kvero_core::driver::Column]> = vec![kvero_core::driver::Column::new("n", "int", kvero_core::driver::ColumnKind::Integer)].into();
    let run = last_run(&rec, tab);
    r.run_of(tab, run).send(&mut r, RunEvent::Started);
    r.run_of(tab, run).send(&mut r, RunEvent::StatementStarted { index: 0, range: 0..batch.len() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 0, columns: cols.clone() });
    r.run_of(tab, run).send(&mut r, RunEvent::Columns { set: 1, columns: cols });
    r.run_of(tab, run).send(&mut r, RunEvent::StatementDone { index: 0, summary: Summary { result_sets: 2, ..Summary::default() } });
    r.run_of(tab, run).send(&mut r, RunEvent::Done { summary: Summary { result_sets: 2, ..Summary::default() }, recorded: true });
    let t = r.tab();
    assert_eq!((t.results()[0].sql.as_str(), t.results()[1].sql.as_str()), ("SELECT * FROM a", "-- the second\nSELECT * FROM b"));
    assert_eq!((t.results()[0].name.as_str(), t.results()[1].name.as_str()), ("a", "b"));
    assert_eq!(t.results()[1].rerun.as_deref(), Some("-- the second\nSELECT * FROM b"));
    let (marked, _) = t.results()[1].source.clone().unwrap();
    assert_eq!(&batch[marked], "-- the second\nSELECT * FROM b");
}

/// B17: a frame drawn between a result's columns and its first rows does not keep the columns
/// at the width of their names. The first rows that arrive size them, as when they came before
/// the first frame.
#[test]
fn column_widths_come_from_the_first_rows() {
    use kvero_core::driver::{Column, ColumnKind};
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let tab = r.tabs()[0].id();
    let sql = "SELECT id, note FROM t";
    let columns: Arc<[Column]> = vec![Column::new("id", "int", ColumnKind::Integer), Column::new("note", "text", ColumnKind::Text)].into();
    let mut b = kvero_core::result::ChunkBuilder::new(2);
    b.push_i64(1);
    b.push_text("a note much wider than the name of its column");
    b.end_row();
    let chunk = Arc::new(b.take().unwrap());
    let mut names_only = Vec::new();
    let mut widths = Vec::new();
    for frame_between in [false, true] {
        r.editor_mut(0).set_text(sql);
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        let run = r.last_run(tab);
        let columns = RunEvent::Columns { set: 0, columns: columns.clone() };
        for event in [RunEvent::Started, RunEvent::StatementStarted { index: 0, range: 0..sql.len() }, columns] {
            run.send_undrawn(&mut r, event);
        }
        if frame_between {
            r.draw();
            names_only = r.tab().results()[0].grid.column_widths().to_vec();
            assert_eq!(names_only.len(), 2, "the frame laid the grid out without rows");
        }
        run.send(&mut r, RunEvent::Rows { set: 0, chunk: chunk.clone() });
        widths.push(r.tab().results()[0].grid.column_widths().to_vec());
    }
    assert_eq!(widths[1], widths[0]);
    assert!(widths[1][1] > names_only[1], "{widths:?} against {names_only:?}");
}

/// A header click sorts a column whose type has an order by it, as the server does: an
/// address by what it holds (the run's columns say so), an enum in its declared order once
/// the schema session told it, which comes after the rows and sorts a view already sorted by
/// the column again. NULLs stay last.
#[test]
fn ordered_columns_sort_by_their_order() {
    use kvero_core::collate::Order;
    use kvero_core::driver::{Column, ColumnKind, FromSchema, SchemaSource, TextRules};
    let Some(mut r) = Rig::builder()
        .connections("[[connection]]\nid = \"pg\"\nname = \"Shop\"\nengine = \"postgres\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n")
        .scripted()
    else {
        return;
    };
    let tab = r.tabs()[0].id();
    let sql = "SELECT mood, addr FROM t";
    r.editor_mut(0).set_text(sql);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = r.last_run(tab);
    let columns: Arc<[Column]> = vec![
        Column::new("mood", "mood", ColumnKind::Text).with_schema_source(Some(SchemaSource::PostgresType(16_390))),
        Column::new("addr", "inet", ColumnKind::Other).with_order(Some(Order::Network)),
    ]
    .into();
    let mut b = kvero_core::result::ChunkBuilder::new(2);
    for (mood, addr) in [(Some("happy"), "::1"), (Some("sad"), "10.0.0.1"), (None, "9.0.0.1"), (Some("ok"), "10.0.0.0/8")] {
        match mood {
            Some(m) => b.push_text(m),
            None => b.push_null(),
        }
        b.push_text(addr);
        b.end_row();
    }
    for event in [
        RunEvent::Started,
        RunEvent::StatementStarted { index: 0, range: 0..sql.len() },
        RunEvent::Columns { set: 0, columns },
        RunEvent::Rows { set: 0, chunk: Arc::new(b.take().unwrap()) },
        RunEvent::ResultState { set: 0, state: ResultState::Complete, note: None },
        RunEvent::StatementDone { index: 0, summary: Summary { result_sets: 1, ..Summary::default() } },
        RunEvent::Done { summary: Summary { result_sets: 1, ..Summary::default() }, recorded: true },
    ] {
        r.run_of(tab, run.run).send(&mut r, event);
    }
    r.draw();
    click_header(&mut r, 1);
    assert_eq!(result_rows(&r), [2, 3, 1, 0], "9.0.0.1, 10.0.0.0/8, 10.0.0.1, ::1");
    // The enum by its text, while its order is not known yet.
    click_header(&mut r, 0);
    assert_eq!(result_rows(&r), [0, 3, 1, 2], "happy, ok, sad");
    let labels = ["sad", "ok", "happy"].map(String::from).to_vec();
    let columns = vec![FromSchema { order: Some(Order::enumeration(labels, TextRules::EXACT)), ..FromSchema::default() }, FromSchema::default()];
    r.tab_event(tab, TabEvent::FromSchema { run: run.run, set: 0, columns });
    r.draw();
    assert_eq!(result_rows(&r), [1, 3, 0, 2], "sad, ok, happy, then NULL");
    assert!(r.status().iter().any(|s| s == "4 rows by mood ▲"), "{:?}", r.status());
    click_header(&mut r, 0);
    assert_eq!(result_rows(&r), [0, 3, 1, 2], "descending by the order, NULL still last");
    // Orders for a run the tab no longer shows go nowhere.
    r.tab_event(tab, TabEvent::FromSchema { run: run.run + 1000, set: 0, columns: vec![FromSchema::default(); 2] });
    assert_eq!(result_rows(&r), [0, 3, 1, 2]);
}

/// A table with a value of every kind the viewer shows differently.
const KINDS_SQL: &str = "CREATE TABLE kinds (id INTEGER, name TEXT, doc TEXT, xml TEXT, data BLOB, note TEXT);\n\
INSERT INTO kinds VALUES (2, 'Müller', '{\"a\":1,\"b\":[true,null]}', '<r><x>1</x></r>', x'00414243ff', NULL),\n\
 (1, 'acme', '[1,2]', 'plain', x'', 'a note'),\n\
 (3, 'O''Brien', 'not json', '<a><b></a>', NULL, 'x');\n\
SELECT * FROM kinds;";

/// The cell viewer's header as it draws it (the column and its type, and the value's size), its
/// text and how the value shows.
fn viewer_text(r: &Rig) -> (String, String, kvero::viewer::Format) {
    let s = r.viewer().shown().expect("a cell shows");
    let header = [s.name.as_str(), &s.ty, &s.sizes].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
    (header, s.text.clone(), s.format())
}

fn result_rows(r: &Rig) -> Vec<u64> {
    let res = r.tab().current_result().unwrap();
    (0..res.shown_rows()).map(|d| res.row_at(d).unwrap()).collect()
}

/// F3 shows the cell under the cursor, following it: JSON and XML pretty-printed, bytes as a
/// hex dump, NULL as such; its text selects and copies. Header clicks sort (again: reversed,
/// again: as sent), typing filters (Esc clears), and copies go by the sorted, filtered view.
#[test]
fn viewer_sort_filter_and_copies() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("k", "Kinds", "k.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "k.sqlite");
    r.run_to_end(KINDS_SQL);
    r.focus(Focus::Results);
    r.key(NamedKey::F3, NONE);
    assert!(r.viewer_open());
    r.draw();
    let (h, t, _) = viewer_text(&r);
    assert!(h.starts_with("id · INTEGER"), "{h}");
    assert_eq!(t, "2");
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    let (h, t, f) = viewer_text(&r);
    assert_eq!(f, kvero::viewer::Format::Json, "{h}");
    assert_eq!(t, "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null\n  ]\n}");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(viewer_text(&r).1, "<r>\n  <x>1</x>\n</r>");
    r.key(NamedKey::ArrowRight, NONE);
    let (h, t, f) = viewer_text(&r);
    assert_eq!((f, h.as_str()), (kvero::viewer::Format::Hex, "data · BLOB · 5 bytes"));
    assert!(t.starts_with("00000000  00 41 42 43") && t.contains("|.ABC"), "{t}");
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(viewer_text(&r).2, kvero::viewer::Format::Null);
    // Down a row: it follows. Text that is not JSON or XML stays as it is.
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(viewer_text(&r), ("doc · TEXT · 8 chars · 8 bytes".into(), "not json".into(), kvero::viewer::Format::Plain));
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(viewer_text(&r).1, "<a><b></a>", "XML that does not nest stays as it is");
    // Its text: a click in it gives it the keyboard; Ctrl+A, Ctrl+C copy what it shows.
    let v = r.layout().viewer;
    assert!(!v.is_empty() && v.x > r.layout().grid.right() - 1, "{v:?} {:?}", r.layout().grid);
    r.click(v.x + 30, v.y + 60, MouseButton::Left);
    assert_eq!(r.focused(), Focus::Viewer);
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("<a><b></a>"));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.focused(), Focus::Results);

    // Sort by id: ascending, descending, as sent.
    click_header(&mut r, 0);
    assert_eq!(result_rows(&r), [1, 0, 2]);
    assert!(r.status().iter().any(|s| s == "3 rows by id ▲"), "{:?}", r.status());
    click_header(&mut r, 0);
    assert_eq!(result_rows(&r), [2, 0, 1]);
    click_header(&mut r, 0);
    assert!(!r.tab().current_result().unwrap().is_viewed());
    // By name, then filtered on top: the view keeps the order.
    click_header(&mut r, 1);
    assert_eq!(result_rows(&r), [1, 0, 2], "acme, Müller, O'Brien");
    r.key(NamedKey::Home, NONE);
    r.type_text("e");
    assert_eq!(r.tab().current_result().unwrap().filter_text(), "e");
    assert_eq!(result_rows(&r), [1, 0, 2], "every row has an e somewhere");
    r.key(NamedKey::Backspace, NONE);
    assert!(!r.tab().current_result().unwrap().is_viewed() || r.tab().current_result().unwrap().sort().is_some());
    r.type_text("r");
    assert_eq!(result_rows(&r), [0, 2], "Müller, O'Brien");
    assert!(r.layout().filter.h > 0, "the filter strip shows");
    assert!(r.status().iter().any(|s| s == "2 of 3 rows by name ▲"));
    // Copy acts on the view: Ctrl+A, Ctrl+C.
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    let tsv = r.host.clipboard.clone().unwrap();
    let names: Vec<&str> = tsv.lines().map(|l| l.split('\t').nth(1).unwrap()).collect();
    assert_eq!(names, ["Müller", "O'Brien"]);
    // The context menu: CSV, JSON, a SQL list of the cursor's column, a VALUES table, the column
    // name.
    let menu = |r: &mut Rig, item: usize| {
        let g = r.layout().grid;
        let res = r.tab().current_result().unwrap();
        let (bx, by) = (res.grid.body().x, res.grid.body().y);
        r.click(bx + 10, by + 4, MouseButton::Right);
        assert!(r.no_modal(), "a menu, not a modal");
        for _ in 0..=item {
            r.key(NamedKey::ArrowDown, NONE);
        }
        r.key(NamedKey::Enter, NONE);
        let _ = g;
    };
    // The id column, selected with Ctrl+Space.
    r.key(NamedKey::Home, M::CONTROL);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::Space, M::CONTROL);
    menu(&mut r, 4);
    assert_eq!(r.host.clipboard.as_deref(), Some("(2,3)"), "the ids of the rows shown");
    assert!(r.notice().unwrap().contains("as a SQL list"));
    r.chord("a", M::CONTROL);
    menu(&mut r, 2);
    assert!(r.host.clipboard.as_deref().unwrap().starts_with("id,name,doc,xml,data,note\n2,Müller,"), "{:?}", r.host.clipboard);
    menu(&mut r, 3);
    assert!(r.host.clipboard.as_deref().unwrap().starts_with("[\n  {\"id\": 2, \"name\": \"Müller\""), "{:?}", r.host.clipboard);
    // A right click outside the selection selects there first.
    r.key(NamedKey::Home, M::CONTROL);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    menu(&mut r, 6);
    assert_eq!(r.host.clipboard.as_deref(), Some("id"), "the right click put the cursor back into id");
    // Esc clears the filter; the sort stays.
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.tab().current_result().unwrap().filter_text(), "");
    assert_eq!(result_rows(&r), [1, 0, 2]);
    // The viewer shows the sorted view's cell.
    r.key(NamedKey::Home, M::CONTROL);
    r.key(NamedKey::Home, NONE);
    r.draw();
    assert_eq!(viewer_text(&r).1, "1");
    r.key(NamedKey::F3, NONE);
    assert!(!r.viewer_open());
    assert!(r.layout().viewer.is_empty());
    // Opened again, its close button in the header closes it as F3 does.
    r.key(NamedKey::F3, NONE);
    r.draw();
    let b = r.viewer().close_button();
    assert!(!b.is_empty());
    r.click(b.x + b.w / 2, b.y + b.h / 2, MouseButton::Left);
    assert!(!r.viewer_open());
}

/// Ctrl+F in the results opens their filter, empty and with the keyboard, as typing opens it;
/// again, what is typed there is selected. Esc closes it, and leaving it empty does too. The
/// editor's Ctrl+F is the find bar still, over a chart it is the filter typing opens there, and
/// in the messages there is nothing to filter.
#[test]
fn ctrl_f_in_the_results_opens_the_filter() {
    let Some(mut r) = Rig::builder().start() else { return };
    r.run_to_end("SELECT 'a b' AS name, 1 AS n UNION ALL SELECT 'ab', 2 UNION ALL SELECT 'c', 3");
    r.focus(Focus::Results);
    let filter = |r: &Rig| r.tab().current_result().unwrap().filter_text();
    let shown = |r: &Rig| r.layout().filter.h > 0;
    assert!(!shown(&r));
    r.chord("f", M::CONTROL);
    assert!(shown(&r) && r.find_bar().is_none());
    assert_eq!(r.focused(), Focus::Results);
    r.snap("ctrl-f-filter");
    // Every row stays while it is empty, and a space is text here, no key of the grid's.
    assert_eq!(r.tab().current_result().unwrap().shown_rows(), 3);
    r.key(NamedKey::Space, NONE);
    r.pass(Duration::from_secs(1));
    r.pump_now();
    assert_eq!(filter(&r), " ");
    // Again: the text is selected, so what is typed takes its place.
    r.chord("f", M::CONTROL);
    r.type_text("c");
    assert_eq!(filter(&r), "c");
    r.key(NamedKey::Escape, NONE);
    assert!(!shown(&r) && filter(&r).is_empty());

    // Opened and closed with nothing typed; the grid has the keys again.
    r.chord("f", M::CONTROL);
    r.key(NamedKey::Escape, NONE);
    assert!(!shown(&r));
    // Opened, then left for the editor; there Ctrl+F finds.
    r.chord("f", M::CONTROL);
    r.focus(Focus::Editor);
    assert!(!shown(&r), "an empty filter goes with the keyboard");
    r.focus(Focus::Results);
    assert!(!shown(&r));
    r.focus(Focus::Editor);
    r.chord("f", M::CONTROL);
    assert!(r.find_bar().is_some() && !shown(&r));
    r.key(NamedKey::Escape, NONE);

    // Over a chart it is the same filter.
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    r.chord("f", M::CONTROL);
    assert!(shown(&r));
    r.type_text("ab");
    assert_eq!(filter(&r), "ab");
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::Escape, NONE);
    assert!(!shown(&r), "{:?}", filter(&r));

    // The messages have none.
    r.run_all("SELECT nothing_here");
    r.pump_until("the error", |r| r.tab().view() == View::Messages && !r.tab().busy());
    r.focus(Focus::Results);
    r.chord("f", M::CONTROL);
    assert!(!shown(&r) && r.find_bar().is_none() && r.no_modal());
}

/// Sorting or filtering a paused result says so and offers to load the rest; then it is done.
#[test]
fn sort_and_filter_on_a_paused_result() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x, 'row ' || x AS label FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::LoadRest { .. })));
    // Cancel: nothing is loaded or sorted.
    r.key(NamedKey::Escape, NONE);
    assert!(!r.tab().loading_rest() && !r.tab().current_result().unwrap().is_viewed());
    // Typing a filter asks too; loading the rest then filters.
    r.type_text("9");
    assert!(r.top::<Confirm>().is_some());
    // The question starts on what was asked for: Enter loads.
    assert_eq!(r.confirm_dialog().focused_button(), Some("Load the rest"));
    r.key(NamedKey::Enter, NONE);
    r.pump_until("all rows", |a| a.tabs()[0].results()[0].set.state() == ResultState::Complete);
    r.pump_now();
    let res = r.tab().current_result().unwrap();
    assert_eq!(res.set.rows(), 3000);
    assert_eq!(res.shown_rows(), (1..=3000).filter(|x| x.to_string().contains('9')).count() as u64);
    r.type_text("9");
    let res = r.tab().current_result().unwrap();
    // x or label containing 99: 99, 199, …, 990-999, 1099, … counted the slow way.
    let want = (1..=3000).filter(|x| x.to_string().contains("99")).count() as u64;
    assert_eq!(res.shown_rows(), want);
    assert!(r.notice().unwrap().contains("3,000 rows are loaded"), "{:?}", r.notice());
    // Now a click sorts at once.
    click_header(&mut r, 0);
    click_header(&mut r, 0);
    assert!(r.no_modal());
    let res = r.tab().current_result().unwrap();
    assert_eq!(res.row_at(0), Some(2998), "descending: x = 2999 first");
}

/// "Loading the rest of the result…" belongs to the tab that loads: another tab's run that
/// ends while the note shows leaves it, and the loading tab says its own rows are loaded.
#[test]
fn the_rest_loaded_is_said_by_the_tab_that_loads_it() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let loading = r.tab_id();
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let paused = r.start(loading);
    paused.one_row(&mut r, false);
    r.focus(Focus::Results);
    click_header(&mut r, 0);
    r.confirm_with("Load the rest");
    assert_eq!(r.notice(), Some("Loading the rest of the result…"));

    r.chord("t", M::CONTROL);
    let other = r.tab_id();
    assert_ne!(other, loading);
    r.editor_mut(1).set_text("SELECT n FROM u");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.start(other).one_row(&mut r, true);
    assert_eq!(r.notice(), Some("Loading the rest of the result…"), "the other tab's rows are not the ones loading");

    paused.fetched(&mut r, 0);
    paused.rows(&mut r, 0, &[2, 3]);
    paused.result(&mut r, 0, ResultState::Complete);
    assert_eq!(r.notice(), Some("All 3 rows are loaded"));
}

/// Starting a new run on the same tab while "Loading the rest of the result…" shows drops that
/// note: neither the interrupted run's truncation nor the new run's completion claims "All N rows
/// are loaded".
#[test]
fn a_new_run_does_not_inherit_loading_the_rest() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let tab = r.tab_id();
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let paused = r.start(tab);
    paused.one_row(&mut r, false);
    paused.state(&mut r, TabState::Paused);
    // Load the rest for a chart so nothing waits in the grid's view and only the loading notice
    // tracks completion.
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    r.confirm_with("Load the rest");
    assert_eq!(r.notice(), Some("Loading the rest of the result…"));

    r.focus(Focus::Editor);
    r.editor_mut(0).set_text("SELECT 2 AS n");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), None, "a new run clears the loading note");
    paused.result(&mut r, 0, ResultState::Truncated);
    paused.run_done(&mut r, Summary { cancelled: true, ..Summary::default() }, false);
    assert_eq!(r.notice(), None, "the interrupted run does not claim all rows are loaded");
    r.start(tab).one_row(&mut r, true);
    assert_eq!(r.notice(), None, "the new run does not inherit the loading note");
}

/// Ctrl+C in the messages copies what the mouse selected there, as Ctrl+C in the cell viewer
/// does: the pane takes the key itself (with Shift too), and the status bar says what was
/// copied, or why it could not be.
#[test]
fn ctrl_c_copies_the_selection_in_the_messages() {
    let Some(mut r) = Rig::builder().start() else { return };
    r.run_to_end("SELECT nope;");
    assert_eq!(r.tab().view(), View::Messages);
    let error = r.tab().messages().lines.iter().position(|l| l.level == kvero_core::driver::MessageLevel::Error).unwrap();
    let text = r.tab().messages().lines[error].shown().to_string();
    // From left of the error's first line to some way into it.
    let body = r.layout().result_body;
    let y = (body.y..body.bottom()).find(|&y| r.tab().messages().message_at((body.x + 40) as f64, y as f64) == Some(error)).unwrap() as f64 + 4.0;
    let (x0, x1) = (body.x as f64 + 12.0, (body.x + 130) as f64);
    r.send(Input::PointerMove { x: x0, y });
    r.send(Input::Press { x: x0, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: x1, y });
    r.send(Input::Release { x: x1, y, button: MouseButton::Left });
    assert_eq!(r.focused(), Focus::Results);
    let picked = r.tab().messages().selected_text().expect("a selection");
    assert!(!picked.is_empty() && picked.len() < text.len() && text.starts_with(&picked), "{picked:?} of {text:?}");
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(picked.as_str()));
    assert_eq!(r.notice(), Some("Copied the selected text"));
    r.host.clipboard = None;
    r.chord("C", M::CONTROL | M::SHIFT);
    assert_eq!(r.host.clipboard.as_deref(), Some(picked.as_str()), "Ctrl+Shift+C copies it too");
    r.host.copy_error = Some("no clipboard tool".into());
    r.chord("c", M::CONTROL);
    assert_eq!(r.notice(), Some("Could not copy: no clipboard tool"));
}

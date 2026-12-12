use super::*;
use crate::results::ResultOrigin;
use kvero_core::driver::{DbError, MessageLevel, SqlPosition};
use kvero_core::result::ResultSet;
use kvero_engine::{RunEvent, TabEvent};

/// B88: Ctrl+Enter on a MySQL statement with a client command in it runs the command too
/// (`\u shop` switches the database first), and the run's text, which the history keeps,
/// spans both. It was the statement alone, so the entry ran in another database when run
/// again.
#[test]
fn ctrl_enter_runs_the_client_commands_in_a_statement_with_it() {
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Mysql));
    // `\u shop;` takes the `;` as its own; after `\W` it ends the statement.
    for (text, sql) in
        [("SELECT 1 \\u shop;", "SELECT 1 \\u shop;"), ("SELECT 1 \\W;", "SELECT 1 \\W"), ("  SELECT 1 \\u shop\n, 2;", "SELECT 1 \\u shop\n, 2")]
    {
        t.editor.set_text(text);
        let run = t.run_text(false).unwrap();
        assert_eq!(run.sql, sql, "{text:?}");
        assert_eq!(&text[run.offset..run.offset + run.sql.len()], sql);
        let Split::Single { batches } = &run.split else { panic!("{text:?}: {:?}", run.split) };
        let statement = batches.last().unwrap();
        let sent = statement.text(&run.sql);
        assert!(sent.starts_with("SELECT 1") && !sent.contains('\\'), "{text:?}: the statement is sent without the command: {sent:?}");
        assert!(batches[..batches.len() - 1].iter().all(|b| b.command.is_some()), "{text:?}: {batches:?}");
    }
}

#[test]
fn error_ranges() {
    let sql = "SELECT 1;\nSELECT nope FROM t;\nSELECT 3";
    assert_eq!(error_range(sql, Some(SqlPosition::Offset(17)), None), Some(17..21));
    assert_eq!(&sql[17..21], "nope");
    assert_eq!(error_range(sql, Some(SqlPosition::Line(2)), None), Some(10..29));
    assert_eq!(&sql[10..29], "SELECT nope FROM t;");
    assert_eq!(error_range(sql, None, Some(9..29)), Some(10..29), "from the first word");
    assert_eq!(error_range("SELECT (", Some(SqlPosition::Offset(8)), None), Some(7..8), "at the end: the last character");
    assert_eq!(error_range("x", Some(SqlPosition::Line(5)), None), None);
    assert_eq!(line_col(sql, 17), (2, 8));
    assert_eq!(line_col("ä b", 3), (1, 3));
    assert_eq!(line_col("ä b", 1), (1, 1), "inside a character: the character's start");
}

/// What Messages says: where, then the server's words, without the stage of a rejected
/// statement and without SQLite's bare result code; one line for a changed host key.
#[test]
fn error_texts() {
    let sql = "SELECT id,\n       customer\n  FROM orders\n WHERE totl > 100;";
    let e = DbError::new(kvero_core::driver::Stage::Query, "no such column: totl").with_number(1).with_position(SqlPosition::Offset(48));
    assert_eq!(error_text(&e, sql, Engine::Sqlite), "Error at line 4, column 8: no such column: totl");
    let e = DbError::new(kvero_core::driver::Stage::Query, "Invalid object name 'ordrs'.").with_number(208).with_position(SqlPosition::Line(3));
    assert_eq!(error_text(&e, sql, Engine::Mssql), "Error at line 3: Invalid object name 'ordrs'. (Msg 208)");
    let e = DbError::new(kvero_core::driver::Stage::SshAuth, "SSH authentication as me@h:22 failed.");
    assert_eq!(error_text(&e, sql, Engine::Postgres), "Error: SSH authentication: SSH authentication as me@h:22 failed.");
    let msg =
        "Host key: the ssh-ed25519 key of jump has CHANGED. The server now presents SHA256:xyz, but /h/.ssh/known_hosts line 3 holds a different key. Either …";
    let e = DbError::new(kvero_core::driver::Stage::HostKey, msg).with_host_key(kvero_core::driver::HostKeyFailure::Changed {
        host: "jump".into(),
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:xyz".into(),
        trusted: None,
        trusted_added: None,
        known_hosts: "/h/.ssh/known_hosts".into(),
        line: 3,
    });
    assert_eq!(error_text(&e, "", Engine::Mssql), "The SSH host key of jump has changed: not connected, nothing was sent.");
}

/// A result's SQL runs again only from where the profile connects: not while a change of the
/// profile waits, nor once the tab connected anew; a change taken back undoes only the mark
/// the wait made. A later result set of a batch, and one over MCP, never run again.
#[test]
fn a_result_runs_again_only_from_where_the_profile_connects() {
    let c = Connection::new(kvero_core::driver::Engine::Sqlite);
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, c.clone());
    let result =
        |sql: Option<&str>| ResultView::new(ResultSet::new(Vec::new()), ResultOrigin { rerun: sql.map(str::to_string), ..ResultOrigin::of_sql("SELECT 1") });
    t.output.results = vec![result(Some("SELECT 1")), result(None)];
    assert_eq!(t.rerun_of(&t.output.results[0]), Ok("SELECT 1"));
    assert_eq!(t.rerun_of(&t.output.results[1]), Err(NoRerun::LaterResultSet));

    t.defer_profile(c.clone(), &[]);
    assert!(t.output.results.iter().all(|r| r.profile == ProfileMark::Waiting));
    t.output.results.push(result(Some("SELECT 2")));
    assert_eq!(t.rerun_of(&t.output.results[2]), Err(NoRerun::ProfileChanged), "while the change waits, no result runs again");
    t.profile_back();
    assert!(t.output.results[..2].iter().all(|r| r.profile == ProfileMark::Current));
    assert_eq!(t.rerun_of(&t.output.results[0]), Ok("SELECT 1"));

    t.defer_profile(c.clone(), &[]);
    t.mark_results_from_before();
    t.session.deferred = None;
    assert!(t.output.results.iter().all(|r| r.profile == ProfileMark::Changed));
    t.profile_back();
    assert_eq!(t.rerun_of(&t.output.results[0]), Err(NoRerun::ProfileChanged), "for good");

    let mut mcp = QueryTab::new(2, TabKind::Mcp, c);
    mcp.output.results = vec![result(Some("SELECT 1")), result(None)];
    assert_eq!(mcp.rerun_of(&mcp.output.results[0]), Err(NoRerun::Mcp));
    assert_eq!(mcp.rerun_of(&mcp.output.results[1]), Err(NoRerun::LaterResultSet));
}

/// Plays the engine's part for the stale-result tests: run `run` of tab `t`.
fn run_event(t: &mut QueryTab, run: RunId, event: RunEvent) {
    t.apply(&TabEvent::Run { run, event }, Instant::now());
}

/// Run `run` starts, sent with `sql`.
fn start_run(t: &mut QueryTab, run: RunId, sql: &str) {
    t.sent(run, RunText { sql: sql.to_string(), offset: 0, version: Some(0), split: Split::Batches, range: None });
    run_event(t, run, RunEvent::Started);
}

/// Run `run` gives result set `set`: one integer column `name`, with `values`, complete.
fn give_result(t: &mut QueryTab, run: RunId, set: u32, name: &str, values: &[i64]) {
    use kvero_core::driver::{Column, ColumnKind};
    use kvero_core::result::ChunkBuilder;
    let columns: Vec<Column> = vec![Column::new(name, "int", ColumnKind::Integer)];
    run_event(t, run, RunEvent::Columns { set, columns: columns.into() });
    let mut b = ChunkBuilder::new(1);
    for v in values {
        b.push_i64(*v);
        b.end_row();
    }
    run_event(t, run, RunEvent::Rows { set, chunk: std::sync::Arc::new(b.take().unwrap()) });
    run_event(t, run, RunEvent::ResultState { set, state: ResultState::Complete, note: None });
}

/// Run `run` ends as `summary` says.
fn end_run(t: &mut QueryTab, run: RunId, summary: Summary) {
    run_event(t, run, RunEvent::Done { summary, recorded: false });
}

/// A user's tab that ran `SELECT a FROM t` (run 1) and shows its result of three rows.
fn tab_with_a_result() -> QueryTab {
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Sqlite));
    start_run(&mut t, 1, "SELECT a FROM t");
    give_result(&mut t, 1, 0, "a", &[1, 2, 3]);
    end_run(&mut t, 1, Summary { result_sets: 1, rows: 3, ..Summary::default() });
    assert_eq!(t.view(), View::Result(0));
    assert!(t.stale().is_none());
    t
}

/// The stale result's sub-tab as it shows: its name and its row count.
fn stale_label(t: &QueryTab) -> Option<(String, String)> {
    t.stale().map(|s| (s.name().to_string(), s.rows_label()))
}

/// S20: a run keeps the result that showed on screen, stale, and none of the tab's results:
/// nothing that asks for the result that shows gets it. The run's first result set replaces
/// it.
#[test]
fn a_run_keeps_the_result_that_showed_until_its_first_result_set() {
    let mut t = tab_with_a_result();
    start_run(&mut t, 2, "SELECT b FROM u");
    assert_eq!(t.view(), View::Stale);
    assert_eq!(stale_label(&t), Some(("t".to_string(), "3 rows".to_string())));
    assert!(t.results().is_empty(), "the stale result is none of the tab's results");
    assert!(t.current_result().is_none() && t.current_result_mut().is_none(), "nothing acts on it");
    assert!(t.activity().running());

    // Messages of the run and its statement do not replace it.
    run_event(&mut t, 2, RunEvent::StatementStarted { index: 0, range: 0..15 });
    run_event(&mut t, 2, RunEvent::Message(kvero_core::driver::Message { level: MessageLevel::Info, text: "working".into(), rows_affected: None }));
    assert_eq!(t.view(), View::Stale);
    assert!(t.stale().is_some());

    give_result(&mut t, 2, 0, "b", &[7]);
    assert!(t.stale().is_none(), "the run's own result replaced it");
    assert_eq!(t.view(), View::Result(0));
    assert_eq!(t.current_result().map(|r| r.name.as_str()), Some("u"));
    end_run(&mut t, 2, Summary { result_sets: 1, rows: 1, ..Summary::default() });
    assert!(t.stale().is_none());
    assert_eq!(t.view(), View::Result(0));
}

/// S20: a run that ends without a result set (an error, a cancel, a statement with no rows)
/// drops the stale result as it ends, and the messages say how it ended.
#[test]
fn a_run_without_a_result_set_drops_the_stale_result_as_it_ends() {
    let error = DbError::new(kvero_core::driver::Stage::Query, "no such table: u");
    let endings = [
        ("an error", Summary { error: Some(error), ..Summary::default() }, "no such table: u"),
        ("a cancel", Summary { cancelled: true, ..Summary::default() }, "Cancelled."),
        ("no rows", Summary { rows_affected: Some(2), ..Summary::default() }, "Finished in"),
    ];
    for (what, summary, says) in endings {
        let mut t = tab_with_a_result();
        start_run(&mut t, 2, "UPDATE u SET b = 1");
        assert!(t.stale().is_some(), "{what}");
        end_run(&mut t, 2, summary);
        assert!(t.stale().is_none(), "{what}: dropped");
        assert!(t.results().is_empty(), "{what}");
        assert_eq!(t.view(), View::Messages, "{what}");
        assert!(t.messages().lines.iter().any(|l| l.text.contains(says)), "{what}: {:?}", t.messages().lines);
    }
}

/// S20: a second run that starts while the first has not given a result yet keeps the same
/// stale result (it is still the last one any run gave); the first run's late end does not
/// drop it, and the second run's first result set replaces it.
#[test]
fn a_second_run_keeps_the_result_the_first_kept() {
    let mut t = tab_with_a_result();
    start_run(&mut t, 2, "SELECT b FROM u");
    let kept = stale_label(&t);
    start_run(&mut t, 3, "SELECT c FROM v");
    assert_eq!(t.view(), View::Stale);
    assert_eq!(stale_label(&t), kept, "still the result of run 1");
    assert!(t.results().is_empty());
    end_run(&mut t, 2, Summary { cancelled: true, ..Summary::default() });
    assert_eq!(stale_label(&t), kept, "the end of a run that no longer shows changes nothing");
    give_result(&mut t, 3, 0, "c", &[1]);
    assert!(t.stale().is_none());
    assert_eq!(t.current_result().map(|r| r.name.as_str()), Some("v"));
}

/// S20: only a result that shows is kept. A run started over the messages starts on the
/// messages, as before; an MCP tab keeps its results live and has none stale; a switch to
/// another connection drops the stale result with the rest of the output.
#[test]
fn only_a_result_that_shows_is_kept() {
    let mut t = tab_with_a_result();
    t.output.view = View::Messages;
    start_run(&mut t, 2, "SELECT b FROM u");
    assert!(t.stale().is_none());
    assert_eq!(t.view(), View::Messages);

    let mut mcp = QueryTab::new(2, TabKind::Mcp, Connection::new(Engine::Sqlite));
    start_run(&mut mcp, 1, "SELECT a FROM t");
    give_result(&mut mcp, 1, 0, "a", &[1]);
    end_run(&mut mcp, 1, Summary { result_sets: 1, ..Summary::default() });
    start_run(&mut mcp, 2, "SELECT b FROM u");
    assert!(mcp.stale().is_none());
    assert_eq!(mcp.results().len(), 1, "an MCP tab keeps its earlier results, live");

    let mut t = tab_with_a_result();
    start_run(&mut t, 2, "SELECT b FROM u");
    t.switch_to(Connection::new(Engine::Sqlite));
    assert!(t.stale().is_none());
    assert_eq!(t.view(), View::Messages);
}

/// Only what is there shows: a result the tab has, the stale result while it is kept, or the
/// messages. Why no result is there to act on follows what shows; for an action about the
/// tab's result ([`QueryTab::subject`]), whether the stale one is kept.
#[test]
fn only_what_is_there_shows() {
    let mut t = tab_with_a_result();
    assert!(!t.show(View::Result(1)), "no second result");
    assert!(!t.show(View::Stale), "nothing is stale");
    assert_eq!(t.view(), View::Result(0));
    assert_eq!(t.current_index(), Ok(0));

    start_run(&mut t, 2, "SELECT b FROM u");
    assert_eq!(t.current_index(), Err(NoResult::Stale));
    assert!(!t.show(View::Result(0)), "the result went stale");
    assert_eq!(t.view(), View::Stale);
    assert!(t.show(View::Messages));
    assert_eq!(t.current_index(), Err(NoResult::None));
    assert_eq!(t.subject().err(), Some(NoResult::Stale), "the stale one is kept, under the messages");
    assert!(t.show(View::Stale));

    end_run(&mut t, 2, Summary { cancelled: true, ..Summary::default() });
    assert!(!t.show(View::Stale), "it went as the run ended");
    assert_eq!(t.view(), View::Messages);
    assert_eq!(t.subject().err(), Some(NoResult::None));
    assert_eq!(NoResult::None.note("pin", "Run a query first"), "Run a query first");
    assert_eq!(NoResult::Stale.note("pin", "Run a query first"), stale_note("pin"));
}

/// Run `run` gives result set `set`: integer columns `x` and `y`, with `rows`, complete.
fn give_pairs(t: &mut QueryTab, run: RunId, set: u32, rows: &[(i64, i64)]) {
    use kvero_core::driver::{Column, ColumnKind};
    use kvero_core::result::ChunkBuilder;
    let columns: Vec<Column> = vec![Column::new("x", "int", ColumnKind::Integer), Column::new("y", "int", ColumnKind::Integer)];
    run_event(t, run, RunEvent::Columns { set, columns: columns.into() });
    let mut b = ChunkBuilder::new(2);
    for (x, y) in rows {
        b.push_i64(*x);
        b.push_i64(*y);
        b.end_row();
    }
    run_event(t, run, RunEvent::Rows { set, chunk: std::sync::Arc::new(b.take().unwrap()) });
    run_event(t, run, RunEvent::ResultState { set, state: ResultState::Complete, note: None });
}

/// A re-run keeps no result of the run before alive, only the charts drawn of them: the
/// result of the same statement compares its chart with it, and what is left when the run ends
/// goes.
#[test]
fn a_re_run_keeps_only_the_chart_before() {
    let sql = "SELECT x, y FROM t";
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Sqlite));
    start_run(&mut t, 1, sql);
    give_pairs(&mut t, 1, 0, &[(1, 2), (2, 3)]);
    end_run(&mut t, 1, Summary { result_sets: 1, rows: 2, ..Summary::default() });
    let chart = crate::results::chart::TabChart::default();
    let r = t.current_result_mut().unwrap();
    r.chart.show(true);
    r.sync_chart(chart.clone(), false);
    assert!(r.chart.drawn_chart().is_some());

    start_run(&mut t, 2, sql);
    assert_eq!(t.output.before.len(), 1, "the chart drawn, not the result");
    give_pairs(&mut t, 2, 0, &[(1, 4), (2, 5)]);
    assert!(t.output.before.is_empty(), "taken by the result of the same statement");
    let r = t.current_result_mut().unwrap();
    r.chart.show(true);
    r.sync_chart(chart, false);
    assert!(r.chart.can_compare());
    end_run(&mut t, 2, Summary { result_sets: 1, rows: 2, ..Summary::default() });

    // The result that stays on screen keeps its chart, a copy goes along; nothing is left past
    // the end of the run.
    start_run(&mut t, 3, "SELECT 1");
    assert_eq!(t.output.before.len(), 1);
    assert!(t.stale().is_some());
    end_run(&mut t, 3, Summary::default());
    assert!(t.output.before.is_empty());
}

/// A SQL statement reads the hint comment on the line after it, and the statement after that
/// line does not, though the splitter gives it the comments before it.
#[test]
fn a_hint_between_statements_is_the_first_ones() {
    let sql = "select region, n from a;\n-- render barchart\nselect ts, v from b;";
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Sqlite));
    start_run(&mut t, 1, sql);
    let pieces: Vec<_> =
        kvero_core::sql::split(kvero_core::sql::Dialect::Sqlite, sql).into_iter().filter(|p| p.kind == kvero_core::sql::PieceKind::Statement).collect();
    assert!(sql[pieces[1].sql.clone()].starts_with("-- render"), "the second statement starts with the comment");
    for (i, p) in pieces.iter().enumerate() {
        run_event(&mut t, 1, RunEvent::StatementStarted { index: i, range: p.sql.clone() });
        give_pairs(&mut t, 1, i as u32, &[(1, 2)]);
    }
    let hints: Vec<Option<String>> = t.results().iter().map(|r| r.set.render().map(|h| h.visualization.clone())).collect();
    assert_eq!(hints, [Some("barchart".to_string()), None]);
}

/// The chart hints of the tab's results, by their names.
fn hints_of(t: &QueryTab) -> Vec<Option<&str>> {
    t.results().iter().map(|r| r.set.render().map(|h| h.visualization.as_str())).collect()
}

/// A SQL Server batch's results read the batch's hint as they come. Once the batch is done
/// and each of its statements made one result, each reads its own statement's hint, which
/// "Write the chart into the query" writes for that statement; the chart takes it.
#[test]
fn a_narrowed_batch_reads_each_statements_hint() {
    let sql = "SELECT x, y FROM a;\n-- render piechart\nSELECT x, y FROM b\n-- render barchart\nGO\nSELECT x, y FROM c";
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Mssql));
    start_run(&mut t, 1, sql);
    let batches: Vec<_> = query::batches(Engine::Mssql, sql).into_iter().filter(|b| b.command.is_none()).collect();
    assert_eq!(batches.len(), 2);
    run_event(&mut t, 1, RunEvent::StatementStarted { index: 0, range: batches[0].sql.clone() });
    give_pairs(&mut t, 1, 0, &[(1, 2)]);
    give_pairs(&mut t, 1, 1, &[(1, 2)]);
    assert_eq!(hints_of(&t), [Some("barchart"), Some("barchart")], "the batch's");
    run_event(&mut t, 1, RunEvent::StatementDone { index: 0, summary: Summary { result_sets: 2, ..Summary::default() } });
    assert_eq!(hints_of(&t), [Some("piechart"), Some("barchart")], "each statement's");
    assert_eq!(t.results()[0].sql, "SELECT x, y FROM a");
    run_event(&mut t, 1, RunEvent::StatementStarted { index: 1, range: batches[1].sql.clone() });
    give_pairs(&mut t, 1, 2, &[(1, 2)]);
    assert_eq!(hints_of(&t), [Some("piechart"), Some("barchart"), None], "the hint before `GO` is the batch's before");
}

/// Ctrl+Enter sends the statement without the comment lines after it, which hold its hint: its
/// result reads the hint in the editor's text around it, while that is the text it ran from.
/// Once the text changed, only the run's own text is known to be what ran.
#[test]
fn ctrl_enter_reads_the_hint_in_the_editor_while_it_is_unchanged() {
    use kvero_ui::widgets::textfield::Pos;
    let text = "SELECT x, y FROM a;\n-- render piechart\n";
    for edited in [false, true] {
        let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Sqlite));
        t.editor.set_text(text);
        t.editor.field_mut().set_cursor(Pos { line: 0, index: 0 });
        let run = t.run_text(false).unwrap();
        assert!(!run.sql.contains("render"), "{:?}", run.sql);
        let Split::Single { batches } = &run.split else { panic!("{:?}", run.split) };
        let range = batches.last().unwrap().sql.clone();
        t.sent(1, run);
        run_event(&mut t, 1, RunEvent::Started);
        if edited {
            t.editor.field_mut().set_cursor(Pos { line: 2, index: 0 });
            t.editor.insert("x");
        }
        run_event(&mut t, 1, RunEvent::StatementStarted { index: 0, range });
        give_pairs(&mut t, 1, 0, &[(1, 2)]);
        assert_eq!(hints_of(&t), [(!edited).then_some("piechart")], "edited: {edited}");
        assert_eq!(t.run.hints.as_ref().map(HashMap::len), Some(1), "the one statement's hint is kept, not the editor's text cut");
    }
}

/// A run keeps the chart hints of the statements its results can come from, one for each, and
/// not the cut of its text they were read from, which holds a token for about every two bytes:
/// a run from a large text holds no more than that while its rows page in. A statement it did
/// not foresee reads its hint all the same, from a cut made for it alone.
#[test]
fn a_run_keeps_its_statements_hints_not_their_tokens() {
    let columns = (0..40).map(|k| format!("c{k}")).collect::<Vec<_>>().join(", ");
    let mut sql: String = (0..50).map(|i| format!("select {columns} from t{i};\n")).collect();
    sql.push_str("-- render barchart\n");
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::Sqlite));
    start_run(&mut t, 1, &sql);
    let batches = query::batches(Engine::Sqlite, &sql);
    assert_eq!(batches.len(), 50);
    for (set, i) in [0, 49].into_iter().enumerate() {
        run_event(&mut t, 1, RunEvent::StatementStarted { index: i, range: batches[i].sql.clone() });
        give_pairs(&mut t, 1, set as u32, &[(1, 2)]);
    }
    assert_eq!(hints_of(&t), [None, Some("barchart")]);
    let kept = t.run.hints.as_ref().expect("read at the first result");
    let tokens = kvero_core::sql::tokenize(kvero_core::sql::Dialect::Sqlite, &sql).len();
    assert_eq!(kept.len(), 50, "one for each statement, of {tokens} tokens");
    assert!(tokens > 100 * kept.len());
    let whole = t.run.hint(Engine::Sqlite, &t.editor, 0..sql.len());
    assert_eq!(whole.map(|h| h.visualization.clone()).as_deref(), Some("barchart"), "not foreseen");
    assert_eq!(t.run.hints.as_ref().map(HashMap::len), Some(50), "and not kept");
    end_run(&mut t, 1, Summary { result_sets: 2, ..Summary::default() });
    assert!(t.run.hints.is_none(), "dropped at the run's end");
}

/// A semantic error explained again with nothing more to say of the name (the schema says
/// otherwise now) takes back the hint and the rewrite said before.
#[test]
fn explained_again_without_a_hint_the_one_before_goes() {
    use kvero_core::kql::classic::Naming;
    use kvero_core::kql::unresolved::{Help, Hint};
    let mut t = QueryTab::new(1, TabKind::User { proposed: false }, Connection::new(Engine::AzureLogs));
    let sql = "requests | take 1";
    t.editor.set_text(sql);
    let version = Some(t.editor.field().version());
    t.sent(1, RunText { sql: sql.to_string(), offset: 0, version, split: Split::Batches, range: None });
    run_event(&mut t, 1, RunEvent::Started);
    let message = "Semantic error: 'take' operator: Failed to resolve table or column expression named 'requests'";
    let error = DbError::new(kvero_core::driver::Stage::Query, message);
    end_run(&mut t, 1, Summary { error: Some(error), ..Summary::default() });
    let lines = |t: &QueryTab| t.output.messages.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    assert_eq!(lines(&t).len(), 1, "{:?}", lines(&t));

    let hint = Hint::Called { name: "AppRequests".into(), naming: Naming::Workspace };
    let help = Help { name: "requests".into(), place: Some(0..8), hint: Some(hint), rewrite: Some((0..8, "AppRequests".into())) };
    t.explain_unresolved(Some(&help), true);
    assert_eq!(lines(&t).len(), 2, "the hint: {:?}", lines(&t));
    assert_eq!(t.rewrite_offered(), Some(Naming::Workspace));

    let help = Help { hint: None, rewrite: None, ..help };
    t.explain_unresolved(Some(&help), false);
    assert_eq!(lines(&t).len(), 1, "the hint went: {:?}", lines(&t));
    assert_eq!(t.rewrite_offered(), None);
    t.explain_unresolved(None, false);
    assert_eq!(lines(&t).len(), 1, "nothing more goes: {:?}", lines(&t));
}

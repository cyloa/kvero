//! The history: searched, in the sidebar, and what it must hold before a tab closes without
//! asking (B72).

use super::*;

/// Every run is recorded; Ctrl+R searches this connection's history, Ctrl+Shift+R every one's;
/// Enter inserts, Ctrl+Enter opens a new tab on the run's connection.
#[test]
fn history_search() {
    let conns = format!("{}{}", sqlite_conn("a", "Orders DB", "a.sqlite", ""), sqlite_conn("b", "CRM", "b.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    sqlite_file(r.dir.path(), "b.sqlite");
    r.run_to_end("SELECT 1 AS one");
    r.run_to_end("SELECT 'orders' AS what, 2 AS n UNION ALL SELECT 'x', 3");
    r.run_to_end("SELECT nope");
    r.chord("p", M::CONTROL);
    r.type_text("crm");
    r.key(NamedKey::Enter, M::CONTROL);
    r.run_to_end("SELECT 'from crm' AS c");

    // This connection's only.
    r.chord("r", M::CONTROL);
    let h = r.modal::<HistoryView>();
    let items: Vec<(String, String)> = h.palette.results().map(|(it, _)| (it.text.clone(), it.secondary.clone())).collect();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "SELECT 'from crm' AS c");
    assert!(items[0].1.starts_with("1 row · just now"), "{items:?}");
    r.key(NamedKey::Escape, NONE);

    // Every connection's, ranked as typed; Enter inserts at the caret.
    r.editor_mut(1).set_text("");
    r.chord("R", M::CONTROL | M::SHIFT);
    let h = r.modal::<HistoryView>();
    assert_eq!(h.palette.results().count(), 4);
    let failed = h.palette.results().find(|(it, _)| it.text == "SELECT nope").unwrap().0;
    assert!(failed.secondary.starts_with("Orders DB · failed"), "{failed:?}");
    r.type_text("orders union");
    let h = r.modal::<HistoryView>();
    let first = h.palette.results().next().unwrap().0.clone();
    assert!(first.text.starts_with("SELECT 'orders'"), "{first:?}");
    assert!(first.secondary.contains("2 rows"), "{first:?}");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab().editor().text(), "SELECT 'orders' AS what, 2 AS n UNION ALL SELECT 'x', 3");
    assert_eq!(r.focused(), Focus::Editor);

    // Ctrl+Enter: a new tab on the connection it ran on.
    r.chord("R", M::CONTROL | M::SHIFT);
    r.type_text("select 1");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tabs().len(), 3);
    assert_eq!(r.tab().connection().id, "a");
    assert_eq!(r.tab().editor().text(), "SELECT 1 AS one");
}

/// A statement too long for its line is found by text past the line, in this connection's
/// history and, with the connection's name, in every connection's; Enter inserts all of it.
/// The palette holds only the lines: the whole statements are looked through in the file, on
/// the palette's thread, and the one chosen is read whole as it is (B71). Text near the end of
/// a statement of 64 KB is found too.
#[test]
fn history_search_matches_past_the_shown_line() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    let long = format!("SELECT '{}' AS padding,\n       'zqxneedle' AS tail", "a".repeat(250));
    r.run_to_end(&long);
    let large = format!("SELECT '{}' AS padding, 'DeepNeedle' AS tail", "b".repeat(64 * 1024));
    r.run_to_end(&large);
    r.run_to_end("SELECT 2 AS other");
    let found = |r: &mut Rig| -> Vec<(String, Vec<usize>)> {
        r.history_searched();
        let h = r.modal::<HistoryView>();
        h.palette.results().map(|(it, marks)| (it.text.clone(), marks.to_vec())).collect()
    };

    r.chord("r", M::CONTROL);
    assert!(r.modal::<HistoryView>().palette.results().all(|(it, _)| it.text.chars().count() <= 241), "lines only");
    r.type_text("zqxneedle");
    let shown = found(&mut r);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].0.starts_with("SELECT 'aaa") && shown[0].0.ends_with('…'), "{shown:?}");
    assert!(!shown[0].0.contains("zqxneedle") && shown[0].1.is_empty(), "the line does not show it: {shown:?}");
    r.key(NamedKey::Escape, NONE);

    // 64 KB in, folded as the query has no capital; then with one, compared as written.
    r.chord("r", M::CONTROL);
    r.type_text("deepneedle");
    let shown = found(&mut r);
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert!(shown[0].0.starts_with("SELECT 'bbb"), "{shown:?}");
    r.type_text("X");
    assert!(found(&mut r).is_empty(), "no X after it");
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::Home, NONE);
    r.type_text("D");
    r.key(NamedKey::Delete, NONE);
    assert_eq!(r.modal::<HistoryView>().palette.query(), "Deepneedle");
    assert!(found(&mut r).is_empty(), "a capital compares case: the statement has DeepNeedle");
    r.editor_mut(0).set_text("");
    r.key(NamedKey::Escape, NONE);
    r.chord("r", M::CONTROL);
    r.type_text("DeepNeedle");
    assert_eq!(found(&mut r).len(), 1);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), large, "chosen, it is read whole");

    r.chord("R", M::CONTROL | M::SHIFT);
    r.type_text("zqxneedle orders");
    assert_eq!(found(&mut r).len(), 1);
    r.editor_mut(0).set_text("");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), long);
}

/// The sidebar's history is the active tab's connection's, newest first and read again after
/// each run; Enter inserts a statement at the caret, Ctrl+Enter opens it in a new tab.
#[test]
fn history_in_the_sidebar() {
    use kvero::sidebar::Row;
    let conns = format!("{}{}", sqlite_conn("a", "Orders DB", "a.sqlite", ""), sqlite_conn("b", "CRM", "b.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    sqlite_file(r.dir.path(), "b.sqlite");
    assert!(r.sidebar().rows.contains(&Row::Note(kvero::sidebar::Note::NoHistory)));
    r.run_to_end("SELECT 1 AS one");
    r.run_to_end("SELECT nope");
    let shown = |r: &Rig| -> Vec<i64> { r.sidebar().rows.iter().filter_map(|x| if let Row::History(id) = x { Some(*id) } else { None }).collect() };
    let ids = shown(&r);
    assert_eq!(ids.len(), 2, "{:?}", r.sidebar().rows);
    assert!(ids[0] > ids[1], "newest first");

    // Another connection's tab has its own, still empty.
    r.chord("p", M::CONTROL);
    r.type_text("crm");
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(shown(&r).is_empty());
    r.chord("1", M::CONTROL);
    assert_eq!(shown(&r), ids);

    // Enter on the older one inserts it into the editor.
    r.editor_mut(0).set_text("");
    r.sidebar_select(Row::History(ids[1]));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT 1 AS one");
    assert_eq!(r.focused(), Focus::Editor);
    r.sidebar_select(Row::History(ids[0]));
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tabs().len(), 3);
    assert_eq!(r.tabs().active_index(), 1, "the new tab comes right after the one that showed");
    assert_eq!((r.tab().connection().id.as_str(), r.tab().editor().text().as_str()), ("a", "SELECT nope"));

    // The sidebar keeps each statement as its line only: one cut there, over lines of its own,
    // is read whole from the file when it is opened.
    let long = format!("SELECT\n  '{}' AS padding\nFROM (SELECT 1) AS zqxneedle", "a".repeat(400));
    r.run_to_end(&long);
    let newest = shown(&r)[0];
    r.active_editor_mut().set_text("");
    r.sidebar_select(Row::History(newest));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), long);
}

/// Ctrl+Enter (with `mods`, as Ctrl+Shift+Enter), and waits for the run to end.
fn run_key(r: &mut Rig, mods: M) {
    let before = r.tab().run_id();
    r.key(NamedKey::Enter, mods);
    r.pump_until("the run to start", move |a| a.tabs().active().run_id() != before);
    r.wait_run();
}

/// B72: an untitled tab's text is only in the tab, which closing it says (only Ctrl+Shift+T
/// brings it back), unless the history holds all of it as it is now. Having run something is
/// not enough: text typed after the run, or a statement the run left out, is not held. Text
/// that ran as it is (whole, or a statement at a time, edits taken back) and text saved to a
/// file are.
#[test]
fn text_the_history_does_not_hold_is_only_in_its_tab() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 1");
    run_key(&mut r, M::CONTROL);
    assert!(!r.text_only_here(), "the text ran as it is; {:?}", r.notice());
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);

    // Typed after the run: asked about until it ran too.
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 1");
    run_key(&mut r, M::CONTROL);
    r.type_text(";\nSELECT 'typed after the run'");
    assert_eq!(r.tab().editor().text(), "SELECT 1;\nSELECT 'typed after the run'");
    assert!(r.text_only_here(), "the new statement is in neither the history nor a file");
    assert_eq!(r.tabs().len(), 2);
    run_key(&mut r, M::CONTROL);
    assert_eq!(r.tab().run_sql(), Some("SELECT 'typed after the run'"));
    assert!(!r.text_only_here(), "each statement ran as it is now");
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);

    // A run of one statement keeps only that one; running all keeps the rest, also after an
    // edit is taken back.
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 2;\nSELECT 3;");
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(0, 0));
    run_key(&mut r, M::CONTROL);
    assert_eq!(r.tab().run_sql(), Some("SELECT 2"));
    assert!(r.text_only_here(), "SELECT 3 never ran");
    run_key(&mut r, M::CONTROL | M::SHIFT);
    assert_eq!(r.tab().run_sql(), Some("SELECT 2;\nSELECT 3;"));
    r.type_text("x");
    assert!(r.text_only_here(), "edited since");
    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), "SELECT 2;\nSELECT 3;");
    assert!(!r.text_only_here(), "as it ran again");
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);

    // Saved to a file: kept there, though it never ran.
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 'saved, never run'");
    r.chord("S", M::CONTROL | M::SHIFT);
    assert!(r.top::<PathPrompt>().is_some(), "the save dialog");
    let path = format!("{}/kept.sql", r.dir.path().display());
    set_path(&mut r, &path);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert!(!r.text_only_here(), "saved");
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);
}

/// B72: text that ran before the app was started again is in the history, though the tab that
/// comes back with the session does not know it ran: the history is asked, and holds all of
/// the text as it is. Text it does not hold (typed after the run) is only in the tab. Every
/// restored untitled tab counted as holding text of its own.
#[test]
fn a_restored_tab_asks_the_history() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 1;\nSELECT 2;");
    run_key(&mut r, M::CONTROL | M::SHIFT);
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 3;");
    run_key(&mut r, M::CONTROL);
    r.type_text("\nSELECT 'typed after the run';");
    r.save_session();

    let mut app = r.next_run();
    let tab_with = |app: &Rig, text: &str| app.tabs().iter().position(|t| t.editor().text() == text).unwrap_or_else(|| panic!("a tab has {text:?}"));
    let ran = tab_with(&app, "SELECT 1;\nSELECT 2;");
    app.chord(&(ran + 1).to_string(), M::CONTROL);
    assert!(!app.text_only_here(), "the history holds it");
    app.chord("w", M::CONTROL);
    assert!(app.tabs().iter().all(|t| t.editor().text() != "SELECT 1;\nSELECT 2;"), "closed");
    let typed = tab_with(&app, "SELECT 3;\nSELECT 'typed after the run';");
    app.chord(&(typed + 1).to_string(), M::CONTROL);
    assert!(app.text_only_here(), "the history does not hold what was typed after the run");
}

/// B72: the history file is asked by the hashes of the tab's texts, so a text that ran on
/// another connection, or before thousands of later runs, counts as kept. It did not when the
/// text was not in the last 2,000 entries of the tab's connection. Text that never ran is only
/// in the tab.
#[test]
fn the_history_finds_text_that_ran_long_ago_or_on_another_connection() {
    let conns = format!("{}{}", sqlite_conn("a", "A", "a.sqlite", ""), sqlite_conn("b", "B", "b.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    r.type_text("SELECT 'on b';\nSELECT 'long ago';");
    r.chord("t", M::CONTROL);
    r.type_text("SELECT 'on b';\nSELECT 'never ran';");
    r.save_session();
    {
        // The runs of an earlier start of the app, as its engine recorded them.
        let mut h = History::open(&history_path(r.dir.path()), HistoryLimits::default()).unwrap();
        let run = |connection: &str, sql: String| NewHistoryEntry {
            time: SystemTime::now(),
            connection: connection.into(),
            dialect: kvero_core::driver::Engine::Sqlite,
            sql,
            duration: Duration::ZERO,
            rows: 1,
            error: None,
            source: HistorySource::User,
            range: None,
        };
        h.record(&run("a", "SELECT 'long ago'".into())).unwrap();
        h.record(&run("b", "SELECT 'on b';".into())).unwrap();
        for i in 0..2100 {
            h.record(&run("a", format!("SELECT {i}"))).unwrap();
        }
    }

    let mut app = r.next_run();
    let tab_with = |app: &Rig, text: &str| app.tabs().iter().position(|t| t.editor().text() == text).unwrap_or_else(|| panic!("a tab has {text:?}"));
    let never = tab_with(&app, "SELECT 'on b';\nSELECT 'never ran';");
    app.chord(&(never + 1).to_string(), M::CONTROL);
    assert!(app.text_only_here(), "the history does not hold the statement that never ran");
    let ran = tab_with(&app, "SELECT 'on b';\nSELECT 'long ago';");
    app.chord(&(ran + 1).to_string(), M::CONTROL);
    assert!(!app.text_only_here(), "the history holds each statement");
    app.chord("w", M::CONTROL);
    assert!(app.tabs().iter().all(|t| t.editor().text() != "SELECT 'on b';\nSELECT 'long ago';"), "closed");
}

/// B72: a run the history did not record (it has no file, or writing to it failed) does not
/// count as keeping the text.
#[test]
fn a_run_the_history_did_not_record_keeps_nothing() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    r.type_text("SELECT 1");
    r.key(NamedKey::Enter, M::CONTROL);
    let run = last_run(&rec, tab);
    r.run_of(tab, run).send(&mut r, RunEvent::Started);
    r.run_of(tab, run).send(&mut r, RunEvent::Done { summary: Summary::default(), recorded: false });
    assert!(r.text_only_here());
    r.key(NamedKey::Enter, M::CONTROL);
    let run = last_run(&rec, tab);
    r.run_of(tab, run).send(&mut r, RunEvent::Started);
    r.run_of(tab, run).run_done(&mut r, Summary::default(), true);
    assert!(!r.text_only_here(), "recorded this time");
    r.chord("w", M::CONTROL);
}

/// B80: a run counts as kept only while the history file holds it. The file is capped by age
/// and size, and a handle that opens it (Ctrl+R, the sidebar, another instance) prunes it: the
/// tab counted a run as kept after it was gone. Run again, the text is held again.
#[test]
fn text_the_history_pruned_since_it_ran_is_only_in_its_tab() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("SELECT 'my untitled work'");
    // Another handle opens the file with limits that keep none of it.
    History::open(&history_path(r.dir.path()), HistoryLimits { max_bytes: 1, ..HistoryLimits::default() }).unwrap();
    assert!(r.text_only_here(), "the history no longer holds the text");
    r.run_to_end("SELECT 'my untitled work'");
    assert!(!r.text_only_here(), "recorded again");
    r.chord("w", M::CONTROL);
}

/// B79: the text is read in every dialect, and to MySQL `\!` and the rest of its line are a
/// client command after the statement, outside what the statement sends: with only `SELECT 1`
/// in the history, a SQLite tab with notes after a `\!` counted as kept.
#[test]
fn text_after_a_backslash_is_in_no_history() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    r.type_text("SELECT 1 \\! TODO: these notes never ran anywhere");
    r.save_session();
    {
        let mut h = History::open(&history_path(r.dir.path()), HistoryLimits::default()).unwrap();
        h.record(&NewHistoryEntry {
            time: SystemTime::now(),
            connection: "a".into(),
            dialect: kvero_core::driver::Engine::Sqlite,
            sql: "SELECT 1".into(),
            duration: Duration::ZERO,
            rows: 1,
            error: None,
            source: HistorySource::User,
            range: None,
        })
        .unwrap();
    }
    let mut app = r.next_run();
    assert!(app.text_only_here(), "the notes after `\\!` are in no history entry");
}

//! Pins: made from a result, joined in Local, shown while under way, refreshed, and asked about
//! where running their SQL again would do more than read.

use super::*;

/// Pin two results from two files, join them in a Local tab; refresh and drop.
#[test]
fn pins_join_in_local() {
    let conns = format!("{}{}", sqlite_conn("a", "Orders DB", "a.sqlite", ""), sqlite_conn("b", "CRM", "b.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    sqlite_file(r.dir.path(), "b.sqlite");
    r.run_to_end("CREATE TABLE orders (id INTEGER, customer_id INTEGER, total REAL);\nINSERT INTO orders VALUES (1, 10, 5.5), (2, 11, 7.0), (3, 10, 1.25);\nSELECT * FROM orders");
    assert_eq!(r.tab().results().len(), 1);
    r.key(NamedKey::Tab, M::CONTROL); // nothing to switch to: one tab
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal::<PinForm>();
    assert_eq!(p.name(), "orders");
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the first pin", |a| a.pins().iter().any(|p| p.name == "orders"));

    // The second database in a new tab from the switcher (Ctrl+Enter).
    r.chord("p", M::CONTROL);
    r.type_text("crm");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().connection().name, "CRM");
    r.run_to_end(
        "CREATE TABLE customers (id INTEGER, name TEXT);\nINSERT INTO customers VALUES (10, 'Müller GmbH'), (11, 'Acme');\nSELECT id, name FROM customers",
    );
    r.chord("P", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the second pin", |a| a.pins().len() == 2);
    let p = r.pins().iter().find(|p| p.name == "customers").unwrap();
    assert_eq!((p.rows, p.connection_name.as_str()), (2, "CRM"));
    assert!(r.sidebar().rows.contains(&kvero::sidebar::Row::Pin("customers".into())));

    // A Local tab joins them.
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tab().connection().id, kvero_engine::LOCAL_CONNECTION_ID);
    r.run_to_end("SELECT c.name, sum(o.total) AS total FROM orders o JOIN customers c ON c.id = o.customer_id GROUP BY c.name ORDER BY c.name");
    let t = r.tab();
    assert!(t.summary().unwrap().error.is_none(), "{:?}", t.summary());
    assert_eq!(t.results()[0].set.rows(), 2);
    let mut s = String::new();
    kvero_core::value::write_plain(t.results()[0].set.cell(1, 0).unwrap(), &mut s);
    assert_eq!(s, "Müller GmbH");

    // Pinning in Local says it is there already.
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.no_modal());
    assert!(r.notice().unwrap().contains("in Local already"));
}

/// With the messages showing, a pin is made of the last result, as an export or an upload is,
/// not of the first.
#[test]
fn a_pin_from_the_messages_takes_the_last_result() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("CREATE TABLE first_t (a INTEGER);\nCREATE TABLE last_t (b INTEGER);\nSELECT * FROM first_t;\nSELECT * FROM last_t;\nSELECT nope;");
    assert_eq!((r.tab().view(), r.tab().results().len()), (View::Messages, 2));
    r.chord("P", M::CONTROL | M::SHIFT);
    assert_eq!(r.modal::<PinForm>().name(), "last_t");
}

/// A pin shows in Local from the moment it is asked for, with how far it is, and stops there
/// on Delete. Local's schema loads with a Local tab and follows the pins; a connection's own
/// follows what its runs create. Untitled tabs are told apart by what they read from.
#[test]
fn pin_progress_and_schemas_that_follow() {
    use kvero::sidebar::Row;
    use kvero_engine::{LOCAL_CONNECTION_ID as LOCAL, PinStage};
    use kvero_ui::widgets::tree::Children;
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    assert_eq!(r.tab_labels(), [("untitled".to_string(), "Orders DB".to_string())]);
    r.run_to_end("CREATE TABLE orders (id INTEGER, total REAL);\nINSERT INTO orders VALUES (1, 5.5), (2, 7.0);\nSELECT * FROM orders");
    assert_eq!(r.tab_labels(), [("orders".to_string(), "Orders DB".to_string())]);
    // Under the Tables heading.
    r.pump_until("the schema after CREATE", |a| a.schema_of("a").is_some_and(|s| matches!(s.tree.top(), Children::Loaded(_)) && s.tree.shown().len() == 2));
    assert_eq!(shown(&r, "a"), ["Tables", "  orders"]);
    // Another table: the tree has it without F5.
    r.run_to_end("CREATE TABLE more (id INTEGER);\nSELECT * FROM orders");
    r.pump_until("the schema to follow", |a| a.schema_of("a").is_some_and(|s| s.tree.shown().len() == 3));
    assert_eq!(shown(&r, "a"), ["Tables", "  more", "  orders"]);

    // A Local tab: its tree is there before anything ran in it, empty.
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tab().connection().id, LOCAL);
    r.pump_until("Local's schema", |a| a.schema_of(LOCAL).is_some_and(|s| matches!(s.tree.top(), Children::Loaded(_))));
    assert!(shown(&r, LOCAL).is_empty());

    // Back on the first tab, a pin: Local's tree follows.
    r.key(NamedKey::Tab, M::CONTROL);
    assert_eq!(r.tab().connection().id, "a");
    r.chord("P", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the pin", |a| a.pins().iter().any(|p| p.name == "orders"));
    assert!(r.pinning().is_empty());
    r.pump_until("Local's schema to follow", |a| a.schema_of(LOCAL).is_some_and(|s| matches!(s.tree.top(), Children::Loaded(_)) && !s.tree.is_empty()));
    assert_eq!(shown(&r, LOCAL), ["Tables", "  orders"]);

    // A result that never ends, pinned: its row is in Local with the rows so far.
    r.editor_mut(0).set_text("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| {
        a.tabs()[0].session_state() == TabState::Paused && a.tabs()[0].results().first().is_some_and(|x| x.sql.contains("n(x)"))
    });
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal::<PinForm>();
    assert_eq!(p.name(), "n");
    r.key(NamedKey::Enter, NONE);
    r.pump_until("the pin to show", |a| !a.pinning().is_empty());
    assert!(r.sidebar().rows.contains(&Row::Pin("n".into())), "{:?}", r.sidebar().rows);
    assert_eq!(r.pinning()[0].connection_name, "Orders DB");
    r.pump_until("rows of the pin", |a| a.pinning().iter().any(|j| j.name == "n" && matches!(j.stage, PinStage::Rows(n) if n > 0)));
    assert!(!r.pins().iter().any(|p| p.name == "n"), "no table yet");

    // Enter on it says it is not there yet; Delete stops it.
    r.sidebar_select(Row::Pin("n".into()));
    r.key(NamedKey::Enter, NONE);
    assert!(r.notice().unwrap().contains("still being pinned"), "{:?}", r.notice());
    r.key(NamedKey::Delete, NONE);
    assert!(r.no_modal(), "no question for a pin under way");
    assert!(r.pinning()[0].cancelling);
    r.pump_until("the pin to stop", |a| a.pinning().is_empty());
    assert!(r.notice().unwrap().contains("was cancelled"), "{:?}", r.notice());
    assert!(!r.sidebar().rows.contains(&Row::Pin("n".into())));
    assert_eq!(r.pins().len(), 1);
}

/// H1: pinning, refreshing or fully exporting SQL that does more than read runs it again, so
/// pinning and refreshing ask first and export offers only the loaded rows; the SQL shows.
#[test]
fn running_a_write_again_asks_first() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("p", "ERP", "p.sqlite", "env = \"prod\"")).start() else { return };
    sqlite_file(r.dir.path(), "p.sqlite");
    // Each write on production is confirmed: Cancel has the focus, Right goes to the run, which
    // acts once the question has been up a moment.
    let run_confirmed = |r: &mut Rig, sql: &str| {
        let before = r.tab().run_id();
        r.active_editor_mut().set_text(sql);
        r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
        assert!(r.top::<Confirm>().is_some(), "a write on production asks first");
        r.key(NamedKey::ArrowRight, NONE);
        r.wait_armed();
        r.key(NamedKey::Enter, NONE);
        r.pump_until("the run to start", move |a| a.tabs().active().run_id() != before);
        r.wait_run();
    };
    run_confirmed(&mut r, "CREATE TABLE acc (id INTEGER, bal INTEGER);\nINSERT INTO acc VALUES (1, 100)");
    run_confirmed(&mut r, "UPDATE acc SET bal = bal + 1 RETURNING bal");
    let bal = |r: &Rig| {
        let mut s = String::new();
        kvero_core::value::write_plain(r.tab().results()[0].set.cell(0, 0).unwrap(), &mut s);
        s
    };
    assert_eq!(bal(&r), "101");
    // The pin form shows the SQL and says what it does; Enter is Cancel.
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal::<PinForm>();
    assert!(p.message().contains("UPDATE acc SET bal = bal + 1") && p.message().contains("production connection"), "{}", p.message());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal() && r.pinning().is_empty());
    // Export offers the loaded rows only.
    r.chord("e", M::CONTROL);
    let f = r.modal_mut::<ExportForm>();
    assert!(!f.full_offered() && f.message().contains("does more than read"), "{}", f.message());
    r.key(NamedKey::Escape, NONE);
    // Nothing ran again.
    r.run_to_end("SELECT bal FROM acc");
    assert_eq!(bal(&r), "101");

    // A pin whose SQL writes is asked about before a refresh runs it again.
    let Some(mut s) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = s.rec.clone();
    let pin = kvero_engine::PinInfo {
        name: "gone".into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: "DELETE FROM queue RETURNING *".into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    s.event(Event::Pins(vec![pin]));
    s.sidebar_select(kvero::sidebar::Row::Pin("gone".into()));
    s.key(NamedKey::ContextMenu, NONE);
    s.key(NamedKey::ArrowDown, NONE);
    s.key(NamedKey::ArrowDown, NONE);
    s.key(NamedKey::Enter, NONE);
    assert!(matches!(s.top::<Confirm>(), Some(Confirm::RefreshPins { .. })), "a question");
    assert!(s.confirm_dialog().body.plain().contains("DELETE FROM queue"));
    s.key(NamedKey::Escape, NONE);
    assert!(commands(&rec, "RefreshPins").is_empty());
    s.key(NamedKey::ContextMenu, NONE);
    s.key(NamedKey::ArrowDown, NONE);
    s.key(NamedKey::ArrowDown, NONE);
    s.key(NamedKey::Enter, NONE);
    s.confirm_with("Run them again");
    assert_eq!(commands(&rec, "RefreshPins").len(), 1);
}

/// B49: pinning to a name that is still being pinned is refused at the name, before anything is
/// sent: the pin under way keeps its row in Local, with its progress and its cancel.
#[test]
fn a_pin_under_way_keeps_its_name() {
    use kvero::sidebar::Row;
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    r.chord("P", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    r.pump_until("rows of the pin", |a| a.pinning().iter().any(|j| j.name == "n" && matches!(j.stage, kvero_engine::PinStage::Rows(n) if n > 0)));

    // The same name again, in another case too, pinned from the checkbox: the name takes the
    // keyboard.
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal_mut::<PinForm>();
    p.set_name("N");
    r.key(NamedKey::Tab, NONE);
    r.key(NamedKey::Enter, NONE);
    let p = r.modal::<PinForm>(); // the form stays open
    assert!(p.name_message().is_some_and(|m| m.contains("still being made")), "{:?}", p.name_message());
    assert_eq!(p.focused_field(), Some("Table name"));
    r.key(NamedKey::Escape, NONE);
    std::thread::sleep(Duration::from_millis(200));
    r.pump_now();
    assert!(r.pinning().iter().any(|j| j.name == "n"), "the pin under way keeps its row");

    r.sidebar_select(Row::Pin("n".into()));
    r.key(NamedKey::Delete, NONE);
    r.pump_until("the pin to stop", |a| a.pinning().is_empty());
    assert!(r.notice().unwrap().contains("was cancelled"), "its cancel still works: {:?}", r.notice());
}

/// A name refused when Pin is pressed from elsewhere in the form gives the name the keyboard,
/// so the user types the new one at once: none, and one SQLite or the app keeps for itself.
#[test]
fn a_refused_name_takes_the_keyboard() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "Orders DB", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end("SELECT 1 AS x");
    r.chord("P", M::CONTROL | M::SHIFT);
    for (name, problem) in [("", "a name is needed"), ("sqlite_x", "this name is reserved")] {
        r.modal_mut::<PinForm>().set_name(name);
        r.key(NamedKey::Tab, NONE);
        assert_eq!(r.modal::<PinForm>().focused_field(), Some("Trim trailing spaces"));
        r.key(NamedKey::Enter, NONE);
        let p = r.modal::<PinForm>();
        assert_eq!((p.name_message(), p.focused_field()), (Some(problem), Some("Table name")), "{name:?}");
    }
    r.key(NamedKey::Escape, NONE);
    assert!(r.pins().is_empty() && r.pinning().is_empty(), "nothing was pinned");
}

/// Opens the pin form on the active tab's result, names the pin `name` and presses Enter;
/// whether a Pin command went to the engine.
fn pin_as(r: &mut Rig, rec: &Recorder, name: &str) -> bool {
    let before = commands(rec, "Pin {").len();
    r.chord("P", M::CONTROL | M::SHIFT);
    let p = r.modal_mut::<PinForm>();
    p.set_name(name);
    r.key(NamedKey::Enter, NONE);
    if r.top::<PinForm>().is_some() {
        r.key(NamedKey::Escape, NONE);
    }
    commands(rec, "Pin {").len() > before
}

/// R4: a pin name is refused only while a pin of that name is under way. A refresh cancelled
/// during its first pin never reaches the second, a refused pin ends with `PinRefused`, and
/// neither leaves its name blocked, in any case.
#[test]
fn a_pin_name_is_free_again_after_a_refresh_or_a_refusal() {
    use kvero::sidebar::Row;
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).scripted() else { return };
    let rec = r.rec.clone();
    let tab = r.tabs()[0].id();
    r.editor_mut(0).set_text("SELECT n FROM t");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.last_run(tab).one_row(&mut r, true);
    let pin = |name: &str| kvero_engine::PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: "SELECT n FROM t".into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    };
    r.event(Event::Pins(vec![pin("first"), pin("second")]));

    // "Refresh all", cancelled during its first pin: the second is never begun.
    r.sidebar_select(Row::Local);
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(commands(&rec, "RefreshPins").len(), 1);
    r.event(Event::PinProgress { name: "first".into(), connection_name: "A".into(), stage: kvero_engine::PinStage::Connecting });
    r.event(Event::PinDone { name: "first".into(), end: JobEnd::Cancelled });
    r.event(Event::RefreshDone { refresh: last_refresh(&rec), end: JobEnd::Cancelled });
    r.focus(Focus::Editor);
    assert!(pin_as(&mut r, &rec, "second"), "the refresh never pinned it: the name is free");

    // That pin is refused by the engine: it ends there, and the name is free again.
    r.event(Event::PinRefused { name: "second".into(), error: DbError::new(Stage::Query, "refused") });
    assert!(pin_as(&mut r, &rec, "second"), "free after PinRefused");
    r.event(Event::PinRefused { name: "second".into(), error: DbError::new(Stage::Query, "refused") });
    assert!(pin_as(&mut r, &rec, "Second"), "in another case too");

    // Under way, it is refused at the name in any case.
    r.event(Event::PinProgress { name: "Second".into(), connection_name: "A".into(), stage: kvero_engine::PinStage::Connecting });
    assert!(!pin_as(&mut r, &rec, "second"), "a pin of that name is under way");
    r.event(Event::PinDone { name: "Second".into(), end: JobEnd::Done(1) });
    assert!(pin_as(&mut r, &rec, "second"), "free once it ended");
}

// ---------------------------------------------------------------------------------------------
// Pin refreshes and the Local query that runs after them.

fn pin(name: &str) -> PinInfo {
    PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: format!("SELECT * FROM {name}"),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    }
}

/// A Local tab with `sql` in its editor, and the pins `p1` and `p2` from A.
fn local_with_pins(sql: &str) -> Option<(Rig, TabId)> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    r.event(Event::Pins(vec![pin("p1"), pin("p2")]));
    r.switch_to("local");
    let tab = r.tab_id();
    assert_eq!(r.tab_of(tab).connection().id, kvero_engine::LOCAL_CONNECTION_ID);
    let i = r.tabs().active_index();
    r.editor_mut(i).set_text(sql);
    Some((r, tab))
}

/// "Refresh" from the sidebar's menu on `row`: all pins on Local, one on a pin.
fn refresh_from(r: &mut Rig, row: Row) {
    r.sidebar_select(row);
    r.key(NamedKey::ContextMenu, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    r.focus(Focus::Editor);
}

fn refreshes(r: &Rig) -> usize {
    r.count(|c| matches!(c, Command::RefreshPins { .. }))
}

/// "Refresh all" from a Local tab re-runs every pin, then the tab's query if every pin
/// refreshed: the app sends it once the refresh ended, as Run all sends it, and its results
/// carry its SQL.
#[test]
fn a_refresh_that_worked_runs_its_local_query() {
    use kvero_engine::{Delivery, Split};
    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1 JOIN p2 USING (id)") else { return };
    refresh_from(&mut r, Row::Local);
    assert_eq!(refreshes(&r), 1);
    for p in ["p1", "p2"] {
        r.event(Event::PinProgress { name: p.into(), connection_name: "A".into(), stage: PinStage::Running });
        r.event(Event::PinDone { name: p.into(), end: JobEnd::Done(1) });
    }
    assert!(r.sent_runs(tab).is_empty(), "the query waits for the refresh's end");
    r.refresh_done(0, Ok(()));
    assert_eq!(r.notice().unwrap_or_default(), "Pins refreshed");
    let sent = r.rec.0.lock().unwrap().iter().rev().find_map(|c| match c {
        Command::Run { tab: t, sql, delivery, split, range, .. } if *t == tab => Some((sql.clone(), *delivery, split.clone(), *range)),
        _ => None,
    });
    assert_eq!(sent, Some(("SELECT * FROM p1 JOIN p2 USING (id)".to_string(), Delivery::Grid, Split::Batches, None)));
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT * FROM p1 JOIN p2 USING (id)");
    run.select(&mut r, "id", &[1]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT * FROM p1 JOIN p2 USING (id)"]);
}

/// A Local tab switched to another connection while its refresh ran: once the refresh worked,
/// the Local query does not run there. It was written for Local, and on a production connection
/// its write would have run without the question every write there asks first.
#[test]
fn a_local_query_never_follows_its_tab_to_another_connection() {
    let conns = format!("{}{}", sqlite("a", "A"), sqlite_conn("p", "ERP", "p.sqlite", "env = \"prod\""));
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    r.event(Event::Pins(vec![pin("p1")]));
    r.switch_to("local");
    let tab = r.tab_id();
    let i = r.tabs().active_index();
    r.editor_mut(i).set_text("DELETE FROM p1 WHERE n = 1");
    refresh_from(&mut r, Row::Local);
    assert_eq!(refreshes(&r), 1);
    r.switch_to("ERP");
    assert_eq!(r.tab_of(tab).connection().id, "p");
    r.refresh_done(0, Ok(()));
    assert_eq!(r.notice().unwrap_or_default(), "Pins refreshed; the Local query did not run: its tab changed connection since");
    // Nothing of the refresh waits in the tab: the next run is the user's own.
    r.run_all("SELECT 2 AS n");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 2 AS n");
    run.select(&mut r, "n", &[2]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 2 AS n"]);
    assert_eq!(r.sent_runs(tab), ["SELECT 2 AS n"]);
}

/// The Local tab ran a query of the user's while its refresh ran: once the refresh worked, the
/// Local query asked with it does not follow. Sent while the user's query still runs, the
/// engine would refuse it with an error in the tab; once that query paused or ended, it would
/// give up or replace its result for the text the tab had before. The notice says it did not
/// run.
#[test]
fn a_local_query_never_runs_over_a_later_one() {
    for ended in [false, true] {
        let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
        refresh_from(&mut r, Row::Local);
        r.run_all("SELECT 2 AS n");
        let run = r.start(tab);
        run.select(&mut r, "n", &[2]);
        if ended {
            run.done(&mut r);
        }
        r.refresh_done(0, Ok(()));
        assert_eq!(r.sent_runs(tab), ["SELECT 2 AS n"], "ended: {ended}");
        assert_eq!(r.notice().unwrap_or_default(), "Pins refreshed; the Local query did not run: its tab ran another query since", "ended: {ended}");
        if !ended {
            run.done(&mut r);
        }
        assert_eq!(r.results(tab), ["SELECT 2 AS n"], "ended: {ended}");
        assert!(r.tab_of(tab).summary().is_some_and(|s| s.error.is_none()), "ended: {ended}");
    }
}

/// A Local tab whose run was sent and has not started when the refresh ends counts as one that
/// ran another query: the Local query does not queue up behind it.
#[test]
fn a_local_query_never_queues_behind_one_not_started() {
    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
    refresh_from(&mut r, Row::Local);
    r.run_all("SELECT 2 AS n");
    r.refresh_done(0, Ok(()));
    assert_eq!(r.sent_runs(tab), ["SELECT 2 AS n"]);
    assert_eq!(r.notice().unwrap_or_default(), "Pins refreshed; the Local query did not run: its tab ran another query since");
}

/// PLAN-APPINSIGHTS section 3: a pin of an Azure Monitor Logs result is made with the range its
/// result ran over, and a refresh makes the range as chosen fixed anew. Its line in Local and
/// the notice when it is done say the range it was sent with, as the status bar says a
/// result's: the two times in UTC, or "set in query".
#[test]
fn a_pin_says_the_time_range_it_was_sent_with() {
    use kvero::pins::describe;
    use kvero_core::driver::{AbsoluteRange, RunRange, TimeRange};
    let Some((mut r, _)) = local_with_pins("SELECT * FROM p1") else { return };
    refresh_from(&mut r, Row::Pin("p1".into()));
    let made = AbsoluteRange::parse("2026-12-03T08:00:00Z/2026-12-03T09:00:00Z");
    let range = RunRange { chosen: TimeRange::parse("PT1H").unwrap(), sent: made };
    let query = RunRange { chosen: TimeRange::Query, sent: None };
    r.event(Event::Pins(vec![PinInfo { range: Some(range), ..pin("p1") }, PinInfo { range: Some(query), ..pin("p2") }]));
    r.event(Event::PinDone { name: "p1".into(), end: JobEnd::Done(1) });
    assert_eq!(r.notice(), Some("Pinned p1: 1 rows in Local. Time range: 2026-12-03 08:00 – 2026-12-03 09:00 UTC"));
    let now = SystemTime::now();
    let lines: Vec<String> = r.pins().iter().map(|p| describe(p, now)).collect();
    assert_eq!(lines, ["1 rows · just now · 2026-12-03 08:00 – 2026-12-03 09:00 UTC", "1 rows · just now · set in query"]);
}

/// A refresh that failed never runs its Local query; the next run's results are its own.
#[test]
fn a_failed_refresh_never_runs_its_local_query() {
    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
    refresh_from(&mut r, Row::Local);
    r.refresh_done(0, Err(DbError::new(Stage::Tcp, "connection refused")));
    assert!(r.notice().unwrap_or_default().starts_with("Refresh failed: "), "{}", r.notice().unwrap_or_default());
    r.run_all("SELECT 2 AS n");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 2 AS n");
    run.select(&mut r, "n", &[2]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 2 AS n"]);
}

/// Two refreshes under way: "Refresh all" from the Local tab, then a refresh of `p2` alone.
/// The engine runs them side by side, so the second can end first. Here it works and the first
/// fails: the first's Local query never runs, and the next run's results are its own.
#[test]
fn a_refresh_ending_before_an_earlier_one_is_its_own_failure() {
    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
    refresh_from(&mut r, Row::Local);
    refresh_from(&mut r, Row::Pin("p2".into()));
    assert_eq!(refreshes(&r), 2);
    r.refresh_done(1, Ok(()));
    r.refresh_done(0, Err(DbError::new(Stage::Tcp, "connection refused")));
    r.run_all("SELECT 2 AS n");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 2 AS n");
    run.select(&mut r, "n", &[2]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 2 AS n"]);
}

/// As above, but the second refresh fails first and the first works: the first one's Local
/// query runs, and its results carry its SQL.
#[test]
fn a_refresh_failing_before_an_earlier_one_leaves_that_ones_query() {
    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
    refresh_from(&mut r, Row::Local);
    refresh_from(&mut r, Row::Pin("p2".into()));
    r.refresh_done(1, Err(DbError::new(Stage::Tcp, "connection refused")));
    r.refresh_done(0, Ok(()));
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT * FROM p1");
    run.select(&mut r, "id", &[1]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT * FROM p1"]);
}

/// The grid's menu pins the result that shows, as Ctrl+Shift+P does, with that key beside it.
/// A result of Local's own is there already: its menu has the way out of it instead.
#[test]
fn pinned_from_the_grids_menu() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).scripted() else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.select(&mut r, "one", &[1]);
    run.done(&mut r);
    let grid_menu = |r: &mut Rig| {
        let g = r.layout().grid;
        r.click(g.x + g.w / 2, g.y + g.h / 2, MouseButton::Right);
        r.menu_entries().into_iter().map(|it| (it.label, it.hint)).collect::<Vec<_>>()
    };
    let items = grid_menu(&mut r);
    assert!(items.contains(&("Pin into Local…".to_string(), "Ctrl+Shift+P".to_string())), "{items:?}");
    r.menu_pick("Pin into Local…");
    assert!(r.top::<PinForm>().is_some());

    let Some((mut r, tab)) = local_with_pins("SELECT * FROM p1") else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(tab);
    run.select(&mut r, "one", &[1]);
    run.done(&mut r);
    let items = grid_menu(&mut r);
    assert!(!items.iter().any(|(l, _)| l == "Pin into Local…") && items.iter().any(|(l, _)| l == "Upload to…"), "{items:?}");
}

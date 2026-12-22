//! Runs paired with their start in one tab, the events that come late for a run cancelled or a
//! session replaced, runs and opens the engine refused, and which part has the keyboard after a
//! run.

use super::*;

// ---------------------------------------------------------------------------------------------
// Runs paired with their start in one tab, and cancels with the events that come late.

fn error_at(message: &str, offset: usize) -> DbError {
    let mut e = DbError::new(Stage::Query, message);
    e.position = Some(SqlPosition::Offset(offset));
    e
}

// ---------------------------------------------------------------------------------------------
// Runs paired with their start, in one tab

/// Two runs sent before either started (Ctrl+Enter twice in a row): each start takes the run
/// sent first, so each result, message and error is that run's own. The second run's error is
/// marked in its own text, and the history's copy of the text as it is now lets the tab close
/// without asking.
#[test]
fn runs_sent_before_they_start_each_get_their_own_results() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT 1 AS one");
    r.run_all("SELECT nope FROM t");
    assert_eq!(r.sent_runs(tab), ["SELECT 1 AS one", "SELECT nope FROM t"], "the second goes while the first waits to start");

    let first = r.start(tab);
    assert_eq!(first.sql, "SELECT 1 AS one");
    first.select(&mut r, "one", &[1]);
    first.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 1 AS one"]);
    assert_eq!(r.rows(tab), [1]);
    assert!(r.messages(tab).iter().any(|m| m.starts_with("Finished in")), "{:?}", r.messages(tab));

    let second = r.start(tab);
    assert_eq!(second.sql, "SELECT nope FROM t");
    second.statement(&mut r, 0, 0..second.sql.len());
    let e = error_at("no such column: nope", 7);
    second.statement_done(&mut r, 0, Summary { error: Some(e.clone()), ..Summary::default() });
    second.failed(&mut r, e);
    assert!(r.results(tab).is_empty(), "the second run's start cleared the first one's results");
    let m = r.messages(tab);
    assert_eq!(m, ["Error at line 1, column 8: no such column: nope"], "only the second run's messages");
    let (from, _, what) = r.tab_of(tab).editor().error().expect("the error is marked in the editor");
    assert_eq!((from.line, from.index, what), (0, 7, "no such column: nope"));
    assert!(!r.text_only_here(), "the history holds the text as it is now");
}

/// Runs in two tabs at once, their events interleaved: each tab shows only its own run, the
/// background tab's end included.
#[test]
fn runs_in_two_tabs_keep_to_their_tab() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let one = r.tab_id();
    r.run_all("SELECT 1 AS one");
    r.chord("t", M::CONTROL);
    let two = r.tab_id();
    assert_ne!(one, two);
    r.run_all("SELECT 2 AS two");

    let b = r.start(two);
    let a = r.start(one);
    a.statement(&mut r, 0, 0..a.sql.len());
    b.statement(&mut r, 0, 0..b.sql.len());
    b.columns(&mut r, 0, &["two"]);
    a.columns(&mut r, 0, &["one"]);
    a.rows(&mut r, 0, &[1]);
    b.rows(&mut r, 0, &[2, 2]);
    a.result(&mut r, 0, ResultState::Complete);
    a.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 1, ..Summary::default() });
    a.done(&mut r);
    assert!(r.status().iter().any(|s| s.starts_with("running")), "the active tab still runs: {:?}", r.status());
    b.result(&mut r, 0, ResultState::Complete);
    b.statement_done(&mut r, 0, Summary { result_sets: 1, rows: 2, ..Summary::default() });
    b.done(&mut r);

    assert_eq!((r.results(one), r.rows(one)), (vec!["SELECT 1 AS one".to_string()], vec![1]));
    assert_eq!((r.results(two), r.rows(two)), (vec!["SELECT 2 AS two".to_string()], vec![2]));
    assert!(r.status().iter().any(|s| s == "2 rows"), "{:?}", r.status());
    for t in [one, two] {
        assert!(r.messages(t).iter().any(|m| m.starts_with("Finished in")), "{:?}", r.messages(t));
    }
}

/// A run sent while the last result is paused: the engine ends the paused run first (it is
/// the same task), so that run's last events come before the new run starts and are still its
/// own. The new run's results are then its own.
#[test]
fn a_run_after_a_paused_result_shows_its_own() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2, 3]);
    first.pause(&mut r, 0);
    assert!(r.status().iter().any(|s| s.starts_with("paused")), "{:?}", r.status());

    r.run_all("SELECT 2 AS two");
    assert_eq!(r.sent_runs(tab).len(), 2, "a paused result does not keep a run back");
    first.cancelled(&mut r, &[0]);
    assert_eq!(r.results(tab), ["SELECT n FROM big"], "the paused result stays until the next run starts");
    assert!(r.messages(tab).contains(&"Cancelled.".to_string()), "{:?}", r.messages(tab));

    let second = r.start(tab);
    assert_eq!(second.sql, "SELECT 2 AS two");
    second.select(&mut r, "two", &[2]);
    second.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 2 AS two"]);
    assert!(!r.messages(tab).contains(&"Cancelled.".to_string()), "{:?}", r.messages(tab));
}

/// A run that may change the schema loads the tree again once it ended. Sent while a result is
/// paused, the paused run's end comes first; that end is not the CREATE's.
#[test]
fn the_tree_loads_again_after_the_run_that_changed_it() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    r.schema_loaded("a");
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2, 3]);
    first.pause(&mut r, 0);

    r.run_all("CREATE TABLE t2 (x INTEGER)");
    first.cancelled(&mut r, &[0]);
    let loads = r.schema_loads("a");
    let second = r.start(tab);
    second.statement(&mut r, 0, 0..second.sql.len());
    second.statement_done(&mut r, 0, Summary::default());
    second.done(&mut r);
    assert!(r.schema_loads("a") > loads, "the tree loads again after the CREATE ended");
}

// ---------------------------------------------------------------------------------------------
// Cancel, then late events

/// Esc cancels the run under way. Its last events (rows already on their way, the cut-off
/// result, the end) are still its own; the next run's results, messages and summary are the
/// next run's.
#[test]
fn a_cancelled_runs_last_events_belong_to_it() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2]);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(r.count(|c| matches!(c, Command::Cancel { tab: t } if *t == tab)), 1);
    assert_eq!(r.notice().unwrap_or_default(), "Cancelling…");
    first.rows(&mut r, 0, &[3]);
    first.cancelled(&mut r, &[0]);
    assert_eq!(r.rows(tab), [3], "the rows that came are shown");
    assert!(r.messages(tab).contains(&"Cancelled.".to_string()), "{:?}", r.messages(tab));

    r.run_all("SELECT 2 AS two");
    let second = r.start(tab);
    second.select(&mut r, "two", &[2]);
    second.done(&mut r);
    assert_eq!((r.results(tab), r.rows(tab)), (vec!["SELECT 2 AS two".to_string()], vec![1]));
    let m = r.messages(tab);
    assert!(!m.contains(&"Cancelled.".to_string()) && m.iter().any(|l| l.starts_with("Finished in")), "{m:?}");
}

/// The tab moves to another connection while its run is under way: the engine cancels the run
/// on the old session, whose last events can come after the new session's first run started
/// (two tasks, one per session). They change nothing of the new run: not its results, its
/// messages or its end.
#[test]
fn a_replaced_sessions_last_run_events_stay_out_of_the_new_run() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{}", sqlite("a", "A"), sqlite("b", "B"))).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let old = r.start(tab);
    old.statement(&mut r, 0, 0..old.sql.len());
    old.columns(&mut r, 0, &["n"]);
    old.rows(&mut r, 0, &[1, 2]);

    r.switch_to("B");
    assert_eq!(r.tab_of(tab).connection().id, "b");
    assert_eq!(r.opens(tab), 2);
    r.tab_state(tab, TabState::NotConnected);
    r.run_all("SELECT 2 AS two");
    let new = r.begin(tab);
    r.tab_state(tab, TabState::Connecting);
    // The old session ends its run late: its rows, the cut-off result, its end.
    old.rows(&mut r, 0, &[3]);
    old.result(&mut r, 0, ResultState::Truncated);
    old.statement_done(&mut r, 0, Summary { cancelled: true, ..Summary::default() });
    old.run_done(&mut r, Summary { cancelled: true, ..Summary::default() }, true);
    r.login_ok(tab);
    r.tab_state(tab, TabState::Running);
    new.select(&mut r, "two", &[2, 2]);
    new.done(&mut r);

    assert_eq!((r.results(tab), r.rows(tab)), (vec!["SELECT 2 AS two".to_string()], vec![2]));
    let m = r.messages(tab);
    assert!(!m.contains(&"Cancelled.".to_string()) && m.iter().any(|l| l.starts_with("Finished in")), "{m:?}");
    assert!(r.status().iter().any(|s| s == "2 rows"), "{:?}", r.status());
}

// ---------------------------------------------------------------------------------------------
// Runs and opens the engine refused.

/// A run the engine refused never starts: its error shows in the tab and the notice, and the
/// next run's results carry their own SQL.
#[test]
fn a_refused_run_leaves_nothing_for_the_next_one() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("DELETE FROM t WHERE n = 1");
    r.refuse(tab, "a query is still running in this tab; cancel it first");
    assert!(r.messages(tab).iter().any(|m| m == "Error: a query is still running in this tab; cancel it first"), "{:?}", r.messages(tab));
    assert_eq!(r.notice().unwrap_or_default(), "a query is still running in this tab; cancel it first");
    r.run_all("SELECT 1 AS n");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 1 AS n");
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 1 AS n"]);
}

/// Pins the active tab's first result into Local, on the tab's session: the pin form, Enter.
fn pin_on_tab(r: &mut Rig) {
    r.chord("P", M::CONTROL | M::SHIFT);
    assert!(r.top::<PinForm>().is_some(), "the pin form; notice {:?}", r.notice());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.count(|c| matches!(c, Command::Pin { tab: Some(_), .. })), 1);
}

/// A pin queued on the tab's session, then two runs: the first is taken while the pin waits
/// (the tab is not busy yet), the second is refused because the pin has started meanwhile. So
/// the refusal comes before the first run starts. The first run's results carry its own SQL.
#[test]
fn a_refusal_while_an_earlier_run_waits_is_the_later_runs() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT 1 AS n");
    let run = r.start(tab);
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    pin_on_tab(&mut r);
    r.run_all("SELECT 'first' AS s");
    // The pin starts on the tab: busy from now on.
    r.tab_state(tab, TabState::Running);
    r.event(Event::PinProgress { name: "n".into(), connection_name: "A".into(), stage: PinStage::Running });
    r.run_all("SELECT 'second' AS s");
    r.refuse(tab, "a query is still running in this tab; cancel it first");
    r.tab_state(tab, TabState::Idle);
    r.event(Event::PinDone { name: "n".into(), end: JobEnd::Done(1) });
    let first = r.start(tab);
    assert_eq!(first.sql, "SELECT 'first' AS s", "the engine runs the one it took");
    first.select(&mut r, "s", &[1]);
    first.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 'first' AS s"]);
}

/// An `Open` the engine could not carry out (no such connection there) shows its error in the
/// tab; a run sent after it is refused, as the engine has no tab then. Neither leaves anything
/// for the run after the next working `Open`.
#[test]
fn an_open_the_engine_refused_shows_in_the_tab() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{}", sqlite("a", "A"), sqlite("b", "B"))).scripted() else { return };
    let tab = r.tab_id();
    r.switch_to("B");
    r.open_failed(tab, "no connection with id \"b\"");
    assert!(r.messages(tab).iter().any(|m| m.starts_with("Error: ") && m.ends_with("no connection with id \"b\"")), "{:?}", r.messages(tab));
    assert!(r.notice().unwrap_or_default().ends_with("no connection with id \"b\""), "{}", r.notice().unwrap_or_default());
    r.run_all("SELECT 1 AS n");
    r.refuse(tab, "no such tab");
    assert!(r.messages(tab).iter().any(|m| m.starts_with("Error: ") && m.ends_with("no such tab")), "{:?}", r.messages(tab));

    r.switch_to("A");
    assert_eq!(r.tab_of(tab).connection().id, "a");
    r.run_all("SELECT 3 AS n");
    let run = r.start(tab);
    assert_eq!(run.sql, "SELECT 3 AS n");
    run.select(&mut r, "n", &[3]);
    run.done(&mut r);
    assert_eq!(r.results(tab), ["SELECT 3 AS n"]);
    assert!(!r.messages(tab).iter().any(|m| m.contains("no such")), "{:?}", r.messages(tab));
}

// ---------------------------------------------------------------------------------------------
// Which part has the keyboard after a run and on another tab (Q22): the results take it while
// the tab has a result or a message, and the focus keeps what the user asked for.

/// A run from the editor leaves the focus in the editor, whether it ends in a result or an
/// error. A run from the results that ends in an error keeps the focus there: on the messages,
/// which take Ctrl+A and Ctrl+C.
#[test]
fn a_run_keeps_the_focus_where_it_was_asked() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    let select_one = |r: &mut Rig| {
        let run = r.start(tab);
        run.select(r, "one", &[1]);
        run.done(r);
    };
    r.run_all("SELECT 1 AS one");
    select_one(&mut r);
    assert_eq!(r.focused(), Focus::Editor);
    r.run_all("SELECT nope");
    r.start(tab).failed(&mut r, error_at("no such column: nope", 7));
    assert_eq!(r.tab().view(), View::Messages);
    assert_eq!(r.focused(), Focus::Editor, "a run from the editor keeps the focus there");

    r.run_all("SELECT 1 AS one");
    select_one(&mut r);
    r.focus(Focus::Results);
    r.set_sql("SELECT nope");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = r.start(tab);
    assert!(r.tab().results().is_empty(), "the run cleared the last result");
    assert_eq!(r.focused(), Focus::Results, "the empty results a run was started from keep the focus");
    run.failed(&mut r, error_at("no such column: nope", 7));
    assert_eq!(r.tab().view(), View::Messages);
    assert_eq!(r.focused(), Focus::Results, "the error's messages keep the focus");
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    assert!(r.host.clipboard.as_deref().is_some_and(|c| c.contains("no such column: nope")), "{:?}", r.host.clipboard);
}

/// The cell viewer shows a cell of the result that shows. A run from the viewer that ends in an
/// error shows the messages, which take the keyboard in its place; the next result gives it
/// back to the viewer.
#[test]
fn the_messages_take_the_keyboard_from_a_hidden_viewer() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    let select_one = |r: &mut Rig| {
        let run = r.start(tab);
        run.select(r, "one", &[1]);
        run.done(r);
    };
    r.run_all("SELECT 1 AS one");
    select_one(&mut r);
    r.focus(Focus::Results);
    r.key(NamedKey::F3, NONE);
    let v = r.layout().viewer;
    r.click(v.x + 30, v.y + 60, MouseButton::Left);
    assert_eq!(r.focused(), Focus::Viewer);
    r.set_sql("SELECT nope");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.start(tab).failed(&mut r, error_at("no such column: nope", 7));
    assert_eq!(r.tab().view(), View::Messages);
    assert_eq!(r.focused(), Focus::Results, "the messages have it");
    r.set_sql("SELECT 1 AS one");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    select_one(&mut r);
    assert_eq!(r.focused(), Focus::Viewer, "a result shows: the viewer has it again");
}

/// Switching tabs keeps the focus asked for. A tab with only messages (its run failed) has it
/// on its results. A tab with nothing in its results gives the editor the keyboard, and typing
/// goes there; F6 goes past its empty results. Coming back to a tab with a result gives the
/// results the keyboard again.
#[test]
fn switching_tabs_keeps_the_focus_asked_for() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let one = r.tab_id();
    r.run_all("SELECT 1 AS one");
    let run = r.start(one);
    run.select(&mut r, "one", &[1]);
    run.done(&mut r);
    r.chord("t", M::CONTROL);
    let two = r.tab_id();
    r.run_all("SELECT nope");
    r.start(two).failed(&mut r, error_at("no such column: nope", 7));
    r.chord("t", M::CONTROL);
    let three = r.tab_id();

    r.chord("1", M::CONTROL);
    r.focus(Focus::Results);
    r.chord("2", M::CONTROL);
    assert_eq!(r.tab().id(), two);
    assert_eq!(r.focused(), Focus::Results, "a tab with only messages keeps it");
    r.chord("3", M::CONTROL);
    assert_eq!(r.tab().id(), three);
    assert_eq!(r.focused(), Focus::Editor, "nothing in the results: the editor has the keyboard");
    r.type_text("x");
    assert_eq!(r.tab().editor().text(), "x", "and typing goes there");
    r.chord("1", M::CONTROL);
    assert_eq!(r.tab().id(), one);
    assert_eq!(r.focused(), Focus::Results, "back on a result, the results have it again");

    r.chord("3", M::CONTROL);
    r.key(NamedKey::F6, NONE);
    assert_eq!(r.focused(), Focus::Sidebar, "F6 goes past the empty results");
    r.key(NamedKey::F6, M::SHIFT);
    assert_eq!(r.focused(), Focus::Editor, "and so does Shift+F6");
}

/// A paused result given up for the next run, in the engine's order: the result is cut off, the
/// statement ends, the session is idle, and only then the paused run ends and the next starts.
/// Until that end the tab shows the pause it had, never a run: no clock in the strip or the
/// status bar and no running band. It showed the paused run's clock, counted from its start
/// minutes ago, for the frame between the session's idle and the run's end. After the end the
/// tab is idle with the run's time, and the next run's clock starts at its own start.
#[test]
fn a_paused_result_given_up_shows_no_run_before_the_next_starts() {
    use kvero::tab::Activity;
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT n FROM big");
    let first = r.start(tab);
    first.statement(&mut r, 0, 0..first.sql.len());
    first.columns(&mut r, 0, &["n"]);
    first.rows(&mut r, 0, &[1, 2, 3]);
    first.pause(&mut r, 0);
    assert_eq!(r.tab_marks(), [(true, None)], "a paused query keeps its dot, without a clock");
    // The user reads the paused result for three minutes, then runs something else.
    r.pass(Duration::from_secs(180));
    r.run_all("SELECT 2 AS two");
    first.result(&mut r, 0, ResultState::Truncated);
    first.statement_done(&mut r, 0, Summary { cancelled: true, ..Summary::default() });
    first.state(&mut r, TabState::Idle);
    assert_eq!(r.tab_marks(), [(true, None)], "no clock in the strip");
    assert!(!r.status().iter().any(|s| s.starts_with("running")), "{:?}", r.status());
    assert!(r.layout().band.is_empty(), "no running band");
    assert_eq!(r.tab().activity(), Activity::Paused, "the paused run has not ended yet");

    first.run_done(&mut r, Summary { cancelled: true, elapsed: Duration::from_secs(181), ..Summary::default() }, true);
    assert_eq!(r.tab().activity(), Activity::Idle);
    assert_eq!(r.tab_marks(), [(false, None)]);
    assert!(r.status().contains(&"3 min 1 s".to_string()), "the run's time: {:?}", r.status());

    let second = r.start(tab);
    assert_eq!(second.sql, "SELECT 2 AS two");
    assert!(matches!(r.tab().activity(), Activity::Running { since } if since >= r.now() - Duration::from_secs(1)));
    assert_eq!(r.tab_marks(), [(true, Some("0 s".to_string()))]);
    assert!(r.status().contains(&"running 0 s".to_string()), "{:?}", r.status());
}

// ---------------------------------------------------------------------------------------------
// The band over a running query

/// A click on the band that says "Esc cancels" cancels the query, as Esc does: it lights under
/// the pointer, which becomes a hand, and says what the click does. It is not the grid's.
#[test]
fn a_click_on_the_band_cancels() {
    use kvero_ui::window::CursorIcon;
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = r.tab_id();
    r.run_all("SELECT 1 AS one");
    let run = r.start(tab);
    run.started(&mut r);
    let band = r.layout().band;
    assert!(!band.is_empty());
    let (x, y) = (band.x + band.w / 2, band.y + band.h / 2);
    let pixel = |r: &Rig| r.buf[(y * r.w as i32 + x) as usize];
    let plain = pixel(&r);
    assert_eq!(r.rest_on(x, y).as_deref(), Some("Cancel the query (Esc)"));
    assert_ne!(pixel(&r), plain, "lit under the pointer");
    assert_eq!(r.cursor_icon(), CursorIcon::Pointer);
    let cancels = |r: &Rig| r.count(|c| matches!(c, Command::Cancel { tab: t } if *t == tab));
    // The other buttons do nothing there.
    r.click(x, y, MouseButton::Right);
    assert!(r.menu_entries().is_empty() && cancels(&r) == 0);
    r.click(x, y, MouseButton::Left);
    assert_eq!(cancels(&r), 1);
    run.cancelled(&mut r, &[]);
    assert!(r.layout().band.is_empty(), "the band goes with the query");
    assert_ne!(r.cursor_icon(), CursorIcon::Pointer, "and its hand");
}

/// Leaving the band puts it out.
#[test]
fn the_band_is_lit_only_under_the_pointer() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.run_all("SELECT 1 AS one");
    let run = r.start(r.tab_id());
    run.started(&mut r);
    let band = r.layout().band;
    let (x, y) = (band.x + band.w / 2, band.y + band.h / 2);
    let pixel = |r: &Rig| r.buf[(y * r.w as i32 + x) as usize];
    let plain = pixel(&r);
    r.send(Input::PointerMove { x: x.into(), y: y.into() });
    assert_ne!(pixel(&r), plain);
    r.send(Input::PointerMove { x: x.into(), y: f64::from(band.bottom() + 40) });
    assert_eq!(pixel(&r), plain);
    r.send(Input::PointerMove { x: x.into(), y: y.into() });
    r.send(Input::PointerLeft);
    assert_eq!(pixel(&r), plain, "the pointer left the window");
}

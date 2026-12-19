//! A context menu chosen from after what it was opened for stopped showing. The menu takes
//! every key and click while it is open, but the engine's events still come: the COMMIT that a
//! tab's close waited for ends, and the tab closes (another one shows in its place), or it
//! fails, and the tab it was for comes to show again; a run sent before the menu opened gives
//! its first result, which takes the place of the one the menu was opened on. An item that acts
//! on a tab or a result then does nothing, and says so, rather than act on what shows now or
//! on what is out of sight.

use kvero::results::stale_note;
use kvero::upload::{UploadForm, UploadPick};
use kvero_core::driver::TimeRange;

use super::transactions::{commit_and_close, open_transaction, play_commit};
use super::*;

/// An App Insights profile without a `timespan`: its tabs start with the last day.
const LOGS: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";

/// A pin of connection A, for the sidebar's list.
fn pin(name: &str) -> kvero_engine::PinInfo {
    kvero_engine::PinInfo {
        name: name.into(),
        connection: "a".into(),
        connection_name: "A".into(),
        sql: "SELECT 1".into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    }
}

/// The sidebar's items that act on the tab that shows ("Open" a connection in it, a pin's
/// "Upload into this tab…") do nothing once that tab closed under their menu: the tab that
/// shows in its place is neither moved to the other connection, which would replace its
/// session, nor uploaded into.
#[test]
fn a_sidebar_item_for_a_tab_that_closed_under_its_menu_does_nothing() {
    for (row, label) in [(Row::Conn { id: "b".into(), grouped: false }, "Open"), (Row::Pin("orders".into()), "Upload into this tab…")] {
        let Some(mut r) = Rig::builder().connections(&format!("{}{}", sqlite("a", "A"), sqlite("b", "B"))).scripted() else { return };
        r.event(Event::Pins(vec![pin("orders")]));
        let first = r.tab_id();
        r.chord("t", M::CONTROL);
        let closing = open_transaction(&mut r);
        commit_and_close(&mut r);
        // While the COMMIT runs, the menu opens over the tab that waits to close.
        r.sidebar_select(row);
        r.key(NamedKey::ContextMenu, NONE);
        play_commit(&mut r, closing, Summary::default(), Some(TxState::Idle));
        assert!(!r.has_tab(closing) && r.tab_id() == first, "the tab closed once committed, and the first one shows");
        assert!(r.menu_entries().iter().any(|e| e.label == label), "the menu outlived its tab: {:?}", r.menu_entries());

        r.menu_pick(label);
        assert!(r.menu_entries().is_empty(), "{label}: the menu closed");
        assert_eq!(r.tab().connection().id, "a", "{label}: the tab that shows now kept its connection");
        assert_eq!(r.opens(first), 1, "{label}: and its session");
        assert!(r.top::<UploadForm>().is_none(), "{label}: nothing is uploaded into it");
        assert_eq!(r.notice(), Some("That tab was closed"), "{label}");
    }
}

/// A tab's own menu (here its list of time ranges) chosen from after another tab came to show
/// (the COMMIT of that one failed, and it shows to say so) changes nothing in the tab out of
/// sight, whose list it was.
#[test]
fn a_tabs_menu_does_nothing_once_another_tab_shows() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{LOGS}", sqlite("a", "A"))).scripted() else { return };
    let closing = open_transaction(&mut r);
    commit_and_close(&mut r);
    r.chord("t", M::CONTROL);
    r.switch_to("Shop telemetry");
    let logs = r.tab_id();
    assert_eq!(r.tab().time_range(), Some(TimeRange::Last(Duration::from_secs(86_400))));
    r.chord("D", M::CONTROL | M::SHIFT);
    let e = DbError::new(Stage::Query, "FOREIGN KEY constraint failed");
    play_commit(&mut r, closing, Summary { error: Some(e), ..Summary::default() }, None);
    assert_eq!(r.tab_id(), closing, "the tab whose COMMIT failed shows");
    assert!(r.menu_entries().iter().any(|e| e.label == "Last 7 days"), "the list outlived its tab's turn: {:?}", r.menu_entries());

    r.menu_pick("Last 7 days");
    assert!(r.menu_entries().is_empty());
    assert_eq!(r.tab_of(logs).time_range(), Some(TimeRange::Last(Duration::from_secs(86_400))), "the range of the tab out of sight stays");
    assert_eq!(r.notice(), Some("That tab no longer shows: nothing was done"));
}

/// The grid's menu opened on a result, while the run sent just before has not started yet.
/// Once it starts, the result shows stale and is still the menu's, so an item says why it does
/// nothing to a stale result (each of them, not only Copy). Once the run's first result takes
/// its place, an item does nothing to the new result: no export of it, no copy, no chart.
#[test]
fn a_grids_menu_does_nothing_to_the_result_that_replaced_its_own() {
    let cases = [
        ("Copy", Some("copy")),
        ("Copy column name", Some("copy")),
        ("Show as a chart", Some("chart")),
        ("Export…", None),
        ("Copy", None),
        ("Show as a chart", None),
    ];
    for (label, stale) in cases {
        let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
        let tab = r.tab_id();
        r.run_all("SELECT a FROM t");
        let run = r.start(tab);
        run.select(&mut r, "a", &[1, 2, 3]);
        run.done(&mut r);
        r.host.clipboard = None;

        r.run_all("SELECT b FROM u");
        let body = r.tab().current_result().expect("the result").grid.body();
        r.click(body.x + 10, body.y + 4, MouseButton::Right);
        assert!(r.menu_entries().iter().any(|e| e.label == label), "{:?}", r.menu_entries());
        let run = r.start(tab);
        assert_eq!(r.tab().view(), View::Stale);
        if let Some(what) = stale {
            r.menu_pick(label);
            assert_eq!(r.notice(), Some(stale_note(what).as_str()), "{label}: the stale result is still the menu's");
            assert_eq!(r.host.clipboard, None, "{label}");
            continue;
        }
        run.select(&mut r, "b", &[7]);
        run.done(&mut r);
        assert_eq!(r.tab().current_result().map(|x| x.name.as_str()), Some("u"), "the run's result shows");
        assert!(r.menu_entries().iter().any(|e| e.label == label), "the menu outlived its result");

        r.menu_pick(label);
        assert!(r.menu_entries().is_empty(), "{label}: the menu closed");
        assert!(r.no_modal(), "{label}: no export of the new result");
        assert_eq!(r.host.clipboard, None, "{label}: nothing copied from it");
        assert!(!r.tab().current_result().unwrap().chart.shown(), "{label}: it shows no chart");
        assert_eq!(r.notice(), Some("That result no longer shows: nothing was done"), "{label}");
    }
}

/// The schema tree's menu acts for the tab it was opened in: "Insert the name" writes into that
/// tab's editor, for its session. Once that tab closed under the menu, the tab that shows in its
/// place gets nothing, though it is on the same connection and shows the same tree.
#[test]
fn a_tree_item_for_a_tab_that_closed_under_its_menu_does_nothing() {
    let ms = "[[connection]]\nid = \"ms\"\nname = \"ERP\"\nengine = \"mssql\"\nhost = \"db\"\ndatabase = \"erp\"\nuser = \"u\"\n";
    let Some(mut r) = Rig::builder().connections(ms).scripted() else { return };
    let first = r.tab_id();
    r.chord("t", M::CONTROL);
    let closing = open_transaction(&mut r);
    commit_and_close(&mut r);
    // While the COMMIT runs, the tree's menu opens over the tab that waits to close.
    to_tree(&mut r);
    let request = schema(&r, "ms").root_request();
    let part = kvero_core::schema::SchemaPart::Databases(vec!["archive".into(), "erp".into()]);
    r.event(Event::Schema { connection: "ms".into(), request, result: Ok(part) });
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ContextMenu, NONE);
    play_commit(&mut r, closing, Summary::default(), Some(TxState::Idle));
    assert!(!r.has_tab(closing) && r.tab_id() == first, "the tab closed once committed, and the first one, also on ERP, shows");
    assert!(r.menu_entries().iter().any(|e| e.label == "Insert the name"), "the menu outlived its tab: {:?}", r.menu_entries());

    r.menu_pick("Insert the name");
    assert_eq!(r.tab().editor().text(), "", "nothing goes into the editor of the tab that shows now");
    assert_eq!(r.notice(), Some("That tab was closed"));
}

/// A pin's "Upload to…", offered over a tab that takes no upload (a Local tab), picks a target
/// as it says, also once a tab that takes one came to show under the menu (the COMMIT that
/// closing it waited for failed): it does not upload into that tab without asking.
#[test]
fn a_pins_upload_to_picks_its_target_whatever_tab_shows_by_then() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.event(Event::Pins(vec![pin("orders")]));
    r.chord("t", M::CONTROL);
    let closing = open_transaction(&mut r);
    commit_and_close(&mut r);
    r.chord("p", M::CONTROL);
    r.type_text("local");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tab().connection().id, kvero_engine::LOCAL_CONNECTION_ID);
    r.sidebar_select(Row::Pin("orders".into()));
    r.key(NamedKey::ContextMenu, NONE);
    assert!(r.menu_entries().iter().any(|e| e.label == "Upload to…"), "{:?}", r.menu_entries());
    let e = DbError::new(Stage::Query, "FOREIGN KEY constraint failed");
    play_commit(&mut r, closing, Summary { error: Some(e), ..Summary::default() }, None);
    assert_eq!(r.tab_id(), closing, "the tab whose COMMIT failed shows, and takes uploads");

    r.menu_pick("Upload to…");
    assert!(r.top::<UploadForm>().is_none(), "no upload straight into the tab that shows");
    assert!(r.top::<UploadPick>().is_some(), "the target is picked, as the item said");
}

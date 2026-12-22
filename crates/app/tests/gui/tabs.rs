//! The tab strip: tabs dragged to another place and moved with the keys, where a new tab goes,
//! a tab's menu, its name typed in place, a copy of it, closed tabs reopened (with their
//! results, those closed at once at once, after a restart too), several closed with one
//! question, pinned tabs, the mark of an open transaction on every tab, news of a run that
//! ended elsewhere, a tab's tooltip, the strip past its tabs, its keys and the tab finder, and
//! a double click on a connection in the sidebar opening a new tab.

use kvero::state::TabFinder;
use kvero_engine::TabId;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::tabs::NameEdit;

use super::transactions::{commit_and_close, open_transaction, play_commit};
use super::*;

/// The tab names in the strip, left to right.
fn names(r: &Rig) -> Vec<String> {
    r.tab_labels().into_iter().map(|(name, _)| name).collect()
}

/// Three tabs on A, each named by the table its text reads (orders, customers, items), the
/// first showing; the engine is a recorder.
fn three_tabs() -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
    r.set_sql("SELECT * FROM orders");
    for table in ["customers", "items"] {
        r.chord("t", M::CONTROL);
        r.set_sql(&format!("SELECT * FROM {table}"));
    }
    r.chord("1", M::CONTROL);
    assert_eq!(names(&r), ["orders", "customers", "items"]);
    Some(r)
}

/// The middle of the tab at place `i` of the strip.
fn middle(r: &Rig, i: usize) -> (i32, i32) {
    let t = r.strip_tab(i);
    (t.x + t.w / 2, t.y + t.h / 2)
}

/// Opens the menu of the tab at place `i` with a right click.
fn tab_menu(r: &mut Rig, i: usize) {
    let (x, y) = middle(r, i);
    r.click(x, y, MouseButton::Right);
    assert!(!r.menu_entries().is_empty(), "the tab's menu opened");
}

/// A tab dragged past its neighbours' middles takes their place, and so do Ctrl+Shift+PageUp
/// and PageDown; Ctrl+1 follows the new order, and the session keeps it.
#[test]
fn a_tab_dragged_or_moved_with_the_keys() {
    let Some(mut r) = three_tabs() else { return };
    let ((x, y), (cx, _)) = (middle(&r, 0), middle(&r, 2));
    let (x, y, cx) = (f64::from(x), f64::from(y), f64::from(cx));
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: cx + 5.0, y });
    assert_eq!(names(&r), ["customers", "items", "orders"], "past both neighbours' middles");
    // Off the strip the tab stays held, and the release ends the drag where it is.
    r.send(Input::PointerMove { x: cx + 5.0, y: y + 300.0 });
    r.send(Input::Release { x: cx + 5.0, y: y + 300.0, button: MouseButton::Left });
    assert_eq!(names(&r), ["customers", "items", "orders"]);
    assert_eq!((r.tabs().active_index(), r.tab().editor().text().as_str()), (2, "SELECT * FROM orders"), "the dragged tab shows");

    r.key(NamedKey::PageUp, M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["customers", "orders", "items"]);
    r.key(NamedKey::PageDown, M::CONTROL | M::SHIFT);
    r.key(NamedKey::PageDown, M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["customers", "items", "orders"], "not past the end");
    assert_eq!(r.tabs().active_index(), 2);
    r.chord("1", M::CONTROL);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM customers", "Ctrl+1 is the first in the strip");

    r.save_session();
    assert_eq!(names(&r.next_run()), ["customers", "items", "orders"], "the session keeps the order");
}

/// A dialog that comes up while a tab is dragged takes the release: the tab stays where it is,
/// and the pointer's moves after the dialog move no tab.
#[test]
fn a_dialog_ends_a_drag() {
    let Some(mut r) = three_tabs() else { return };
    let ((x, y), (bx, _)) = (middle(&r, 0), middle(&r, 1));
    let (x, y, bx) = (f64::from(x), f64::from(y), f64::from(bx));
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: bx + 5.0, y });
    assert_eq!(names(&r), ["customers", "orders", "items"]);
    r.chord("p", M::CONTROL);
    r.send(Input::Release { x: bx + 5.0, y, button: MouseButton::Left });
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    let (cx, _) = middle(&r, 2);
    r.send(Input::PointerMove { x: f64::from(cx) + 5.0, y });
    assert_eq!(names(&r), ["customers", "orders", "items"], "no tab moves without a press");
}

/// A tab held while the tabs change under it (a key moved it) is let go: the pointer's moves
/// move no other tab. A press while a tab is held (its release went elsewhere) goes where it
/// lands, and the strip shows the tab that shows.
#[test]
fn a_held_tab_let_go_when_the_tabs_change() {
    let Some(mut r) = three_tabs() else { return };
    let ((x, y), (cx, _)) = (middle(&r, 0), middle(&r, 2));
    let (x, y) = (f64::from(x), f64::from(y));
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: x + 20.0, y });
    r.key(NamedKey::PageDown, M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["customers", "orders", "items"]);
    assert!(!r.strip_holds(), "let go at once: the next frame draws no other tab under the pointer");
    r.send(Input::PointerMove { x: f64::from(cx) + 5.0, y });
    assert_eq!(names(&r), ["customers", "orders", "items"], "no tab moved with the pointer");
    assert_eq!(r.tabs().active_index(), 1);

    let (ix, _) = middle(&r, 2);
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::Press { x: f64::from(ix), y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::Release { x: f64::from(ix), y, button: MouseButton::Left });
    assert_eq!(r.tab().editor().text(), "SELECT * FROM items");
    assert_eq!(r.strip_active(), r.tabs().active_index(), "the strip shows the tab that shows");
}

/// Another button's release while a tab is held leaves it held: the left one's lets go, in the
/// strip too.
#[test]
fn only_the_left_buttons_release_lets_go() {
    let Some(mut r) = three_tabs() else { return };
    let ((x, y), (bx, _)) = (middle(&r, 0), middle(&r, 1));
    let (x, y, bx) = (f64::from(x), f64::from(y), f64::from(bx));
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::Release { x, y, button: MouseButton::Right });
    r.send(Input::PointerMove { x: bx + 5.0, y });
    assert_eq!(names(&r), ["customers", "orders", "items"], "still dragged");
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders");
    r.send(Input::Release { x: bx + 5.0, y, button: MouseButton::Left });
    assert!(!r.strip_holds());
    let (cx, _) = middle(&r, 2);
    r.send(Input::PointerMove { x: f64::from(cx) + 5.0, y });
    assert_eq!(names(&r), ["customers", "orders", "items"], "no tab moves without a press");
}

/// Ctrl+O from an empty tab that has a name of its own opens the file in a new tab: the name
/// would hide the file's.
#[test]
fn a_named_empty_tab_is_not_reused_for_a_file() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    std::fs::write(r.dir.path().join("report.sql"), "SELECT 'report'").unwrap();
    r.key(NamedKey::F2, NONE);
    r.type_text("Scratch");
    r.key(NamedKey::Enter, NONE);
    r.chord("o", M::CONTROL);
    r.type_text("report.sql");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(names(&r), ["Scratch", "report.sql"]);
}

/// A new tab goes right after the one that shows. A closed tab that held something comes back
/// where it was with Ctrl+Shift+T, an empty one is not kept.
#[test]
fn new_tabs_go_beside_and_closed_ones_come_back_where_they_were() {
    let Some(mut r) = three_tabs() else { return };
    r.chord("t", M::CONTROL);
    assert_eq!(r.tabs().active_index(), 1, "right after the one that showed");
    assert_eq!(names(&r), ["orders", "untitled", "customers", "items"]);
    r.chord("w", M::CONTROL);
    assert!(r.no_modal(), "an empty tab closes without a question");
    assert_eq!(r.tab().editor().text(), "SELECT * FROM customers", "the tab that took its place shows");
    r.chord("w", M::CONTROL);
    assert_eq!(names(&r), ["orders", "items"], "its text comes back with Ctrl+Shift+T: no question");

    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["orders", "customers", "items"], "back where it was");
    assert_eq!((r.tabs().active_index(), r.tab().editor().text().as_str()), (1, "SELECT * FROM customers"));
    let notice = r.notice().unwrap_or_default().to_string();
    assert!(notice.starts_with("Reopened customers (A) on a new session"), "{notice}");
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), Some("No closed tab to reopen"), "the empty one was not kept");
    assert_eq!(r.tabs().len(), 3);
}

/// A double click on a tab, or "Rename…" in its menu, puts a field over it holding its name.
/// Enter or a click elsewhere keeps what was typed, Esc the name it had, blanks give back the
/// name worked out from the text; the session keeps a name.
#[test]
fn a_name_typed_in_place() {
    let Some(mut r) = three_tabs() else { return };
    let (x, y) = middle(&r, 1);
    r.double_click(x, y, NONE);
    assert_eq!(r.tabs().active_index(), 1, "the tab shows");
    assert_eq!(r.modal::<NameEdit>().text(), "customers", "the name it shows, selected");
    r.type_text("Top customers");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(names(&r), ["orders", "Top customers", "items"]);
    assert_eq!(r.tab().name(), Some("Top customers"));

    tab_menu(&mut r, 1);
    r.menu_pick("Rename…");
    r.type_text("nothing kept");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(names(&r)[1], "Top customers", "Esc keeps the name");

    // The name worked out, typed as it is, gives no name of its own: it goes on following the
    // text.
    tab_menu(&mut r, 2);
    r.menu_pick("Rename…");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().name(), None);

    r.chord("2", M::CONTROL);
    tab_menu(&mut r, 1);
    r.menu_pick("Rename…");
    r.type_text("  ");
    let editor = r.layout().editor;
    r.click(editor.x + 40, editor.y + 40, MouseButton::Left);
    assert!(r.no_modal(), "a click elsewhere ends the typing");
    assert_eq!(names(&r)[1], "customers", "blanks: the name worked out from the text");

    // A click on another tab keeps the name, and that tab shows.
    r.key(NamedKey::F2, NONE);
    r.type_text("Archive");
    let (x, y) = middle(&r, 0);
    r.click(x, y, MouseButton::Left);
    assert!(r.no_modal());
    assert_eq!(names(&r)[1], "Archive");
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders", "the click shows the tab it was on");
    tab_menu(&mut r, 1);
    r.menu_pick("Rename…");
    r.type_text(" ");
    r.key(NamedKey::Enter, NONE);

    let (x, y) = middle(&r, 0);
    r.double_click(x, y, NONE);
    r.type_text("Monthly orders");
    r.key(NamedKey::Enter, NONE);
    r.save_session();
    assert_eq!(names(&r.next_run()), ["Monthly orders", "customers", "items"], "the session keeps the name");
}

/// "Duplicate" puts a copy right after its tab, with its text, on a session of its own;
/// "Close" in the menu of a tab that does not show closes that one, asking first as Ctrl+W
/// does.
#[test]
fn a_copy_of_a_tab_and_its_menu() {
    let Some(mut r) = three_tabs() else { return };
    tab_menu(&mut r, 1);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|e| e.label).collect();
    assert_eq!(
        labels,
        ["Rename…", "Duplicate", "Pin tab", "Change connection…", "Close", "Close others", "Close to the right", "Close all", "Reopen closed tab"],
        "no file, so no path to copy"
    );
    assert!(r.menu_entries().iter().find(|e| e.label == "Reopen closed tab").is_some_and(|e| !e.enabled), "nothing closed yet");
    let source = r.tabs().id_at(1).unwrap();
    r.menu_pick("Duplicate");
    assert_eq!(names(&r), ["orders", "customers", "customers", "items"]);
    assert_eq!(r.tabs().active_index(), 2, "the copy shows");
    let copy = r.tab_id();
    assert_ne!(copy, source);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM customers");
    assert_eq!(r.opens(copy), 1, "a session of its own");

    tab_menu(&mut r, 0);
    r.menu_pick("Close");
    assert_eq!(r.notice(), Some("Closed orders (A). Ctrl+Shift+T brings it back with its text"), "it names the tab, which does not show");
    assert_eq!(names(&r), ["customers", "customers", "items"]);
    assert_eq!(r.tab_id(), copy, "the tab that showed still shows");
}

/// "Close others" asks once, for changes not saved to a file only: text in no file comes back
/// with Ctrl+Shift+T. It leaves a tab with a transaction open, whose "TX" shows on its tab
/// whichever tab shows; the closed ones come back with one Ctrl+Shift+T, each where it was,
/// the changes too.
#[test]
fn closing_several_asks_once_and_leaves_open_transactions() {
    let Some(mut r) = three_tabs() else { return };
    // customers saved to a file, then changed.
    r.chord("2", M::CONTROL);
    r.chord("s", M::CONTROL);
    let path = format!("{}/customers.sql", r.dir.path().display());
    set_path(&mut r, &path);
    r.key(NamedKey::Enter, NONE);
    r.type_text("-- changed\n");
    assert!(r.tab().modified());
    r.chord("9", M::CONTROL);
    r.chord("t", M::CONTROL);
    let tx = open_transaction(&mut r);
    let warn = Theme::default().warn;
    r.chord("1", M::CONTROL);
    assert_eq!(r.tab_badges(), [None, None, None, Some(("TX".to_string(), warn))], "on the tab that does not show too");

    tab_menu(&mut r, 0);
    r.menu_pick("Close others");
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::CloseTabs { .. })), "one question");
    let body = r.confirm_dialog().body.plain();
    assert_eq!(
        body,
        "Changes not saved to its file: customers.sql (A). Ctrl+Shift+T brings the tab back with them.\nLeft open, with a transaction open: untitled (A)."
    );
    r.confirm_with("Close without saving");
    assert_eq!(names(&r), ["orders", "untitled"]);
    assert!(r.has_tab(tx));
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings the 2 closed tabs back"), "the question said which stay");

    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["orders", "customers.sql", "items", "untitled"]);
    assert!(r.tabs()[1].modified() && r.tabs()[1].editor().text().contains("-- changed"), "with its changes: {:?}", r.tabs()[1].editor().text());
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), Some("No closed tab to reopen"));

    // A transaction that ends while the question is up does not add its tab to what the
    // answer closes: the question said it stays.
    r.chord("9", M::CONTROL);
    r.type_text("SELECT 1");
    tab_menu(&mut r, 0);
    r.menu_pick("Close others");
    r.tab_event(tx, TabEvent::Transaction(TxState::Idle));
    r.confirm_with("Close without saving");
    assert_eq!(names(&r), ["orders", "untitled"], "nor is its text lost unasked");
}

/// Closing several without a question says which tabs stayed open for their transaction.
#[test]
fn a_transaction_left_open_is_said() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    r.chord("t", M::CONTROL);
    open_transaction(&mut r);
    r.chord("1", M::CONTROL);
    tab_menu(&mut r, 0);
    r.menu_pick("Close others");
    assert!(r.no_modal(), "nothing to lose");
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.notice(), Some("Kept untitled (A) open: its transaction is open"));
}

/// The last tab closing while its name is typed (its COMMIT ended, and "Commit and close"
/// closes it) takes the field with it, and the fresh tab that takes its place shows.
#[test]
fn the_last_tab_closes_while_its_name_is_typed() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    let tab = open_transaction(&mut r);
    commit_and_close(&mut r);
    r.key(NamedKey::F2, NONE);
    assert!(r.top::<NameEdit>().is_some(), "F2 types the name of the tab that shows");
    play_commit(&mut r, tab, Summary::default(), Some(TxState::Idle));
    assert!(!r.has_tab(tab) && r.no_modal());
    assert_eq!(r.tabs().len(), 1);
    r.type_text("SELECT 2");
    assert_eq!(r.tab().editor().text(), "SELECT 2", "the keyboard is the fresh tab's");
}

/// Ctrl+Shift+T on a file another tab opened since shows that tab; a closed tab with changes
/// comes back without the file. "Close all" and a tab reopened: the empty tab that took the
/// place of the last one gives way.
#[test]
fn reopening_a_file_that_is_open_again() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).scripted() else { return };
    std::fs::write(r.dir.path().join("report.sql"), "SELECT 'report'").unwrap();
    let open = |r: &mut Rig| {
        r.chord("o", M::CONTROL);
        r.type_text("report.sql");
        r.key(NamedKey::Enter, NONE);
    };
    open(&mut r);
    assert_eq!(names(&r), ["report.sql"], "{:?}", r.notice());
    r.chord("t", M::CONTROL);
    r.chord("1", M::CONTROL);
    r.chord("w", M::CONTROL);
    assert_eq!(names(&r), ["untitled"]);
    open(&mut r);
    assert_eq!(names(&r), ["report.sql"], "into the empty tab");
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["report.sql"]);
    assert!(r.notice().unwrap_or_default().ends_with("/report.sql is open already"), "{:?}", r.notice());

    // With changes, closed without saving from its menu while another tab shows: back without
    // the file, beside the open one.
    r.type_text("-- changed\n");
    r.chord("t", M::CONTROL);
    tab_menu(&mut r, 0);
    r.menu_pick("Close");
    assert_eq!(r.confirm_dialog().title, "Close report.sql without saving?");
    let m = r.confirm_dialog().body.plain();
    assert!(m.contains("Ctrl+Shift+T brings the tab back") && !m.contains("Ctrl+S saves"), "{m}");
    r.confirm_with("Close without saving");
    open(&mut r);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r).len(), 2, "the empty tab took the file");
    assert_eq!(r.tab().file(), None);
    assert!(r.tab().editor().text().starts_with("-- changed"));
    assert!(r.notice().unwrap_or_default().ends_with("/report.sql is open in another tab"), "{:?}", r.notice());

    tab_menu(&mut r, 0);
    r.menu_pick("Close all");
    assert_eq!(names(&r), ["untitled"]);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r).len(), 2, "both, closed at once, come back at once, and the empty tab gave way: {:?}", names(&r));
    assert!(r.tabs().iter().all(|t| !t.editor().text().is_empty()), "no empty tab is left");
}

/// Text the history holds closes without a question, also several at once; "Close to the
/// right" leaves the tabs before.
#[test]
fn closing_to_the_right_without_a_question() {
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("a", "A", "a.sqlite", "")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    for sql in ["SELECT 1 AS one", "SELECT 2 AS two", "SELECT 3 AS three"] {
        r.run_to_end(sql);
        r.chord("t", M::CONTROL);
    }
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 3);
    r.chord("1", M::CONTROL);
    tab_menu(&mut r, 0);
    r.menu_pick("Close to the right");
    assert!(r.no_modal(), "the history holds their text");
    assert_eq!(r.tabs().len(), 1);
    assert_eq!(r.tab().editor().text(), "SELECT 1 AS one");
}

/// A double click on a connection in the sidebar opens it in a new tab, with Ctrl in the tab
/// that shows.
#[test]
fn a_double_click_on_a_connection_opens_a_new_tab() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{}", sqlite("a", "A"), sqlite("b", "B"))).scripted() else { return };
    let first = r.tab_id();
    let b = Row::Conn { id: "b".into(), grouped: false };
    let row = r.sidebar().row_rect(&b).expect("B shows in the sidebar");
    let (x, y) = (row.x + 30, row.y + row.h / 2);
    r.double_click(x, y, NONE);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().connection().id, "b");
    assert_eq!(r.tab_of(first).connection().id, "a", "the tab that showed kept its connection");

    let a = r.sidebar().row_rect(&Row::Conn { id: "a".into(), grouped: false }).expect("A shows");
    r.double_click(a.x + 30, a.y + a.h / 2, M::CONTROL);
    assert_eq!(r.tabs().len(), 2, "with Ctrl, no new tab");
    assert_eq!(r.tab().connection().id, "a", "the tab that shows switched");
}

/// The ids of the rig's tabs, left to right.
fn ids(r: &Rig) -> Vec<TabId> {
    r.tabs().iter().map(|t| t.id()).collect()
}

/// Run `run`'s first page of one row, then a pause until the user scrolls, as the engine sends
/// them.
fn first_page(r: &mut Rig, run: &Run) {
    run.statement(r, 0, 0..run.sql.len());
    run.columns(r, 0, &["n"]);
    run.rows(r, 0, &[1]);
    run.pause(r, 0);
}

/// A run that ends, fails or pauses on its first page while another tab shows leaves news on
/// its tab, in the colour of how it went, until the tab shows; a cancel leaves none. The
/// tooltip says so, under the tab's whole name and its connection.
#[test]
fn news_of_a_run_that_ended_elsewhere() {
    let Some(mut r) = three_tabs() else { return };
    let (theme, id) = (Theme::default(), ids(&r));
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(id[0]);
    r.chord("2", M::CONTROL);
    run.select(&mut r, "n", &[1, 2]);
    run.done(&mut r);
    assert_eq!(r.tab_news(), [Some(theme.ok), None, None]);
    let (x, y) = middle(&r, 0);
    let tip = r.rest_on(x, y).unwrap_or_default();
    assert!(tip.starts_with("orders\nA · sqlite") && tip.ends_with("Its run ended while another tab showed"), "{tip}");
    r.chord("1", M::CONTROL);
    assert_eq!(r.tab_news(), [None, None, None], "seen");
    // customers fails, and items pauses on its first page, while orders shows.
    for i in [2, 3] {
        r.chord(&i.to_string(), M::CONTROL);
        r.key(NamedKey::Enter, M::CONTROL);
    }
    let (failing, pausing) = (r.start(id[1]), r.start(id[2]));
    r.chord("1", M::CONTROL);
    failing.failed(&mut r, DbError::new(Stage::Query, "no such table: customers"));
    first_page(&mut r, &pausing);
    assert_eq!(r.tab_news(), [None, Some(theme.error), Some(theme.ok)]);
    assert!(!r.tab_marks()[2].0, "its news over the dot of a session it holds");
    r.chord("3", M::CONTROL);
    assert!(r.tab_marks()[2].0, "seen, its paused result keeps the session");
    // The next page, asked for before another tab showed, pauses again: no news.
    pausing.fetched(&mut r, 0);
    r.chord("1", M::CONTROL);
    pausing.rows(&mut r, 0, &[2]);
    pausing.pause(&mut r, 0);
    assert_eq!(r.tab_news()[2], None, "a page asked for");
    // A cancel is the user's own doing.
    r.chord("1", M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(id[0]);
    r.chord("2", M::CONTROL);
    run.cancelled(&mut r, &[]);
    assert_eq!(r.tab_news()[0], None);
}

/// A closed tab comes back with the results it showed; one whose rest was still to be read
/// stops where it was, and says so, as its session is gone. With no room in the memory budget
/// it comes back without them.
#[test]
fn a_reopened_tab_has_its_results() {
    let Some(mut r) = three_tabs() else { return };
    let id = ids(&r);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(id[0]);
    run.select(&mut r, "n", &[1, 2, 3]);
    run.done(&mut r);
    r.chord("w", M::CONTROL);
    assert_eq!(names(&r), ["customers", "items"], "the history holds its text: no question");
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["orders", "customers", "items"]);
    assert_eq!(r.tab().current_result().map(|x| x.set.rows()), Some(3));
    assert_eq!(r.notice(), Some("Reopened orders (A) with its results, on a new session"));
    // Paused on its first page when it closed.
    r.chord("2", M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(id[1]);
    first_page(&mut r, &run);
    r.chord("w", M::CONTROL);
    r.chord("T", M::CONTROL | M::SHIFT);
    let res = r.tab().current_result().expect("its result");
    assert_eq!((res.set.state(), res.note.as_deref()), (ResultState::Truncated, Some("the tab was closed before the rest was read")));
    assert!(r.status().iter().any(|s| s == "truncated: the tab was closed before the rest was read"), "{:?}", r.status());

    let settings = Settings { memory_budget_mb: 0, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "A")).settings(settings).scripted() else { return };
    r.set_sql("SELECT * FROM orders");
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(r.tab().id());
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    r.chord("t", M::CONTROL);
    r.chord("1", M::CONTROL);
    r.chord("w", M::CONTROL);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert!(r.tab().current_result().is_none(), "more than the budget");
    assert_eq!(r.notice(), Some("Reopened orders (A) on a new session"));
}

/// An empty tab the user kept with Close others stays when the others come back; the empty tab
/// the window got when its last tab closed gives way to them.
#[test]
fn a_kept_empty_tab_stays() {
    let Some(mut r) = three_tabs() else { return };
    r.chord("t", M::CONTROL);
    tab_menu(&mut r, 1);
    r.menu_pick("Close others");
    assert_eq!(names(&r), ["untitled"]);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["orders", "untitled", "customers", "items"]);
    assert_eq!(r.notice(), Some("Reopened 3 tabs on new sessions"));
    tab_menu(&mut r, 1);
    r.menu_pick("Close all");
    assert_eq!(names(&r), ["untitled"], "the window's own");
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["orders", "customers", "items"], "the kept empty tab was not worth keeping closed");
}

/// A tab closed with news not seen yet comes back with it and its results, beside the tab that
/// still shows.
#[test]
fn news_comes_back_with_its_tab() {
    let Some(mut r) = three_tabs() else { return };
    let id = ids(&r);
    r.chord("2", M::CONTROL);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(id[1]);
    r.chord("3", M::CONTROL);
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    tab_menu(&mut r, 2);
    r.menu_pick("Close others");
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!((r.tab().editor().text(), r.strip_active()), ("SELECT * FROM items".to_string(), 2));
    assert_eq!(r.tab_news(), [None, Some(Theme::default().ok), None]);
}

/// "Pin tab" puts a tab at the left and keeps it there: a middle click does not close it, Close
/// all and Close others leave it, Ctrl+W closes it. It comes back pinned, its menu unpins it,
/// and the session keeps it.
#[test]
fn a_pinned_tab() {
    let Some(mut r) = three_tabs() else { return };
    tab_menu(&mut r, 2);
    r.menu_pick("Pin tab");
    assert_eq!((names(&r), r.tab_pins()), (vec!["items".to_string(), "orders".into(), "customers".into()], vec![true, false, false]));
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders", "the tab that showed still shows");
    let (x, y) = middle(&r, 0);
    r.click(x, y, MouseButton::Middle);
    assert_eq!(r.tabs().len(), 3, "a middle click leaves it");
    let tip = r.rest_on(x, y).unwrap_or_default();
    assert!(tip.ends_with("Pinned: Close others and Close all leave it open"), "{tip}");
    tab_menu(&mut r, 1);
    r.menu_pick("Close all");
    assert_eq!(names(&r), ["items"]);
    tab_menu(&mut r, 0);
    let reopen = r.menu_entries().into_iter().find(|e| e.label.starts_with("Reopen")).map(|e| e.label);
    assert_eq!(reopen.as_deref(), Some("Reopen 2 closed tabs"));
    r.key(NamedKey::Escape, NONE);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), ["items", "orders", "customers"], "both at once, after the pinned one");
    assert_eq!(r.tab().editor().text(), "SELECT * FROM orders", "the one that showed shows");
    assert!(r.notice().unwrap_or_default().starts_with("Reopened 2 tabs on new sessions"), "{:?}", r.notice());
    // Ctrl+W closes it; it comes back pinned.
    r.chord("1", M::CONTROL);
    r.chord("w", M::CONTROL);
    assert_eq!(names(&r), ["orders", "customers"]);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.tab_pins(), [true, false, false]);
    r.save_session();
    assert_eq!(r.next_run().tab_pins(), [true, false, false], "the session keeps it");
    tab_menu(&mut r, 0);
    r.menu_pick("Unpin tab");
    assert_eq!((names(&r)[0].as_str(), r.tab_pins()), ("items", vec![false, false, false]));
}

/// The closed tabs are kept in the session: after a restart one Ctrl+Shift+T brings back those
/// closed at once, each where it was, and the tab that showed goes on showing, in the strip
/// too, though the tabs come back before it.
#[test]
fn closed_tabs_outlive_a_restart() {
    let Some(mut r) = three_tabs() else { return };
    r.chord("3", M::CONTROL);
    tab_menu(&mut r, 2);
    r.menu_pick("Close others");
    r.save_session();
    let mut n = r.next_run();
    assert_eq!(names(&n), ["items"]);
    n.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&n), ["orders", "customers", "items"]);
    assert_eq!((n.tab().editor().text(), n.strip_active()), ("SELECT * FROM items".to_string(), 2));
}

/// Past the tabs a double click opens a tab and a right click the strip's menu; Shift+F10 and
/// then "This tab" in the editor's menu opens the menu of the tab that shows under it, its first
/// item lit; Ctrl+Shift+O and "Find a tab…" find a tab by typing; Esc while a tab is dragged puts
/// it back.
#[test]
fn the_strip_by_its_keys_and_past_its_tabs() {
    let Some(mut r) = three_tabs() else { return };
    let (x, y) = (r.layout().tabs.right() - 20, middle(&r, 0).1);
    r.double_click(x, y, NONE);
    assert_eq!((names(&r), r.tabs().active_index()), (vec!["orders".to_string(), "untitled".into(), "customers".into(), "items".into()], 1));
    r.chord("w", M::CONTROL);
    r.click(x, y, MouseButton::Right);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|e| e.label).collect();
    assert_eq!(labels, ["New tab", "Reopen closed tab", "Find a tab…"]);
    r.menu_pick("Find a tab…");
    assert_eq!(r.modal::<TabFinder>().palette.results().count(), 3);
    r.type_text("item");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab().editor().text(), "SELECT * FROM items");
    r.chord("O", M::CONTROL | M::SHIFT);
    r.type_text("cust");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "SELECT * FROM customers");
    // The menu of the tab that shows, from the keyboard.
    r.key(NamedKey::F10, M::SHIFT);
    r.menu_pick("This tab ▸");
    assert_eq!(r.menu_lit().as_deref(), Some("Rename…"));
    assert_eq!(r.menu_rect().map(|m| m.y), Some(r.strip_tab(1).bottom()), "under the tab");
    r.key(NamedKey::Escape, NONE);
    // Dragged past both neighbours, then Esc.
    let ((x0, y0), (x2, _)) = (middle(&r, 0), middle(&r, 2));
    let (x0, y0, x2) = (f64::from(x0), f64::from(y0), f64::from(x2));
    r.send(Input::PointerMove { x: x0, y: y0 });
    r.send(Input::Press { x: x0, y: y0, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: x2 + 5.0, y: y0 });
    assert_eq!(names(&r), ["customers", "items", "orders"]);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(names(&r), ["orders", "customers", "items"], "back where it was pressed");
    assert!(!r.strip_holds());
    r.send(Input::PointerMove { x: x2 + 30.0, y: y0 });
    r.send(Input::Release { x: x2 + 30.0, y: y0, button: MouseButton::Left });
    assert_eq!(names(&r), ["orders", "customers", "items"]);
}

/// A name being typed is kept when another tab comes to show by itself (a COMMIT that failed
/// shows its tab), as a press elsewhere keeps it, and the strip marks the tab that shows.
#[test]
fn a_name_typed_is_kept_when_another_tab_shows() {
    let Some(mut r) = three_tabs() else { return };
    r.chord("t", M::CONTROL);
    let tx = open_transaction(&mut r);
    commit_and_close(&mut r);
    r.chord("1", M::CONTROL);
    r.key(NamedKey::F2, NONE);
    r.type_text("Monthly orders");
    let e = DbError::new(Stage::Query, "FOREIGN KEY constraint failed");
    play_commit(&mut r, tx, Summary { error: Some(e), ..Summary::default() }, None);
    assert!(r.no_modal(), "the field closed");
    assert_eq!(names(&r)[0], "Monthly orders");
    assert_eq!((r.tab_id(), r.strip_active()), (tx, 1));
}

/// Several closed at once, text in no file among them: no question, and the status bar says
/// Ctrl+Shift+T brings them back. The finder says which tab shows and which are pinned.
#[test]
fn closing_several_says_how_to_get_them_back() {
    let Some(mut r) = three_tabs() else { return };
    tab_menu(&mut r, 0);
    r.menu_pick("Pin tab");
    tab_menu(&mut r, 1);
    r.menu_pick("Close to the right");
    assert!(r.no_modal());
    assert_eq!(names(&r), ["orders", "customers"]);
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings the closed tab back"));
    r.chord("O", M::CONTROL | M::SHIFT);
    let details: Vec<String> = r.modal::<TabFinder>().palette.results().map(|(i, _)| i.secondary.clone()).collect();
    assert_eq!(details, ["A · shows · pinned", "A"]);
}

/// Close all over more tabs than Ctrl+Shift+T brings back (twenty): twenty untitled tabs whose
/// text is in no file or history close unasked and all come back. With a twenty-first, the
/// question names the one the closed tabs have no room for, whose text is lost, and the status
/// bar says how many come back. A tab whose text the history holds makes room for the others:
/// it closes first, and it is the one left out, without a question.
#[test]
fn closing_more_tabs_than_ctrl_shift_t_brings_back() {
    // Tab `i` reads table `t{i}`, by which it is named.
    let drafts = |n: usize| -> Option<Rig> {
        let mut r = Rig::builder().connections(&sqlite("a", "A")).scripted()?;
        r.set_sql("SELECT * FROM t0");
        for i in 1..n {
            r.chord("t", M::CONTROL);
            r.set_sql(&format!("SELECT * FROM t{i}"));
        }
        Some(r)
    };
    let tables = |range: std::ops::Range<usize>| range.map(|i| format!("t{i}")).collect::<Vec<_>>();
    // From the first tab's menu, which shows once that tab does.
    let close_all = |r: &mut Rig| {
        r.chord("1", M::CONTROL);
        tab_menu(r, 0);
        r.menu_pick("Close all");
    };

    let Some(mut r) = drafts(20) else { return };
    close_all(&mut r);
    assert!(r.no_modal(), "all twenty come back");
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings the 20 closed tabs back"));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), tables(0..20));

    let Some(mut r) = drafts(21) else { return };
    close_all(&mut r);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::CloseTabs { .. })), "a question");
    assert_eq!(r.confirm_dialog().body.plain(), "Unsaved text lost, as Ctrl+Shift+T brings back 20 closed tabs at most: t0 (A).");
    r.confirm_with("Close 21 tabs");
    assert_eq!(names(&r), ["untitled"]);
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings back 20 of the 21 closed tabs"));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), tables(1..21));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), Some("No closed tab to reopen"));

    // Twenty drafts and, at the right, a tab whose text ran.
    let Some(mut r) = drafts(20) else { return };
    r.chord("t", M::CONTROL);
    r.set_sql("SELECT * FROM ran");
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(r.tab_id());
    run.select(&mut r, "n", &[1]);
    run.done(&mut r);
    close_all(&mut r);
    assert!(r.no_modal(), "the history holds the text of the one left out");
    assert_eq!(r.notice(), Some("Ctrl+Shift+T brings back 20 of the 21 closed tabs"));
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(names(&r), tables(0..20));
}

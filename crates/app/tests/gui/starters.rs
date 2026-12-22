//! The starter queries of a tab on Azure Monitor Logs, on scripted events (no server: nothing
//! runs): listed in the empty editor, put in by a click or by Alt+1 … without running, as a
//! block of their own when the editor has text, also from the editor's menu (a right click);
//! a workspace's as far as its tables are known; none in a tab on another engine.

use kvero_core::schema::{SchemaPart, SchemaRequest, TableInfo, TableKind};
use kvero_ui::canvas::Rect;

use super::*;

const APP: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";
const WORKSPACE: &str =
    "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\n";

const FAILED: &str = "requests\n| where success == \"False\"\n| summarize failed = count() by name, resultCode\n| order by failed desc";
const TRACES: &str = "traces\n| summarize count() by severityLevel\n| order by severityLevel asc";

/// Clicks the middle of a rectangle.
fn click_in(r: &mut Rig, at: Rect) {
    r.click(at.x + at.w / 2, at.y + at.h / 2, MouseButton::Left);
}

#[test]
fn the_empty_editor_lists_the_starters() {
    let Some(mut r) = Rig::builder().connections(APP).scripted() else { return };
    let tab = r.tab_id();
    let (titles, rows) = r.starter_lines();
    assert_eq!(
        titles,
        [
            "Failed requests by name and result code",
            "Slowest requests by name",
            "Exceptions by type and message",
            "Failing dependencies by target, type and result code",
            "Requests and failures over time",
            "Traces by severity",
        ]
    );
    assert_eq!(rows.len(), titles.len(), "each drawn: {rows:?}");
    let editor = r.layout().editor;
    assert!(rows.iter().all(|row| editor.contains(f64::from(row.x), f64::from(row.y)) && row.bottom() <= editor.bottom()), "{rows:?} in {editor:?}");

    // A click on the first: its text in the editor, which takes the keys, the caret at its end;
    // nothing runs, and the list is gone.
    r.focus(Focus::Sidebar);
    click_in(&mut r, rows[0]);
    assert_eq!(r.tab().editor().text(), FAILED);
    assert_eq!(r.focused(), Focus::Editor);
    let f = r.tab().editor().field();
    assert_eq!(f.cursor(), f.end());
    assert!(r.sent_runs(tab).is_empty(), "nothing runs");
    assert_eq!(r.starter_lines(), (vec![], vec![]));

    // Emptied again, the list is back; Alt+6 puts in the sixth.
    r.set_sql("");
    r.draw();
    assert_eq!(r.starter_lines().1.len(), 6);
    r.chord("6", M::ALT);
    assert_eq!(r.tab().editor().text(), TRACES);
    assert!(r.sent_runs(tab).is_empty());

    // In a text, as a block of its own after the query the caret is in, with a blank line
    // between: one undo step.
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(0, 3));
    r.chord("1", M::ALT);
    assert_eq!(r.tab().editor().text(), format!("{TRACES}\n\n{FAILED}"));
    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), TRACES);
    // A key past the list does nothing.
    r.chord("9", M::ALT);
    assert_eq!(r.tab().editor().text(), TRACES);
}

/// The editor's menu (a right click) lists the starters, and the one picked goes in where the
/// click was: the caret moves there first.
#[test]
fn the_editors_menu_inserts_a_starter() {
    let Some(mut r) = Rig::builder().connections(APP).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("requests | take 1\n\nexceptions | take 1");
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(0, 0));
    r.draw();
    let editor = r.layout().editor;
    // Below the text, past the gutter: inside its last line, the second query.
    r.click(editor.x + 120, editor.y + editor.h / 2, MouseButton::Right);
    let caret = r.tab().editor().field().cursor();
    assert!(caret.line == 2 && caret.index > 0, "the caret is where the click was: {caret:?}");
    // After run and the clipboard, which every tab's editor has, and before the tab's menu.
    let all: Vec<String> = r.menu_entries().into_iter().map(|it| it.label).collect();
    assert_eq!(all[..6], ["Run", "Run all", "Cut", "Copy", "Paste", "Select all"]);
    assert_eq!(all.last().map(String::as_str), Some("This tab ▸"));
    let items = &r.menu_entries()[6..12];
    assert_eq!((items[0].label.as_str(), items[0].hint.as_str()), ("Failed requests by name and result code", "Alt+1"));
    assert_eq!((items[5].label.as_str(), items[5].hint.as_str()), ("Traces by severity", "Alt+6"));
    r.menu_pick("Traces by severity");
    assert_eq!(r.tab().editor().text(), format!("requests | take 1\n\nexceptions | take 1\n\n{TRACES}"));
    assert!(r.sent_runs(r.tab_id()).is_empty());
}

/// A workspace offers its starters while its tables are unknown, and once they are known only
/// those whose tables it has, `Usage`'s among them.
#[test]
fn a_workspace_offers_the_starters_of_its_tables() {
    let Some(mut r) = Rig::builder().connections(WORKSPACE).scripted() else { return };
    assert_eq!(r.starter_lines().0.len(), 7, "all, while the tables are unknown");
    r.focus(Focus::Editor);
    r.key(NamedKey::Space, M::CONTROL);
    let tables = r.schema_requests("logs");
    assert!(matches!(tables[..], [SchemaRequest::Tables { .. }]), "{tables:?}");
    let list = ["AppRequests", "AppExceptions", "Usage"].map(|n| TableInfo::new(n, TableKind::Table)).to_vec();
    r.schema_part("logs", tables[0].clone(), SchemaPart::Tables(list));
    r.key(NamedKey::Escape, NONE);
    assert_eq!(
        r.starter_lines().0,
        [
            "Failed requests by name and result code",
            "Slowest requests by name",
            "Exceptions by type and message",
            "Requests and failures over time",
            "Data volume by table"
        ]
    );
    r.chord("5", M::ALT);
    assert_eq!(r.tab().editor().text(), "Usage\n| summarize MB = sum(Quantity) by DataType\n| order by MB desc");
}

/// A tab on another engine lists none, keeps the keys of the empty editor, and its editor's
/// menu has none.
#[test]
fn a_sql_tab_has_no_starters() {
    let Some(mut r) = Rig::builder().scripted() else { return };
    assert_eq!(r.starter_lines(), (vec![], vec![]));
    r.focus(Focus::Editor);
    r.chord("1", M::ALT);
    assert_eq!(r.tab().editor().text(), "");
    let editor = r.layout().editor;
    r.click(editor.x + 40, editor.y + editor.h / 2, MouseButton::Right);
    assert!(!r.menu_entries().is_empty() && r.menu_entries().iter().all(|it| !it.hint.starts_with("Alt+")), "{:?}", r.menu_entries());
}

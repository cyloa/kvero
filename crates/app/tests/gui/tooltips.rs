//! What the pointer resting on the window's frame says: the buttons and marks of the sidebar's
//! rows and the names it has no room for, its history's whole statements, the strip's "+", the
//! parts of the status bar that do something, and a column's header the grid cuts.

use kvero::sidebar::Group;
use kvero_ui::canvas::Rect;

use super::mcp::MCP_CONNECTIONS;
use super::*;

fn middle(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn rest(r: &mut Rig, at: Rect) -> Option<String> {
    let (x, y) = middle(at);
    r.rest_on(x, y)
}

fn conn(id: &str) -> Row {
    Row::Conn { id: id.into(), grouped: false }
}

/// Rests on the name of `row`, at its left.
fn rest_on_name(r: &mut Rig, row: &Row) -> Option<String> {
    let at = r.sidebar().row_rect(row).unwrap_or_else(|| panic!("{row:?} shows"));
    r.rest_on(at.x + 50, at.y + at.h / 2)
}

/// The buttons on a connection's row, which show under the pointer, say what they do and which
/// key does it; the mark after a name says whose tab works on it. A name with room says nothing.
#[test]
fn a_connections_row() {
    let Some(mut r) = Rig::builder().connections(&format!("{}{}{}", sqlite("a", "Orders"), sqlite("b", "Billing"), sqlite("c", "Archive"))).scripted() else {
        return;
    };
    r.chord("t", M::CONTROL);
    r.switch_to("Billing");
    assert_eq!(rest_on_name(&mut r, &conn("c")), None);
    let [here, new_tab] = r.sidebar().row_buttons(&conn("c")).expect("the row under the pointer has them");
    assert_eq!(rest(&mut r, here).as_deref(), Some("Open in this tab (Enter)"));
    assert_eq!(rest(&mut r, new_tab).as_deref(), Some("Open in a new tab (Ctrl+Enter)"));
    for (id, says) in [("b", "This tab works on it"), ("a", "Another tab works on it")] {
        let mark = r.sidebar().row_mark(&conn(id)).expect("a tab works on it");
        assert_eq!(rest(&mut r, mark).as_deref(), Some(says));
    }
    assert_eq!(r.sidebar().row_mark(&conn("c")), None);
    // A click takes the tooltip away and does what it said.
    r.rest_on(middle(new_tab).0, middle(new_tab).1);
    r.click(middle(new_tab).0, middle(new_tab).1, MouseButton::Left);
    assert_eq!((r.tooltip(), r.tabs().len(), r.tab().connection().name.as_str()), (None, 3, "Archive"));
}

/// The names the sidebar cuts are told whole: a connection's, a group's, a pin's with where it
/// came from, this tab's header, and a table in the tree.
#[test]
fn names_the_sidebar_cuts() {
    const LONG: &str = "Archive of the customer reports of 2019 in the old hall";
    const GROUP: &str = "Everything that is only read once a year, for the audit";
    const PIN: &str = "customers_with_more_than_one_open_order_this_year";
    const TABLE: &str = "a_table_whose_name_is_longer_than_the_sidebar_is_wide";
    let conns = format!("{}{}", sqlite("a", LONG), sqlite_conn("g", "Audit", "g.sqlite", &format!("group = \"{GROUP}\"")));
    let Some(mut r) = Rig::builder().connections(&conns).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    assert_eq!(rest_on_name(&mut r, &conn("a")).as_deref(), Some(LONG));
    assert_eq!(rest_on_name(&mut r, &Row::Group(Group::Named(GROUP.into()))).as_deref(), Some(GROUP));
    assert_eq!(rest_on_name(&mut r, &Row::ThisTab), Some(format!("untitled\n{LONG}")));
    r.event(Event::Pins(vec![PinInfo {
        name: PIN.into(),
        connection: "a".into(),
        connection_name: "Orders".into(),
        sql: "SELECT 1".into(),
        rows: 1,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: None,
    }]));
    let tip = rest_on_name(&mut r, &Row::Pin(PIN.into())).expect("cut");
    assert!(tip.starts_with(&format!("{PIN}\n")) && tip.contains("Orders"), "{tip}");

    r.run_to_end(&format!("CREATE TABLE {TABLE} (id INTEGER); CREATE TABLE short (id INTEGER)"));
    r.key(NamedKey::F5, NONE);
    r.pump_until("the tables", |r| shown(r, "a").iter().any(|l| l.trim() == TABLE));
    r.draw();
    let head = r.sidebar().schema_header();
    let tree = Rect::new(head.x, head.bottom(), head.w, r.layout().sidebar.bottom() - head.bottom());
    let told: Vec<String> = (tree.y..tree.y + 90).step_by(8).filter_map(|y| r.rest_on(tree.x + 60, y)).collect();
    assert!(!told.is_empty() && told.iter().all(|t| t.starts_with(TABLE)), "{TABLE} only: {told:?}");
}

/// In the smallest window the headers of the sidebar are cut too: the pointer tells their names,
/// and the "+" stays beside the Connections one.
#[test]
fn headers_in_a_narrow_sidebar() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).window(480, 300).scripted() else { return };
    let header = r.sidebar().row_rect(&Row::Section(kvero::sidebar::Section::Connections)).unwrap();
    let plus = r.sidebar().add_button();
    assert!(header.contains(f64::from(plus.x), f64::from(plus.y)) && header.contains(f64::from(plus.right() - 1), f64::from(plus.bottom() - 1)));
    assert_eq!(r.rest_on(plus.x - 6, middle(header).1).as_deref(), Some("Connections"));
    assert_eq!(rest(&mut r, plus).as_deref(), Some("New connection (Ctrl+N)"));
}

/// A history row tells its whole statement under when and how it went, "Failed" first where it
/// did; a very long statement is told as far as a tooltip reasonably goes.
#[test]
fn a_history_row_tells_its_statement() {
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    let sql = "SELECT 1 AS one,\n       'the second column' AS two,\n       'and a third, past the row' AS three";
    r.run_to_end(sql);
    r.run_to_end("SELECT nope");
    r.run_to_end(&format!("SELECT {}", (0..300).map(|i| format!("{i} AS c{i}")).collect::<Vec<_>>().join(",\n  ")));
    let rows: Vec<Row> = r.sidebar().rows.iter().filter(|x| matches!(x, Row::History(_))).cloned().collect();
    assert_eq!(rows.len(), 3, "newest first");
    let tip = rest_on_name(&mut r, &rows[2]).expect("a tooltip");
    let (head, told) = tip.split_once('\n').unwrap();
    assert!(head.starts_with("1 row · ") && head.ends_with("just now"), "{head}");
    assert_eq!(told, sql);
    let tip = rest_on_name(&mut r, &rows[1]).expect("a tooltip");
    assert!(tip.starts_with("Failed · ") && tip.ends_with("\nSELECT nope"), "{tip}");
    let tip = rest_on_name(&mut r, &rows[0]).expect("a tooltip");
    assert!(tip.starts_with("1 row") && tip.ends_with("\n…") && tip.lines().count() < 20, "{tip}");
}

/// The strip's "+" and the parts of the status bar that can be clicked say what they do, with
/// their keys; the bar's other parts say nothing.
#[test]
fn the_strip_and_the_status_bar() {
    let logs = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nenv = \"prod\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";
    let Some(mut r) = Rig::builder().connections(logs).scripted() else { return };
    let plus = r.strip_new();
    assert_eq!(rest(&mut r, plus).as_deref(), Some("New tab on this connection (Ctrl+T)"));
    let at = |r: &Rig, text: &str| r.status_rect(text).unwrap_or_else(|| panic!("{text:?} shows: {:?}", r.status()));
    for (text, says) in [
        ("prod", "Change this tab's connection (Ctrl+P)"),
        ("Shop telemetry", "Change this tab's connection (Ctrl+P)"),
        ("last 24 hours", "Choose the time range (Ctrl+Shift+D)"),
    ] {
        let seg = at(&r, text);
        assert_eq!(rest(&mut r, seg).as_deref(), Some(says), "{text}");
    }
    let bar = r.layout().status;
    assert_eq!(r.rest_on(bar.x + bar.w / 2, bar.y + bar.h / 2), None, "nothing to click there");

    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    r.request(Request::Run { connection: "Shop dev".into(), sql: "SELECT 1 AS one".into(), note: String::new(), timespan: None });
    r.draw();
    let seg = at(&r, "MCP request · Ctrl+Shift+A");
    assert_eq!(rest(&mut r, seg).as_deref(), Some("Look at the request (Ctrl+Shift+A)"));
}

/// The header of a column the grid cuts tells its name and type; one with room says nothing,
/// and neither does a cell under a cut header.
#[test]
fn a_cut_column_header() {
    let name = "the_name_of_a_column_that_goes_on_and_on_far_past_the_widest_a_column_gets_on_its_own_".repeat(2);
    let Some(mut r) = Rig::builder().connections(&sqlite("a", "Orders")).start() else { return };
    sqlite_file(r.dir.path(), "a.sqlite");
    r.run_to_end(&format!("CREATE TABLE t (note TEXT, \"{name}\" INTEGER); INSERT INTO t VALUES ('wider than its header', 2); SELECT * FROM t"));
    let res = r.tab().current_result().expect("the grid shows");
    let widths = res.grid.column_widths().to_vec();
    let (x0, top) = (res.grid.body().x, r.layout().grid.y + 6);
    let second = x0 + widths[0] + 40;
    assert_eq!(r.rest_on(second, top), Some(format!("{name}\nINTEGER")));
    assert_eq!(r.rest_on(x0 + widths[0] / 2, top), None, "the note's has room");
    let cell = r.tab().current_result().unwrap().grid.body().y + 10;
    assert_eq!(r.rest_on(second, cell), None);
}

/// Images of the tooltips, for a person to look at.
#[test]
#[ignore = "writes images to look at"]
fn tooltip_snapshots() {
    for (name, theme, scale, (w, h)) in
        [("dark", Theme::default(), 1.0, (1280, 800)), ("light", Theme::of(LATTE), 2.0, (1280, 800)), ("small", Theme::default(), 1.0, (480, 300))]
    {
        let conns = format!("{}{}", sqlite("a", "Orders"), sqlite("b", "Archive of the customer reports of 2019"));
        let Some(mut r) = Rig::builder().connections(&conns).theme(theme, scale).window(w, h).start() else { return };
        sqlite_file(r.dir.path(), "a.sqlite");
        r.run_to_end("SELECT nope");
        r.run_to_end(
            "SELECT 1 AS id,\n  'x' AS the_name_of_a_column_that_goes_on_and_on_far_past_the_widest_a_column_gets_on_its_own_and_further\nFROM (SELECT 1)",
        );
        rest_on_name(&mut r, &conn("b"));
        r.snap(&format!("tip-cut-{name}"));
        if let Some([_, new_tab]) = r.sidebar().row_buttons(&conn("b")) {
            rest(&mut r, new_tab);
            r.snap(&format!("tip-new-tab-{name}"));
        }
        let rows: Vec<Row> = r.sidebar().rows.iter().filter(|x| matches!(x, Row::History(_))).cloned().collect();
        for (row, which) in rows.iter().zip(["history", "failed"]) {
            if r.sidebar().row_rect(row).is_some() {
                rest_on_name(&mut r, row);
                r.snap(&format!("tip-{which}-{name}"));
            }
        }
        let res = r.tab().current_result().expect("the grid shows");
        let (x, y) = (res.grid.body().x + res.grid.column_widths()[0] + (20.0 * scale) as i32, r.layout().grid.y + 6);
        r.rest_on(x, y);
        r.snap(&format!("tip-header-{name}"));
        if let Some(seg) = r.status_rect("Orders") {
            rest(&mut r, seg);
            r.snap(&format!("tip-status-{name}"));
        }
    }
}

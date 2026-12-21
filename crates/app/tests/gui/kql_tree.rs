//! The schema tree of a workspace on the real engine against a fake query API (never Azure):
//! a table's menu shows its latest rows, by the time column its metadata names, and resting
//! the pointer on a column shows the description the metadata gives for it.
//!
//! Unix only: the fake `az` is a shell script.
#![cfg(unix)]

use kvero_ui::widgets::tree::{Children, Node};

use super::kql_errors::{fake, rig};
use super::*;

/// The node labelled `label` among `nodes` and their loaded children.
fn find<'a>(nodes: &'a [Node], label: &str) -> Option<&'a Node> {
    nodes.iter().find_map(|n| {
        if n.label == label {
            return Some(n);
        }
        match &n.children {
            Children::Loaded(kids) => find(kids, label),
            _ => None,
        }
    })
}

fn node_id(r: &Rig, label: &str) -> u64 {
    find(schema(r, "logs").tree.roots(), label).unwrap_or_else(|| panic!("no {label} in {:?}", shown(r, "logs"))).id
}

#[test]
fn a_table_shows_its_latest_rows_and_a_column_what_it_holds() {
    let fake = fake(true);
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = rig(&fake, az_dir.path(), true) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | take 1");
    r.pump_until("the groups", |a| a.schema_of("logs").is_some_and(|s| matches!(s.tree.top(), Children::Loaded(_))));
    let group = schema(&r, "logs").tree.roots()[0].id;
    to_tree(&mut r);
    r.select_in_tree("logs", group);
    r.key(NamedKey::ArrowRight, NONE);
    r.pump_until("the group's tables", |a| shown(a, "logs").iter().any(|l| l.contains("All tables")));

    // Its menu, from the keys: the latest rows first, by the table's time column.
    let table = node_id(&r, "AppRequests");
    r.select_in_tree("logs", table);
    r.key(NamedKey::ContextMenu, NONE);
    assert_eq!(r.menu_lit().as_deref(), Some("Latest 100 rows"));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().editor().text(), "AppRequests\n| top 100 by TimeGenerated desc");
    r.wait_run();

    // Resting on a column: its name and type, and what the metadata says it holds.
    to_tree(&mut r);
    r.select_in_tree("logs", table);
    r.key(NamedKey::ArrowRight, NONE);
    r.pump_until("the table's columns", |a| find(schema(a, "logs").tree.roots(), "TimeGenerated").is_some());
    let column = node_id(&r, "TimeGenerated");
    let side = r.layout().sidebar;
    let x = side.x + side.w / 2;
    let y = (side.y..side.bottom()).find(|&y| schema(&r, "logs").tree.node_id_at(f64::from(x), f64::from(y)) == Some(column)).expect("the column's row shows");
    r.send(Input::PointerMove { x: f64::from(x), y: f64::from(y + 2) });
    let due = r.wake_deadline().expect("the tooltip is waited for");
    r.pass(Duration::from_millis(600));
    r.wake(due.max(r.now()));
    assert_eq!(r.tooltip(), Some("TimeGenerated · datetime\nDate and time when request processing started."));

    // With the sidebar folded away the editor is there, and no row of the tree speaks.
    r.send(Input::PointerMove { x: 900.0, y: 400.0 });
    r.chord("b", M::CONTROL);
    r.draw();
    r.send(Input::PointerMove { x: f64::from(x), y: f64::from(y + 2) });
    let due = r.wake_deadline();
    r.pass(Duration::from_millis(600));
    r.wake(due.unwrap_or(r.now()).max(r.now()));
    assert_eq!(r.tooltip(), None);
}

//! "Show this operation", the grid's item on a row of a result on Azure Monitor Logs, on the
//! real engine against a fake query API and a fake Azure CLI (never Azure, never the user's own
//! `az`): offered on a row with an operation id and on that line of the row opened under itself,
//! not without the column, on a row whose id is empty, on another line, in an MCP tab, or on a
//! result from before the profile was pointed at another resource; chosen, a new tab runs the
//! query of the operation's items, its time filter in the text and no range sent with it, and
//! none in the text either for a row without a time whose run sent no range.
//!
//! Unix only: the fake `az` is a shell script.
#![cfg(unix)]

use std::path::Path;

use kvero_core::driver::TimeRange;
use kvero_testkit::{Answer, FakeHttps, Recorded};
use kvero_ui::canvas::Rect;

use super::azure_logs::{fake_az, recorded};
use super::*;

const APP: &str = "aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa";
const ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const ITEM: &str = "Show this operation";

/// What the operation's query lists, as the user expects to see it written.
const QUERY: &str = "union isfuzzy=true requests, dependencies, exceptions, traces, customEvents, pageViews, availabilityResults\n\
    | where timestamp between (datetime(2026-12-02T10:15:30Z) .. datetime(2026-12-04T10:15:30Z))\n\
    | where operation_Id == '4bf92f3577b34da6a3ce929d0e0e4736'\n\
    | project timestamp, itemType, name, message, duration, success, resultCode, severityLevel, type, outerMessage, operation_ParentId, id, cloud_RoleName, customDimensions\n\
    | order by timestamp asc";

/// The body a request sent, `None` for the metadata's GET.
fn body_of(req: &Recorded) -> Option<Value> {
    serde_json::from_slice(&req.body).ok()
}

/// The query a request sent.
fn query_of(req: &Recorded) -> Option<String> {
    body_of(req)?.get("query")?.as_str().map(str::to_string)
}

/// An answer of one table, `columns` by name and type.
fn table(columns: &[(&str, &str)], rows: Value) -> Answer {
    let columns: Vec<Value> = columns.iter().map(|(n, t)| serde_json::json!({ "name": n, "type": t })).collect();
    Answer::json(200, serde_json::json!({ "tables": [{ "name": "PrimaryResult", "columns": columns, "rows": rows }] }).to_string())
}

/// The fake API of an Application Insights resource: its metadata; the items of an operation;
/// `getschema`; for a query that projects the id alone, a row of it without a time; the rows of
/// requests, one of them without an operation id, for another query that projects the id; rows
/// of names and counts for everything else.
fn fake_api() -> FakeHttps {
    FakeHttps::start(|req| {
        let Some(q) = query_of(req) else { return recorded("meta-ai.json") };
        if q.starts_with("union isfuzzy=true") {
            table(
                &[("timestamp", "datetime"), ("itemType", "string"), ("name", "string")],
                serde_json::json!([["2026-12-03T10:15:30.1234567Z", "request", "GET /checkout"], ["2026-12-03T10:15:30.2Z", "dependency", "SQL: shop"]]),
            )
        } else if q.trim_end().ends_with("getschema") {
            table(
                &[("ColumnName", "string"), ("ColumnOrdinal", "int"), ("DataType", "string"), ("ColumnType", "string")],
                serde_json::json!([
                    ["timestamp", 0, "System.DateTime", "datetime"],
                    ["name", 1, "System.String", "string"],
                    ["operation_Id", 2, "System.String", "string"]
                ]),
            )
        } else if q.trim_end().ends_with("| project operation_Id") {
            table(&[("operation_Id", "string")], serde_json::json!([[ID]]))
        } else if q.contains("operation_Id") {
            table(
                &[("timestamp", "datetime"), ("name", "string"), ("operation_Id", "string")],
                serde_json::json!([["2026-12-03T10:15:30.1234567Z", "GET /checkout", ID], ["2026-12-03T10:16:00Z", "GET /orders", ""]]),
            )
        } else {
            table(&[("name", "string"), ("count_", "long")], serde_json::json!([["GET /checkout", 3]]))
        }
    })
}

/// The app with one Application Insights resource on the fake API, an hour by default, open to
/// MCP runs when `mcp`.
fn app_rig(fake: &FakeHttps, az_dir: &Path, mcp: bool) -> Option<Rig> {
    let mut conn = format!(
        "[[connection]]\nid = \"app\"\nname = \"Shop app\"\nengine = \"azure-logs\"\napp_id = \"{APP}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    if mcp {
        conn.push_str("mcp = \"run\"\n");
    }
    let settings = Settings { azure_cli: Some(fake_az(az_dir)), ..Settings::default() };
    let b = Rig::builder().connections(&conn).settings(settings);
    if mcp { b.mcp("/home/me/shop-backend").start() } else { b.start() }
}

/// Right-clicks row `row` of the result that shows: the grid's menu, the labels of its items.
fn grid_menu(r: &mut Rig, row: i32) -> Vec<String> {
    let res = r.tab().current_result().expect("a result");
    let (body, h) = (res.grid.body(), res.grid.row_height());
    r.click(body.x + 10, body.y + row * h + h / 2, MouseButton::Right);
    r.menu_entries().into_iter().map(|it| it.label).collect()
}

#[test]
fn a_row_shows_its_operation_in_a_new_tab() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = app_rig(&fake, az_dir.path(), false) else { return };
    r.focus(Focus::Editor);

    // A result without the column: not offered.
    r.run_to_end("requests\n| summarize count() by name");
    assert!(!grid_menu(&mut r, 0).iter().any(|l| l == ITEM));
    r.key(NamedKey::Escape, NONE);

    // A row without an id: not offered. One with: offered, after the items that filter the
    // query by the cell's value, before the cell viewer's.
    r.focus(Focus::Editor);
    r.run_to_end("requests\n| project timestamp, name, operation_Id");
    assert!(!grid_menu(&mut r, 1).iter().any(|l| l == ITEM), "an empty id");
    r.key(NamedKey::Escape, NONE);
    let labels = grid_menu(&mut r, 0);
    let at = labels.iter().position(|l| l == ITEM).expect("offered on a row with an id");
    assert!(labels[at - 1].starts_with("Add | where timestamp"), "{labels:?}");
    assert_eq!(labels[at + 1], "Show the cell viewer", "{labels:?}");
    r.key(NamedKey::Escape, NONE);

    // The row opened under itself: on the line of the operation's id, not on another line.
    let e: Rect = r.tab().current_result().expect("a result").grid.expander_rect(0).expect("row 1 shows");
    r.click(e.x + e.w / 2, e.y + e.h / 2, MouseButton::Left);
    let line = |r: &mut Rig, line: usize| -> Vec<String> {
        let at = r.tab().current_result().unwrap().grid.line_rect(0, line).expect("the line shows");
        r.click(at.x + at.w / 2, at.y + at.h / 2, MouseButton::Right);
        r.menu_entries().into_iter().map(|it| it.label).collect()
    };
    let labels = line(&mut r, 1);
    assert!(labels.iter().any(|l| l.starts_with("Add | where name")) && !labels.iter().any(|l| l == ITEM), "the name's line: {labels:?}");
    r.key(NamedKey::Escape, NONE);
    let labels = line(&mut r, 2);
    let at = labels.iter().position(|l| l == ITEM).expect("offered on the id's line");
    assert!(labels[at - 1].starts_with("Add | where operation_Id"), "{labels:?}");

    // Chosen: a new tab beside it, on the same connection, with the query, its range set in
    // the query, run at once; the request carries the query and no range.
    let before = r.tabs().len();
    let (first, place) = (r.tab().id(), r.tabs().active_index());
    r.menu_pick(ITEM);
    r.pump_until("the new tab's run to start", |r| r.tab().id() != first && r.tab().run_id().is_some());
    r.wait_run();
    assert_eq!((r.tabs().len(), r.tabs().active_index()), (before + 1, place + 1));
    let t = r.tab();
    assert!(!t.is_mcp() && t.connection().id == "app");
    assert_eq!(t.editor().text(), QUERY);
    assert_eq!(t.time_range(), Some(TimeRange::Query));
    assert_eq!(t.current_result().map(|res| res.set.rows()), Some(2), "the operation's items");
    let sent: Vec<Value> = fake.requests().iter().filter_map(body_of).filter(|b| b["query"].as_str().is_some_and(|q| q.starts_with("union "))).collect();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["query"], QUERY);
    assert!(sent[0].get("timespan").is_none(), "{}", sent[0]);
}

/// An MCP tab's result is the client's: its rows lead to no new tab.
#[test]
fn an_mcp_tab_offers_no_operation() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = app_rig(&fake, az_dir.path(), true) else { return };
    let c = r.request(Request::Run {
        connection: "Shop app".into(),
        sql: "requests | project timestamp, name, operation_Id".into(),
        note: String::new(),
        timespan: None,
    });
    r.pump_until("the request to wait for the user", |r| r.mcp_waiting() == 1);
    r.open_card();
    r.wait_armed();
    r.press("Run");
    r.answer(c);
    r.settle(Duration::from_millis(300));
    assert!(r.tab().is_mcp());
    assert_eq!(r.tab().current_result().map(|res| res.set.rows()), Some(2));
    let labels = grid_menu(&mut r, 0);
    assert!(labels.iter().any(|l| l == "Copy column name") && !labels.iter().any(|l| l == ITEM), "{labels:?}");
}

/// A result whose run sent no range, as its query filters on its own time, and whose rows have
/// no time: the operation's query looks through all the data the resource keeps, not through
/// the tab's range, which those rows need not be in.
#[test]
fn an_operation_of_a_query_that_sets_its_own_times() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = app_rig(&fake, az_dir.path(), false) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("requests\n| where timestamp between (ago(7d) .. ago(6d))\n| project operation_Id");
    let range = r.tab().current_result().and_then(|res| res.range);
    assert!(range.is_some_and(|x| x.sent.is_none()), "no range sent: {range:?}");
    let first = r.tab().id();
    assert!(grid_menu(&mut r, 0).iter().any(|l| l == ITEM));
    r.menu_pick(ITEM);
    r.pump_until("the new tab's run to start", |r| r.tab().id() != first && r.tab().run_id().is_some());
    r.wait_run();
    let text = r.tab().editor().text();
    assert!(!text.contains("between"), "no time filter: {text}");
    assert!(text.contains(&format!("| where operation_Id == '{ID}'")), "{text}");
}

/// A result from where the profile connected before it was pointed at another resource: its
/// operation ids are of the old resource's data, and the new tab would query the new one, so
/// the item is not offered; chosen from a menu that opened before the change, no tab opens.
#[test]
fn no_operation_from_before_the_profile_moved() {
    let fake = fake_api();
    let az_dir = tempfile::tempdir().unwrap();
    let Some(mut r) = app_rig(&fake, az_dir.path(), false) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("requests\n| project timestamp, name, operation_Id");
    assert!(grid_menu(&mut r, 0).iter().any(|l| l == ITEM));
    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&text.replace(APP, "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"));
    assert!(r.tab().current_result().is_some_and(|res| res.profile.changed()));
    let tabs = r.tabs().len();
    r.menu_pick(ITEM);
    assert_eq!(r.tabs().len(), tabs, "no new tab");
    assert!(r.notice().is_some_and(|n| n.starts_with("This result came from where the connection's profile connected before")), "{:?}", r.notice());
    assert!(!grid_menu(&mut r, 0).iter().any(|l| l == ITEM), "no longer offered");
}

//! A row opened under itself in the grid, and what its lines' menus write into the query: on
//! SQLite (the real engine) a condition in the statement's WHERE, and on Azure Monitor Logs
//! (the real engine against a fake query API) `| where` and `| extend` on the values inside a
//! dynamic column. Each runs the query at once, and Ctrl+Z takes the change out of the editor.

use super::*;

/// The grid of the result that shows.
fn grid(r: &Rig) -> &kvero_ui::widgets::grid::Grid {
    &r.tab().current_result().expect("a result").grid
}

/// The centre of a rect.
fn centre(rect: kvero_ui::canvas::Rect) -> (i32, i32) {
    (rect.x + rect.w / 2, rect.y + rect.h / 2)
}

/// Right-clicks line `line` of open row `row`: its menu opens.
fn line_menu(r: &mut Rig, row: u64, line: usize) {
    let (x, y) = centre(grid(r).line_rect(row, line).expect("the line shows"));
    r.click(x, y, MouseButton::Right);
}

/// Unfolds line `line` of open row `row` by its chevron: the lines it holds show.
fn unfold(r: &mut Rig, row: u64, line: usize) {
    let (x, y) = centre(grid(r).fold_rect(row, line).expect("the line holds others"));
    r.click(x, y, MouseButton::Left);
    assert!(grid(r).is_unfolded(row, line));
}

fn labels(r: &Rig) -> Vec<String> {
    r.menu_entries().into_iter().map(|e| e.label).collect()
}

/// Picks `label` from the menu that is open, which runs the query again, and waits for that
/// run to end.
fn pick_and_run(r: &mut Rig, label: &str) {
    let before = r.tab().run_id();
    r.menu_pick(label);
    r.pump_until("the run to start", move |r| r.tab().run_id() != before);
    r.wait_run();
}

/// The tooltip of the menu item `label`, once the pointer rested on it.
fn item_tip(r: &mut Rig, label: &str) -> Option<String> {
    let (x, y) = centre(r.menu_item_rect(label)?);
    r.send(Input::PointerMove { x: x as f64, y: y as f64 });
    let due = r.wake_deadline()?;
    r.pass(Duration::from_millis(600));
    r.wake(due.max(r.now()));
    r.tooltip().map(str::to_string)
}

/// The chevron opens a row: its columns as lines. A line's menu adds its value to the query's
/// WHERE and runs it; Ctrl+Z takes the condition out of the editor again.
#[test]
fn a_rows_line_filters_the_sql_it_came_from() {
    let Some(mut r) = Rig::builder().connections(&sqlite("lite", "Lite")).start() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.focus(Focus::Editor);
    r.run_to_end("CREATE TABLE t (id INTEGER, status TEXT, note TEXT); INSERT INTO t VALUES (1, 'open', 'a'), (2, 'closed', NULL), (3, 'open', NULL)");
    let sql = "SELECT id, status, note FROM t ORDER BY id";
    r.run_to_end(sql);
    assert_eq!(r.tab().current_result().unwrap().set.rows(), 3);

    let (x, y) = centre(grid(&r).expander_rect(0).expect("row 1 shows"));
    r.click(x, y, MouseButton::Left);
    assert_eq!(grid(&r).open_rows(), vec![0]);
    let names: Vec<String> = grid(&r).details(0).unwrap().iter().map(|l| l.name.clone()).collect();
    assert_eq!(names, ["id", "status", "note"]);

    line_menu(&mut r, 0, 1);
    let items = labels(&r);
    assert!(items.contains(&"Add WHERE status = 'open'".to_string()), "{items:?}");
    assert!(items.contains(&"Add WHERE status <> 'open'".to_string()), "{items:?}");
    assert!(!items.iter().any(|l| l.contains("extend")), "SQL has no extend: {items:?}");
    assert_eq!(grid(&r).picked(), Some((0, 1)));
    assert_eq!(grid(&r).cursor(), kvero_ui::widgets::grid::Cell { row: 0, col: 1 }, "the cursor on the line's cell");
    pick_and_run(&mut r, "Add WHERE status = 'open'");
    assert_eq!(r.tab().editor().text(), "SELECT id, status, note FROM t WHERE status = 'open' ORDER BY id");
    assert_eq!(r.tab().current_result().unwrap().set.rows(), 2, "the query ran with it");
    assert_eq!(r.notice(), Some("Added WHERE status = 'open': Ctrl+Z takes it out"));
    assert!(grid(&r).open_rows().is_empty(), "a new result, no row open");

    // A NULL is asked about with IS NULL, ANDed with the condition there; from a cell's menu
    // (the second row's note).
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    assert_eq!(grid(&r).open_rows(), vec![0], "Space opens the cursor's row");
    r.key(NamedKey::Space, NONE);
    assert!(grid(&r).open_rows().is_empty(), "and closes it");
    let body = grid(&r).body();
    let (nx, ny) = (body.x + grid(&r).column_widths()[0] + grid(&r).column_widths()[1] + 10, body.y + grid(&r).row_height() + 4);
    r.click(nx, ny, MouseButton::Right);
    assert!(labels(&r).contains(&"Add AND note IS NOT NULL".to_string()), "{:?}", labels(&r));
    pick_and_run(&mut r, "Add AND note IS NOT NULL");
    assert_eq!(r.tab().editor().text(), "SELECT id, status, note FROM t WHERE status = 'open' AND note IS NOT NULL ORDER BY id");

    // Ctrl+Z takes the last one out, then the first.
    r.focus(Focus::Editor);
    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), "SELECT id, status, note FROM t WHERE status = 'open' ORDER BY id");
    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), sql);
}

/// What cannot be written into the statement is greyed, its tooltip saying why; and a statement
/// changed in the editor since it ran is left alone.
#[test]
fn a_filter_that_cannot_be_written_says_why() {
    let Some(mut r) = Rig::builder().connections(&sqlite("lite", "Lite")).start() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.focus(Focus::Editor);
    r.run_to_end("SELECT 1 AS n UNION ALL SELECT 2");
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    line_menu(&mut r, 0, 0);
    let item = r.menu_entries().into_iter().find(|e| e.label == "Filter the query by this value").expect("the greyed item");
    assert!(!item.enabled);
    let tip = item_tip(&mut r, "Filter the query by this value");
    assert_eq!(tip.as_deref(), Some("Not here: its statement combines SELECTs (UNION, INTERSECT or EXCEPT)"));
    r.key(NamedKey::Escape, NONE);

    r.focus(Focus::Editor);
    r.run_to_end("CREATE TABLE u (n INTEGER); INSERT INTO u VALUES (1)");
    r.run_to_end("SELECT n FROM u");
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    line_menu(&mut r, 0, 0);
    // The statement is changed in the editor while the menu is open.
    r.active_editor_mut().set_text("SELECT n + 1 FROM u");
    r.menu_pick("Add WHERE n = 1");
    assert_eq!(r.tab().editor().text(), "SELECT n + 1 FROM u", "left alone");
    assert_eq!(r.notice(), Some("The statement changed in the editor since it ran: run it again to filter it"));
}

/// A result of a selection (part of a statement) is filtered as it ran: the new text is
/// selected and runs alone, not the statement around it.
#[test]
fn a_result_of_a_selection_is_filtered_as_one() {
    let Some(mut r) = Rig::builder().connections(&sqlite("lite", "Lite")).start() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.focus(Focus::Editor);
    r.run_to_end("CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (1), (2), (3)");
    let part = "SELECT n FROM t";
    r.set_sql(&format!("{part}\nORDER BY n LIMIT 1"));
    let f = r.active_editor_mut().field_mut();
    let (a, b) = (f.pos_of(0), f.pos_of(part.len()));
    f.select(a, b);
    let before = r.tab().run_id();
    r.key(NamedKey::Enter, M::CONTROL);
    r.pump_until("the run to start", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert_eq!(r.tab().current_result().unwrap().set.rows(), 3, "the selection ran");

    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    line_menu(&mut r, 0, 0);
    pick_and_run(&mut r, "Add WHERE n <> 1");
    assert_eq!(r.tab().editor().text(), "SELECT n FROM t WHERE n <> 1\nORDER BY n LIMIT 1");
    assert_eq!(r.tab().current_result().unwrap().set.rows(), 2, "the new text ran, not the statement with its LIMIT");
    assert_eq!(r.tab().editor().field().selected_text().as_deref(), Some("SELECT n FROM t WHERE n <> 1"));
}

/// The rows of a query on Azure Monitor Logs: a request's name, and its dynamic columns, the
/// cart in customDimensions a string of JSON as App Insights keeps an object there.
#[cfg(unix)]
const REQUESTS: &str = r#"{"tables":[{"name":"PrimaryResult","columns":[
    {"name":"name","type":"string"},
    {"name":"customDimensions","type":"dynamic"},
    {"name":"customMeasurements","type":"dynamic"}],
  "rows":[
    ["GET /", "{\"Region\":\"west\",\"Tier\":\"gold\",\"cart\":\"{\\\"items\\\": 2}\"}", "{\"duration ms\":12.5}"],
    ["GET /a", "{\"Region\":\"east\"}", null]]}]}"#;

/// On Azure Monitor Logs, a value inside a dynamic column (`customDimensions`,
/// `customMeasurements`) opens as a line of its own: its menu adds `| where` on it converted to
/// its JSON type, or `| extend` makes it a column, and the query runs with it at once.
#[cfg(unix)]
#[test]
fn a_value_inside_a_dynamic_filters_and_extends_the_kql() {
    use super::azure_logs::{WS, fake_az, recorded};
    use kvero_testkit::{Answer, FakeHttps};
    let fake = FakeHttps::start(|req| if req.method == "GET" { recorded("meta-la-cut.json") } else { Answer::json(200, REQUESTS) });
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    let sent = |fake: &FakeHttps| {
        let posts: Vec<_> = fake.requests().into_iter().filter(|q| q.method == "POST").collect();
        let body: Value = serde_json::from_slice(&posts.last().unwrap().body).unwrap();
        body["query"].as_str().unwrap().to_string()
    };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | take 10");
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    let lines: Vec<(u16, String, String)> = grid(&r).details(0).unwrap().iter().map(|l| (l.depth, l.name.clone(), l.value.clone())).collect();
    let names: Vec<(u16, &str)> = lines.iter().map(|(d, n, _)| (*d, n.as_str())).collect();
    assert_eq!(
        names,
        [(0, "name"), (0, "customDimensions"), (1, "Region"), (1, "Tier"), (1, "cart"), (2, "items"), (0, "customMeasurements"), (1, "duration ms")],
        "the cart's string of JSON opens as what it holds"
    );
    assert_eq!((lines[2].2.as_str(), lines[4].2.as_str(), lines[5].2.as_str()), ("west", r#"{"items": 2}"#, "2"));
    assert!(grid(&r).line_rect(0, 2).is_none(), "a dynamic's members start folded");
    unfold(&mut r, 0, 1);

    line_menu(&mut r, 0, 2);
    let items = labels(&r);
    for want in [
        "Add | where tostring(customDimensions.Region) == 'west'",
        "Add | where tostring(customDimensions.Region) != 'west'",
        "Add | extend Region = tostring(customDimensions.Region)",
        "Copy the path",
    ] {
        assert!(items.contains(&want.to_string()), "{want}: {items:?}");
    }
    r.menu_pick("Copy the path");
    assert_eq!(r.host.clipboard.as_deref(), Some("customDimensions.Region"));
    line_menu(&mut r, 0, 2);
    pick_and_run(&mut r, "Add | extend Region = tostring(customDimensions.Region)");
    assert_eq!(r.tab().editor().text(), "AppRequests | take 10\n| extend Region = tostring(customDimensions.Region)");
    assert_eq!(sent(&fake), "AppRequests | take 10\n| extend Region = tostring(customDimensions.Region)", "the query ran with it");

    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    unfold(&mut r, 0, 6);
    line_menu(&mut r, 0, 7);
    pick_and_run(&mut r, "Add | where todouble(customMeasurements['duration ms']) == 12.5");
    let want = "AppRequests | take 10\n| extend Region = tostring(customDimensions.Region)\n| where todouble(customMeasurements['duration ms']) == 12.5";
    assert_eq!((r.tab().editor().text(), sent(&fake)), (want.to_string(), want.to_string()));

    // Inside the cart's string: parsed on the way.
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    unfold(&mut r, 0, 1);
    unfold(&mut r, 0, 4);
    line_menu(&mut r, 0, 5);
    let items = labels(&r);
    assert!(items.contains(&"Add | extend items = todouble(parse_json(tostring(customDimensions.cart)).items)".to_string()), "{items:?}");
    pick_and_run(&mut r, "Add | where todouble(parse_json(tostring(customDimensions.cart)).items) == 2");
    let want = format!("{want}\n| where todouble(parse_json(tostring(customDimensions.cart)).items) == 2");
    assert_eq!((r.tab().editor().text(), sent(&fake)), (want.clone(), want));

    // A whole dynamic is compared by none of its values: greyed, and a cell's menu has it too.
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    line_menu(&mut r, 0, 1);
    let item = r.menu_entries().into_iter().find(|e| e.label == "Filter the query by this value").expect("greyed");
    assert!(!item.enabled);
}

/// The grid's menu says what choosing it does, as Space would: with every row selected (more
/// than the grid opens at once) it is the cursor's row's alone, which is open here.
#[test]
fn the_grids_menu_names_what_space_would_do() {
    let Some(mut r) = Rig::builder().connections(&sqlite("lite", "Lite")).start() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.focus(Focus::Editor);
    r.run_to_end("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 150) SELECT x FROM c");
    r.focus(Focus::Results);
    r.key(NamedKey::End, M::CONTROL);
    r.key(NamedKey::Space, NONE);
    assert_eq!(grid(&r).open_rows(), vec![149]);
    r.chord("a", M::CONTROL);
    assert_eq!(grid(&r).cursor().row, 149, "the cursor stays on the open row");
    // A cell of the selection keeps it.
    let row = grid(&r).expander_rect(149).expect("the last row shows");
    r.click(grid(&r).body().x + 10, row.y + row.h / 2, MouseButton::Right);
    let items = labels(&r);
    assert!(items.contains(&"Close the row".to_string()), "{items:?}");
    r.menu_pick("Close the row");
    assert!(grid(&r).open_rows().is_empty());
}

/// JSON in a SQLite text column opens under its row, folded; a value inside it, a string of
/// JSON on the way, filters the query with SQLite's json_extract, which runs, the rows whose
/// text is no JSON passed over; and its path copies as SQLite reads it.
#[test]
fn a_value_inside_json_filters_the_sql() {
    let Some(mut r) = Rig::builder().connections(&sqlite("lite", "Lite")).start() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.focus(Focus::Editor);
    r.run_to_end(
        r#"CREATE TABLE e (id INTEGER, doc TEXT); INSERT INTO e VALUES (1, '{"region":"eu","cart":"{\"items\": 2}"}'), (2, '{"region":"us","cart":"{\"items\": 5}"}'), (3, 'no JSON'), (4, '{"cart":"n/a"}')"#,
    );
    r.run_to_end("SELECT id, doc FROM e ORDER BY id");
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    let names: Vec<(u16, String)> = grid(&r).details(0).unwrap().iter().map(|l| (l.depth, l.name.clone())).collect();
    let want: Vec<(u16, String)> = [(0, "id"), (0, "doc"), (1, "cart"), (2, "items"), (1, "region")].iter().map(|(d, n)| (*d, n.to_string())).collect();
    assert_eq!(names, want);
    unfold(&mut r, 0, 1);
    unfold(&mut r, 0, 2);
    line_menu(&mut r, 0, 3);
    r.menu_pick("Copy the path");
    assert_eq!(r.host.clipboard.as_deref(), Some("json_extract(json_extract(doc, '$.cart'), '$.items')"));
    line_menu(&mut r, 0, 3);
    let written = "json_extract(CASE WHEN json_valid(json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart')) THEN json_extract(CASE WHEN json_valid(doc) THEN doc END, '$.cart') END, '$.items') = 2";
    assert_eq!(item_tip(&mut r, "Add WHERE …: only this value").as_deref(), Some(format!("WHERE {written}").as_str()));
    pick_and_run(&mut r, "Add WHERE …: only this value");
    assert_eq!(r.tab().editor().text(), format!("SELECT id, doc FROM e WHERE {written} ORDER BY id"));
    let set = &r.tab().current_result().expect("SQLite ran it, past the rows of other text").set;
    assert_eq!((set.rows(), set.cell(0, 0)), (1, Some(kvero_core::value::Cell::Int(1))));
}

//! Completion in a KQL tab (PLAN-APPINSIGHTS A4, A5) on the real engine, against a fake query
//! API serving the metadata A1 recorded and a fake Azure CLI (never Azure, never the user's own
//! `az`): the tables where a query starts, the operators after a `|`, and the columns the query
//! has at that point of its pipes, each loaded when completion first asks for it.
//!
//! The tests on the real engine are Unix only, as the fake `az` is a shell script; the one on
//! scripted events runs everywhere.

use std::collections::HashMap;

use kvero_core::driver::ColumnKind;
use kvero_core::schema::{ColumnInfo, KeyKind, SchemaPart, SchemaRequest, TableInfo, TableKind};
#[cfg(unix)]
use kvero_testkit::FakeHttps;

#[cfg(unix)]
use super::azure_logs::{fake_az, recorded};
use super::*;

/// The rig on a workspace profile whose metadata the fake serves, with the fake server and the
/// folder of the fake `az`, which must live as long as the rig.
#[cfg(unix)]
fn rig() -> Option<(Rig, FakeHttps, tempfile::TempDir)> {
    let fake = FakeHttps::start(|req| recorded(if req.method == "GET" { "meta-la-cut.json" } else { "q-data.json" }));
    let az_dir = tempfile::tempdir().unwrap();
    let az = fake_az(az_dir.path());
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(az), ..Settings::default() };
    let r = Rig::builder().connections(&logs).settings(settings).start()?;
    Some((r, fake, az_dir))
}

/// Puts `text` in the editor with the caret at its end and asks for completion with Ctrl+Space;
/// waits for the popup.
#[cfg(unix)]
fn ask_at_end(r: &mut Rig, text: &str) {
    r.set_sql(text);
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    r.pump_until("the popup", |a| a.tabs()[0].editor().completion_open());
}

/// A query typed from scratch: the tables while its first name is typed, the operators after
/// the `|` (`project-away` as one word), then the table's columns, each popup opening by
/// itself and accepted with Tab or Enter.
#[test]
#[cfg(unix)]
fn a_query_typed_from_scratch() {
    let Some((mut r, _fake, _az)) = rig() else { return };
    r.focus(Focus::Editor);
    r.set_sql("");
    r.type_text("AppReq");
    r.pump_until("the tables in the popup", |a| a.tabs()[0].editor().completion_open());
    assert_eq!(completion_labels(&r)[0], "AppRequests", "{:?}", completion_labels(&r));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.tab().editor().text(), "AppRequests");

    r.type_text(" | ");
    r.pump_until("the operators", |a| a.tabs()[0].editor().completion_open());
    let ops = completion_labels(&r);
    assert!(ops.contains(&"where".to_string()) && ops.contains(&"project-away".to_string()), "{ops:?}");
    r.type_text("wh");
    assert_eq!(completion_labels(&r)[0], "where");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.tab().editor().text(), "AppRequests | where");

    // The columns come when they are asked for, after the popup was.
    r.type_text(" ResultC");
    r.pump_until("the columns in the popup", |a| a.tabs()[0].editor().completion().is_some_and(|(items, _)| items.iter().any(|i| i.label == "ResultCode")));
    assert_eq!(completion_labels(&r)[0], "ResultCode", "{:?}", completion_labels(&r));
    let item = &r.tab().editor().completion().unwrap().0[0];
    assert_eq!(item.detail, "AppRequests · string");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "AppRequests | where ResultCode");
}

/// After a `summarize`, only its keys and aggregations are offered, under KQL's names; a
/// join's condition offers both sides; inside a string nothing opens.
#[test]
#[cfg(unix)]
fn columns_follow_the_pipes() {
    let Some((mut r, _fake, _az)) = rig() else { return };
    r.focus(Focus::Editor);
    ask_at_end(&mut r, "AppRequests\n| summarize count(), avg(DurationMs) by bin(TimeGenerated, 1h), Name\n| where ");
    // The columns ask for the table's; the popup fills in when they arrive.
    r.pump_until("the columns", |a| a.tabs()[0].editor().completion().is_some_and(|(items, _)| items.len() > 4));
    assert_eq!(completion_labels(&r)[..4], ["TimeGenerated", "Name", "count_", "avg_DurationMs"]);

    ask_at_end(&mut r, "AppRequests | join kind=inner (AppDependencies | project OperationId, Target) on $right.");
    r.pump_until("the right side", |a| a.tabs()[0].editor().completion().is_some_and(|(items, _)| items.len() == 2));
    assert_eq!(completion_labels(&r), ["OperationId", "Target"]);

    r.key(NamedKey::Escape, NONE);
    r.set_sql("AppRequests | where Name == 'App");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    r.pump_now();
    assert!(!r.tab().editor().completion_open());
}

/// A bracketed name completes to the name as KQL quotes it, its `['` replaced.
#[test]
#[cfg(unix)]
fn a_bracketed_name() {
    let Some((mut r, _fake, _az)) = rig() else { return };
    r.focus(Focus::Editor);
    ask_at_end(&mut r, "['Heart");
    assert_eq!(completion_labels(&r)[0], "Heartbeat", "{:?}", completion_labels(&r));
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.tab().editor().text(), "Heartbeat");
}

/// The rows of a query on Application Insights' `requests`: its `customDimensions` holds
/// `Region` in both rows, the others in one, `cart` a string of JSON as App Insights keeps an
/// object there.
#[cfg(unix)]
const REQUESTS: &str = r#"{"tables":[{"name":"PrimaryResult","columns":[
    {"name":"name","type":"string"},
    {"name":"customDimensions","type":"dynamic"}],
  "rows":[
    ["GET /", "{\"Region\":\"west\",\"Tier\":\"gold\",\"Request-Id\":\"r1\",\"cart\":\"{\\\"items\\\": 2}\",\"client\":{\"os\":\"linux\"}}"],
    ["GET /a", "{\"Region\":\"east\"}"]]}]}"#;

/// After `customDimensions.` the keys the loaded results showed in that column, most rows
/// first, without a query sent for them: a plain one goes after the `.`, any other in
/// brackets, also after `['`; a nested object's keys one level down, none inside a string of
/// JSON.
#[test]
#[cfg(unix)]
fn the_keys_of_a_dynamic_column() {
    use kvero_testkit::Answer;
    let fake = FakeHttps::start(|req| if req.method == "GET" { recorded("meta-ai.json") } else { Answer::json(200, REQUESTS) });
    let az_dir = tempfile::tempdir().unwrap();
    let app = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&app).settings(settings).start() else { return };
    let posts = |fake: &FakeHttps| fake.requests().iter().filter(|q| q.method == "POST").count();
    r.focus(Focus::Editor);
    r.run_to_end("requests | take 10");
    r.pump_until("the keys read", |r| !r.dynamic_keys("logs", "customDimensions").is_empty());
    let ran = posts(&fake);

    // The popup opens by itself after the `.`, the keys under the column, most rows first.
    r.set_sql("requests | where customDimensions");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.type_text(".");
    r.pump_until("the keys", |a| a.tabs()[0].editor().completion_open());
    assert_eq!(completion_labels(&r), ["Region", "Request-Id", "Tier", "cart", "client"]);
    assert_eq!(r.tab().editor().completion().unwrap().0[0].detail, "key · customDimensions");
    r.type_text("Ti");
    assert_eq!(completion_labels(&r)[0], "Tier");
    r.key(NamedKey::Tab, NONE);
    assert_eq!(r.tab().editor().text(), "requests | where customDimensions.Tier");

    // Another name goes in brackets, in place of the `.`; after `['` too.
    r.set_sql("requests | where customDimensions");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.type_text(".Req");
    r.pump_until("the keys", |a| a.tabs()[0].editor().completion_open());
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "requests | where customDimensions['Request-Id']");
    ask_at_end(&mut r, "requests | where customDimensions['Req");
    assert_eq!(completion_labels(&r)[0], "Request-Id");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "requests | where customDimensions['Request-Id']");

    // One level down in an object; none inside a string of JSON.
    ask_at_end(&mut r, "requests | where customDimensions.client.");
    assert_eq!(completion_labels(&r), ["os"]);
    r.key(NamedKey::Escape, NONE);
    r.set_sql("requests | where customDimensions.cart.");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    r.pump_now();
    assert!(!r.tab().editor().completion_open());
    assert!(r.notice().is_some_and(|n| n.contains("No keys of customDimensions.cart")), "{:?}", r.notice());
    assert_eq!(posts(&fake), ran, "completion sent no query");
}

/// An Application Insights resource, for the tests on scripted events.
const INSIGHTS: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";

/// A workspace as large as a user's: 695 tables (`Table000` …), each with the eight columns
/// every Log Analytics table has and 22 of its own, every three tables sharing theirs (`Col0`
/// … `Col5103`), whose first is a `long` in the even tables and a `string` in the odd ones.
fn big_workspace() -> Vec<(String, Vec<ColumnInfo>)> {
    let column =
        |name: String, ty: &str| ColumnInfo { name, type_name: ty.into(), kind: ColumnKind::Text, nullable: true, key: KeyKind::None, description: None };
    (0..695)
        .map(|i| {
            let common = ["TenantId", "TimeGenerated", "SourceSystem", "Type", "_ResourceId", "_SubscriptionId", "_BilledSize", "_IsBillable"];
            let mut cols: Vec<ColumnInfo> = common.iter().map(|n| column(n.to_string(), "string")).collect();
            cols.extend((0..22).map(|k| column(format!("Col{}", (i / 3) * 22 + k), if k == 0 && i % 2 == 0 { "long" } else { "string" })));
            (format!("Table{i:03}"), cols)
        })
        .collect()
}

/// `union *` on a large workspace waits for the columns of every table, and is offered again
/// once the last have come, not as each table's come: that held the window for the whole
/// minute the 695 took, the highlight going back to the first item each time. A name typed
/// while they come is offered when they are all there. On scripted events: the fake server
/// would answer the tables at once.
#[test]
fn union_star_waits_for_every_tables_columns() {
    let Some(mut r) = Rig::builder().connections(INSIGHTS).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("union * | where ");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    let tables = r.schema_requests("logs");
    assert!(matches!(tables[..], [SchemaRequest::Tables { .. }]), "{tables:?}");
    let workspace = big_workspace();
    let list = workspace.iter().map(|(n, _)| TableInfo::new(n, TableKind::Table)).collect();
    r.schema_part("logs", tables[0].clone(), SchemaPart::Tables(list));
    let asked: Vec<SchemaRequest> = r.schema_requests("logs").into_iter().skip(1).collect();
    assert_eq!(asked.len(), 695, "every table's columns");
    assert!(r.tab().editor().completion_open(), "the functions, while the columns load");
    r.key(NamedKey::ArrowDown, NONE);

    let mut columns: HashMap<String, Vec<ColumnInfo>> = workspace.into_iter().collect();
    let mut answer = |r: &mut Rig, req: &SchemaRequest| {
        let SchemaRequest::Columns { table, .. } = req else { panic!("{req:?}") };
        r.schema_part("logs", req.clone(), SchemaPart::Columns(columns.remove(table).unwrap()));
    };
    let (first, rest) = asked.split_at(400);
    for req in first {
        answer(&mut r, req);
        assert_eq!(r.tab().editor().completion().map(|(_, at)| at), Some(1), "not offered again yet");
    }
    // Typed while the rest come: the columns of the tables there so far, then all.
    r.type_text("Col51");
    for req in rest {
        answer(&mut r, req);
    }
    let labels = completion_labels(&r);
    assert!(labels.contains(&"Col5103".to_string()), "{} items, Col5103 not among them", labels.len());
    r.type_text("0");
    assert_eq!(completion_labels(&r)[..5], ["Col510", "Col5100", "Col5101", "Col5102", "Col5103"]);
    assert_eq!(r.schema_requests("logs").len(), 1 + 695, "each level asked for once");
}

/// A workspace of 20 tables, `Table00` to `Table19`, each with three columns of its own:
/// `Col7_0`, `Col7_1` and `Col7_2` in `Table07`.
fn small_workspace(table: &str) -> Vec<ColumnInfo> {
    let i: usize = table["Table".len()..].parse().unwrap();
    let column = |k: usize| ColumnInfo {
        name: format!("Col{i}_{k}"),
        type_name: "string".into(),
        kind: ColumnKind::Text,
        nullable: true,
        key: KeyKind::None,
        description: None,
    };
    (0..3).map(column).collect()
}

/// The small workspace's tables.
fn small_tables() -> SchemaPart {
    SchemaPart::Tables((0..20).map(|i| TableInfo::new(format!("Table{i:02}"), TableKind::Table)).collect())
}

/// Asks for completion with Ctrl+Space at the end of `union * | where ` and answers the table
/// list with the small workspace's: the requests for each table's columns that follow.
fn ask_union_star(r: &mut Rig) -> Vec<SchemaRequest> {
    r.focus(Focus::Editor);
    r.set_sql("union * | where ");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    let tables = r.schema_requests("logs");
    assert!(matches!(tables[..], [SchemaRequest::Tables { .. }]), "{tables:?}");
    r.schema_part("logs", tables[0].clone(), small_tables());
    let asked: Vec<SchemaRequest> = r.schema_requests("logs").into_iter().skip(1).collect();
    assert_eq!(asked.len(), 20, "{asked:?}");
    asked
}

/// The small workspace's columns of the table `req` asks for.
fn answer_columns(r: &mut Rig, req: &SchemaRequest) {
    let SchemaRequest::Columns { table, .. } = req else { panic!("{req:?}") };
    r.schema_part("logs", req.clone(), SchemaPart::Columns(small_workspace(table)));
}

/// The columns `union *` waits for arrive whichever tab shows: some come while another tab
/// does, and the popup fills once the last has come back in the tab that asked. Before, those
/// that came meanwhile were not counted, and the popup never filled.
#[test]
fn the_columns_come_while_another_tab_shows() {
    let Some(mut r) = Rig::builder().connections(INSIGHTS).scripted() else { return };
    let asked = ask_union_star(&mut r);
    let (before, rest) = asked.split_at(5);
    let (meanwhile, after) = rest.split_at(5);
    for req in before {
        answer_columns(&mut r, req);
    }
    r.chord("t", M::CONTROL);
    assert_eq!(r.tabs().active_index(), 1);
    for req in meanwhile {
        answer_columns(&mut r, req);
    }
    r.chord("1", M::CONTROL);
    assert_eq!(r.tabs().active_index(), 0);
    r.focus(Focus::Editor);
    for req in after {
        answer_columns(&mut r, req);
    }
    let labels = completion_labels(&r);
    assert!(labels.contains(&"Col19_2".to_string()) && labels.contains(&"Col7_0".to_string()), "{} items: {labels:?}", labels.len());
}

/// The last of the columns `union *` waits for arrives while another tab shows: the popup does
/// not open there, and opens with them all on coming back to the tab that asked.
#[test]
fn what_came_meanwhile_is_offered_on_coming_back() {
    let Some(mut r) = Rig::builder().connections(INSIGHTS).scripted() else { return };
    let asked = ask_union_star(&mut r);
    r.chord("t", M::CONTROL);
    r.focus(Focus::Editor);
    for req in &asked {
        answer_columns(&mut r, req);
    }
    assert!(!r.tab().editor().completion_open(), "offered in the other tab");
    r.chord("1", M::CONTROL);
    assert_eq!(r.tabs().active_index(), 0);
    let labels = completion_labels(&r);
    assert!(labels.contains(&"Col19_2".to_string()), "{} items: {labels:?}", labels.len());
    assert_eq!(r.schema_requests("logs").len(), 1 + 20, "nothing asked for again");
}

/// Every level `union *` waits for fails with an error at that level, not a failure to connect
/// (Azure Monitor answering 429 for the metadata): completion offers what it has and the
/// letters typed next ask for none of them again, where each asked for all 20 before. Once
/// the wait has passed, or after F5, they are asked for again.
#[test]
fn a_failed_level_is_not_asked_for_on_every_keystroke() {
    let Some(mut r) = Rig::builder().connections(INSIGHTS).scripted() else { return };
    let asked = ask_union_star(&mut r);
    let throttled = |r: &mut Rig, req: &SchemaRequest| {
        let e = DbError::new(Stage::Schema, "Azure Monitor answered 429: too many requests");
        r.event_undrawn(Event::Schema { connection: "logs".into(), request: req.clone(), result: Err(e) });
    };
    for req in &asked {
        throttled(&mut r, req);
    }
    assert!(r.tab().editor().completion_open(), "the functions, without the columns");
    let sent = r.schema_requests("logs").len();
    r.type_text("C");
    r.type_text("o");
    assert_eq!(r.schema_requests("logs").len(), sent, "asked for again while typing");

    // After the wait, the next letter asks for them again; when they fail again, the wait is
    // longer.
    r.pass(Duration::from_secs(31));
    r.type_text("l");
    let again: Vec<SchemaRequest> = r.schema_requests("logs")[sent..].to_vec();
    assert_eq!(again.len(), 20, "{again:?}");
    for req in &again {
        throttled(&mut r, req);
    }
    let sent = r.schema_requests("logs").len();
    r.pass(Duration::from_secs(31));
    r.type_text("1");
    assert_eq!(r.schema_requests("logs").len(), sent, "asked for again within the longer wait");

    // F5 forgets that they failed.
    r.key(NamedKey::F5, NONE);
    r.focus(Focus::Editor);
    r.key(NamedKey::Space, M::CONTROL);
    let tables = r.schema_requests("logs")[sent..].iter().find(|q| matches!(q, SchemaRequest::Tables { .. })).cloned().expect("the tables again");
    r.schema_part("logs", tables, small_tables());
    let columns = r.schema_requests("logs")[sent..].iter().filter(|q| matches!(q, SchemaRequest::Columns { .. })).count();
    assert_eq!(columns, 20, "the columns after F5");
}

/// The profile is pointed at another workspace while completion waits for a table's columns
/// from the old one: that answer, which the engine's schema session still sends, is dropped,
/// and completion asks the new workspace for its tables and the table's columns.
#[test]
fn an_answer_from_the_old_workspace_is_dropped() {
    const WORKSPACE: &str =
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb\"\n";
    let Some(mut r) = Rig::builder().connections(WORKSPACE).scripted() else { return };
    r.focus(Focus::Editor);
    r.set_sql("AppRequests | where ");
    let end = r.tab().editor().field().end();
    r.active_editor_mut().field_mut().set_cursor(end);
    r.key(NamedKey::Space, M::CONTROL);
    let tables = r.schema_requests("logs");
    assert!(matches!(tables[..], [SchemaRequest::Tables { .. }]), "{tables:?}");
    let app_requests = || SchemaPart::Tables(vec![TableInfo::new("AppRequests", TableKind::Table)]);
    r.schema_part("logs", tables[0].clone(), app_requests());
    let columns = r.schema_requests("logs")[1].clone();
    assert!(matches!(columns, SchemaRequest::Columns { .. }), "{columns:?}");

    r.rewrite_config(&WORKSPACE.replace("bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb", "11111111-2222-3333-4444-555555555555"));
    r.focus(Focus::Editor);
    let column = |name: &str| ColumnInfo {
        name: name.into(),
        type_name: "string".into(),
        kind: ColumnKind::Text,
        nullable: true,
        key: KeyKind::None,
        description: None,
    };
    r.schema_part("logs", columns.clone(), SchemaPart::Columns(vec![column("OldWorkspaceOnly")]));
    assert!(!completion_labels(&r).contains(&"OldWorkspaceOnly".to_string()));

    // Completion, which waited for the old answer, asks the new workspace.
    let sent = r.schema_requests("logs");
    assert_eq!(sent[2..], [tables[0].clone()], "the new workspace's tables");
    r.schema_part("logs", tables[0].clone(), app_requests());
    assert_eq!(&r.schema_requests("logs")[3..], std::slice::from_ref(&columns), "the new workspace's columns");
    r.schema_part("logs", columns, SchemaPart::Columns(vec![column("NewWorkspaceOnly")]));
    let labels = completion_labels(&r);
    assert!(labels.contains(&"NewWorkspaceOnly".to_string()) && !labels.contains(&"OldWorkspaceOnly".to_string()), "{labels:?}");
}

/// A run under way when the profile is pointed at another resource gives its result from the
/// old one, though it loads after the change: its keys do not join the connection's, which are
/// the new resource's from then on. The next run's, on the new resource, do.
#[test]
fn keys_of_a_result_from_before_the_profile_moved() {
    use kvero_core::driver::Column;
    use kvero_core::result::ChunkBuilder;

    const APP: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";
    let Some(mut r) = Rig::builder().connections(APP).scripted() else { return };
    let columns = |run: &Run, r: &mut Rig| {
        run.statement(r, 0, 0..run.sql.len());
        run.send(r, RunEvent::Columns { set: 0, columns: vec![Column::new("customDimensions", "dynamic", ColumnKind::Json)].into() });
    };
    // A row whose `customDimensions` has the one key `key`, and the result's end.
    let row = |run: &Run, r: &mut Rig, key: &str| {
        let mut b = ChunkBuilder::new(1);
        b.push_text(&format!("{{\"{key}\":1}}"));
        b.end_row();
        run.send(r, RunEvent::Rows { set: 0, chunk: Arc::new(b.take().unwrap()) });
        run.result(r, 0, ResultState::Complete);
        run.statement_done(r, 0, Summary { result_sets: 1, rows: 1, ..Summary::default() });
        run.done(r);
    };
    r.focus(Focus::Editor);
    r.set_sql("requests | project customDimensions");
    let tab = r.tab_id();
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(tab);
    columns(&run, &mut r);
    r.rewrite_config(&APP.replace("aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa", "bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb"));
    row(&run, &mut r, "previousCustomer");

    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(tab);
    columns(&run, &mut r);
    row(&run, &mut r, "currentCustomer");
    r.pump_until("the new resource's keys", |r| !r.dynamic_keys("logs", "customDimensions").is_empty());
    r.settle(Duration::from_millis(200));
    assert_eq!(r.dynamic_keys("logs", "customDimensions"), ["currentCustomer"]);
}

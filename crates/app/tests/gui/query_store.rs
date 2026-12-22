//! SQL Server's Query Store (PLAN-QUERY-STORE.md), with the engine's part played by the script:
//! its node in the schema tree in each state of the store, also under a database that is not the
//! profile's; its ready queries from the tree and from the list of Ctrl+Shift+Q, opened beside
//! and run, on production without a question; the script that helps it, written and not run; what
//! the key says where there is no store; a missing right explained; what the grid's menu asks
//! about the query of a row, and where it asks nothing; the time range that stands in the text,
//! read and changed there; the watch of who runs a query, from its question to its end; the
//! script that catches every run; and the search in App Insights. The queries themselves run against real servers in the engine's
//! tests (`query_store.rs`).

use kvero::sidebar::Row;
use kvero::state::{LogsList, StoreList};
use kvero_core::driver::{Column, ColumnKind, DbError, ErrorCode, Stage};
use kvero_core::query_store::{Mode, OneQuery, QueryHash, Replica, Server, Status};
use kvero_core::result::ChunkBuilder;
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_engine::{LOCAL_CONNECTION_ID, PinInfo, WatchEnd, WatchEvent, WatchRequest, Watched};
use kvero_ui::widgets::tree::{Children, Node};

use super::*;

pub(super) const SHOP: &str =
    "[[connection]]\nid = \"ms\"\nname = \"Shop\"\nengine = \"mssql\"\nenv = \"prod\"\nhost = \"db\"\ndatabase = \"shop\"\nuser = \"u\"\n";

/// The store of `database` on a SQL Server 2022, recording for a week, with every right.
pub(super) fn recording(database: &str) -> Status {
    Status {
        database: database.to_string(),
        mode: Mode::Recording,
        used_mb: 20,
        max_mb: 1000,
        no_new: false,
        server: Server::new(16, 3),
        may_read: true,
        may_see_others: true,
        oldest_hours: Some(7 * 24),
        newest: Some("2026-12-18 14:00".to_string()),
        interval_minutes: Some(60),
    }
}

pub(super) fn rig(connections: &str) -> Option<Rig> {
    let mut r = Rig::builder().connections(connections).scripted()?;
    r.focus(Focus::Editor);
    Some(r)
}

/// The request for the state of the store of `database` (`None`: the profile's).
pub(super) fn store_of(database: Option<&str>) -> SchemaRequest {
    SchemaRequest::QueryStore { database: database.map(str::to_string) }
}

/// The server says `status` of the store of `database`.
pub(super) fn answer(r: &mut Rig, database: Option<&str>, status: Status) {
    assert!(r.schema_requests("ms").contains(&store_of(database)), "asked for: {:?}", r.schema_requests("ms"));
    r.schema_part("ms", store_of(database), SchemaPart::QueryStore(Box::new(status)));
    r.draw();
}

/// How often the state of the profile's database was asked for.
fn asked(r: &Rig) -> usize {
    r.schema_requests("ms").iter().filter(|q| **q == store_of(None)).count()
}

/// The node labelled `label` among `nodes` and their loaded children, the `n`th of that name.
pub(super) fn find<'a>(nodes: &'a [Node], label: &str, n: &mut usize) -> Option<&'a Node> {
    for node in nodes {
        if node.label == label {
            if *n == 0 {
                return Some(node);
            }
            *n -= 1;
        }
        if let Children::Loaded(kids) = &node.children
            && let Some(found) = find(kids, label, n)
        {
            return Some(found);
        }
    }
    None
}

pub(super) fn node(r: &Rig, label: &str) -> u64 {
    find(schema(r, "ms").tree.roots(), label, &mut 0).unwrap_or_else(|| panic!("no {label} in {:?}", shown(r, "ms"))).id
}

/// Opens the tree down to the stores: the server has the databases `shop` (the profile's),
/// `my ]shop` and `master`, each with a schema.
pub(super) fn open_tree(r: &mut Rig) {
    to_tree(r);
    r.key(NamedKey::Enter, NONE);
    let databases = r.schema_requests("ms");
    assert_eq!(databases.last(), Some(&SchemaRequest::Databases), "{databases:?}");
    r.schema_part("ms", SchemaRequest::Databases, SchemaPart::Databases(["master", "my ]shop", "shop"].map(String::from).to_vec()));
    for (name, key) in [("shop", None), ("my ]shop", Some("my ]shop")), ("master", Some("master"))] {
        let id = node(r, name);
        expand(r, id);
        let request = SchemaRequest::Schemas { database: key.map(str::to_string) };
        r.schema_part("ms", request, SchemaPart::Schemas(vec!["dbo".to_string()]));
    }
    r.draw();
}

/// Opens node `id` with the keyboard.
pub(super) fn expand(r: &mut Rig, id: u64) {
    to_tree(r);
    r.select_in_tree("ms", id);
    r.key(NamedKey::ArrowRight, NONE);
}

/// The lines the tree shows under the first "Query Store" that is open.
fn store_lines(r: &Rig) -> Vec<String> {
    let lines = shown(r, "ms");
    let at = lines.iter().position(|l| l.trim() == "Query Store").unwrap_or_else(|| panic!("{lines:?}"));
    let depth = |l: &str| l.len() - l.trim_start().len();
    lines[at + 1..].iter().take_while(|l| depth(l) > depth(&lines[at])).map(|l| l.trim().to_string()).collect()
}

#[test]
fn the_tree_shows_the_store_and_opens_its_queries() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    // A store after the schemas of each database, none for the server's own.
    let stores = shown(&r, "ms").iter().filter(|l| l.trim() == "Query Store").count();
    assert_eq!(stores, 2, "{:?}", shown(&r, "ms"));

    let store = node(&r, "Query Store");
    expand(&mut r, store);
    // The databases are in the tree's order: `my ]shop` comes first.
    let first = r.schema_requests("ms").last().cloned().unwrap();
    let SchemaRequest::QueryStore { database } = &first else { panic!("{first:?}") };
    let name = database.clone().unwrap_or_else(|| "shop".to_string());
    answer(&mut r, database.as_deref(), recording(&name));
    let lines = store_lines(&r);
    assert_eq!(&lines[..3], ["Recording, 7 days", "Open the page", "Load over time"], "{lines:?}");
    assert_eq!(&lines[lines.len() - 2..], ["Who runs what now", "Watch who runs what…"], "{lines:?}");

    // The state itself does nothing; a query opens beside the tab that shows, named for what it
    // is, and runs at once on production too, as it only reads.
    let state = node(&r, "Recording, 7 days");
    r.select_in_tree("ms", state);
    r.key(NamedKey::Enter, NONE);
    assert_eq!((r.tabs().len(), r.focused()), (1, Focus::Sidebar));
    let load = node(&r, "Load over time");
    r.select_in_tree("ms", load);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!((r.tabs().len(), r.tabs().active_index()), (2, 1));
    assert_eq!(r.tab_labels()[1].0, "Load over time");
    let text = r.tab().editor().text();
    let quoted = format!("FROM [{}].sys.query_store_runtime_stats", name.replace(']', "]]"));
    assert!(text.contains(&quoted), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()), [text]);
    assert_eq!(r.focused(), Focus::Editor);

    // Its menu does the same.
    to_tree(&mut r);
    let slowest = node(&r, "Slowest queries");
    r.select_in_tree("ms", slowest);
    r.key(NamedKey::ContextMenu, NONE);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|i| i.label).collect();
    assert_eq!(labels, ["Open and run", "Refresh the schema"]);
    r.menu_pick("Open and run");
    assert_eq!(r.tab_labels()[2].0, "Slowest queries");
}

#[test]
fn the_node_says_what_is_wrong_and_writes_the_script() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    let mut n = 1;
    let store = find(schema(&r, "ms").tree.roots(), "Query Store", &mut n).map(|n| n.id).unwrap();
    expand(&mut r, store);
    answer(&mut r, None, Status { mode: Mode::Off, oldest_hours: None, newest: None, ..recording("shop") });
    // Nothing is recorded, so the only question left is whether it records, and who runs what.
    let lines: Vec<String> = shown(&r, "ms").into_iter().map(|l| l.trim().to_string()).collect();
    let off = lines.iter().position(|l| l == "Off").unwrap_or_else(|| panic!("{lines:?}"));
    assert_eq!(&lines[off..off + 5], ["Off", "Write the script that switches it on", "Is Query Store recording?", "Who runs what now", "Watch who runs what…"]);

    let script = node(&r, "Write the script that switches it on");
    r.select_in_tree("ms", script);
    r.key(NamedKey::Enter, NONE);
    let tab = r.tab_id();
    assert!(r.tab().editor().text().contains("ALTER DATABASE [shop] SET QUERY_STORE"), "{}", r.tab().editor().text());
    assert!(r.sent_runs(tab).is_empty(), "nothing of the server is changed by the app");
    assert_eq!(r.notice(), Some("Nothing ran yet: Ctrl+Shift+Enter runs the script"));
    // The user runs it: production asks, as for any write.
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    assert!(matches!(r.modal::<Confirm>(), Confirm::Run { .. }));
    assert!(r.sent_runs(tab).is_empty());
}

#[test]
fn a_login_without_the_right_is_told_which() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, Status { may_read: false, may_see_others: false, oldest_hours: None, newest: None, ..recording("shop") });
    let list = &r.modal::<StoreList>().palette;
    // The watch of all that runs reads no store: it lacks the other right.
    let server_s = "needs the right VIEW SERVER PERFORMANCE STATE";
    let why = |text: &str| if text == "Watch who runs what…" { server_s } else { "needs the right VIEW DATABASE PERFORMANCE STATE" };
    assert!(list.results().all(|(i, _)| i.dim && i.secondary == why(&i.text)));
    // Enter on a greyed one says why, and the list stays.
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.notice(), Some("Open the page: needs the right VIEW DATABASE PERFORMANCE STATE"));
    r.modal::<StoreList>();
    assert_eq!(r.tabs().len(), 1);
}

#[test]
fn the_key_lists_the_queries_before_the_server_answers() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 1);
    let list = &r.modal::<StoreList>().palette;
    assert_eq!(list.results().count(), 19);
    assert!(list.results().all(|(i, _)| !i.dim));

    // Found by what it answers, and kept as the state comes: on 2016 without the waits.
    r.type_text("got slower");
    r.draw();
    let lit = |r: &Rig| {
        let p = &r.modal::<StoreList>().palette;
        p.results().next().map(|(i, _)| i.text.clone())
    };
    assert_eq!(lit(&r).as_deref(), Some("Queries that got slower"));
    answer(&mut r, None, Status { server: Server::new(13, 3), ..recording("shop") });
    assert_eq!(lit(&r).as_deref(), Some("Queries that got slower"));
    for _ in 0.."got slower".len() {
        r.key(NamedKey::Backspace, NONE);
    }
    let dim: Vec<(String, String)> =
        r.modal::<StoreList>().palette.results().filter(|(i, _)| i.dim).map(|(i, _)| (i.text.clone(), i.secondary.clone())).collect();
    assert_eq!(dim.len(), 2, "{dim:?}");
    assert!(dim.iter().all(|(_, why)| why == "needs SQL Server 2017 or later"), "{dim:?}");

    // Esc closes it; the next time nothing is asked again, and Enter runs the one lit, the
    // first query after the page.
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 1);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab_labels()[1].0, "Load over time");
    assert_eq!(r.sent_runs(r.tab_id()).len(), 1);
}

/// The line of the list called `text`: what stands beside it, whether it is greyed, and whether
/// it is marked as a chart.
fn entry(r: &Rig, text: &str) -> (String, bool, bool) {
    let p = &r.modal::<StoreList>().palette;
    let (i, _) = p.results().find(|(i, _)| i.text == text).unwrap_or_else(|| panic!("no {text:?} in the list"));
    (i.secondary.clone(), i.dim, i.mark.is_some())
}

/// Every entry says beside its name what it answers or does, and a chart is marked. Where the
/// server refuses one the reason takes that place, and what it answers still finds it.
#[test]
fn an_entry_says_what_it_answers() {
    let Some(mut r) = rig(SHOP) else { return };
    let says = |text: &str| (text.to_string(), false);
    let of = |r: &Rig, text: &str| {
        let (beside, dim, mark) = entry(r, text);
        assert!(!dim, "{text}: {beside}");
        (beside, mark)
    };
    list(&mut r, recording("shop"));
    let p = &r.modal::<StoreList>().palette;
    assert!(p.results().all(|(i, _)| !i.secondary.is_empty()), "{:?}", p.results().collect::<Vec<_>>());
    assert_eq!(of(&r, "Open the page"), says("All of it on one page: load, queries, plans, waits"));
    assert_eq!(of(&r, "Load over time"), ("When was the server busy?".to_string(), true));
    assert_eq!(of(&r, "Slowest queries"), says("What takes the most time in total?"));
    assert_eq!(of(&r, "Watch who runs what…"), says("Records logins and queries, once a second"));
    let charts: Vec<String> = p.results().filter(|(i, _)| i.mark.is_some()).map(|(i, _)| i.text.clone()).collect();
    assert_eq!(charts, ["Load over time", "Which queries make the load", "What queries wait for"]);
    r.key(NamedKey::Escape, NONE);

    // SQL Server 2016 has no waits, and the store is full.
    r.forget_schemas();
    list(&mut r, Status { server: Server::new(13, 3), mode: Mode::Stopped(65536), used_mb: 1000, ..recording("shop") });
    let p = &r.modal::<StoreList>().palette;
    let first: Vec<&str> = p.results().take(3).map(|(i, _)| i.text.as_str()).collect();
    assert_eq!(first, ["Open the page", "Write the script for more room", "Load over time"]);
    assert_eq!(of(&r, "Write the script for more room"), says("Opens in a tab, for you to read and run"));
    assert_eq!(entry(&r, "What queries wait for"), ("needs SQL Server 2017 or later".to_string(), true, false));
    r.type_text("log, network");
    let p = &r.modal::<StoreList>().palette;
    assert_eq!(p.results().next().map(|(i, _)| i.text.as_str()), Some("What queries wait for"));
}

/// Over the query the list says whose store it is and what state that is in, which stays while
/// the user types, and warns where the store stopped recording. Before the server has answered
/// it names the store alone.
#[test]
fn the_list_s_heading_has_the_state() {
    let Some(mut r) = rig(SHOP) else { return };
    let heading = |r: &Rig| r.modal::<StoreList>().palette.heading().map(|(of, state, warns)| (of.to_string(), state.to_string(), warns)).unwrap();
    let says = |state: &str, warns: bool| ("Query Store of shop".to_string(), state.to_string(), warns);
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(heading(&r), says("", false));
    answer(&mut r, None, Status { mode: Mode::Stopped(65536), used_mb: 1000, ..recording("shop") });
    let full = says("Not recording: full (1,000 of 1,000 MB), since 2026-12-18 14:00 UTC", true);
    assert_eq!(heading(&r), full);
    r.type_text("slow");
    assert_eq!(heading(&r), full);
    r.key(NamedKey::Escape, NONE);
    let nothing = Status { oldest_hours: None, newest: None, ..recording("shop") };
    for (status, state) in [
        (recording("shop"), "Recording, 7 days"),
        (Status { mode: Mode::Off, ..nothing.clone() }, "Off"),
        (Status { may_read: false, ..nothing }, "No right to read it"),
    ] {
        r.forget_schemas();
        r.chord("Q", M::CONTROL | M::SHIFT);
        answer(&mut r, None, status);
        assert_eq!(heading(&r), says(state, false));
        r.key(NamedKey::Escape, NONE);
    }
}

/// What the server refused or had nothing for a moment ago is asked again as the list opens: a
/// store that was switched on records, a right was given. Until the answer comes the list shows
/// what is known, and the tree follows the answer, its cursor where it was.
#[test]
fn a_state_that_may_have_changed_is_asked_for_again() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    let store = find(schema(&r, "ms").tree.roots(), "Query Store", &mut 1).map(|n| n.id).unwrap();
    expand(&mut r, store);
    let empty = Status { oldest_hours: None, newest: None, ..recording("shop") };
    answer(&mut r, None, empty.clone());
    assert_eq!(
        store_lines_of(&r, "Recording, nothing yet"),
        ["Recording, nothing yet", "Is Query Store recording?", "Who runs what now", "Watch who runs what…"]
    );
    let who = node(&r, "Who runs what now");
    r.select_in_tree("ms", who);

    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 2);
    let dim = |r: &Rig| r.modal::<StoreList>().palette.results().filter(|(i, _)| i.dim).count();
    assert!(dim(&r) > 10);
    // One question at a time, whatever the user does meanwhile.
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.notice(), Some("Open the page: nothing is recorded yet"));
    r.key(NamedKey::Escape, NONE);
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 2);
    // The server cannot answer: what was known stays.
    r.event(Event::Schema { connection: "ms".into(), request: store_of(None), result: Err(DbError::new(Stage::Schema, "Lock request time out.")) });
    assert!(dim(&r) > 10);
    r.key(NamedKey::Escape, NONE);
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 3);
    answer(&mut r, None, recording("shop"));
    assert_eq!(dim(&r), 0);
    let lines = store_lines_of(&r, "Recording, 7 days");
    assert_eq!(&lines[..3], ["Recording, 7 days", "Open the page", "Load over time"], "{lines:?}");
    let at = schema(&r, "ms").tree.selected();
    assert_eq!(at, Some(node(&r, "Who runs what now")));
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab_labels()[1].0, "Load over time");

    // Nothing is missing now, so nothing is asked again.
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(asked(&r), 3);
}

/// The tree's lines from `first` to the end of its store.
fn store_lines_of(r: &Rig, first: &str) -> Vec<String> {
    let lines = shown(r, "ms");
    let depth = |l: &str| l.len() - l.trim_start().len();
    let at = lines.iter().position(|l| l.trim() == first).unwrap_or_else(|| panic!("no {first:?} in {lines:?}"));
    lines[at..].iter().take_while(|l| depth(l) == depth(&lines[at])).map(|l| l.trim().to_string()).collect()
}

#[test]
fn a_query_chosen_early_waits_for_the_version() {
    let Some(mut r) = rig(SHOP) else { return };
    let choose = |r: &mut Rig| {
        r.chord("Q", M::CONTROL | M::SHIFT);
        r.type_text("which queries make");
        r.key(NamedKey::Enter, NONE);
        assert!(r.no_modal());
    };
    choose(&mut r);
    assert_eq!(r.tabs().len(), 1);
    assert_eq!(r.notice(), Some("Which queries make the load: asking the server about its Query Store…"));
    // SQL Server 2019 has no variants of a query: its text goes without them.
    answer(&mut r, None, Status { server: Server::new(15, 3), ..recording("shop") });
    assert_eq!(r.tabs().len(), 2);
    let text = r.tab().editor().text();
    assert!(text.contains("[shop].sys.query_store_plan") && !text.contains("query_store_query_variant"), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()), [text]);

    // The state cannot be read: the query runs as every version takes it, and the server says
    // what is wrong. Where the server cannot be reached there is nothing to open.
    r.forget_schemas();
    choose(&mut r);
    r.event(Event::Schema { connection: "ms".into(), request: store_of(None), result: Err(DbError::new(Stage::Schema, "Lock request time out.")) });
    assert_eq!(r.tabs().len(), 3);
    assert!(r.tab().editor().text().contains("[shop].sys.query_store_plan"));
    r.forget_schemas();
    choose(&mut r);
    r.event(Event::Schema { connection: "ms".into(), request: store_of(None), result: Err(DbError::new(Stage::Tcp, "refused")) });
    assert_eq!(r.tabs().len(), 3);
    assert!(r.notice().is_some_and(|n| n.starts_with("Which queries make the load: ") && n.contains("refused")), "{:?}", r.notice());
}

/// The database is the one the tab's session works in, whichever the profile names.
#[test]
fn the_key_follows_use() {
    let Some(mut r) = rig(SHOP) else { return };
    let tab = r.tab_id();
    let info = kvero_engine::SessionInfo {
        engine: kvero_core::driver::Engine::Mssql,
        server_version: Some("16.0.4175.1".into()),
        database: Some("orders".into()),
        schema: None,
        tls: true,
        legacy_tls: false,
        signed_in: None,
    };
    // As the engine says after a `USE`.
    r.tab_event(tab, TabEvent::Connected(info));
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, Some("orders"), recording("orders"));
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(r.tab().editor().text().contains("[orders].sys.query_store_runtime_stats"));
}

#[test]
fn the_key_says_why_there_is_no_list() {
    let master = SHOP.replace("database = \"shop\"", "database = \"master\"");
    let Some(mut r) = rig(&format!("{master}\n{}", sqlite("lite", "A file"))) else { return };
    let press = |r: &mut Rig| {
        r.chord("Q", M::CONTROL | M::SHIFT);
        assert!(r.no_modal());
        r.notice().map(str::to_string)
    };
    assert_eq!(press(&mut r).as_deref(), Some("The server keeps no Query Store for master: choose another database first"));
    r.switch_to("A file");
    assert_eq!(press(&mut r).as_deref(), Some("Query Store is the record SQL Server keeps of its queries: A file is SQLite"));
    r.switch_to("Local");
    assert_eq!(press(&mut r).as_deref(), Some("Query Store is the record SQL Server keeps of its queries: Local has none"));
}

/// The server's message names the right; the line after it says who gives it, for what reads the
/// store and nothing else.
#[test]
fn a_refused_right_is_explained() {
    let Some(mut r) = rig(SHOP) else { return };
    let denied = || {
        let mut e = DbError::new(Stage::Query, "VIEW DATABASE PERFORMANCE STATE permission denied in database 'shop'.");
        e.code = Some(ErrorCode::Number(262));
        e
    };
    let tab = r.tab_id();
    r.set_sql("SELECT * FROM sys.query_store_query");
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(tab);
    run.failed(&mut r, denied());
    let said = r.messages(tab).join("\n");
    assert!(said.contains("GRANT VIEW DATABASE PERFORMANCE STATE TO [user]"), "{said}");

    r.set_sql("SELECT * FROM orders");
    r.key(NamedKey::Enter, M::CONTROL);
    let run = r.start(tab);
    run.failed(&mut r, denied());
    let said = r.messages(tab).join("\n");
    assert!(!said.contains("GRANT"), "{said}");
}

/// A cell of a planted result.
#[derive(Clone, Copy)]
pub(super) enum V {
    Int(i64),
    Text(&'static str),
    Yes(bool),
    Null,
}

/// Runs the text of the active tab, whose one result set is `columns` and `rows`.
fn result(r: &mut Rig, columns: &[(&str, ColumnKind)], rows: &[&[V]]) {
    let tab = r.tab_id();
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let run = r.start(tab);
    finish(r, &run, columns, rows);
}

pub(super) fn finish(r: &mut Rig, run: &Run, columns: &[(&str, ColumnKind)], rows: &[&[V]]) {
    rows_of(r, run, columns, rows);
    run.done(r);
}

/// Run `run`'s one result set, `columns` and `rows`, complete; the run goes on.
pub(super) fn rows_of(r: &mut Rig, run: &Run, columns: &[(&str, ColumnKind)], rows: &[&[V]]) {
    let columns: Vec<Column> = columns.iter().map(|(n, k)| Column::new(*n, "", *k)).collect();
    run.send(r, RunEvent::Columns { set: 0, columns: columns.clone().into() });
    let mut b = ChunkBuilder::new(columns.len());
    for row in rows {
        for v in *row {
            match v {
                V::Int(n) => b.push_i64(*n),
                V::Text(t) => b.push_text(t),
                V::Yes(y) => b.push_bool(*y),
                V::Null => b.push_null(),
            }
        }
        b.end_row();
    }
    if let Some(chunk) = b.take() {
        run.send(r, RunEvent::Rows { set: 0, chunk: Arc::new(chunk) });
    }
    run.result(r, 0, ResultState::Complete);
}

const QUERIES: &[(&str, ColumnKind)] = &[("query_id", ColumnKind::Integer), ("avg_ms", ColumnKind::Decimal), ("query_sql_text", ColumnKind::Text)];

/// Right-clicks row `row` of the result that shows: the labels of the grid's menu.
fn grid_menu(r: &mut Rig, row: i32) -> Vec<String> {
    let res = r.tab().current_result().expect("a result");
    let (body, h) = (res.grid.body(), res.grid.row_height());
    r.click(body.x + 10, body.y + row * h + h / 2, MouseButton::Right);
    r.menu_entries().into_iter().map(|i| i.label).collect()
}

/// The menu's items about a query, of those [`grid_menu`] gave.
fn about_query(labels: &[String]) -> Vec<&str> {
    const ITEMS: [&str; 12] = [
        "History of this query",
        "Its plans",
        "Who runs it now",
        "Open sessions that sent it last",
        "Watch who runs it…",
        "Catch every run…",
        "What was caught",
        "Find it in App Insights…",
        "Open its text in a tab",
        "Show this plan",
        "Force this plan…",
        "Stop forcing this plan…",
    ];
    labels.iter().map(String::as_str).filter(|l| ITEMS.contains(l)).collect()
}

#[test]
fn a_row_asks_about_its_query() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql("SELECT q.query_id, 1 AS avg_ms, t.query_sql_text FROM [orders].sys.query_store_query q JOIN [orders].sys.query_store_query_text t ON 1 = 1");
    let text = "(@id int,@n nvarchar(40) OUTPUT)SELECT * FROM dbo.item WHERE id = @id AND name = @n";
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text(text)], &[V::Null, V::Int(8), V::Null]]);
    let labels = grid_menu(&mut r, 0);
    assert_eq!(
        about_query(&labels),
        [
            "History of this query",
            "Its plans",
            "Who runs it now",
            "Open sessions that sent it last",
            "Watch who runs it…",
            "Catch every run…",
            "What was caught",
            "Find it in App Insights…",
            "Open its text in a tab"
        ]
    );

    // The store of the database the statement names, not the profile's. Nobody asked for its
    // state yet, so the question waits for it.
    r.menu_pick("History of this query");
    assert_eq!(r.tabs().len(), 1);
    answer(&mut r, Some("orders"), Status { may_see_others: false, ..recording("orders") });
    assert_eq!(r.tab_labels()[1].0, "Query 42: history");
    let history = r.tab().editor().text();
    assert!(history.contains("[orders].sys.query_store_plan") && history.contains("SELECT 42)"), "{history}");
    assert_eq!(r.sent_runs(r.tab_id()), [history]);

    // Now the login is known to see its own sessions only: who runs it is greyed, and says why.
    r.chord("1", M::CONTROL);
    grid_menu(&mut r, 0);
    let off: Vec<String> = r.menu_entries().into_iter().filter(|i| !i.enabled).map(|i| i.label).collect();
    assert_eq!(off, ["Who runs it now", "Open sessions that sent it last", "Watch who runs it…", "Find it in App Insights…"]);
    let at = r.menu_item_rect("Who runs it now").unwrap();
    assert_eq!(r.rest_on(at.x + 20, at.y + at.h / 2).as_deref(), Some("needs the right VIEW SERVER PERFORMANCE STATE"));

    // Its text as it can be run: the parameters as variables, in the database it ran in. It is
    // not run: the store keeps no values.
    r.menu_pick("Open its text in a tab");
    assert_eq!(r.tab_labels()[1].0, "Query 42: text");
    let text = r.tab().editor().text();
    assert!(text.starts_with("USE [orders];\n") && text.contains("DECLARE @id int;\nDECLARE @n nvarchar(40);\nSELECT * FROM dbo.item"), "{text}");
    assert!(r.sent_runs(r.tab_id()).is_empty());

    // A row without a number has nothing to ask about.
    r.chord("1", M::CONTROL);
    let labels = grid_menu(&mut r, 1);
    assert!(about_query(&labels).is_empty(), "{labels:?}");
}

#[test]
fn a_plan_is_forced_by_a_script() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, recording("shop"));
    r.key(NamedKey::Escape, NONE);
    r.set_sql("SELECT p.query_id, p.plan_id, p.is_forced_plan AS forced FROM sys.query_store_plan p");
    let columns = [("query_id", ColumnKind::Integer), ("plan_id", ColumnKind::Integer), ("forced", ColumnKind::Bool)];
    result(&mut r, &columns, &[&[V::Int(42), V::Int(7), V::Yes(false)], &[V::Int(42), V::Int(8), V::Yes(true)]]);
    assert!(about_query(&grid_menu(&mut r, 1)).contains(&"Stop forcing this plan…"));
    r.key(NamedKey::Escape, NONE);
    assert!(about_query(&grid_menu(&mut r, 0)).contains(&"Force this plan…"));
    // The statement named no database: the one its session was in, here the profile's.
    r.menu_pick("Force this plan…");
    let text = r.tab().editor().text();
    assert!(text.contains("[shop]") && text.contains("sp_query_store_force_plan") && text.contains("42") && text.contains('7'), "{text}");
    assert!(r.sent_runs(r.tab_id()).is_empty());
    assert_eq!(r.notice(), Some("Nothing ran yet: Ctrl+Shift+Enter runs the script"));
}

/// Where a result tells replicas apart, a row's replica is the one its plan is forced for, and
/// stopped for: each replica group's forcing is a thing of its own. "Load by replica" is in the
/// key's list once the database is known to be in an availability group, and not before.
#[test]
fn a_plan_is_forced_for_the_replica_of_its_row() {
    let Some(mut r) = rig(SHOP) else { return };
    let listed = |r: &Rig| r.modal::<StoreList>().palette.results().any(|(i, _)| i.text == "Load by replica");
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert!(!listed(&r));
    answer(&mut r, None, Status { server: Server { replica: Replica::Primary, ..Server::new(16, 3) }, ..recording("shop") });
    assert!(listed(&r));
    r.key(NamedKey::Escape, NONE);
    r.set_sql("SELECT p.query_id, p.plan_id, 'x' AS replica, p.is_forced_plan AS forced FROM sys.query_store_plan p");
    let columns = [("query_id", ColumnKind::Integer), ("plan_id", ColumnKind::Integer), ("replica", ColumnKind::Text), ("forced", ColumnKind::Bool)];
    let rows: [&[V]; 2] = [&[V::Int(42), V::Int(7), V::Text("secondary"), V::Yes(false)], &[V::Int(42), V::Int(7), V::Text("primary"), V::Yes(true)]];
    result(&mut r, &columns, &rows);
    grid_menu(&mut r, 0);
    r.menu_pick("Force this plan…");
    assert_eq!(r.tab_labels().iter().find(|t| t.0.contains("force")).map(|t| t.0.as_str()), Some("Query 42: force a plan for the secondary"));
    let text = r.tab().editor().text();
    assert!(text.ends_with("@query_id = 42, @plan_id = 7, @replica_group_id = 2"), "{text}");
    r.chord("1", M::CONTROL);
    grid_menu(&mut r, 1);
    r.menu_pick("Stop forcing this plan…");
    let text = r.tab().editor().text();
    assert!(text.ends_with("sp_query_store_unforce_plan @query_id = 42, @plan_id = 7"), "{text}");
}

/// The secondary can show a plan before the primary assigns its permanent IDs. Its XML is
/// readable immediately, but the IDs cannot yet be used in a forcing script.
#[test]
fn temporary_ids_cannot_be_used_for_forcing() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, Status { mode: Mode::SecondaryOnly, server: Server { replica: Replica::Secondary, ..Server::new(17, 3) }, ..recording("shop") });
    r.key(NamedKey::Escape, NONE);
    r.set_sql("SELECT p.query_id, p.plan_id, p.is_forced_plan AS forced, p.query_plan FROM sys.query_store_plan p");
    let columns = [("query_id", ColumnKind::Integer), ("plan_id", ColumnKind::Integer), ("forced", ColumnKind::Bool), ("query_plan", ColumnKind::Text)];
    let xml = include_str!("../../../core/src/showplan/fixtures/seek_and_lookup.xml");
    let rows: [&[V]; 4] = [
        &[V::Int(-42), V::Int(7), V::Yes(false), V::Text(xml)],
        &[V::Int(42), V::Int(-7), V::Yes(false), V::Text(xml)],
        &[V::Int(42), V::Int(0), V::Yes(true), V::Text(xml)],
        &[V::Int(42), V::Int(7), V::Yes(false), V::Text(xml)],
    ];
    result(&mut r, &columns, &rows);
    for row in 0..4 {
        grid_menu(&mut r, row);
        let label = if row == 2 { "Stop forcing this plan…" } else { "Force this plan…" };
        let enabled = |label: &str| r.menu_entries().into_iter().find(|i| i.label == label).unwrap().enabled;
        assert_eq!(enabled(label), row == 3);
        assert!(enabled("Show this plan"));
        if row == 0 {
            let at = r.menu_item_rect(label).unwrap();
            assert!(r.rest_on(at.x + 20, at.y + at.h / 2).unwrap().contains("positive query and plan IDs"));
        }
        r.key(NamedKey::Escape, NONE);
    }
}

/// "Its plans" has each plan's XML: "Show this plan" puts the grid's cursor on it and opens the
/// cell viewer, which shows it as its steps. A row without the XML does not offer it.
#[test]
fn a_plan_opens_in_the_cell_viewer() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql("SELECT p.query_id, p.plan_id, p.query_plan FROM sys.query_store_plan p");
    let columns = [("query_id", ColumnKind::Integer), ("plan_id", ColumnKind::Integer), ("query_plan", ColumnKind::Text)];
    let xml = include_str!("../../../core/src/showplan/fixtures/seek_and_lookup.xml");
    result(&mut r, &columns, &[&[V::Int(42), V::Int(8), V::Null], &[V::Int(42), V::Int(7), V::Text(xml)]]);
    assert!(!about_query(&grid_menu(&mut r, 0)).contains(&"Show this plan"));
    r.key(NamedKey::Escape, NONE);
    assert!(!r.viewer_open());
    assert!(about_query(&grid_menu(&mut r, 1)).contains(&"Show this plan"));
    r.menu_pick("Show this plan");
    assert!(r.viewer_open());
    assert_eq!(r.tab().current_result().unwrap().grid.cursor(), kvero_ui::widgets::grid::Cell { row: 1, col: 2 });
    let s = r.viewer().shown().expect("the plan shows");
    assert_eq!(s.format(), kvero::viewer::Format::Plan);
    assert!(s.text.contains("└ Key Lookup  50% · 1 row\n"), "{}", s.text);
}

/// A `query_id` of the user's own table is no query of the store's, nor one of several stores.
#[test]
fn other_results_ask_nothing() {
    let Some(mut r) = rig(SHOP) else { return };
    for sql in [
        "SELECT query_id, avg_ms, query_sql_text FROM dbo.query_store_copy",
        "SELECT a.query_id FROM shop.sys.query_store_query a JOIN orders.sys.query_store_query b ON a.query_hash = b.query_hash",
    ] {
        r.set_sql(sql);
        result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT 1")]]);
        let labels = grid_menu(&mut r, 0);
        assert!(about_query(&labels).is_empty(), "{sql}: {labels:?}");
        r.key(NamedKey::Escape, NONE);
    }
    // Nor is the old result asked about while a run has none yet.
    r.set_sql("SELECT query_id FROM sys.query_store_query");
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT 1")]]);
    assert!(!about_query(&grid_menu(&mut r, 0)).is_empty());
    r.key(NamedKey::Escape, NONE);
    let tab = r.tab_id();
    r.focus(Focus::Editor);
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    let _run = r.start(tab);
    let body = r.layout().result_body;
    r.click(body.x + 40, body.y + 40, MouseButton::Right);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|i| i.label).collect();
    assert!(about_query(&labels).is_empty(), "{labels:?}");
}

/// The range stands in the statement's text: the box reads it there, and a pick changes it
/// there, wherever it stands, as one step, and runs the statement.
#[test]
fn the_range_box_reads_and_changes_the_text() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, recording("shop"));
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    let tab = r.tab_id();
    let before = r.tab().editor().text();
    assert_eq!(r.range_bar(), Some(("Last 24 hours".to_string(), None)));
    assert_eq!(r.tab().time_range(), None, "no setting of the tab");

    // While it runs, a pick is refused and the text stays.
    let run = r.start(tab);
    r.chord("D", M::CONTROL | M::SHIFT);
    let labels: Vec<(String, Option<bool>)> = r.menu_entries().into_iter().map(|i| (i.label, i.checked)).collect();
    let listed: Vec<&str> = labels.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(listed, ["Last 4 hours", "Last 24 hours", "Last 2 days", "Last 7 days", "Last 30 days"]);
    assert_eq!(labels.iter().filter(|(_, on)| *on == Some(true)).map(|(l, _)| l.as_str()).collect::<Vec<_>>(), ["Last 24 hours"]);
    r.menu_pick("Last 7 days");
    assert_eq!((r.tab().editor().text(), r.sent_runs(tab).len()), (before.clone(), 1));
    run.done(&mut r);

    // With a click on the box, as on Azure Monitor Logs.
    let at = r.layout().range_box;
    r.click(at.x + 10, at.y + at.h / 2, MouseButton::Left);
    r.menu_pick("Last 7 days");
    let after = r.tab().editor().text();
    assert_eq!(after, before.replace("DATEADD(hour, -24, ", "DATEADD(day, -7, "));
    // The statement runs, as Ctrl+Enter runs it: without the chart's line under it, which is read
    // from the editor.
    let sent = r.sent_runs(tab);
    assert_eq!((sent.len(), &sent[0]), (2, &before));
    assert!(sent[1].contains("DATEADD(day, -7, ") && after.starts_with(&sent[1]), "{}", sent[1]);
    assert_eq!(r.range_bar(), Some(("Last 7 days".to_string(), None)));
    r.start(tab).done(&mut r);
    r.chord("z", M::CONTROL);
    assert_eq!(r.tab().editor().text(), before, "one step");
    assert_eq!(r.range_bar(), Some(("Last 24 hours".to_string(), None)));

    // A duration of the user's joins the list.
    let mine = before.replace("DATEADD(hour, -24, ", "DATEADD(hour, -36, ");
    r.set_sql(&mine);
    r.chord("D", M::CONTROL | M::SHIFT);
    assert_eq!(r.menu_entries().iter().position(|i| i.label == "Last 36 hours" && i.checked == Some(true)), Some(2));
    r.key(NamedKey::Escape, NONE);
}

#[test]
fn a_statement_with_times_of_its_own_has_nothing_to_pick() {
    let Some(mut r) = rig(SHOP) else { return };
    let two = "SELECT * FROM sys.query_store_runtime_stats_interval WHERE end_time > DATEADD(day, -7, SYSDATETIMEOFFSET()) AND end_time < DATEADD(hour, -2, SYSDATETIMEOFFSET())";
    r.set_sql(two);
    assert_eq!(r.range_bar().map(|b| b.0).as_deref(), Some("Set in query"));
    r.chord("D", M::CONTROL | M::SHIFT);
    assert!(r.menu_entries().is_empty());
    assert_eq!(r.notice(), Some("This query sets its times itself: change them in its text"));

    // No box over a statement without a range, nor over another table's: the one under the caret
    // counts.
    for sql in ["SELECT * FROM sys.query_store_plan", "SELECT * FROM dbo.log WHERE start_time > DATEADD(day, -7, SYSDATETIMEOFFSET())"] {
        r.set_sql(sql);
        assert_eq!(r.range_bar(), None, "{sql}");
    }
    r.set_sql("SELECT 1;\nSELECT * FROM sys.query_store_runtime_stats_interval WHERE end_time > DATEADD(day, -7, SYSDATETIMEOFFSET());");
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(0, 3));
    r.draw();
    assert_eq!(r.range_bar(), None);
    r.active_editor_mut().field_mut().set_cursor(kvero_ui::widgets::textfield::Pos::new(1, 3));
    r.draw();
    assert_eq!(r.range_bar().map(|b| b.0).as_deref(), Some("Last 7 days"));
    // Only that statement changes and runs.
    r.chord("D", M::CONTROL | M::SHIFT);
    r.menu_pick("Last 2 days");
    let text = r.tab().editor().text();
    assert!(text.starts_with("SELECT 1;\n") && text.contains("DATEADD(day, -2, "), "{text}");
    let sent = r.sent_runs(r.tab_id());
    assert!(sent.len() == 1 && !sent[0].contains("SELECT 1;"), "{sent:?}");
}

/// A preset's tab after a restart is as it was: its name, its text with the database in it, and
/// its range, which is nowhere but in the text.
#[test]
fn a_restart_keeps_the_text_and_so_the_range() {
    let Some(mut r) = rig(SHOP) else { return };
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, recording("shop"));
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    let tab = r.tab_id();
    r.start(tab).done(&mut r);
    r.chord("D", M::CONTROL | M::SHIFT);
    r.menu_pick("Last 30 days");
    let text = r.tab().editor().text();
    r.save_session();
    let mut r = r.next_run();
    r.draw();
    assert_eq!((r.tab_labels()[1].0.as_str(), r.tab().editor().text()), ("Load over time", text));
    assert_eq!(r.range_bar(), Some(("Last 30 days".to_string(), None)));
}

/// Opens the list of Ctrl+Shift+Q on `shop`, whose store `status` is the state of.
fn list(r: &mut Rig, status: Status) {
    r.chord("Q", M::CONTROL | M::SHIFT);
    if !r.schema_requests("ms").is_empty() {
        answer(r, None, status);
    }
}

/// Chooses line `text` of the list that is open.
fn choose(r: &mut Rig, text: &str) {
    r.type_text(text);
    r.key(NamedKey::Enter, NONE);
}

/// What `f` finds among the commands the app has sent.
pub(super) fn sent<T>(r: &Rig, f: impl Fn(&Command) -> Option<T>) -> Vec<T> {
    r.rec.0.lock().unwrap().iter().filter_map(f).collect()
}

/// The watches the app has asked the engine for.
fn watches(r: &Rig) -> Vec<(u64, WatchRequest)> {
    sent(r, |c| if let Command::Watch { watch, what } = c { Some((*watch, what.clone())) } else { None })
}

fn watched(table: &str, query: Option<i64>, rows: u64) -> PinInfo {
    PinInfo {
        name: table.into(),
        connection: "ms".into(),
        connection_name: "erp".into(),
        sql: String::new(),
        rows,
        pinned_at: SystemTime::now(),
        trim_trailing_spaces: false,
        exact_columns: Vec::new(),
        range: None,
        columns: Vec::new(),
        watch: Some(Watched { database: "shop".into(), query }),
    }
}

/// Plays watch `watch`'s start into `table` and its first looks, which saw `rows` requests.
fn looks(r: &mut Rig, watch: u64, table: &str, query: Option<i64>, rows: u64) {
    r.event(Event::Pins(vec![watched(table, query, 0)]));
    r.event(Event::Watching { watch, event: WatchEvent::Started { table: table.into() } });
    r.event(Event::Watching { watch, event: WatchEvent::Sampled { samples: 1, rows: 0 } });
    r.event(Event::Watching { watch, event: WatchEvent::Sampled { samples: 2, rows } });
}

/// The status bar's segment that has `part` in it.
fn status_line(r: &mut Rig, part: &str) -> Option<String> {
    r.draw();
    r.status().into_iter().find(|s| s.contains(part))
}

/// Clicks that segment.
fn status_click(r: &mut Rig, part: &str) {
    let text = status_line(r, part).unwrap_or_else(|| panic!("no {part:?} in {:?}", r.status()));
    let at = r.status_rect(&text).expect("drawn");
    assert_eq!(r.rest_on(at.x + at.w / 2, at.y + at.h / 2).as_deref(), Some("What there is to do with the watch"));
    r.click(at.x + at.w / 2, at.y + at.h / 2, MouseButton::Left);
}

/// The labels of the menu over `row` of the sidebar.
fn side_menu(r: &mut Rig, row: Row) -> Vec<String> {
    r.sidebar_select(row);
    r.key(NamedKey::ContextMenu, NONE);
    r.menu_entries().into_iter().map(|i| i.label).collect()
}

/// A watch is asked about first, with what it records. It runs whatever tab shows, opens what it
/// saw when there is something, and stops where it is named.
#[test]
fn a_watch_is_asked_about_shown_and_stopped() {
    let Some(mut r) = rig(SHOP) else { return };
    list(&mut r, recording("shop"));
    choose(&mut r, "Watch who runs what");
    let says = r.confirm_dialog().body.plain();
    assert!(says.contains("logins") && says.contains("may need an agreement") && says.contains("for an hour at most"), "{says}");
    assert!(watches(&r).is_empty(), "not before Start");
    r.key(NamedKey::Escape, NONE);
    assert!(watches(&r).is_empty());

    list(&mut r, recording("shop"));
    choose(&mut r, "Watch who runs what");
    r.confirm_with("Start");
    let asked = watches(&r);
    let [(watch, what)] = &asked[..] else { panic!("{asked:?}") };
    let watch = *watch;
    assert_eq!((what.connection.as_str(), what.database.as_str(), what.query), ("ms", "shop", None));
    assert_eq!(status_line(&mut r, "watching").as_deref(), Some("watching shop · connecting…"));

    // Nobody runs anything at first: nothing opens. Then what it saw opens beside.
    let tabs = r.tabs().len();
    r.event(Event::Pins(vec![watched("watch_shop_1", None, 0)]));
    r.event(Event::Watching { watch, event: WatchEvent::Started { table: "watch_shop_1".into() } });
    r.event(Event::Watching { watch, event: WatchEvent::Sampled { samples: 1, rows: 0 } });
    assert_eq!(r.tabs().len(), tabs);
    r.event(Event::Watching { watch, event: WatchEvent::Sampled { samples: 2, rows: 3 } });
    assert_eq!(r.tabs().len(), tabs + 1);
    assert_eq!(r.tab_labels()[1].0, "Who ran what in shop");
    assert_eq!(r.tab().connection().id, LOCAL_CONNECTION_ID);
    let text = r.tab().editor().text();
    assert!(text.contains("FROM watch_shop_1") && text.contains("-- render columnchart"), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()).len(), 1);
    assert!(status_line(&mut r, "watching shop").is_some_and(|s| s.ends_with("3 seen")));
    r.event(Event::Watching { watch, event: WatchEvent::Sampled { samples: 3, rows: 1204 } });
    assert_eq!(r.tabs().len(), tabs + 1, "opened once");
    assert!(status_line(&mut r, "watching shop").is_some_and(|s| s.ends_with("1,204 seen")));

    // From the sidebar the same tab shows again, run anew; there is no refresh.
    let tab = r.tab_id();
    r.start(tab).done(&mut r);
    r.sidebar_select(Row::Pin("watch_shop_1".into()));
    r.key(NamedKey::Enter, NONE);
    assert_eq!((r.tab_id(), r.tabs().len(), r.sent_runs(tab).len()), (tab, tabs + 1, 2));
    r.start(tab).done(&mut r);
    let labels = side_menu(&mut r, Row::Pin("watch_shop_1".into()));
    assert_eq!(labels, ["Who ran it", "Query in a Local tab", "Stop the watch", "Upload to…", "Drop…"]);
    r.menu_pick("Stop the watch");
    assert_eq!(sent(&r, |c| if let Command::StopWatch { watch } = c { Some(*watch) } else { None }), [watch]);
    r.event(Event::Pins(vec![watched("watch_shop_1", None, 1204)]));
    r.event(Event::Watching { watch, event: WatchEvent::Ended(WatchEnd::Stopped) });
    assert_eq!(status_line(&mut r, "watching"), None);
    assert_eq!(r.notice(), Some("The watch of shop is over: 1,204 seen, in Local as watch_shop_1"));
}

/// What a watch saw first does not take the place of what the user does meanwhile; a second
/// watch takes the first one's place, and what that still says is not the second one's.
#[test]
fn a_watch_interrupts_nobody_and_there_is_one() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql("SELECT q.query_id, 1 AS avg_ms, t.query_sql_text FROM sys.query_store_query q JOIN sys.query_store_query_text t ON 1 = 1");
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT 1")]]);
    list(&mut r, recording("shop"));
    r.key(NamedKey::Escape, NONE);
    grid_menu(&mut r, 0);
    r.menu_pick("Watch who runs it…");
    r.confirm_with("Start");
    let first = watches(&r)[0].clone();
    assert_eq!(first.1.query, Some(42));
    r.focus(Focus::Editor);
    r.type_text(" ");
    let tabs = r.tabs().len();
    looks(&mut r, first.0, "watch_shop_1", Some(42), 2);
    assert_eq!(r.tabs().len(), tabs, "the user types");
    assert!(r.notice().is_some_and(|n| n.contains("saw the first run")), "{:?}", r.notice());
    status_click(&mut r, "watching query 42 of shop");
    let labels: Vec<String> = r.menu_entries().into_iter().map(|i| i.label).collect();
    assert_eq!(labels, ["Who ran it", "Catch every run…", "Stop the watch"]);
    r.menu_pick("Who ran it");
    assert_eq!(r.tab_labels()[1].0, "Query 42: who ran it");

    r.chord("1", M::CONTROL);
    list(&mut r, recording("shop"));
    choose(&mut r, "Watch who runs what");
    let says = r.confirm_dialog().body.plain();
    assert!(says.contains("The watch of query 42 of shop that runs now ends"), "{says}");
    r.confirm_with("Start");
    let second = watches(&r)[1].0;
    // It has no table yet to show.
    list(&mut r, recording("shop"));
    let beside = |text: &str| entry(&r, text).0;
    assert_eq!(beside("Who ran it"), "What the watch of shop saw so far");
    assert_eq!(beside("Stop the watch"), "The watch of shop: what it saw stays in Local");
    choose(&mut r, "Who ran it");
    assert_eq!(r.notice(), Some("The watch still connects: it saw nothing yet"));
    r.event(Event::Watching { watch: first.0, event: WatchEvent::Ended(WatchEnd::Stopped) });
    assert_eq!(status_line(&mut r, "watching").as_deref(), Some("watching shop · connecting…"));

    // It ends by itself: the reason stays until it was read, in the words for a missing right.
    let e = DbError {
        code: Some(ErrorCode::Number(300)),
        ..DbError::new(Stage::Schema, "VIEW SERVER PERFORMANCE STATE permission was denied on object 'server', database 'master'.")
    };
    r.event(Event::Watching { watch: second, event: WatchEvent::Ended(WatchEnd::Failed(e)) });
    let line = status_line(&mut r, "ended").expect("the reason");
    assert!(line.starts_with("the watch of shop ended: ") && line.contains("sees its own sessions only"), "{line}");
    status_click(&mut r, "the watch of shop ended");
    r.menu_pick("Read the whole message…");
    let whole = r.modal::<FormDialog<()>>().body.plain();
    assert!(whole.contains("GRANT VIEW SERVER PERFORMANCE STATE"), "{whole}");
    r.key(NamedKey::Enter, NONE);
    status_click(&mut r, "the watch of shop ended");
    r.menu_pick("Clear this message");
    assert_eq!(status_line(&mut r, "ended"), None);
}

/// "Who ran it" on the real Local: both queries run, and the first opens as a chart with a column
/// per login.
#[test]
fn who_ran_it_runs_on_local() {
    let Some(mut r) = Rig::builder().start() else { return };
    r.switch_to("Local");
    let tab = r.tab_id();
    r.run_all(
        "CREATE TABLE watch_shop_1 (time_utc TEXT, seconds REAL, login TEXT, program TEXT, context TEXT, query_id INTEGER);
         INSERT INTO watch_shop_1 VALUES ('2026-12-18 14:00:01.0', 1.0, 'web_app', 'shop', 'user:17', 42), ('2026-12-18 14:00:02.0', 1.0, 'web_app', 'shop', NULL, 42),
           ('2026-12-18 14:01:02.0', 1.5, 'batch_job', 'nightly', NULL, NULL)",
    );
    r.pump_until("the table", |r| !r.tab_of(tab).busy());
    r.run_all(&kvero_core::query_store::watch::who_ran_text("watch_shop_1"));
    r.pump_until("both results", |r| !r.tab_of(tab).busy() && r.rows(tab).len() == 2);
    // Two minutes and logins; then web_app with and without its user, and batch_job.
    assert_eq!(r.rows(tab), [2, 3], "{:?}", r.messages(tab));
    let shown: Vec<bool> = r.tab().results().iter().map(|v| v.chart.shown()).collect();
    assert_eq!(shown, [true, false]);
}

/// A pin does not take a watch's table, and a watch is nothing to refresh.
#[test]
fn a_watch_s_tables_are_its_own() {
    let Some(mut r) = rig(SHOP) else { return };
    r.event(Event::Pins(vec![watched("watch_shop_1", None, 7)]));
    r.set_sql("SELECT 1 AS a");
    result(&mut r, &[("a", ColumnKind::Integer)], &[&[V::Int(1)]]);
    r.chord("P", M::CONTROL | M::SHIFT);
    for name in ["Watch_shop_1", "watch_shop_1_texts"] {
        r.chord("a", M::CONTROL);
        r.type_text(name);
        r.key(NamedKey::Enter, NONE);
        assert!(r.top::<kvero::pins::PinForm>().is_some(), "{name} was taken");
    }
    assert_eq!(r.count(|c| matches!(c, Command::Pin { .. })), 0);
    r.key(NamedKey::Escape, NONE);
    side_menu(&mut r, Row::Local);
    r.menu_pick("Refresh all pins");
    assert_eq!(r.notice(), Some("Nothing is pinned yet"));
    side_menu(&mut r, Row::Pin("watch_shop_1".into()));
    r.menu_pick("Drop…");
    let says = r.confirm_dialog().body.plain();
    assert!(says.contains("What the watch saw goes from Local"), "{says}");
}

/// "Catch every run…" names the query by its hash, which the server is asked for first; a query
/// with variants is not caught that way, and the window says what sees it.
#[test]
fn the_event_session_s_script_names_the_hash() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql("SELECT query_id, 1 AS avg_ms, '' AS query_sql_text FROM sys.query_store_query");
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT 1")]]);
    list(&mut r, recording("shop"));
    r.key(NamedKey::Escape, NONE);
    let tabs = r.tabs().len();
    let ask = |r: &mut Rig, result: Result<Option<QueryHash>, DbError>| {
        grid_menu(r, 0);
        r.menu_pick("Catch every run…");
        let asked = sent(r, |c| if let Command::HashQuery { job, database, query, .. } = c { Some((*job, database.clone(), *query)) } else { None });
        let Some((job, database, 42)) = asked.last() else { panic!("{asked:?}") };
        assert_eq!(database, "shop");
        assert!(r.notice().is_some_and(|n| n.contains("asking the server for its hash")), "{:?}", r.notice());
        r.event(Event::QueryHashed { job: *job, result });
    };
    ask(&mut r, Ok(Some(QueryHash { hash: -77, variants: 2 })));
    assert_eq!(r.tabs().len(), tabs);
    assert!(r.notice().is_some_and(|n| n.contains("has variants") && n.contains("Watch who runs it")), "{:?}", r.notice());
    ask(&mut r, Ok(None));
    assert_eq!(r.notice(), Some("The Query Store has no query 42 any more"));
    ask(&mut r, Ok(Some(QueryHash { hash: -77, variants: 0 })));
    assert_eq!(r.tab_labels()[1].0, "Query 42: catch every run");
    let text = r.tab().editor().text();
    assert!(text.contains("CREATE EVENT SESSION") && text.contains("query_hash_signed = -77"), "{text}");
    assert!(r.sent_runs(r.tab_id()).is_empty());
}

/// From a watch's menu it is about the watch's query: the tab that shows need not have a result.
/// Where the login could not read the store, the server is asked whether it can now.
#[test]
fn a_watch_s_query_is_caught_whatever_tab_shows() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql("SELECT query_id, 1 AS avg_ms, '' AS query_sql_text FROM sys.query_store_query");
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT 1")]]);
    list(&mut r, recording("shop"));
    r.key(NamedKey::Escape, NONE);
    grid_menu(&mut r, 0);
    r.menu_pick("Watch who runs it…");
    r.confirm_with("Start");
    let watch = watches(&r)[0].0;
    r.event(Event::Pins(vec![watched("watch_shop_1", Some(42), 0)]));
    r.event(Event::Watching { watch, event: WatchEvent::Started { table: "watch_shop_1".into() } });
    let hashes = |r: &Rig| sent(r, |c| if let Command::HashQuery { job, query, .. } = c { Some((*job, *query)) } else { None });

    r.chord("t", M::CONTROL);
    assert!(r.tab().current_result().is_none());
    status_click(&mut r, "watching query 42 of shop");
    r.menu_pick("Catch every run…");
    let asked_for = hashes(&r);
    assert!(matches!(asked_for[..], [(_, 42)]), "{asked_for:?}, {:?}", r.notice());
    r.event(Event::QueryHashed { job: asked_for[0].0, result: Ok(Some(QueryHash { hash: -77, variants: 0 })) });
    assert!(r.tab().editor().text().contains("CREATE EVENT SESSION"));

    r.chord("t", M::CONTROL);
    side_menu(&mut r, Row::Pin("watch_shop_1".into()));
    r.menu_pick("Catch every run…");
    assert_eq!(hashes(&r).len(), 2);

    // The state known refuses it: asked again, and the answer decides.
    r.forget_schemas();
    r.focus(Focus::Editor);
    let none = Status { may_read: false, oldest_hours: None, newest: None, ..recording("shop") };
    list(&mut r, none.clone());
    r.schema_part("ms", store_of(None), SchemaPart::QueryStore(Box::new(none.clone())));
    r.key(NamedKey::Escape, NONE);
    let before = asked(&r);
    side_menu(&mut r, Row::Pin("watch_shop_1".into()));
    r.menu_pick("Catch every run…");
    assert_eq!((hashes(&r).len(), asked(&r)), (2, before + 1));
    answer(&mut r, None, none);
    assert_eq!(r.notice(), Some("Query 42: catch every run: needs the right VIEW DATABASE PERFORMANCE STATE"));
    assert_eq!(asked(&r), before + 1, "asked once");
    side_menu(&mut r, Row::Pin("watch_shop_1".into()));
    r.menu_pick("Catch every run…");
    answer(&mut r, None, recording("shop"));
    assert_eq!(hashes(&r).len(), 3);
}

/// The search in App Insights takes a piece of the statement without its values, in the names
/// the target has, over the range the row's result had.
#[test]
fn a_query_is_looked_for_in_app_insights() {
    let logs = "[[connection]]\nid = \"ai\"\nname = \"shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";
    let Some(mut r) = rig(&format!("{SHOP}\n{logs}")) else { return };
    r.set_sql(
        "SELECT query_id, 1 AS avg_ms, '' AS query_sql_text FROM sys.query_store_runtime_stats_interval WHERE end_time > DATEADD(day, -7, SYSDATETIMEOFFSET())",
    );
    result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT total FROM dbo.orders WHERE customer = 'Miller'")], &[V::Int(43), V::Int(7), V::Null]]);
    grid_menu(&mut r, 1);
    assert!(r.menu_entries().iter().any(|i| i.label == "Find it in App Insights…" && !i.enabled), "a row without the text");
    r.key(NamedKey::Escape, NONE);
    grid_menu(&mut r, 0);
    r.menu_pick("Find it in App Insights…");
    assert_eq!(r.modal::<LogsList>().palette.results().count(), 1);
    r.key(NamedKey::Enter, NONE);
    assert_eq!((r.tab_labels()[1].0.as_str(), r.tab().connection().id.as_str()), ("Query 42: in App Insights", "ai"));
    let text = r.tab().editor().text();
    assert!(text.starts_with("dependencies\n| where timestamp > ago(7d)") && text.contains("FROM dbo.orders WHERE customer"), "{text}");
    assert!(!text.contains("Miller"), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()), [text]);
}

/// An empty answer to "Open sessions that sent it last" is not "nobody".
#[test]
fn nobody_is_not_said_where_it_is_not_known() {
    let Some(mut r) = rig(SHOP) else { return };
    r.set_sql(&OneQuery::LastSessions.text("shop", 42, Server::new(16, 3)));
    result(&mut r, &[("login_name", ColumnKind::Text)], &[]);
    assert_eq!(r.notice(), Some("Cannot tell: no open session sent this text last"));
    assert!(r.messages(r.tab_id()).iter().any(|m| m.contains("Cannot tell who ran it")), "{:?}", r.messages(r.tab_id()));
}

/// Images of the node, the list, the empty editor, the watch and a row's menu for a person to
/// look at, and of the list in every state of the store.
#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn query_store_snapshots() {
    list_snapshots();
    for (variant, theme, scale) in [("dark", Theme::default(), 1.0), ("light", Theme::of(LATTE), 1.0), ("dark-2x", Theme::default(), 2.0)] {
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme, scale).scripted() else { return };
        r.snap(&format!("qs-01-empty-{variant}"));
        open_tree(&mut r);
        let store = find(schema(&r, "ms").tree.roots(), "Query Store", &mut 1).map(|n| n.id).unwrap();
        expand(&mut r, store);
        answer(&mut r, None, Status { mode: Mode::Stopped(65536), used_mb: 1000, ..recording("shop") });
        r.snap(&format!("qs-02-tree-{variant}"));
        r.chord("Q", M::CONTROL | M::SHIFT);
        r.snap(&format!("qs-03-list-{variant}"));
        r.key(NamedKey::Escape, NONE);
        r.forget_schemas();
        r.chord("Q", M::CONTROL | M::SHIFT);
        answer(&mut r, None, Status { server: Server::new(13, 3), may_see_others: false, ..recording("shop") });
        r.type_text("w");
        r.snap(&format!("qs-04-list-2016-{variant}"));
        r.key(NamedKey::Escape, NONE);
        r.forget_schemas();

        // The watch: the question, what it saw as a chart with its line in the status bar and
        // its table in the sidebar, its menu, the list while it runs, and the end nobody asked
        // for.
        list(&mut r, recording("shop"));
        choose(&mut r, "Watch who runs what");
        r.snap(&format!("qs-05-watch-question-{variant}"));
        r.confirm_with("Start");
        let watch = watches(&r)[0].0;
        looks(&mut r, watch, "watch_shop_1", None, 1204);
        let tab = r.tab_id();
        let run = r.start(tab);
        let minutes = ["2026-12-18 14:00:00", "2026-12-18 14:01:00", "2026-12-18 14:02:00", "2026-12-18 14:03:00", "2026-12-18 14:04:00"];
        let mut rows: Vec<[V; 3]> = Vec::new();
        for (i, minute) in (0..).zip(minutes) {
            rows.push([V::Text(minute), V::Text("CONTOSO\\mmiller"), V::Int(12 + i * 7)]);
            rows.push([V::Text(minute), V::Text("reporting"), V::Int(30 - i * 5)]);
            rows.push([V::Text(minute), V::Text("web_app"), V::Int(8 + (i * 13) % 9)]);
        }
        let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
        finish(&mut r, &run, &[("minute_utc", ColumnKind::Text), ("login", ColumnKind::Text), ("seconds", ColumnKind::Decimal)], &rows);
        r.snap(&format!("qs-06-who-ran-it-{variant}"));
        status_click(&mut r, "watching shop");
        r.snap(&format!("qs-07-watch-menu-{variant}"));
        r.key(NamedKey::Escape, NONE);
        r.chord("1", M::CONTROL);
        list(&mut r, recording("shop"));
        r.type_text("watch");
        r.snap(&format!("qs-08-list-watching-{variant}"));
        r.key(NamedKey::Escape, NONE);
        let e = DbError { code: Some(ErrorCode::Number(300)), ..DbError::new(Stage::Schema, "VIEW SERVER PERFORMANCE STATE permission was denied.") };
        r.event(Event::Watching { watch, event: WatchEvent::Ended(WatchEnd::Failed(e)) });

        // The menu over a query's row.
        r.set_sql("SELECT q.query_id, 1 AS avg_ms, t.query_sql_text FROM sys.query_store_query q JOIN sys.query_store_query_text t ON 1 = 1");
        result(&mut r, QUERIES, &[&[V::Int(42), V::Int(7), V::Text("SELECT total FROM dbo.orders WHERE customer = @c")]]);
        grid_menu(&mut r, 0);
        r.snap(&format!("qs-09-row-menu-{variant}"));
        r.key(NamedKey::Escape, NONE);
    }
}

/// The list over a store that records, one that is full, one that is off and one the login may
/// not read, also while something is typed: in a wide window, in a narrow one, and in the
/// smallest there is.
fn list_snapshots() {
    let nothing = Status { oldest_hours: None, newest: None, ..recording("shop") };
    let states = [
        ("records", recording("shop")),
        ("full", Status { mode: Mode::Stopped(65536), used_mb: 1000, ..recording("shop") }),
        ("off", Status { mode: Mode::Off, ..nothing.clone() }),
        ("no-right", Status { may_read: false, may_see_others: false, ..nothing.clone() }),
        ("off-no-right", Status { mode: Mode::Off, may_read: false, may_see_others: false, ..nothing }),
        ("long-name", Status { mode: Mode::Stopped(65536), used_mb: 1000, ..recording(&"a_database_of_a_long_name_".repeat(5)) }),
    ];
    for (variant, theme) in [("dark", Theme::default()), ("light", Theme::of(LATTE))] {
        for (size, window) in [("wide", (1280, 800)), ("narrow", (620, 700)), ("smallest", (480, 300))] {
            let Some(mut r) = Rig::builder().connections(SHOP).theme(theme.clone(), 1.0).window(window.0, window.1).scripted() else { return };
            for (name, status) in &states {
                r.forget_schemas();
                r.chord("Q", M::CONTROL | M::SHIFT);
                answer(&mut r, None, status.clone());
                r.snap(&format!("qs-10-list-{size}-{name}-{variant}"));
                if *name == "full" {
                    r.type_text("wait");
                    r.snap(&format!("qs-11-list-{size}-typed-{variant}"));
                }
                r.key(NamedKey::Escape, NONE);
            }
        }
    }
}

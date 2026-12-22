//! The Query Store's page (PLAN-QUERY-STORE.md section 15), with the engine's part played by
//! the script: opened from the tree's line and from the key's list, one page per database; what
//! it asks when it first shows, one statement at a time on its tab, what a new question drops or
//! cancels, Esc and Ctrl+Enter; a part that fails alone; hours picked on its chart, the list that
//! follows them and "Open as query"; a choice by the arrows that asks once it rests; the narrow
//! window; a restart; and its images in both themes. Its statements run against real servers in
//! the engine's tests (`query_store.rs`).

use kvero::state::StoreList;
use kvero::store_page::{CHOICE_REST, PagePart, Pane, PartKind, StorePage, WhoAsk};
use kvero_core::driver::ColumnKind;
use kvero_core::query_store::Status;
use kvero_core::query_store::page::Measure;
use kvero_core::schema::{SchemaPart, SchemaRequest, TableInfo, TableKind};
use kvero_ui::canvas::Rect;

use super::query_store::{SHOP, V, answer, expand, find, node, open_tree, recording, rig, rows_of, sent};
use super::*;

/// The page of the active tab.
fn page(r: &Rig) -> &StorePage {
    r.tab().page().expect("the active tab is a page")
}

/// Opens the page of `shop` with Ctrl+Shift+Q, whose store is `status`: its first line.
pub(super) fn open_by_key(r: &mut Rig, status: Status) {
    let asked = |r: &Rig| r.schema_requests("ms").iter().filter(|q| matches!(q, SchemaRequest::QueryStore { database: None })).count();
    let before = asked(r);
    r.chord("Q", M::CONTROL | M::SHIFT);
    if asked(r) > before {
        answer(r, None, status);
    }
    let first = r.modal::<StoreList>().palette.results().next().map(|(i, _)| i.text.clone());
    assert_eq!(first.as_deref(), Some("Open the page"));
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
}

/// The time `n` hours before the hour that runs now, in seconds since 1970, and as SQL Server
/// sends a `datetimeoffset`.
fn hour(n: i64) -> (i64, String) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
    let secs = now / 3600 * 3600 - n * 3600;
    (secs, utc(secs))
}

/// `secs` since 1970 as `2026-12-18 14:00:00 +00:00` (days to a civil date, after Howard
/// Hinnant's algorithm).
fn utc(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:00 +00:00", rest / 3600, rest % 3600 / 60)
}

/// A query of the scripted store's list: number, total ms, share, runs, the average, the
/// longest, plans, timeouts, procedure and text.
type Query = (i64, &'static str, &'static str, i64, &'static str, &'static str, i64, i64, Option<&'static str>, &'static str);

/// The queries of the scripted store, with the most first.
const QUERIES: [Query; 5] = [
    (
        1187,
        "52000.0",
        "41.2",
        310,
        "167.74",
        "30000.0",
        2,
        12,
        Some("dbo.orders_by_customer"),
        "SELECT o.id, o.total\nFROM dbo.orders AS o\nWHERE o.customer = @c ORDER BY o.created DESC",
    ),
    (42, "30100.0", "23.9", 12000, "2.51", "410.0", 1, 0, None, "UPDATE dbo.stock SET qty = qty - @n WHERE item = @i"),
    (9, "21800.5", "17.3", 860, "25.35", "1900.0", 1, 0, None, "SELECT * FROM dbo.customers WHERE email LIKE @p"),
    (77, "12000.0", "9.5", 40, "300.00", "4100.0", 3, 1, Some("report.monthly"), "EXEC report.monthly @month = @m"),
    (5, "10000.0", "7.9", 1500, "6.67", "90.0", 1, 0, None, "INSERT INTO dbo.audit (at, who, what) VALUES (@a, @w, @x)"),
];

/// Run `run` of the page answers `columns` and `rows`, and ends; the page's statements are not
/// recorded in the history.
fn finish(r: &mut Rig, run: &Run, columns: &[(&str, ColumnKind)], rows: &[&[V]]) {
    rows_of(r, run, columns, rows);
    run.state(r, TabState::Idle);
    run.run_done(r, Summary::default(), false);
}

/// Run `run` of the page fails with `e`.
fn fail(r: &mut Rig, run: &Run, e: DbError) {
    run.state(r, TabState::Idle);
    run.run_done(r, Summary { error: Some(e), ..Summary::default() }, false);
}

/// What runs on the page's tab now, started: the part it is for must be `part`.
fn next(r: &mut Rig, part: PartKind) -> Run {
    let tab = r.tab_id();
    assert_eq!(page(r).running_part(), Some(part), "waiting: {:?}", page(r).waiting());
    r.start(tab)
}

/// The load's answer: twelve hours of the first four queries and all others, in seconds.
fn load(r: &mut Rig) {
    let run = next(r, PartKind::Load);
    let mut rows: Vec<(String, &str, String)> = Vec::new();
    for h in (0..12).rev() {
        let (_, at) = hour(h);
        for (i, q) in ["query 1187", "query 42", "query 9", "query 77", "all others"].into_iter().enumerate() {
            let tenths = 400 + (i as i64 * 170 + h * 53) % 900 + if q == "query 1187" && h < 4 { 2500 } else { 0 };
            rows.push((at.clone(), q, format!("{}.{}", tenths / 10, tenths % 10)));
        }
    }
    let rows: Vec<[V; 3]> = rows.iter().map(|(at, q, s)| [V::Text(leak(at)), V::Text(q), V::Text(leak(s))]).collect();
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    finish(r, &run, &[("start_time", ColumnKind::TimestampTz), ("query", ColumnKind::Text), ("seconds", ColumnKind::Decimal)], &rows);
}

/// A text for the life of the test, as [`V`] holds `&'static str`.
fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

/// The list's answer, of `queries`.
fn list(r: &mut Rig, queries: &[Query]) {
    let run = next(r, PartKind::List);
    let (_, last) = hour(0);
    let last = leak(&last);
    let rows: Vec<[V; 12]> = queries
        .iter()
        .map(|&(q, total, share, runs, avg, max, plans, timeouts, module, text)| {
            [
                V::Int(q),
                V::Text(total),
                V::Text(share),
                V::Int(runs),
                V::Text(avg),
                V::Text(max),
                V::Int(plans),
                V::Int(timeouts),
                V::Text(last),
                V::Null,
                module.map_or(V::Null, V::Text),
                V::Text(text),
            ]
        })
        .collect();
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    let columns = [
        ("query_id", ColumnKind::Integer),
        ("total_ms", ColumnKind::Decimal),
        ("percent_of_all", ColumnKind::Decimal),
        ("runs", ColumnKind::Integer),
        ("avg_ms", ColumnKind::Decimal),
        ("max_ms", ColumnKind::Decimal),
        ("plans", ColumnKind::Integer),
        ("timeouts", ColumnKind::Integer),
        ("last_run", ColumnKind::TimestampTz),
        ("percent_on_secondaries", ColumnKind::Decimal),
        ("module", ColumnKind::Text),
        ("query_sql_text", ColumnKind::Text),
    ];
    finish(r, &run, &columns, &rows);
}

/// The history's answer: plan 7 for eight hours, then plan 9, 59 times as slow.
fn history(r: &mut Rig) {
    let run = next(r, PartKind::History);
    let rows: Vec<[V; 3]> = (0..12)
        .rev()
        .map(|h| {
            let (_, at) = hour(h);
            let (plan, ms) = if h < 4 { ("plan 9", 9_900 + h * 40) } else { ("plan 7", 160 + h * 3) };
            [V::Text(leak(&at)), V::Text(plan), V::Text(leak(&ms.to_string()))]
        })
        .collect();
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    finish(r, &run, &[("start_time", ColumnKind::TimestampTz), ("plan_name", ColumnKind::Text), ("avg_ms", ColumnKind::Decimal)], &rows);
}

/// A plan's XML, short.
const PLAN: &str = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.564"><BatchSequence><Batch><Statements><StmtSimple StatementText="SELECT o.id, o.total FROM dbo.orders AS o WHERE o.customer = @c" StatementSubTreeCost="12.4"><QueryPlan><RelOp NodeId="0" PhysicalOp="Sort" LogicalOp="Sort" EstimatedTotalSubtreeCost="12.4"><RelOp NodeId="1" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimatedTotalSubtreeCost="11.9"><IndexScan><Object Table="[orders]" Index="[PK_orders]"/></IndexScan></RelOp></RelOp></QueryPlan></StmtSimple></Statements></Batch></BatchSequence></ShowPlanXML>"#;

/// The plans' answer: plan 7, then plan 9 since four hours.
fn plans(r: &mut Rig) {
    plans_with(r, PLAN);
}

/// [`plans`], each with the XML `plan`.
fn plans_with(r: &mut Rig, plan: &'static str) {
    plans_where(r, plan, false);
}

/// As [`plans_with`], plan 9 forced or not.
fn plans_where(r: &mut Rig, plan: &'static str, forced9: bool) {
    let run = next(r, PartKind::Plans);
    let (_, first7) = hour(48);
    let (_, first9) = hour(4);
    let (_, last) = hour(0);
    let rows: Vec<[V; 11]> = vec![
        [
            V::Int(1187),
            V::Int(7),
            V::Int(280),
            V::Text("168.20"),
            V::Text("410.0"),
            V::Text("171.50"),
            V::Yes(false),
            V::Yes(false),
            V::Text(leak(&first7)),
            V::Text(leak(&first9)),
            V::Text(plan),
        ],
        [
            V::Int(1187),
            V::Int(9),
            V::Int(30),
            V::Text("9930.00"),
            V::Text("30000.0"),
            V::Text("9930.00"),
            V::Yes(forced9),
            V::Yes(true),
            V::Text(leak(&first9)),
            V::Text(leak(&last)),
            V::Text(plan),
        ],
    ];
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    let columns = [
        ("query_id", ColumnKind::Integer),
        ("plan_id", ColumnKind::Integer),
        ("runs", ColumnKind::Integer),
        ("avg_ms", ColumnKind::Decimal),
        ("max_ms", ColumnKind::Decimal),
        ("avg_ever", ColumnKind::Decimal),
        ("forced", ColumnKind::Bool),
        ("parallel", ColumnKind::Bool),
        ("first_run", ColumnKind::TimestampTz),
        ("last_run", ColumnKind::TimestampTz),
        ("query_plan", ColumnKind::Other),
    ];
    finish(r, &run, &columns, &rows);
}

/// The plans' answer where replicas are told apart: plan 7 on the primary, forced there, and
/// plan 7 on the secondaries.
fn plans_of_replicas(r: &mut Rig) {
    let run = next(r, PartKind::Plans);
    let (_, first) = hour(48);
    let (_, last) = hour(0);
    let row = |replica: &'static str, forced: bool| -> [V; 12] {
        [
            V::Int(1187),
            V::Int(7),
            V::Text(replica),
            V::Int(280),
            V::Text("168.20"),
            V::Text("410.0"),
            V::Text("171.50"),
            V::Yes(forced),
            V::Yes(false),
            V::Text(leak(&first)),
            V::Text(leak(&last)),
            V::Text(PLAN),
        ]
    };
    let rows = [row("primary", true), row("secondary", false)];
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    let columns = [
        ("query_id", ColumnKind::Integer),
        ("plan_id", ColumnKind::Integer),
        ("replica", ColumnKind::Text),
        ("runs", ColumnKind::Integer),
        ("avg_ms", ColumnKind::Decimal),
        ("max_ms", ColumnKind::Decimal),
        ("avg_ever", ColumnKind::Decimal),
        ("forced", ColumnKind::Bool),
        ("parallel", ColumnKind::Bool),
        ("first_run", ColumnKind::TimestampTz),
        ("last_run", ColumnKind::TimestampTz),
        ("query_plan", ColumnKind::Other),
    ];
    finish(r, &run, &columns, &rows);
}

/// The waits' answer.
fn waits(r: &mut Rig) {
    let run = next(r, PartKind::Waits);
    let row = |wait: &'static str, seconds: &'static str| [V::Text(wait), V::Text(seconds)];
    let rows = [row("Parallelism", "2210.0"), row("Lock", "812.4"), row("Buffer IO", "230.0"), row("CPU", "41.7")];
    let rows: Vec<&[V]> = rows.iter().map(|r| &r[..]).collect();
    finish(r, &run, &[("wait", ColumnKind::Text), ("seconds", ColumnKind::Decimal)], &rows);
}

/// Opens the page by the key and answers all it asks first: the load, the list, and the first
/// query's history and plans.
fn opened(r: &mut Rig) {
    open_by_key(r, recording("shop"));
    load(r);
    list(r, &QUERIES);
    history(r);
    plans(r);
    assert!(!page(r).busy(), "{:?}", page(r).waiting());
}

/// How many cancels the page's tab was sent.
fn cancels(r: &Rig) -> usize {
    let tab = r.tab_id();
    sent(r, |c| matches!(c, Command::Cancel { tab: t } if *t == tab).then_some(())).len()
}

/// The middle of `rect`.
fn mid(rect: Rect) -> (i32, i32) {
    (rect.x + rect.w / 2, rect.y + rect.h / 2)
}

#[test]
fn the_tree_and_the_key_open_one_page_per_database() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    let store = find(schema(&r, "ms").tree.roots(), "Query Store", &mut 1).map(|n| n.id).unwrap();
    expand(&mut r, store);
    answer(&mut r, None, recording("shop"));

    // The tree's line under the state opens it beside, and it asks at once: the chart first.
    let line = node(&r, "Open the page");
    r.select_in_tree("ms", line);
    r.key(NamedKey::Enter, NONE);
    assert_eq!((r.tabs().len(), r.tabs().active_index()), (2, 1));
    assert_eq!(r.tab_labels()[1].0, "Query Store · shop");
    assert_eq!(r.focused(), Focus::Editor);
    let tab = r.tab_id();
    assert_eq!(r.sent_runs(tab).len(), 1);
    assert_eq!((page(&r).running_part(), page(&r).waiting()), (Some(PartKind::Load), vec![PartKind::List]));

    // The key on the first tab offers it first, and shows the one that is open.
    r.chord("1", M::CONTROL);
    r.chord("Q", M::CONTROL | M::SHIFT);
    r.key(NamedKey::Enter, NONE);
    assert_eq!((r.tabs().len(), r.tabs().active_index()), (2, 1));
    assert_eq!(r.notice(), Some("The page of shop is open"));
    // On the page, the key's list is of its database, and the page is first there too.
    r.chord("Q", M::CONTROL | M::SHIFT);
    assert_eq!(r.modal::<StoreList>().palette.results().next().map(|(i, _)| i.text.clone()).as_deref(), Some("Open the page"));
    r.key(NamedKey::Escape, NONE);

    // Another database has a page of its own.
    to_tree(&mut r);
    let other = find(schema(&r, "ms").tree.roots(), "Query Store", &mut 0).map(|n| n.id).unwrap();
    expand(&mut r, other);
    answer(&mut r, Some("my ]shop"), recording("my ]shop"));
    let line = find(schema(&r, "ms").tree.roots(), "Open the page", &mut 0).map(|n| n.id).unwrap();
    r.select_in_tree("ms", line);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tabs().len(), 3);
    assert_eq!(r.tab_labels()[r.tabs().active_index()].0, "Query Store · my ]shop");
    assert!(r.sent_runs(r.tab_id())[0].contains("[my ]]shop].sys.query_store_runtime_stats"));

    // Where nothing is recorded there is no line, and the key's says why.
    r.forget_schemas();
    r.chord("1", M::CONTROL);
    r.chord("Q", M::CONTROL | M::SHIFT);
    answer(&mut r, None, Status { oldest_hours: None, newest: None, ..recording("shop") });
    let first = r.modal::<StoreList>().palette.results().next().map(|(i, _)| (i.text.clone(), i.dim, i.secondary.clone())).unwrap();
    assert_eq!(first, ("Open the page".to_string(), true, "nothing is recorded yet".to_string()));
}

#[test]
fn it_asks_one_statement_at_a_time_and_a_new_question_replaces_the_old() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    let p = page(&r);
    assert_eq!(p.chosen(), Some(1187));
    assert_eq!(r.sent_runs(tab).len(), 4);
    assert!(p.part(PartKind::History).answer.is_some() && p.part(PartKind::Plans).answer.is_some());
    let line = p.plan_change(now_secs());
    let line = line.expect("the plan changed");
    assert!(line.said.starts_with("Plan 9 since ") && line.said.contains("59 times as long as with plan 7"), "{line:?}");
    assert!(line.worse);

    // Another measure asks the chart, the list and the history again, the chart first; the old
    // answers stay until the new ones come.
    let cpu = page(&r).layout.measures.iter().find(|(_, m)| *m == Measure::Cpu).map(|(r, _)| *r).unwrap();
    let (x, y) = mid(cpu);
    r.click(x, y, MouseButton::Left);
    assert_eq!(page(&r).ask().measure, Measure::Cpu);
    assert_eq!((page(&r).running_part(), page(&r).waiting()), (Some(PartKind::Load), vec![PartKind::List, PartKind::History]));
    assert!(r.sent_runs(tab).last().unwrap().contains("avg_cpu_time"));
    assert!(page(&r).part(PartKind::Load).answer.is_some());

    // While the chart runs, the range changes: its statement is cancelled, the list that waited
    // is dropped for the new one.
    let run = r.start(tab);
    r.chord("D", M::CONTROL | M::SHIFT);
    r.menu_pick("Last 7 days");
    assert_eq!(cancels(&r), 1);
    run.cancelled(&mut r, &[]);
    assert_eq!((page(&r).running_part(), page(&r).waiting()), (Some(PartKind::Load), vec![PartKind::List, PartKind::History]));
    assert!(r.sent_runs(tab).last().unwrap().contains("DATEADD(day, -7, "));

    // Esc cancels what runs and drops what waits; the parts keep their answers.
    r.start(tab);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(cancels(&r), 2);
    assert_eq!(r.notice(), Some("Cancelling…"));
    assert!(page(&r).waiting().is_empty());
    let run = r.last_run(tab);
    run.cancelled(&mut r, &[]);
    let sent_before = r.sent_runs(tab).len();
    assert_eq!(page(&r).running_part(), None);
    assert!(page(&r).part(PartKind::List).answer.is_some());

    // Ctrl+Enter asks all that shows again.
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.sent_runs(tab).len(), sent_before + 1);
    assert_eq!((page(&r).running_part(), page(&r).waiting()), (Some(PartKind::Load), vec![PartKind::List, PartKind::History, PartKind::Plans]));
}

#[test]
fn a_part_that_fails_says_why_and_leaves_the_others() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &QUERIES);
    let run = next(&mut r, PartKind::History);
    let e = DbError { code: Some(kvero_core::driver::ErrorCode::Number(207)), ..DbError::new(Stage::Query, "Invalid column name 'plan_forcing_type_desc'.") };
    fail(&mut r, &run, e);
    let p = page(&r);
    assert!(p.part(PartKind::History).error.as_deref().is_some_and(|e| e.contains("Invalid column name")), "{:?}", p.part(PartKind::History).error);
    assert!(p.part(PartKind::Load).answer.is_some() && p.part(PartKind::List).answer.is_some());
    assert!(r.no_modal());
    // The plans still ask, and come.
    plans(&mut r);
    assert!(page(&r).part(PartKind::Plans).answer.is_some());
    assert!(page(&r).part(PartKind::History).error.is_some());

    // Where the session cannot connect, the parts that wait say so too, and none tries again.
    r.key(NamedKey::Enter, M::CONTROL);
    let tab = r.tab_id();
    let run = r.start(tab);
    let sent_before = r.sent_runs(tab).len();
    fail(&mut r, &run, DbError::new(Stage::Tcp, "Connection refused"));
    assert_eq!(r.sent_runs(tab).len(), sent_before);
    for k in [PartKind::Load, PartKind::List, PartKind::History, PartKind::Plans] {
        assert!(page(&r).part(k).error.as_deref().is_some_and(|e| e.contains("refused")), "{k:?}");
    }
}

#[test]
fn hours_picked_on_the_chart_go_to_the_list_and_open_as_a_query() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    let chart = page(&r).layout.chart;
    assert!(!chart.is_empty());

    // A drag across the middle picks hours, without zooming, and the list asks for them.
    drag(&mut r, 0.4, 0.6);
    let window = page(&r).ask().window.expect("hours picked");
    assert!(window.to - window.from >= 3600 && window.to - window.from < 12 * 3600, "{window:?}");
    assert_eq!(page(&r).chosen(), Some(1187), "a drag chooses nothing");
    assert_eq!(page(&r).running_part(), Some(PartKind::List));
    let asked = r.sent_runs(tab).last().unwrap().clone();
    assert!(asked.contains("AND i.start_time < CAST('"), "{asked}");
    assert!(!page(&r).layout.chip.is_empty());
    list(&mut r, &QUERIES[1..]);
    // The chosen query is not in those hours: it stays chosen, and its header says so.
    assert_eq!(page(&r).chosen(), Some(1187));
    assert!(!page(&r).chosen_listed());

    // "Open as query" in the list's ⋯: its statement, with those hours, in a tab beside, run
    // as a preset is; the range box says the times are set in it.
    let (x, y) = mid(page(&r).layout.list_more);
    r.click(x, y, MouseButton::Left);
    r.menu_pick("Open as query");
    assert_eq!(r.tabs().len(), 3);
    assert_eq!(r.tab_labels()[2].0, "shop: queries");
    let text = r.tab().editor().text();
    assert!(text.contains("AND i.start_time < CAST('"), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()), [text]);
    assert_eq!(r.range_bar().map(|b| b.0).as_deref(), Some("Set in query"));

    // Back on the page, Esc drops the hours first, and the list asks for the range again.
    r.chord("2", M::CONTROL);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(page(&r).ask().window, None);
    assert_eq!(page(&r).running_part(), Some(PartKind::List));
    assert!(!r.sent_runs(tab).last().unwrap().contains("AND i.start_time <"));

    // A click on a column's part chooses its query.
    list(&mut r, &QUERIES);
    let chart = page(&r).layout.chart;
    'find: for dx in (chart.w / 3..chart.w * 9 / 10).step_by(7) {
        for dy in (chart.h / 4..chart.h * 9 / 10).step_by(5) {
            r.click(chart.x + dx, chart.y + dy, MouseButton::Left);
            if page(&r).chosen() != Some(1187) {
                break 'find;
            }
        }
    }
    assert!(page(&r).singled().is_some_and(|q| q != 1187), "no click chose another query");
    assert_eq!(page(&r).ask().window, None, "a click picks no hours");
}

#[test]
fn arrows_in_the_list_choose_and_ask_once_they_rest() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    assert_eq!(page(&r).part_focus, PagePart::List);
    let before = r.sent_runs(tab).len();
    for _ in 0..3 {
        r.key(NamedKey::ArrowDown, NONE);
    }
    assert_eq!(page(&r).chosen(), Some(77));
    assert_eq!(r.sent_runs(tab).len(), before, "nothing is asked while the arrows move");
    assert!(page(&r).asking(PartKind::History));
    let due = r.wake_deadline().expect("a rest to wait for");
    r.pass(CHOICE_REST);
    assert!(r.wake_deadline().is_some_and(|d| d <= r.now()) || due <= r.now());
    let now = r.now();
    r.wake(now);
    r.draw();
    let sent = r.sent_runs(tab);
    assert_eq!(sent.len(), before + 1);
    assert!(sent[before].contains("parent_query_id = 77"), "{}", sent[before]);
    history(&mut r);
    assert!(r.sent_runs(tab).last().unwrap().contains("77"));
    assert_eq!(page(&r).running_part(), Some(PartKind::Plans));

    // Enter goes to the query; Alt+3 shows its waits, which ask once they show, and F6 goes on
    // to the sidebar.
    r.key(NamedKey::Enter, NONE);
    assert_eq!(page(&r).part_focus, PagePart::Query);
    r.chord("3", M::ALT);
    assert_eq!(page(&r).pane(), Pane::Waits);
    assert_eq!(page(&r).waiting(), [PartKind::Waits]);
    r.key(NamedKey::F6, NONE);
    assert_eq!(r.focused(), Focus::Sidebar);
    r.key(NamedKey::F6, NONE);
    assert_eq!((r.focused(), page(&r).part_focus), (Focus::Editor, PagePart::Chart));
}

/// A row of the list has the grid's menu over a query's row, then the list as a query; the
/// page's answers are never stale, as its session is its own.
#[test]
fn a_row_s_menu_asks_about_its_query() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let (rect, q) = page(&r).layout.list.rows[1];
    assert_eq!(q, 42);
    let (x, y) = mid(rect);
    r.click(x, y, MouseButton::Right);
    assert_eq!(page(&r).chosen(), Some(42));
    let labels: Vec<String> = r.menu_entries().into_iter().map(|i| i.label).collect();
    assert_eq!(labels.first().map(String::as_str), Some("History of this query"), "what is about the row comes first: {labels:?}");
    assert_eq!(labels.last().map(String::as_str), Some("Open the list as a query"), "{labels:?}");
    for item in ["History of this query", "Its plans", "Who runs it now", "Watch who runs it…", "Open its text in a tab"] {
        assert!(labels.iter().any(|l| l == item), "{item} in {labels:?}");
    }
    r.menu_pick("History of this query");
    assert_eq!(r.tabs().len(), 3);
    let text = r.tab().editor().text();
    assert!(text.contains("42"), "{text}");
    assert_eq!(r.sent_runs(r.tab_id()), [text]);
}

#[test]
fn a_narrow_window_puts_the_query_under_the_list() {
    let Some(mut r) = Rig::builder().connections(SHOP).window(860, 760).scripted() else { return };
    r.focus(Focus::Editor);
    opened(&mut r);
    let p = page(&r);
    let l = &p.layout;
    assert!(l.narrow);
    assert!(l.query.y >= l.list.rect.bottom(), "{:?} {:?}", l.query, l.list.rect);
    let titles: Vec<String> = p.list_rows(true).cols.iter().map(|c| c.title.clone()).collect();
    assert!(l.tight && !titles.iter().any(|t| t == "Runs" || t == "Longest"), "{titles:?}");
    let wide: Vec<String> = p.list_rows(false).cols.iter().map(|c| c.title.clone()).collect();
    assert!(wide.iter().any(|t| t == "Runs") && wide.iter().any(|t| t == "Longest"), "{wide:?}");

    // With more room all columns are there, and the query is still under the list, whose texts
    // have the whole width; from 1200 on it is beside it.
    let Some(mut r) = Rig::builder().connections(SHOP).window(1280, 800).scripted() else { return };
    r.focus(Focus::Editor);
    opened(&mut r);
    let l = &page(&r).layout;
    assert!(l.narrow && !l.tight && l.query.y >= l.list.rect.bottom());
    let Some(mut r) = Rig::builder().connections(SHOP).window(1600, 900).scripted() else { return };
    r.focus(Focus::Editor);
    opened(&mut r);
    let l = &page(&r).layout;
    assert!(!l.narrow && l.query.x >= l.list.rect.right());
}

#[test]
fn a_restart_keeps_what_the_page_shows_and_asks_once_it_shows() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    // Plans of query 42, by CPU, over 7 days, in hours of its own.
    r.key(NamedKey::ArrowDown, NONE);
    r.chord("2", M::ALT);
    drag(&mut r, 0.5, 0.8);
    assert!(page(&r).ask().window.is_some());
    r.chord("D", M::CONTROL | M::SHIFT);
    r.menu_pick("Last 7 days");
    let cpu = page(&r).layout.measures.iter().find(|(_, m)| *m == Measure::Cpu).map(|(r, _)| *r).unwrap();
    let (x, y) = mid(cpu);
    r.click(x, y, MouseButton::Left);
    let ask = page(&r).ask();
    assert_eq!((ask.measure, ask.span.label()), (Measure::Cpu, "Last 7 days".to_string()));
    assert_eq!(r.tab_id(), tab);
    r.chord("1", M::CONTROL);
    r.save_session();

    let mut r = r.next_run();
    r.draw();
    assert_eq!(r.tab_labels()[1].0, "Query Store · shop");
    let page_tab = r.tabs().iter().nth(1).unwrap().id();
    let p = r.tab_of(page_tab).page().unwrap();
    assert_eq!((p.ask(), p.chosen(), p.pane()), (ask, Some(42), Pane::Plans));
    assert!(p.part(PartKind::Load).answer.is_none(), "no numbers are kept");
    // Nothing is asked until it shows; then the store's state, then the parts.
    assert!(r.sent_runs(page_tab).is_empty() && r.schema_requests("ms").is_empty());
    r.chord("2", M::CONTROL);
    assert!(r.sent_runs(page_tab).is_empty());
    answer(&mut r, None, recording("shop"));
    assert_eq!(page(&r).running_part(), Some(PartKind::Load));
    let sent = r.sent_runs(page_tab);
    assert!(sent[0].contains("avg_cpu_time") && sent[0].contains("DATEADD(day, -7, "), "{}", sent[0]);
    assert_eq!(page(&r).waiting(), [PartKind::List, PartKind::History, PartKind::Plans]);
}

/// The page has no messages: what is wrong in `connections.toml` when only the page is open
/// waits for the next tab, whose messages have it.
#[test]
fn problems_of_the_config_wait_for_the_next_tab() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let page_tab = r.tab_id();
    while r.tabs().len() > 1 {
        r.chord("1", M::CONTROL);
        assert_ne!(r.tab_id(), page_tab);
        r.chord("w", M::CONTROL);
    }
    r.rewrite_config(&format!("colour = 1\n{SHOP}"));
    let line = "connections.toml: file, field \"colour\": unknown entry, ignored";
    assert!(r.notice().unwrap().starts_with(line), "{:?}", r.notice());
    r.chord("t", M::CONTROL);
    assert_ne!(r.tab_id(), page_tab);
    assert_eq!(r.messages(r.tab_id()), ["connections.toml was read again", line]);
    r.chord("t", M::CONTROL);
    assert!(r.messages(r.tab_id()).is_empty(), "once");
}

/// Where replicas are told apart a plan has a row for each, chosen on its own: the second
/// row of plan 7 is the secondaries', which forcing there forces for them, as it is not forced
/// there; the first row's plan stops being forced on the primary (the scripts' default group).
#[test]
fn a_plan_of_each_replica_is_its_own_row() {
    let Some(mut r) = rig(SHOP) else { return };
    r.focus(Focus::Editor);
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &QUERIES);
    history(&mut r);
    plans_of_replicas(&mut r);
    r.chord("2", M::ALT);
    r.draw();
    let rows = page(&r).layout.plans.rows.clone();
    let row = |k: i64| rows.iter().find(|(_, key)| *key == k).map(|(r, _)| *r).unwrap_or_else(|| panic!("{rows:?}"));
    let (x, y) = mid(row(1));
    r.click(x, y, MouseButton::Left);
    assert_eq!(page(&r).shown_plan(), Some((7, 1)));
    let (x, y) = mid(page(&r).layout.force);
    let page_tab = r.tab_id();
    r.click(x, y, MouseButton::Left);
    assert_ne!(r.tab_id(), page_tab);
    let text = r.tab().editor().text();
    assert!(text.contains("sp_query_store_force_plan @query_id = 1187, @plan_id = 7, @replica_group_id = 2"), "{text}");
    r.chord("2", M::CONTROL);
    let (x, y) = mid(row(0));
    r.click(x, y, MouseButton::Left);
    assert_eq!(page(&r).shown_plan(), Some((7, 0)));
    let (x, y) = mid(page(&r).layout.force);
    r.click(x, y, MouseButton::Left);
    let text = r.tab().editor().text();
    assert!(text.ends_with("sp_query_store_unforce_plan @query_id = 1187, @plan_id = 7"), "the primary's, which goes unnamed: {text}");
}

/// A page closed comes back with Ctrl+Shift+T, as a tab with text does. One whose connection is
/// gone by the next start is a plain tab on Local, which has no Query Store to ask.
#[test]
fn a_closed_page_comes_back_and_one_without_its_connection_does_not() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    assert_eq!(r.tabs().len(), 2);
    r.chord("w", M::CONTROL);
    assert_eq!(r.tabs().len(), 1);
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.tabs().len(), 2, "{:?}", r.notice());
    assert!(r.tab().page().is_some(), "it is a page again");
    assert_eq!(r.tab_labels()[r.tabs().active_index()].0, "Query Store · shop");
    r.save_session();
    std::fs::write(connections_path(r.dir.path()), "").unwrap();
    let mut r = r.next_run();
    r.draw();
    assert_eq!(r.tabs().len(), 2);
    assert!(r.tabs().iter().all(|t| t.page().is_none()), "no page on Local");
    assert_eq!(r.notice(), Some("Restored tabs whose connection is gone are on Local"));
}

/// On a page, what would go into the editor, which does not show, starts a tab of its own
/// beside it: a table's name from the tree, a file opened.
#[test]
fn names_and_files_go_to_a_new_tab_beside_a_page() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    r.focus(Focus::Editor);
    opened(&mut r);
    let page_tab = r.tab_id();
    let dbo = node(&r, "dbo");
    expand(&mut r, dbo);
    let tables = r.schema_requests("ms");
    let request = tables.iter().rev().find(|q| matches!(q, SchemaRequest::Tables { .. })).cloned().unwrap_or_else(|| panic!("{tables:?}"));
    let list = ["orders"].map(|n| TableInfo::new(n, TableKind::Table)).to_vec();
    r.schema_part("ms", request, SchemaPart::Tables(list));
    if let Some(routines) = r.schema_requests("ms").into_iter().rev().find(|q| matches!(q, SchemaRequest::Routines { .. })) {
        r.schema_part("ms", routines, SchemaPart::Routines(Vec::new()));
    }
    let orders = node(&r, "orders");
    r.select_in_tree("ms", orders);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tabs().len(), 3);
    assert_ne!(r.tab_id(), page_tab);
    assert!(r.tab().page().is_none() && r.tab().editor().text().contains("orders"), "{}", r.tab().editor().text());
    assert_eq!(r.tabs().active_index(), r.tabs().iter().position(|t| t.id() == page_tab).unwrap() + 1, "beside the page");
    assert!(r.tab_of(page_tab).editor().text().is_empty());
    // A file, from the page.
    r.chord("2", M::CONTROL);
    assert_eq!(r.tab_id(), page_tab);
    let path = r.dir.path().join("q.sql");
    std::fs::write(&path, "SELECT 1;\n").unwrap();
    r.chord("o", M::CONTROL);
    r.type_text("q.sql");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    assert_ne!(r.tab_id(), page_tab, "not into the page's tab");
    assert_eq!(r.tab().file(), Some(path.as_path()));
    assert!(r.tab_of(page_tab).page().is_some() && r.tab_of(page_tab).file().is_none());
}

/// Before SQL Server 2017 the store keeps no waits: Alt+3, like a click on its tab, says so
/// and leaves the tab that shows.
#[test]
fn waits_before_2017_say_why() {
    let Some(mut r) = rig(SHOP) else { return };
    r.focus(Focus::Editor);
    open_by_key(&mut r, Status { server: kvero_core::query_store::Server::new(13, 0), ..recording("shop") });
    r.chord("3", M::ALT);
    assert_eq!(page(&r).pane(), Pane::History);
    let notice = r.notice().unwrap_or_default().to_string();
    assert!(notice.starts_with("Waits: ") && notice.contains("2017"), "{notice}");
}

/// The tree's line that opens the page has the menu of a line that opens something: "Open the
/// page", and the refresh, but no name to insert or copy.
#[test]
fn the_page_s_line_in_the_tree_opens_it_from_its_menu() {
    let Some(mut r) = rig(SHOP) else { return };
    open_tree(&mut r);
    // The second store is the profile's database's.
    let store = find(schema(&r, "ms").tree.roots(), "Query Store", &mut 1).map(|n| n.id).unwrap();
    expand(&mut r, store);
    answer(&mut r, None, recording("shop"));
    let line = node(&r, "Open the page");
    r.select_in_tree("ms", line);
    r.key(NamedKey::ContextMenu, NONE);
    let labels: Vec<String> = r.menu_entries().iter().map(|e| e.label.clone()).collect();
    assert_eq!(labels, ["Open the page", "Refresh the schema"]);
    r.menu_pick("Open the page");
    assert!(r.tab().page().is_some());
}

#[test]
#[ignore = "writes snapshot images to look at; see the file header"]
fn store_page_snapshots() {
    let theme = |variant: &str| if variant == "dark" { Theme::default() } else { Theme::of(LATTE) };
    for variant in ["dark", "light"] {
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme(variant), 1.0).scripted() else { return };
        r.focus(Focus::Editor);
        r.fix_wall_clock(SystemTime::now());
        open_by_key(&mut r, recording("shop"));
        r.snap(&format!("page-01-asking-{variant}"));
        load(&mut r);
        list(&mut r, &QUERIES);
        history(&mut r);
        plans(&mut r);
        r.snap(&format!("page-02-history-{variant}"));
        r.chord("2", M::ALT);
        viewer_ready(&mut r);
        r.snap(&format!("page-03-plans-{variant}"));
        r.chord("3", M::ALT);
        waits(&mut r);
        r.snap(&format!("page-04-waits-{variant}"));
        r.chord("4", M::ALT);
        r.snap(&format!("page-05-who-{variant}"));
        press_who(&mut r, WhoAsk::Now);
        who_now(&mut r);
        r.snap(&format!("page-11-who-now-{variant}"));
        press_who(&mut r, WhoAsk::Last);
        let run = next(&mut r, PartKind::Who);
        finish(&mut r, &run, &[("login_name", ColumnKind::Text)], &[]);
        r.snap(&format!("page-12-who-nobody-{variant}"));
        press_who(&mut r, WhoAsk::Now);
        let run = next(&mut r, PartKind::Who);
        fail(&mut r, &run, DbError::new(Stage::Query, "VIEW SERVER PERFORMANCE STATE permission was denied on object 'server', database 'master'."));
        r.snap(&format!("page-13-who-failed-{variant}"));
        r.chord("1", M::ALT);
        drag(&mut r, 0.5, 0.8);
        r.snap(&format!("page-06-hours-asking-{variant}"));
        list(&mut r, &QUERIES[1..]);
        r.snap(&format!("page-07-hours-{variant}"));
        let (x, y) = mid(page(&r).layout.load_line);
        r.click(x, y, MouseButton::Left);
        r.snap(&format!("page-08-folded-{variant}"));
        r.click(x, y, MouseButton::Left);
        r.key(NamedKey::Enter, M::CONTROL);
        let run = next(&mut r, PartKind::Load);
        fail(
            &mut r,
            &run,
            DbError {
                code: Some(kvero_core::driver::ErrorCode::Number(208)),
                ..DbError::new(Stage::Query, "Invalid object name 'sys.query_store_runtime_stats'.")
            },
        );
        r.snap(&format!("page-09-failed-{variant}"));

        for (name, w, h) in [("narrow", 860, 760), ("wide", 1920, 1080)] {
            let Some(mut r) = Rig::builder().connections(SHOP).theme(theme(variant), 1.0).window(w, h).scripted() else { return };
            r.focus(Focus::Editor);
            opened(&mut r);
            r.snap(&format!("page-10-{name}-{variant}"));
            r.chord("2", M::ALT);
            viewer_ready(&mut r);
            r.snap(&format!("page-14-{name}-plans-{variant}"));
            r.chord("3", M::ALT);
            waits(&mut r);
            r.snap(&format!("page-15-{name}-waits-{variant}"));
            r.chord("4", M::ALT);
            r.snap(&format!("page-16-{name}-who-{variant}"));
            r.chord("5", M::ALT);
            r.snap(&format!("page-17-{name}-text-{variant}"));
            r.chord("s", M::ALT);
            r.snap(&format!("page-18-{name}-no-sort-{variant}"));
        }

        // A store that stopped recording, a long list sorted another way, a query singled out,
        // and a tooltip.
        let Some(mut r) = Rig::builder().connections(SHOP).theme(theme(variant), 1.0).window(1600, 900).scripted() else { return };
        r.focus(Focus::Editor);
        let stopped = kvero_core::query_store::Mode::Stopped(65536);
        open_by_key(&mut r, Status { mode: stopped, used_mb: 1000, may_see_others: false, ..recording("shop") });
        load(&mut r);
        list(&mut r, &fifty());
        history(&mut r);
        plans(&mut r);
        r.snap(&format!("page-19-stopped-{variant}"));
        r.chord("s", M::ALT);
        r.menu_pick("Query");
        r.key(NamedKey::ArrowDown, NONE);
        r.snap(&format!("page-20-sorted-{variant}"));
        let at = mid(page(&r).layout.refresh);
        tip(&mut r, at);
        r.snap(&format!("page-21-tooltip-{variant}"));
    }
}

/// The plan in Plans copies as the cell viewer's does: Ctrl+C copies its XML, a selection of
/// its steps made with the mouse (which goes on where the pointer leaves the viewer) only
/// itself, Ctrl+A selects all of the steps; the status bar says what was copied. Ctrl+Enter
/// still asks again.
#[test]
fn the_plan_s_text_copies() {
    let Some(mut r) = rig(SHOP) else { return };
    r.focus(Focus::Editor);
    opened(&mut r);
    r.chord("2", M::ALT);
    viewer_ready(&mut r);
    assert_eq!((page(&r).pane(), page(&r).part_focus), (Pane::Plans, PagePart::Query));
    r.chord("c", M::CONTROL);
    let xml = r.host.clipboard.clone().expect("the plan was copied");
    assert_eq!(xml, PLAN);
    assert_eq!(r.notice(), Some("Copied the plan"));
    // A drag from within the steps to above the viewer.
    let v = page(&r).layout.viewer;
    let (x0, y0) = (f64::from(v.x + 80), f64::from(v.y + v.h / 2));
    let (x1, y1) = (f64::from(v.x) - 30.0, f64::from(v.y) - 30.0);
    r.send(Input::PointerMove { x: x0, y: y0 });
    r.send(Input::Press { x: x0, y: y0, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: f64::from(v.x + 40), y: f64::from(v.y + v.h / 3) });
    r.send(Input::PointerMove { x: x1, y: y1 });
    r.send(Input::Release { x: x1, y: y1, button: MouseButton::Left });
    let picked = page(&r).viewer.selected_text().expect("a selection");
    assert!(picked.starts_with("STATEMENT") && !picked.contains("Clustered Index Scan"), "{picked:?}");
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(picked.as_str()));
    assert_eq!(r.notice(), Some("Copied the selected text"));
    r.chord("a", M::CONTROL);
    r.chord("c", M::CONTROL);
    let steps = r.host.clipboard.clone().unwrap();
    assert!(steps.starts_with(&picked) && steps.contains("Clustered Index Scan"), "{steps:?}");
    // The page's own keys still reach it.
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(page(&r).busy(), "Ctrl+Enter asked again");
}

/// Lets the page's cell viewer lay out its plan, on its thread.
fn viewer_ready(r: &mut Rig) {
    let until = Instant::now() + Duration::from_secs(5);
    while page(r).viewer.waiting() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
        let now = r.now();
        r.wake(now);
    }
    r.draw();
}

/// A drag on the load chart from `from` to `to` of its width, at half its height.
fn drag(r: &mut Rig, from: f64, to: f64) {
    let chart = page(r).layout.chart;
    let y = f64::from(chart.y + chart.h / 2);
    let x = |f: f64| f64::from(chart.x) + f64::from(chart.w) * f;
    r.send(Input::PointerMove { x: x(from), y });
    r.send(Input::Press { x: x(from), y, button: MouseButton::Left, clicks: 1, mods: NONE });
    for i in 1..=4 {
        r.send(Input::PointerMove { x: x(from + (to - from) * f64::from(i) / 4.0), y });
    }
    r.send(Input::Release { x: x(to), y, button: MouseButton::Left });
}

/// Now, in seconds since 1970, as the page's lines are told it.
fn now_secs() -> i64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A list of fifty queries, number 1 with the most.
fn fifty() -> Vec<Query> {
    (1..=50).map(|q| (q, leak(&format!("{}.0", 60_000 - q * 1000)), "2.0", 10, "100.00", "200.0", 1, 0, None, "SELECT 1")).collect()
}

/// The wheel turned by `lines` over (`x`, `y`), down where negative.
fn wheel(r: &mut Rig, (x, y): (i32, i32), lines: f32) {
    r.send(Input::PointerMove { x: x.into(), y: y.into() });
    r.send(Input::WheelLines { x: 0.0, y: lines, mods: NONE });
}

/// Presses Who's button `w`, whose tab shows.
fn press_who(r: &mut Rig, w: WhoAsk) {
    let b = page(r).layout.who.iter().find(|(_, k)| *k == w).map(|(b, _)| *b).unwrap_or_else(|| panic!("no {w:?} on the page"));
    let (x, y) = mid(b);
    r.click(x, y, MouseButton::Left);
}

/// The wheel scrolls the list away from the chosen query, which only a choice brings back.
#[test]
fn the_wheel_scrolls_the_list_past_the_chosen_query() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &fifty());
    history(&mut r);
    plans(&mut r);
    assert_eq!((page(&r).chosen(), page(&r).part_focus), (Some(1), PagePart::List));
    let at = mid(page(&r).layout.list.rect);
    wheel(&mut r, at, -2.0);
    r.draw();
    assert_eq!(page(&r).list.scroll, 6);
    // The arrows go on from the chosen query, and show it.
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!((page(&r).chosen(), page(&r).list.scroll), (Some(2), 1));
    // A key that leaves the choice where it is shows it too.
    r.key(NamedKey::Home, NONE);
    wheel(&mut r, at, -2.0);
    r.key(NamedKey::Home, NONE);
    assert_eq!((page(&r).chosen(), page(&r).list.scroll), (Some(1), 0));
}

/// A long plan glides under the wheel and the keys, as the cell viewer does.
#[test]
fn a_long_plan_scrolls_where_steps_glide() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &QUERIES);
    history(&mut r);
    // Sixty sorts, one in the other: more steps than the viewer has lines.
    let sort = |i: usize| format!(r#"<RelOp NodeId="{i}" PhysicalOp="Sort" LogicalOp="Sort" EstimatedTotalSubtreeCost="{}">"#, 100 - i);
    let steps: String = (0..60).map(sort).collect();
    let (head, rest) = PLAN.split_once("<RelOp ").unwrap();
    let foot = rest.split_once("</QueryPlan>").unwrap().1;
    plans_with(&mut r, leak(&format!("{head}{steps}{}</QueryPlan>{foot}", "</RelOp>".repeat(60))));
    r.chord("2", M::ALT);
    viewer_ready(&mut r);
    r.set_glide(true);
    let v = page(&r).layout.viewer;
    let pixels = |r: &Rig| -> Vec<u32> {
        // Without the scrollbar at its right, which lights by itself.
        (v.y + v.h / 2..v.bottom()).flat_map(|y| (v.x..v.right() - 20).map(move |x| (y as u32 * r.w + x as u32) as usize)).map(|i| r.buf[i]).collect()
    };
    let at = mid(v);
    r.send(Input::PointerMove { x: at.0.into(), y: at.1.into() });
    let before = pixels(&r);
    wheel(&mut r, at, -3.0);
    r.glide_out();
    let wheeled = pixels(&r);
    assert_ne!(wheeled, before, "the wheel moves the plan");
    r.key(NamedKey::Home, NONE);
    r.glide_out();
    assert_eq!(pixels(&r), before, "Home goes back");
}

/// The page stays with the database it is of when the profile's changes: what it asks and the
/// scripts it writes name that one, not the profile's new one.
#[test]
fn a_page_stays_with_its_database_when_the_profile_s_changes() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    r.rewrite_config(&SHOP.replace("database = \"shop\"", "database = \"sales\""));
    let last =
        r.schema_requests("ms").into_iter().rev().find_map(|q| if let SchemaRequest::QueryStore { database } = q { Some(database) } else { None }).unwrap();
    answer(&mut r, last.as_deref(), recording(last.as_deref().unwrap_or("sales")));
    assert!(r.sent_runs(tab).last().unwrap().contains("[shop].sys."), "{:?}", r.sent_runs(tab).last());
    load(&mut r);
    list(&mut r, &QUERIES);
    history(&mut r);
    plans(&mut r);
    r.chord("2", M::ALT);
    let (x, y) = mid(page(&r).layout.force);
    r.click(x, y, MouseButton::Left);
    let text = r.tab().editor().text();
    assert!(text.contains("[shop].sys.sp_query_store_force_plan"), "{text}");
}

/// A question of Who's that failed leaves the buttons, to ask it or another one again, and
/// Ctrl+Enter asks it again with the rest.
#[test]
fn who_can_be_asked_again_after_it_failed() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("4", M::ALT);
    press_who(&mut r, WhoAsk::Now);
    let run = next(&mut r, PartKind::Who);
    fail(&mut r, &run, DbError::new(Stage::Query, "VIEW SERVER STATE permission was denied"));
    assert!(page(&r).part(PartKind::Who).error.is_some());
    assert_eq!(page(&r).layout.who.len(), WhoAsk::ALL.len(), "the buttons stay");
    r.key(NamedKey::Enter, M::CONTROL);
    assert!(page(&r).waiting().contains(&PartKind::Who), "{:?}", page(&r).waiting());
    // Another question takes the message away.
    press_who(&mut r, WhoAsk::Last);
    assert!(page(&r).part(PartKind::Who).error.is_none());
}

/// Another query chosen: until its plans are there, nothing on the page is about the plan of the
/// one before.
#[test]
fn nothing_of_the_query_before_is_copied_or_opened() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("2", M::ALT);
    viewer_ready(&mut r);
    let (rect, q) = page(&r).layout.list.rows[1];
    assert_eq!(q, 42);
    let (x, y) = mid(rect);
    r.double_click(x, y, NONE);
    assert_eq!((page(&r).chosen(), page(&r).part_focus), (Some(42), PagePart::Query));
    r.host.clipboard = None;
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard, None, "the plan of query 1187 is not copied");
    for k in [PartKind::History, PartKind::Plans] {
        let text = page(&r).part_text(k).unwrap();
        assert!(text.contains("parent_query_id = 42"), "{k:?}: {text}");
    }
}

/// Where the store's state could not be read the page asks as SQL Server 2016 takes it; Ctrl+Enter
/// asks for the state again, and then as the server is.
#[test]
fn a_state_that_could_not_be_read_is_asked_for_again() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.save_session();
    let mut r = r.next_run();
    r.draw();
    r.chord("2", M::CONTROL);
    let request = r.schema_requests("ms").into_iter().find(|q| matches!(q, SchemaRequest::QueryStore { .. })).unwrap();
    r.event(Event::Schema { connection: "ms".into(), request, result: Err(DbError::new(Stage::Tcp, "No route to host")) });
    let run = next(&mut r, PartKind::Load);
    fail(&mut r, &run, DbError::new(Stage::Tcp, "No route to host"));
    assert!(page(&r).pane_refused(Pane::Waits).is_some(), "as 2016");
    r.key(NamedKey::Enter, M::CONTROL);
    answer(&mut r, None, recording("shop"));
    assert!(page(&r).pane_refused(Pane::Waits).is_none(), "as 2022");
    assert_eq!(page(&r).running_part(), Some(PartKind::Load));
    let text = r.sent_runs(r.tab_id()).last().unwrap().clone();
    assert!(text.contains("query_store_query_variant"), "{text}");
}

/// A menu that was open over a query's row when the connection went to another server does
/// nothing: the number is the old server's.
#[test]
fn a_row_s_menu_ends_with_the_server_it_was_opened_on() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let (x, y) = mid(page(&r).layout.list.rows[1].0);
    r.click(x, y, MouseButton::Right);
    assert!(r.menu_items().is_some());
    r.rewrite_config(&SHOP.replace("host = \"db\"", "host = \"other\""));
    r.menu_pick("Its plans");
    // The new server's state, which the page asks for, opens nothing either.
    answer(&mut r, None, recording("shop"));
    assert_eq!(r.tabs().len(), 2, "nothing opened: {:?}", r.notice());
}

/// A click on the legend chooses its query, as one on its columns does, and a second one lets the
/// load be read as a whole again; "all others" is no query.
#[test]
fn the_legend_chooses_its_query() {
    let Some(mut r) = page_of(recording("shop"), 1600) else { return };
    let widget = |r: &Rig| {
        let w = page(r).part(PartKind::Load).answer.as_ref().unwrap().view.chart.widget();
        let row = |name: &str| w.data().series.iter().position(|s| s.label == name).and_then(|i| w.legend_row(i)).expect(name);
        (mid(row("query 42")), mid(row("all others")))
    };
    let (q42, others) = widget(&r);
    assert_eq!(page(&r).singled(), None, "nothing is singled out before a choice");
    r.click(others.0, others.1, MouseButton::Left);
    assert_eq!((page(&r).chosen(), page(&r).singled()), (Some(1187), None));
    r.click(q42.0, q42.1, MouseButton::Left);
    assert_eq!((page(&r).chosen(), page(&r).singled()), (Some(42), Some(42)));
    assert_eq!(page(&r).ask().window, None, "it picks no hours");
    r.pass(Duration::from_secs(2));
    r.click(q42.0, q42.1, MouseButton::Left);
    assert_eq!((page(&r).chosen(), page(&r).singled()), (Some(42), None));
}

/// What is the editor's does nothing on a page from the sidebar either: Ctrl+S would save its
/// empty text.
#[test]
fn the_sidebar_saves_no_page() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.focus(Focus::Sidebar);
    r.chord("s", M::CONTROL);
    assert!(r.no_modal());
    assert!(r.notice().is_some_and(|n| n.contains("no text to save")), "{:?}", r.notice());
}

/// Esc from the sidebar cancels all the page asks, not only the statement that runs.
#[test]
fn escape_from_the_sidebar_cancels_all_the_page_asks() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = next(&mut r, PartKind::Load);
    r.focus(Focus::Sidebar);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(cancels(&r), 1);
    run.cancelled(&mut r, &[]);
    assert_eq!((page(&r).running_part(), page(&r).waiting()), (None, Vec::new()));
}

/// Ctrl+R opens the history on a page as on any tab.
#[test]
fn the_history_opens_from_a_page() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("r", M::CONTROL);
    assert!(r.top::<kvero::history::HistoryView>().is_some(), "{:?}", r.notice());
}

/// The application's keys go before the plan's: Ctrl+Shift+A asks for the MCP card and selects
/// nothing, Ctrl+Shift+Page Down moves the tab.
#[test]
fn the_plan_leaves_the_application_s_keys_alone() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("2", M::ALT);
    viewer_ready(&mut r);
    r.chord("A", M::CONTROL | M::SHIFT);
    assert_eq!(page(&r).viewer.selected_text(), None);
    assert_eq!(r.notice(), Some("No MCP request waits"));
    assert_eq!(r.tabs().active_index(), 1);
    r.key(NamedKey::PageUp, M::CONTROL | M::SHIFT);
    assert_eq!(r.tabs().active_index(), 0, "the tab moved");
}

/// There is one page per database, so its tab has no copy.
#[test]
fn a_page_has_no_duplicate() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.key(NamedKey::F10, M::SHIFT);
    let item = r.menu_entries().into_iter().find(|e| e.label == "Duplicate").unwrap();
    assert!(!item.enabled);
}

/// "Who runs it now" answers a row in ten columns, more than the page has room for.
fn who_now(r: &mut Rig) {
    let run = next(r, PartKind::Who);
    let names = ["login_name", "original_login_name", "host_name", "program_name", "address", "context_info", "wait_type", "blocked_by", "statement", "batch"];
    let columns: Vec<(&str, ColumnKind)> = names.iter().map(|n| (*n, ColumnKind::Text)).collect();
    let long = "SELECT o.id, o.total FROM dbo.orders AS o WHERE o.customer = @c";
    let row: Vec<V> = names.iter().map(|n| V::Text(if ["statement", "batch"].contains(n) { long } else { "CORP\\webshop_service" })).collect();
    finish(r, &run, &columns, &[&row]);
}

/// "Who runs it now" has more columns than the page has room for: the wheel with Shift, the
/// arrows and the bar under them move them sideways, and who it is comes first.
#[test]
fn who_s_answer_scrolls_sideways() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("4", M::ALT);
    press_who(&mut r, WhoAsk::Now);
    who_now(&mut r);
    assert_eq!(page(&r).who_rows().cols[1].title, "Waits for");
    let left = |r: &Rig| page(r).who.left;
    let bar = page(&r).layout.who_table.bar.expect("a bar under the columns");
    let row = page(&r).layout.who_table.rows[0].0;
    let at = (bar.track.x + 20, row.y + row.h / 2);
    r.send(Input::PointerMove { x: at.0.into(), y: at.1.into() });
    r.send(Input::WheelLines { x: 0.0, y: -2.0, mods: M::SHIFT });
    r.draw();
    let wheeled = left(&r);
    assert!(wheeled > 0);
    r.click(at.0, at.1, MouseButton::Left);
    r.key(NamedKey::ArrowRight, NONE);
    assert!(left(&r) > wheeled);
    // The thumb, dragged to the end and back past the start.
    let bar = page(&r).layout.who_table.bar.unwrap();
    let y = f64::from(bar.track.y + bar.track.h / 2);
    let x = (bar.track.x..bar.track.right()).map(f64::from).find(|&x| bar.on_thumb(x, y)).unwrap() + 4.0;
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: x + 4000.0, y });
    r.draw();
    let end = left(&r);
    r.send(Input::WheelLines { x: 0.0, y: -9.0, mods: M::SHIFT });
    r.draw();
    assert_eq!(left(&r), end, "no further than the last column");
    r.send(Input::PointerMove { x: -4000.0, y });
    r.send(Input::Release { x: -4000.0, y, button: MouseButton::Left });
    r.draw();
    assert_eq!(left(&r), 0);
}

/// The rows of the list stay where they are under a click, also one that shows by half.
#[test]
fn a_click_in_the_list_does_not_move_it() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &fifty());
    history(&mut r);
    plans(&mut r);
    let at = mid(page(&r).layout.list.rect);
    wheel(&mut r, at, -2.0);
    r.draw();
    let (row, q) = *page(&r).layout.list.rows.last().unwrap();
    r.click(row.x + 20, row.y + 2, MouseButton::Left);
    r.draw();
    assert_eq!((page(&r).chosen(), page(&r).list.scroll), (Some(q), 6));
}

/// A page of a store in `status`, in a window `w` wide, its first parts answered.
fn page_of(status: Status, w: u32) -> Option<Rig> {
    let mut r = Rig::builder().connections(SHOP).window(w, 900).scripted()?;
    r.focus(Focus::Editor);
    open_by_key(&mut r, status);
    load(&mut r);
    list(&mut r, &QUERIES);
    history(&mut r);
    plans(&mut r);
    Some(r)
}

/// The labels of the open menu.
fn labels(r: &Rig) -> Vec<String> {
    r.menu_entries().into_iter().map(|i| i.label).collect()
}

/// What the tooltip says after the pointer rested on (`x`, `y`).
fn tip(r: &mut Rig, (x, y): (i32, i32)) -> Option<String> {
    r.send(Input::PointerMove { x: x.into(), y: y.into() });
    r.pass(Duration::from_secs(1));
    let now = r.now();
    r.wake(now);
    r.draw();
    r.tooltip().map(str::to_string)
}

/// A store that stopped recording says so over the load, with the script that helps a click
/// away, and Ctrl+Enter asks for its state again.
#[test]
fn a_store_that_stopped_says_so_and_offers_the_script() {
    let stopped = Status { mode: kvero_core::query_store::Mode::Stopped(65536), used_mb: 1000, ..recording("shop") };
    let Some(mut r) = page_of(stopped, 1280) else { return };
    let l = &page(&r).layout;
    assert!(!l.trouble.is_empty() && !l.fix.is_empty());
    assert!(l.load_line.y >= l.trouble.bottom(), "the load is under it");
    let page_tab = r.tab_id();
    let (x, y) = mid(l.fix);
    r.click(x, y, MouseButton::Left);
    assert_ne!(r.tab_id(), page_tab);
    let text = r.tab().editor().text();
    assert!(text.contains("MAX_STORAGE_SIZE_MB = 2000"), "{text}");
    assert!(r.sent_runs(r.tab_id()).is_empty(), "the user runs it");
    // It has more room now.
    r.chord("2", M::CONTROL);
    let asked = |r: &Rig| r.schema_requests("ms").iter().filter(|q| matches!(q, SchemaRequest::QueryStore { .. })).count();
    let before = asked(&r);
    let (x, y) = mid(page(&r).layout.refresh);
    r.click(x, y, MouseButton::Left);
    assert_eq!(asked(&r), before + 1, "the state is asked for again");
    assert_eq!(page(&r).running_part(), Some(PartKind::Load), "and the parts, without waiting for it");
    answer(&mut r, None, recording("shop"));
    r.draw();
    assert!(page(&r).trouble().is_none() && page(&r).layout.trouble.is_empty());
}

/// Hours are picked with the keys too: Space the hour under the crosshair, Shift with the arrows
/// more of them, asked for once they rest. Esc cancels, then lets them go.
#[test]
fn the_keys_pick_hours() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let tab = r.tab_id();
    r.key(NamedKey::F6, M::SHIFT);
    assert_eq!(page(&r).part_focus, PagePart::Chart);
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::Space, NONE);
    let one = page(&r).ask().window.expect("an hour");
    assert_eq!(one.to - one.from, 3600);
    let before = r.sent_runs(tab).len();
    r.key(NamedKey::ArrowRight, M::SHIFT);
    r.key(NamedKey::ArrowRight, M::SHIFT);
    let three = page(&r).ask().window.unwrap();
    assert_eq!((three.from, three.to), (one.from, one.to + 2 * 3600));
    assert_eq!(r.sent_runs(tab).len(), before, "nothing is asked while they move");
    r.pass(CHOICE_REST);
    let now = r.now();
    r.wake(now);
    r.draw();
    assert_eq!(page(&r).running_part(), Some(PartKind::List));
    assert!(r.sent_runs(tab).last().unwrap().contains("AND i.start_time < CAST('"));
    let run = r.start(tab);
    r.key(NamedKey::Escape, NONE);
    assert_eq!((cancels(&r), page(&r).ask().window), (1, Some(three)), "what runs first");
    run.cancelled(&mut r, &[]);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(page(&r).ask().window, None);
    // The list still has the whole range's answer: nothing is asked.
    assert!(!page(&r).busy());
}

/// The measure, the sort and the menus have keys: Alt+M, Alt+S and Alt+Enter.
#[test]
fn menus_open_from_the_keys() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("s", M::ALT);
    let sorts = labels(&r);
    assert_eq!(sorts, ["Query", "Total", "Runs", "Average", "Longest", "Plans", "Timeouts", "Text"]);
    r.menu_pick("Average");
    assert_eq!(page(&r).list_order(), [77, 1187, 9, 5, 42], "by the average, the largest first");
    assert!(page(&r).list_title(now_secs()).ends_with("sorted by average"), "{}", page(&r).list_title(now_secs()));
    r.key(NamedKey::Enter, M::ALT);
    assert!(labels(&r).iter().any(|l| l == "Its plans"), "{:?}", labels(&r));
    r.key(NamedKey::Escape, NONE);
    r.chord("m", M::ALT);
    assert_eq!(labels(&r), ["Duration", "CPU", "Reads", "Waits"]);
    r.menu_pick("Reads");
    assert_eq!(page(&r).ask().measure, Measure::Reads);
    // On the load and on the query, Alt+Enter is their ⋯.
    r.key(NamedKey::F6, M::SHIFT);
    r.key(NamedKey::Enter, M::ALT);
    assert_eq!(labels(&r), ["Open as query", "Ask again", "Fold the chart"]);
    r.menu_pick("Fold the chart");
    assert!(page(&r).folded);
}

/// The plans go by the arrows, Enter writes the script of the one the link offers, which without
/// a choice is the faster one, and the line about the change leads there.
#[test]
fn the_faster_plan_is_offered_and_the_keys_choose_another() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let (x, y) = mid(page(&r).layout.plan_change);
    r.click(x, y, MouseButton::Left);
    assert_eq!((page(&r).pane(), page(&r).part_focus), (Pane::Plans, PagePart::Query));
    r.draw();
    assert_eq!(page(&r).shown_plan().map(|p| p.0), Some(9), "the steps are of the plan that runs");
    let page_tab = r.tab_id();
    r.key(NamedKey::Enter, NONE);
    assert_ne!(r.tab_id(), page_tab);
    let text = r.tab().editor().text();
    assert!(text.contains("@query_id = 1187, @plan_id = 7"), "{text}");
    r.chord("2", M::CONTROL);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    assert_eq!(page(&r).shown_plan().map(|p| p.0), Some(9));
    r.key(NamedKey::Enter, NONE);
    let text = r.tab().editor().text();
    assert!(text.contains("@plan_id = 9"), "the one chosen, though it is slower: {text}");
}

/// The query's whole text is a tab of its own, which a click on its start opens, and copies.
#[test]
fn the_whole_text_shows_and_copies() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let (x, y) = mid(page(&r).layout.query_text);
    r.click(x, y, MouseButton::Left);
    assert_eq!(page(&r).pane(), Pane::Text);
    r.draw();
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(QUERIES[0].9));
    assert_eq!(r.notice(), Some("Copied the query's text"));
    // Another query's, once it is chosen.
    r.key(NamedKey::F6, M::SHIFT);
    r.key(NamedKey::ArrowDown, NONE);
    r.chord("5", M::ALT);
    r.draw();
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some(QUERIES[1].9));
}

/// Who's buttons are pressed with the keys too.
#[test]
fn who_s_buttons_take_the_keys() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("4", M::ALT);
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(page(&r).who_at, WhoAsk::Last);
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(page(&r).running_part(), Some(PartKind::Who));
    who_now(&mut r);
    assert_eq!(page(&r).who_rows().rows.len(), 1);
}

/// Buttons, heads and texts that are cut have tooltips.
#[test]
fn what_a_place_does_or_cuts_is_in_its_tooltip() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    let long = "SELECT o.id, o.total, o.created, o.customer, o.shipped, o.address, o.city, o.country, o.note, o.discount, o.currency FROM dbo.orders AS o WHERE o.customer = @customer AND o.created > @since AND o.total > @least";
    list(&mut r, &[(1187, "52000.0", "41.2", 310, "167.74", "30000.0", 1, 0, None, long)]);
    history(&mut r);
    plans(&mut r);
    let at = mid(page(&r).layout.refresh);
    assert!(tip(&mut r, at).is_some_and(|t| t.contains("Ctrl+Enter")));
    let row = page(&r).layout.list.rows[0].0;
    assert_eq!(tip(&mut r, (row.right() - 40, row.y + row.h / 2)).as_deref(), Some(long));
    let average = page(&r).layout.list.heads[3];
    assert_eq!(tip(&mut r, mid(average)).as_deref(), Some("What one run took of it on average"));
}

/// A list longer than its room has a bar that drags it.
#[test]
fn a_long_list_has_a_bar() {
    let Some(mut r) = rig(SHOP) else { return };
    open_by_key(&mut r, recording("shop"));
    load(&mut r);
    list(&mut r, &fifty());
    let bar = page(&r).layout.list.rows_bar.expect("a bar beside the rows");
    let x = f64::from(bar.track.x + bar.track.w / 2);
    let y = f64::from(bar.thumb.y + bar.thumb.h / 2);
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x, y: y + 4000.0 });
    r.draw();
    assert_eq!(page(&r).layout.list.rows.last().map(|(_, q)| *q), Some(50), "the last row shows");
    r.send(Input::Release { x, y: y + 4000.0, button: MouseButton::Left });
    assert_eq!(page(&r).chosen(), Some(1), "the bar chooses nothing");
}

/// The history can be zoomed into; Esc shows all of it again before it lets the hours go, and
/// Alt+Left goes back one step.
#[test]
fn a_zoom_goes_before_the_hours() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    drag(&mut r, 0.4, 0.6);
    list(&mut r, &QUERIES);
    let zoom = |r: &mut Rig| {
        let c = page(r).layout.pane_chart;
        let y = f64::from(c.y + c.h / 2);
        let x = |f: f64| f64::from(c.x) + f64::from(c.w) * f;
        r.send(Input::PointerMove { x: x(0.3), y });
        r.send(Input::Press { x: x(0.3), y, button: MouseButton::Left, clicks: 1, mods: NONE });
        r.send(Input::PointerMove { x: x(0.45), y });
        r.send(Input::PointerMove { x: x(0.6), y });
        r.send(Input::Release { x: x(0.6), y, button: MouseButton::Left });
        r.draw();
    };
    zoom(&mut r);
    assert_eq!(page(&r).zoomed(), Some(PartKind::History));
    r.key(NamedKey::ArrowLeft, M::ALT);
    assert_eq!(page(&r).zoomed(), None);
    zoom(&mut r);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(page(&r).zoomed(), None);
    assert!(page(&r).ask().window.is_some());
    r.key(NamedKey::Escape, NONE);
    assert_eq!(page(&r).ask().window, None);
}

/// A menu stays open while an answer comes. Its item writes the script it says, or none.
#[test]
fn a_menu_s_force_does_what_it_said() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    r.chord("2", M::ALT);
    r.key(NamedKey::Enter, M::CONTROL);
    load(&mut r);
    list(&mut r, &QUERIES);
    history(&mut r);
    r.key(NamedKey::Enter, M::ALT);
    assert!(labels(&r).iter().any(|l| l == "Force plan 7…"), "{:?}", labels(&r));
    // Somebody forced plan 9 since the plans were asked for last.
    plans_where(&mut r, PLAN, true);
    let tabs = r.tabs().iter().count();
    r.menu_pick("Force plan 7…");
    assert_eq!(r.tabs().iter().count(), tabs, "nothing was written");
    r.key(NamedKey::Enter, M::ALT);
    r.menu_pick("Stop forcing plan 9…");
    assert_eq!(r.tabs().iter().count(), tabs + 1);
}

/// A load that failed has no chart under its message, and one folded none for the keys: Enter
/// shows it again.
#[test]
fn a_chart_that_does_not_show_takes_nothing() {
    let Some(mut r) = rig(SHOP) else { return };
    opened(&mut r);
    let at = mid(page(&r).layout.chart);
    r.key(NamedKey::F6, M::SHIFT);
    let line = page(&r).layout.load_line;
    r.click(line.x + 40, line.y + line.h / 2, MouseButton::Left);
    assert!(page(&r).folded);
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, M::SHIFT);
    assert_eq!(page(&r).ask().window, None);
    r.key(NamedKey::Enter, NONE);
    assert!(!page(&r).folded);
    r.key(NamedKey::Enter, M::CONTROL);
    let run = next(&mut r, PartKind::Load);
    fail(&mut r, &run, DbError::new(Stage::Query, "Lock request time out period exceeded."));
    assert!(page(&r).layout.chart.is_empty());
    let chosen = page(&r).chosen();
    r.click(at.0, at.1, MouseButton::Left);
    r.key(NamedKey::Space, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!((page(&r).chosen(), page(&r).ask().window), (chosen, None));
}

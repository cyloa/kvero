//! The page's rules of asking, without a window: what it asks when it first shows, for another
//! range, measure or hours and for another query; that a new question drops a part's statement
//! while it waits and supersedes it while it runs; that its statements go one at a time; a
//! failure in one part only; what Esc does; and what its lines say: the store's state, the plan
//! to force, the order of the rows.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::driver::{Column, ColumnKind, DbError, Summary};
use kvero_core::query_store::page::{Measure, Window};
use kvero_core::query_store::{Mode, Server, Span, Status, Unit};
use kvero_core::result::ChunkBuilder;
use kvero_engine::RunEvent;

use super::*;

fn status() -> Status {
    Status {
        database: "shop".to_string(),
        mode: Mode::Recording,
        used_mb: 20,
        max_mb: 1000,
        no_new: false,
        server: Server::new(16, 3),
        may_read: true,
        may_see_others: true,
        oldest_hours: Some(7 * 24),
        newest: None,
        interval_minutes: Some(60),
    }
}

fn page() -> StorePage {
    StorePage::new(PageOf { connection: "ms".into(), database: None, name: "shop".into() }, Some(&status()))
}

const NOW: SystemTime = SystemTime::UNIX_EPOCH;

/// Sends what waits, one statement at a time, numbering the runs from `next`.
fn send(p: &mut StorePage, next: &mut u64, now: Instant) -> Option<(u64, String)> {
    p.send_next(
        || {
            *next += 1;
            *next
        },
        now,
    )
}

/// The statement under way ends with a result of `columns` and `rows` (of integers).
fn answer(p: &mut StorePage, columns: &[&str], rows: &[&[i64]]) {
    let cols: Vec<Column> = columns.iter().map(|n| Column::new(*n, "int", ColumnKind::Integer)).collect();
    p.event(&RunEvent::Columns { set: 0, columns: cols.into() }, kvero_core::driver::Engine::Mssql, NOW);
    let mut b = ChunkBuilder::new(columns.len());
    for row in rows {
        for v in *row {
            b.push_i64(*v);
        }
        b.end_row();
    }
    if let Some(chunk) = b.take() {
        p.event(&RunEvent::Rows { set: 0, chunk: Arc::new(chunk) }, kvero_core::driver::Engine::Mssql, NOW);
    }
    p.event(&RunEvent::Done { summary: Summary::default(), recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
}

/// When it first shows it asks for the load and the list, one after the other; the list's first
/// query is chosen, and its history and plans follow.
#[test]
fn it_asks_when_it_first_shows_and_chooses_the_first_query() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    assert_eq!(send(&mut p, &mut n, now), None, "nothing before it shows");
    assert!(p.first_show(NOW));
    assert!(!p.first_show(NOW), "once");
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List]);
    let (_, load) = send(&mut p, &mut n, now).unwrap();
    assert!(load.contains("render columnchart"), "{load}");
    assert_eq!(send(&mut p, &mut n, now), None, "one at a time");
    assert!(p.asking(PartKind::Load) && p.asking(PartKind::List));
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    let (_, list) = send(&mut p, &mut n, now).unwrap();
    assert!(list.contains("TOP (50)"), "{list}");
    answer(&mut p, &["query_id", "total_ms", "runs"], &[&[1187, 3400, 9], &[845, 1500, 4]]);
    assert_eq!(p.chosen(), Some(1187));
    assert_eq!(p.waiting(), [PartKind::History, PartKind::Plans]);
    assert_eq!(p.answered(), Some(NOW));
}

/// Picking CPU and then Reads at once leaves only Reads' statements: those of CPU that waited
/// are dropped, and the one that ran is to be cancelled once.
#[test]
fn a_new_question_drops_what_waits_and_cancels_what_runs() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    p.set_measure(Measure::Cpu, NOW);
    assert!(p.take_cancel(), "the load under way was for duration");
    assert!(!p.take_cancel(), "cancelled once");
    p.set_measure(Measure::Reads, NOW);
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List], "one statement a part");
    // The cancelled run ends: its part keeps what it showed, and Reads' load goes next.
    p.event(&RunEvent::Done { summary: Summary { cancelled: true, ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    assert!(p.part(PartKind::Load).answer.is_none() && p.part(PartKind::Load).error.is_none());
    let (_, sql) = send(&mut p, &mut n, now).unwrap();
    assert!(sql.contains("avg_logical_io_reads"), "{sql}");
    // Waits on a server that cannot measure them is refused.
    let mut old =
        StorePage::new(PageOf { connection: "ms".into(), database: None, name: "shop".into() }, Some(&Status { server: Server::new(13, 0), ..status() }));
    old.set_measure(Measure::Waits, NOW);
    assert_eq!(old.ask().measure, Measure::Duration);
}

/// Other hours ask for the list only (and Waits where it shows); another range or measure asks
/// for the chart, the list and History. Esc cancels first and keeps the hours, then drops them.
#[test]
fn hours_range_and_escape() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_ms"], &[&[7, 1]]);
    while send(&mut p, &mut n, now).is_some() {
        answer(&mut p, &["x"], &[]);
    }
    p.set_window(Some(Window::new(1_797_602_400, 1_797_606_000)));
    assert_eq!(p.waiting(), [PartKind::List]);
    let (_, sql) = send(&mut p, &mut n, now).unwrap();
    assert!(sql.contains("2026-12-18T14:00:00+00:00") && sql.contains("2026-12-18T15:00:00+00:00"), "{sql}");
    answer(&mut p, &["query_id", "total_ms"], &[&[7, 1]]);
    p.show_pane(Pane::Waits);
    assert_eq!(p.waiting(), [PartKind::Waits], "Waits asks as it first shows");
    p.set_span(Span { n: 7, unit: Unit::Day }, SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_610_000));
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List, PartKind::History, PartKind::Waits], "asked again, at the end");
    assert_eq!(p.escape(), Escaped::Cancelled);
    assert!(p.waiting().is_empty());
    assert!(p.ask().window.is_some(), "what runs is what Esc is pressed for");
    assert_eq!(p.escape(), Escaped::Window);
    assert_eq!(p.ask().window, None);
    assert_eq!(p.waiting(), [PartKind::List, PartKind::Waits], "of the whole range again");
    p.cancel_all();
    assert_eq!(p.escape(), Escaped::Nothing);
}

/// Arrowing down the list asks once, at the end, once the choice has rested.
#[test]
fn a_choice_asks_once_it_rests() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_ms"], &[&[1, 3], &[2, 2], &[3, 1]]);
    while send(&mut p, &mut n, now).is_some() {
        answer(&mut p, &["x"], &[]);
    }
    p.choose(2, now);
    p.choose(3, now + Duration::from_millis(100));
    assert!(p.waiting().is_empty());
    assert!(p.asking(PartKind::History), "what showed is asked again");
    assert!(!p.tick(now + Duration::from_millis(350)), "not rested yet");
    assert!(p.tick(now + Duration::from_millis(400)));
    assert_eq!(p.waiting(), [PartKind::History, PartKind::Plans]);
    let (_, sql) = send(&mut p, &mut n, now).unwrap();
    assert!(sql.contains("parent_query_id = 3"), "{sql}");
}

/// A part whose statement failed shows the server's message; the others are not touched.
#[test]
fn a_failure_stays_in_its_part() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    let e = DbError::new(kvero_core::driver::Stage::Query, "Invalid object name 'sys.query_store_plan'.");
    p.event(&RunEvent::Done { summary: Summary { error: Some(e), ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    assert!(p.part(PartKind::Load).error.as_deref().is_some_and(|e| e.contains("Invalid object name")));
    assert!(p.part(PartKind::List).error.is_none());
    assert!(send(&mut p, &mut n, now).is_some(), "the list goes on");
}

/// A restored page asks nothing until it shows, and drops hours older than its range.
#[test]
fn restored_pages_wait_and_drop_old_hours() {
    let of = PageOf { connection: "ms".into(), database: None, name: "shop".into() };
    let ask = PageAsk { span: Span { n: 24, unit: Unit::Hour }, measure: Measure::Cpu, window: Some(Window::new(1_000, 2_000)) };
    let p = StorePage::restored(of.clone(), ask, Some(5), Pane::Plans, SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_610_000));
    assert_eq!(p.ask().window, None);
    assert_eq!((p.chosen(), p.pane(), p.ask().measure), (Some(5), Pane::Plans, Measure::Cpu));
    let mut p = StorePage::restored(
        of,
        PageAsk { window: Some(Window::new(1_797_602_400, 1_797_606_000)), ..ask },
        Some(5),
        Pane::Plans,
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_797_610_000),
    );
    assert!(p.ask().window.is_some(), "within the range");
    assert!(!p.first_show(NOW), "the state is not known yet");
    assert!(p.wants_state());
    p.set_status(&status());
    assert!(p.first_show(NOW));
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List, PartKind::History, PartKind::Plans]);
}

/// After the profile changed, the session may reach another server: what the page showed and
/// knew of the store goes, nothing of the old statements is heard, and it asks again from the
/// store's state once it shows, keeping the query chosen.
#[test]
fn a_new_session_forgets_the_old_server() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_ms", "runs"], &[&[1187, 3400, 9]]);
    send(&mut p, &mut n, now);
    p.session_replaced();
    assert!(p.part(PartKind::Load).answer.is_none() && p.part(PartKind::List).answer.is_none());
    assert!(p.status().is_none() && p.server().is_none(), "the state was the old server's");
    assert!(p.waiting().is_empty() && !p.busy());
    assert_eq!(send(&mut p, &mut n, now), None, "nothing until it shows");
    assert!(!p.first_show(NOW), "it waits for the state");
    assert!(p.wants_state());
    p.set_status(&status());
    assert!(p.first_show(NOW));
    assert_eq!(p.chosen(), Some(1187));
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List, PartKind::History, PartKind::Plans]);
}

/// Before SQL Server 2017 the store keeps no waits: Waits does not show, is not asked, and a
/// session that kept it on Waits shows History.
#[test]
fn waits_need_sql_server_2017() {
    let old = Status { server: Server::new(13, 0), ..status() };
    let mut p = StorePage::new(PageOf { connection: "ms".into(), database: None, name: "shop".into() }, Some(&old));
    assert!(p.pane_refused(Pane::Waits).is_some());
    assert!(p.pane_refused(Pane::Plans).is_none());
    p.show_pane(Pane::Waits);
    assert_eq!(p.pane(), Pane::History);
    assert!(p.job(PartKind::Waits).is_none());
    let of = PageOf { connection: "ms".into(), database: None, name: "shop".into() };
    let ask = PageAsk { span: Span { n: 24, unit: Unit::Hour }, measure: Measure::Duration, window: None };
    let mut p = StorePage::restored(of, ask, Some(5), Pane::Waits, NOW);
    p.set_status(&old);
    assert_eq!(p.pane(), Pane::History);
    p.set_status(&status());
    p.show_pane(Pane::Waits);
    assert_eq!(p.pane(), Pane::Waits, "from 2017 on");
}

/// Another query's parts start afresh: what failed for the one before does not stay. A part
/// with nothing, not asked (Esc dropped it), says so.
#[test]
fn a_new_choice_drops_the_old_errors() {
    let mut p = page();
    let now = Instant::now();
    let mut n = 0;
    p.first_show(NOW);
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_ms", "runs"], &[&[1187, 3400, 9], &[845, 1500, 4]]);
    send(&mut p, &mut n, now);
    let e = DbError::new(kvero_core::driver::Stage::Query, "Timeout expired.");
    p.event(&RunEvent::Done { summary: Summary { error: Some(e), ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    assert!(p.part(PartKind::History).error.is_some());
    p.choose(845, now);
    assert!(p.part(PartKind::History).error.is_none());
    assert!(!p.not_asked(PartKind::History), "it is about to be asked");
    assert_eq!(p.escape(), Escaped::Cancelled);
    assert!(p.not_asked(PartKind::History) && p.not_asked(PartKind::Plans));
    assert!(!p.not_asked(PartKind::List), "the list has its answer");
}

/// A pick on a chart of one column covers the whole column, as that chart cannot say how long it
/// is. Every other pick is what the chart says, in either direction.
#[test]
fn a_pick_covers_at_least_a_column() {
    let day = Span { n: 24, unit: Unit::Hour };
    let week = Span { n: 7, unit: Unit::Day };
    assert_eq!(picked(36_000, 36_000, day, true), Window::new(36_000, 39_600));
    assert_eq!(picked(36_000, 36_000, week, true), Window::new(36_000, 36_000 + 6 * 3_600));
    assert_eq!(picked(50_000, 36_000, day, true), Window::new(36_000, 50_000));
    // With more than one the chart knows: a store with intervals of 15 minutes has them picked.
    assert_eq!(picked(36_000, 36_900, day, false), Window::new(36_000, 36_900));
}

/// [`answer`], with each cell as its text and each column of its kind.
fn answer_texts(p: &mut StorePage, columns: &[(&str, ColumnKind)], rows: &[&[&str]]) {
    let cols: Vec<Column> = columns.iter().map(|(n, k)| Column::new(*n, "", *k)).collect();
    p.event(&RunEvent::Columns { set: 0, columns: cols.into() }, kvero_core::driver::Engine::Mssql, NOW);
    let mut b = ChunkBuilder::new(columns.len());
    for row in rows {
        for v in *row {
            if *v == "NULL" { b.push_null() } else { b.push_text(v) }
        }
        b.end_row();
    }
    if let Some(chunk) = b.take() {
        p.event(&RunEvent::Rows { set: 0, chunk: Arc::new(chunk) }, kvero_core::driver::Engine::Mssql, NOW);
    }
    p.event(&RunEvent::Done { summary: Summary::default(), recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
}

/// A page by `measure` that shows its load and the list, whose queries are `queries`; the first
/// is chosen, and its history runs.
fn listed(measure: Measure, queries: &[i64], n: &mut u64) -> StorePage {
    let mut p = page();
    let now = Instant::now();
    p.set_measure(measure, NOW);
    p.first_show(NOW);
    send(&mut p, n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    send(&mut p, n, now);
    let rows: Vec<Vec<String>> = queries.iter().map(|q| vec![q.to_string(), "10".into(), format!("SELECT {q}")]).collect();
    let rows: Vec<Vec<&str>> = rows.iter().map(|r| r.iter().map(String::as_str).collect()).collect();
    let rows: Vec<&[&str]> = rows.iter().map(Vec::as_slice).collect();
    answer_texts(&mut p, &[("query_id", ColumnKind::Integer), (measure.list_column(), ColumnKind::Decimal), ("query_sql_text", ColumnKind::Text)], &rows);
    send(&mut p, n, now);
    p
}

/// 2026-12-18 14:00:00 in UTC.
const FRIDAY_14: i64 = 1_797_602_400;

/// What the page by `measure` says of a plan's change where its history is `rows`: an interval's
/// hour on 2026-12-18, the plan and its average.
fn change(measure: Measure, rows: &[(u32, &str, &str)]) -> Option<String> {
    let mut p = listed(measure, &[1187], &mut 0);
    let rows: Vec<(String, &str, &str)> = rows.iter().map(|(h, plan, avg)| (format!("2026-12-18 {h:02}:00:00.0000000 +00:00"), *plan, *avg)).collect();
    let rows: Vec<[&str; 3]> = rows.iter().map(|(at, plan, avg)| [at.as_str(), *plan, *avg]).collect();
    let rows: Vec<&[&str]> = rows.iter().map(|r| &r[..]).collect();
    answer_texts(&mut p, &[("start_time", ColumnKind::TimestampTz), ("plan_name", ColumnKind::Text), (measure.history_column(), ColumnKind::Decimal)], &rows);
    p.plan_change(FRIDAY_14).map(|c| c.said)
}

/// The line under History speaks of what is measured.
#[test]
fn a_plan_s_change_is_told_in_its_measure() {
    let slower = [(8, "plan 7", "10"), (9, "plan 9", "590")];
    let said = |m, rows: &[(u32, &str, &str)]| change(m, rows).unwrap();
    assert_eq!(said(Measure::Duration, &slower), "Plan 9 since 09:00 UTC: a run takes 59 times as long as with plan 7");
    assert_eq!(said(Measure::Cpu, &slower), "Plan 9 since 09:00 UTC: a run uses 59 times as much CPU as with plan 7");
    assert_eq!(said(Measure::Reads, &slower), "Plan 9 since 09:00 UTC: a run reads 59 times as many pages as with plan 7");
    assert_eq!(said(Measure::Waits, &slower), "Plan 9 since 09:00 UTC: a run waits 59 times as long as with plan 7");
    let fewer = [(8, "plan 7", "100"), (9, "plan 9", "40")];
    assert_eq!(said(Measure::Reads, &fewer), "Plan 9 since 09:00 UTC: a run reads 40 % of the pages it read with plan 7");
    let alike = [(8, "plan 7", "100"), (9, "plan 9", "101")];
    assert_eq!(said(Measure::Cpu, &alike), "Plan 9 since 09:00 UTC: a run uses about as much CPU as with plan 7");
}

/// A plan is compared with the one whose place it took: not with one that ran on beside it, and
/// not with another replica's.
#[test]
fn a_plan_s_change_is_of_plans_that_took_turns() {
    let d = Measure::Duration;
    assert_eq!(change(d, &[(8, "plan 7", "10"), (9, "plan 7", "10"), (9, "plan 9", "50"), (10, "plan 7", "10")]), None, "plan 7 ran on");
    assert_eq!(change(d, &[(8, "plan 7", "10"), (8, "plan 9", "50"), (9, "plan 9", "50")]), None, "they began together");
    // Both in the interval the change fell in.
    let line = change(d, &[(8, "plan 7", "10"), (9, "plan 7", "10"), (9, "plan 9", "50"), (10, "plan 9", "50")]).unwrap();
    assert_eq!(line, "Plan 9 since 09:00 UTC: a run takes 5 times as long as with plan 7");
    // The last before it, not the one before that.
    let line = change(d, &[(6, "plan 5", "1"), (7, "plan 7", "10"), (9, "plan 9", "50")]).unwrap();
    assert!(line.ends_with("as with plan 7"), "{line}");
    // The primary's one plan is no change by a secondary's.
    assert_eq!(change(d, &[(8, "plan 7", "10"), (9, "plan 7, secondary", "50")]), None);
    let line = change(d, &[(8, "plan 7", "10"), (8, "plan 7, secondary", "10"), (9, "plan 9, secondary", "50")]).unwrap();
    assert_eq!(line, "Plan 9 (secondary) since 09:00 UTC: a run takes 5 times as long as with plan 7");
    assert_eq!(change(d, &[(8, "plan 7", "10")]), None);
}

/// A time that is not today's has its day: a week's range shows a week of them.
#[test]
fn times_of_another_day_have_it() {
    let hour = 3_600;
    let label = |from: i64, to: i64| window_label(Window::new(from, to), FRIDAY_14);
    assert_eq!(label(FRIDAY_14 - 4 * hour, FRIDAY_14 - 3 * hour), "10:00–11:00 UTC");
    assert_eq!(label(FRIDAY_14 - hour, FRIDAY_14), "since 13:00 UTC");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14 - 27 * hour), "Dec 17 10:00–11:00 UTC");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14), "since Dec 17 10:00 UTC");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14 - 3 * hour), "Dec 17 10:00–Dec 18 11:00 UTC");
    let mut p = listed(Measure::Duration, &[1187], &mut 0);
    let rows: [&[&str]; 2] = [&["2026-12-17 08:00:00.0000000 +00:00", "plan 7", "10"], &["2026-12-17 13:00:00.0000000 +00:00", "plan 9", "10"]];
    answer_texts(&mut p, &[("start_time", ColumnKind::TimestampTz), ("plan_name", ColumnKind::Text), ("avg_ms", ColumnKind::Decimal)], &rows);
    let change = p.plan_change(FRIDAY_14).unwrap();
    assert_eq!(change.said, "Plan 9 since Dec 17 13:00 UTC: a run takes about as long as with plan 7");
    assert!(!change.worse);
}

/// Titles speak of the numbers under them: after Esc dropped the question of another measure or
/// other hours, of the ones still shown, and say how to ask.
#[test]
fn titles_are_of_the_answers_that_show() {
    let mut n = 0;
    let now = Instant::now();
    let mut p = listed(Measure::Duration, &[1187], &mut n);
    while p.running_part().is_some() {
        answer(&mut p, &["x"], &[]);
        send(&mut p, &mut n, now);
    }
    p.set_measure(Measure::Cpu, NOW);
    assert_eq!(p.load_title(), "Duration per hour, top 8 queries", "until CPU's come");
    assert_eq!(p.escape(), Escaped::Cancelled);
    assert_eq!(p.load_title(), "Duration per hour, top 8 queries · Ctrl+Enter asks again");
    assert_eq!(p.list_title(FRIDAY_14), "1 query by duration in the last 24 hours · Ctrl+Enter asks again");
    assert!(!p.ask_again(NOW));
    assert_eq!(p.load_title(), "Duration per hour, top 8 queries");
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    assert_eq!(p.load_title(), "CPU per hour, top 8 queries");
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "cpu_ms"], &[&[1187, 1], &[845, 1]]);
    assert_eq!(p.list_title(FRIDAY_14), "2 queries by CPU in the last 24 hours");
}

/// "Not in these hours" is said only where the list would have the query if it had run in them.
#[test]
fn a_query_the_list_has_not_did_not_always_not_run() {
    let hours = Some(Window::new(FRIDAY_14 - 3_600, FRIDAY_14));
    let now = Instant::now();
    // The list of `measure` in the hours picked has `queries`; asked about the first of `before`.
    let said = |measure: Measure, before: &[i64], queries: &[i64]| {
        let mut n = 0;
        let mut p = listed(measure, before, &mut n);
        p.remember_chosen();
        while p.running_part().is_some() {
            answer(&mut p, &["x"], &[]);
            send(&mut p, &mut n, now);
        }
        p.set_window(hours);
        send(&mut p, &mut n, now);
        let rows: Vec<[i64; 2]> = queries.iter().map(|q| [*q, 1]).collect();
        let rows: Vec<&[i64]> = rows.iter().map(|r| &r[..]).collect();
        answer(&mut p, &["query_id", measure.list_column()], &rows);
        p.not_listed()
    };
    let full: Vec<i64> = (1..=50).collect();
    assert_eq!(said(Measure::Duration, &[1187], &[1187, 42]), None);
    assert_eq!(said(Measure::Duration, &[1187], &[42]), Some("not in these hours"));
    assert_eq!(said(Measure::Duration, &[1187], &full), Some("not in the list"), "fifty others had more");
    assert_eq!(said(Measure::Waits, &[1187], &[42]), Some("not in the list"), "it may have run and not waited");
    // One no list ever had, chosen on the chart: the list leaves it out, however often it ran.
    let mut p = listed(Measure::Duration, &[1187], &mut 0);
    p.choose(7, now);
    assert_eq!(p.not_listed(), Some("not in the list"));
}

/// Hours picked go with a refresh once they have fallen out of the range, not before.
#[test]
fn hours_that_fell_out_of_the_range_go_when_asked_again() {
    let at = |secs: i64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs as u64);
    let mut p = listed(Measure::Duration, &[1187], &mut 0);
    let picked = Window::new(FRIDAY_14 - 20 * 3_600, FRIDAY_14 - 19 * 3_600);
    p.set_window(Some(picked));
    assert!(!p.ask_again(at(FRIDAY_14)));
    assert_eq!(p.ask().window, Some(picked));
    assert!(!p.ask_again(at(FRIDAY_14 + 4 * 3_600 + 1_800)), "half of the hour is still in the range");
    assert!(p.ask_again(at(FRIDAY_14 + 5 * 3_600)), "24 hours after its end");
    assert_eq!(p.ask().window, None);
}

/// An empty answer of Who's says what is known: that nobody runs it, not that nobody ever did.
#[test]
fn an_empty_answer_of_who_s_says_what_it_means() {
    use super::query::nobody;
    let sql = |w: OneQuery| w.text("shop", 1187, Server::new(16, 3));
    let said = |w: OneQuery| nobody(Some(w), &sql(w));
    assert_eq!(said(OneQuery::WhoNow), "Nobody, as far as the server can tell");
    assert!(said(OneQuery::LastSessions).starts_with("Cannot tell who ran it"));
    assert!(said(OneQuery::Caught).starts_with("Nothing was caught: the event session"));
}

/// Who's answer has first who it was and what holds it up, and sorts its numbers as numbers, one
/// that is missing last.
#[test]
fn who_s_columns_and_numbers() {
    let mut n = 0;
    let now = Instant::now();
    let mut p = listed(Measure::Duration, &[1187], &mut n);
    while p.running_part().is_some() {
        answer(&mut p, &["x"], &[]);
        send(&mut p, &mut n, now);
    }
    p.show_pane(Pane::Who);
    p.ask_who(OneQuery::WhoNow);
    send(&mut p, &mut n, now);
    let columns = [
        ("login_name", ColumnKind::Text),
        ("address", ColumnKind::Text),
        ("session_id", ColumnKind::Integer),
        ("request_ms", ColumnKind::Integer),
        ("blocking_session", ColumnKind::Integer),
        ("batch", ColumnKind::Text),
    ];
    let rows: [&[&str]; 3] =
        [&["ann", "10.0.0.1", "51", "900", "NULL", "a"], &["bob", "10.0.0.2", "52", "12000", "51", "b"], &["cem", "10.0.0.3", "53", "80", "9", "c"]];
    answer_texts(&mut p, &columns, &rows);
    let who = p.who_rows();
    let titles: Vec<&str> = who.cols.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["Login", "Running for", "Blocked by session", "Address", "Session", "Batch"]);
    assert_eq!(who.rows[0].cells[2].text, "");
    assert_eq!(who.rows[1].cells[1].text, "12.0 s");
    // The server sorts by how long they run, the longest first: a click turns that around.
    p.sort(PageTable::Who, 1);
    assert_eq!(who.keys(&p.who), [2, 0, 1], "80, 900, 12000");
    p.sort(PageTable::Who, 2);
    assert_eq!(who.keys(&p.who), [1, 2, 0], "51, 9, none");
}

/// A sort follows its column where the narrow list leaves columns out, and the wheel keeps what
/// it moved short of a row.
#[test]
fn sorts_follow_their_column_and_the_wheel_adds_up() {
    use super::table::{Cell, Col, Row};
    let row = |k: i64, v: f64| Row { key: k, cells: vec![Cell::num(k.to_string(), k as f64), Cell::num("", -v), Cell::num("", v)] };
    let wide = Rows { cols: vec![Col::right("query"), Col::right("runs"), Col::right("avg")], rows: vec![row(1, 1.0), row(2, 2.0)], order: None };
    let narrow = Rows {
        cols: vec![Col::right("query"), Col::right("avg")],
        rows: vec![
            Row { key: 1, cells: vec![wide.rows[0].cells[0].clone(), wide.rows[0].cells[2].clone()] },
            Row { key: 2, cells: vec![wide.rows[1].cells[0].clone(), wide.rows[1].cells[2].clone()] },
        ],
        order: None,
    };
    let mut s = TableState::default();
    s.sort_by(&wide, 2);
    assert_eq!(wide.keys(&s), [2, 1], "by avg, the larger first");
    assert_eq!(narrow.keys(&s), [2, 1], "still by avg, not by the column now at 2");
    s.sort_by(&narrow, 1);
    assert_eq!(narrow.keys(&s), [1, 2], "avg again: the other way");
    let mut s = TableState::default();
    for _ in 0..3 {
        s.wheel(0.4);
    }
    assert_eq!(s.scroll, 1);
    s.wheel(-5.0);
    assert_eq!(s.scroll, 0);
}

/// The rows' own order is marked from the start, a click on that head turns it around, and the
/// title says what the list is sorted by only where that is not what the queries were chosen by.
#[test]
fn the_server_s_order_is_the_first_sort() {
    let mut p = listed(Measure::Duration, &[1187, 845, 12], &mut 0);
    let rows = p.list_rows(false);
    let at = |title: &str| rows.cols.iter().position(|c| c.title == title).unwrap();
    assert_eq!(p.list.sorted(&rows), Some((at("Total"), true)));
    assert!(!p.list.resorted(&rows));
    assert_eq!(p.list_title(FRIDAY_14), "3 queries by duration in the last 24 hours");
    p.sort(PageTable::List, at("Query"));
    assert_eq!(rows.keys(&p.list), [1187, 845, 12], "the larger number first");
    assert_eq!(p.list_title(FRIDAY_14), "3 queries by duration in the last 24 hours, sorted by query");
    // A text is read from A on.
    p.sort(PageTable::List, at("Text"));
    assert_eq!(p.list.sorted(&rows), Some((at("Text"), false)));
    // Back to the measure, and the other way.
    p.sort(PageTable::List, at("Total"));
    assert!(!p.list.resorted(&rows));
    p.sort(PageTable::List, at("Total"));
    assert_eq!(p.list.sorted(&rows), Some((at("Total"), false)));
    assert!(p.list_title(FRIDAY_14).ends_with(", sorted by total"));
}

/// Fifty are the most the list has: only then are they the top of more.
#[test]
fn a_full_list_is_a_top_50() {
    let all: Vec<i64> = (1..=50).collect();
    assert_eq!(listed(Measure::Reads, &all, &mut 0).list_title(FRIDAY_14), "Top 50 queries by reads in the last 24 hours");
    let mut p = listed(Measure::Duration, &[1187, 845], &mut 0);
    p.set_window(Some(Window::new(FRIDAY_14 - 7_200, FRIDAY_14)));
    let mut n = 9;
    p.event(&RunEvent::Done { summary: Summary { cancelled: true, ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    while send(&mut p, &mut n, Instant::now()).is_some() && p.running_part() != Some(PartKind::List) {
        answer(&mut p, &["x"], &[]);
    }
    answer(&mut p, &["query_id", "total_ms"], &[&[1187, 1], &[845, 1]]);
    assert_eq!(p.list_title(FRIDAY_14), "2 queries by duration since 12:00 UTC");
}

/// The columns Plans reads, by duration.
const PLANS: [(&str, ColumnKind); 9] = [
    ("plan_id", ColumnKind::Integer),
    ("replica", ColumnKind::Text),
    ("runs", ColumnKind::Integer),
    ("avg_ms", ColumnKind::Decimal),
    ("max_ms", ColumnKind::Decimal),
    ("avg_ever", ColumnKind::Decimal),
    ("forced", ColumnKind::Bool),
    ("last_run", ColumnKind::TimestampTz),
    ("query_plan", ColumnKind::Text),
];

/// A page whose chosen query has these plans: the plan, its replica, its average in the hours and
/// over all, whether it is forced, and the hour of 2026-12-18 it last ran in.
fn planned(plans: &[(&str, &str, &str, &str, &str, u32)]) -> StorePage {
    let mut n = 0;
    let mut p = listed(Measure::Duration, &[1187], &mut n);
    answer(&mut p, &["x"], &[]);
    send(&mut p, &mut n, Instant::now());
    assert_eq!(p.running_part(), Some(PartKind::Plans));
    let last: Vec<String> = plans.iter().map(|r| format!("2026-12-18 {:02}:10:00.0000000 +00:00", r.5)).collect();
    let rows: Vec<[&str; 9]> = plans
        .iter()
        .zip(&last)
        .map(|(&(plan, replica, avg, ever, forced, _), last)| [plan, replica, if avg == "NULL" { "NULL" } else { "10" }, avg, avg, ever, forced, last, "<x/>"])
        .collect();
    let rows: Vec<&[&str]> = rows.iter().map(|r| &r[..]).collect();
    answer_texts(&mut p, &PLANS, &rows);
    p
}

/// After a change to a slower plan, the link offers the faster one, not the slower that runs now;
/// a plan the user chose is offered as they chose it, and said to be the slower one.
#[test]
fn the_plan_offered_to_force_is_the_faster_one() {
    let offered = |p: &StorePage| {
        let o = p.force_offer().unwrap();
        (o.plan, o.forced, p.offer_compared(&o).map(|c| c.0))
    };
    let two = [("9", "primary", "590", "590", "0", 13), ("7", "primary", "10", "10", "0", 9)];
    let mut p = planned(&two);
    assert_eq!(p.shown_plan().map(|s| s.0), Some(9), "the steps are of the one that runs");
    assert_eq!(offered(&p), (7, false, Some("plan 9 takes 59 times as long".into())));
    p.choose_plan(0);
    assert_eq!(offered(&p), (9, false, Some("it takes 59 times as long as plan 7".into())));
    let o = p.force_offer().unwrap();
    assert!(p.offer_compared(&o).unwrap().1, "it warns");
    p.choose_plan(1);
    assert_eq!(offered(&p), (7, false, Some("plan 9 takes 59 times as long".into())));
    // A little faster is no reason for another than the one that runs.
    let p = planned(&[("9", "primary", "11", "11", "0", 13), ("7", "primary", "10", "10", "0", 9)]);
    assert_eq!(offered(&p), (9, false, Some("about the same as plan 7".into())));
    // One that did not run in the hours is compared over all that is recorded.
    let p = planned(&[("9", "primary", "590", "590", "0", 13), ("7", "primary", "NULL", "10", "0", 9)]);
    assert_eq!(offered(&p), (7, false, Some("plan 9 takes 59 times as long, over all that is recorded".into())));
    // Alone there is nothing to compare it with.
    assert_eq!(offered(&planned(&two[..1])), (9, false, None));
}

/// A plan that is forced is the one the link is about, and another replica's plans are not
/// compared with this one's.
#[test]
fn a_forced_plan_comes_first_and_replicas_stay_apart() {
    let p = planned(&[("9", "primary", "590", "590", "0", 13), ("7", "primary", "10", "10", "1", 9)]);
    let o = p.force_offer().unwrap();
    assert_eq!((o.plan, o.forced), (7, true));
    let p = planned(&[("9", "primary", "590", "590", "0", 13), ("7", "secondary", "10", "10", "0", 9)]);
    let o = p.force_offer().unwrap();
    assert_eq!((o.plan, o.against), (9, None));
}

/// What the link offers, and what it says of the other plan.
fn offered(p: &StorePage) -> (String, Option<(String, bool)>) {
    let o = p.force_offer().unwrap();
    (o.label(), p.offer_compared(&o))
}

/// The numbers of the hours go before those of all that is recorded, and an old plan that is no
/// better than what runs now is not offered for what the other took long ago.
#[test]
fn old_numbers_do_not_offer_a_slower_plan() {
    let p = planned(&[("9", "primary", "10", "1000", "0", 13), ("8", "primary", "NULL", "100", "0", 9)]);
    assert_eq!(offered(&p), ("Force plan 9…".into(), None));
    let p = planned(&[("9", "primary", "100", "1000", "0", 13), ("7", "primary", "50", "60", "0", 12), ("8", "primary", "NULL", "400", "0", 9)]);
    assert_eq!(offered(&p), ("Force plan 7…".into(), Some(("plan 9 takes 2 times as long".into(), false))));
    // Where no plan of the hours is better, one from before them is.
    let p = planned(&[("9", "primary", "100", "90", "0", 13), ("7", "primary", "95", "95", "0", 12), ("8", "primary", "NULL", "10", "0", 9)]);
    assert_eq!(offered(&p), ("Force plan 8…".into(), Some(("plan 9 takes 9 times as long, over all that is recorded".into(), false))));
}

/// An average the statement rounds to nothing is the best there is, not one that is not known.
#[test]
fn a_plan_that_takes_next_to_nothing_is_the_best() {
    let mut p = planned(&[("9", "primary", "590", "590", "0", 13), ("8", "primary", "300", "300", "0", 12), ("7", "primary", "0", "0", "0", 9)]);
    assert_eq!(offered(&p), ("Force plan 7…".into(), Some(("plan 9 takes far longer".into(), false))));
    p.choose_plan(0);
    assert_eq!(offered(&p), ("Force plan 9…".into(), Some(("it takes far longer than plan 7".into(), true))));
    // Both next to nothing are alike.
    let p = planned(&[("9", "primary", "0.1", "0.1", "0", 13), ("7", "primary", "0", "0", "0", 9)]);
    assert_eq!(offered(&p), ("Force plan 9…".into(), Some(("about the same as plan 7".into(), false))));
}

/// A page by CPU whose chosen query has these plans: the plan, the query it is of, its CPU and its
/// duration a run, and the hour it last ran in.
fn planned_by_cpu(plans: &[(&str, &str, &str, &str, u32)]) -> StorePage {
    let mut n = 0;
    let mut p = listed(Measure::Cpu, &[1187], &mut n);
    answer(&mut p, &["x"], &[]);
    send(&mut p, &mut n, Instant::now());
    let number = ColumnKind::Decimal;
    let columns = [
        ("query_id", ColumnKind::Integer),
        ("plan_id", ColumnKind::Integer),
        ("runs", ColumnKind::Integer),
        ("avg_cpu_ms", number),
        ("avg_ever", number),
        ("avg_ms", number),
        ("avg_ms_ever", number),
        ("last_run", ColumnKind::TimestampTz),
    ];
    let last: Vec<String> = plans.iter().map(|r| format!("2026-12-18 {:02}:10:00.0000000 +00:00", r.4)).collect();
    let rows: Vec<[&str; 8]> = plans.iter().zip(&last).map(|(&(plan, query, cpu, took, _), last)| [query, plan, "10", cpu, cpu, took, took, last]).collect();
    let rows: Vec<&[&str]> = rows.iter().map(|r| &r[..]).collect();
    answer_texts(&mut p, &columns, &rows);
    p
}

/// A plan that saves CPU and takes longer is not offered by itself; the user who chooses it
/// reads what it costs.
#[test]
fn a_plan_that_saves_cpu_and_takes_longer_says_so() {
    let two = [("9", "1187", "8000", "1000", 13), ("7", "1187", "5000", "6000", 9)];
    let mut p = planned_by_cpu(&two);
    let titles: Vec<_> = p.plans_table().cols.iter().map(|c| c.title.clone()).collect();
    assert_eq!(titles, ["Plan", "Runs", "Average", "Duration", "Last run (UTC)"]);
    assert_eq!(offered(&p), ("Force plan 9…".into(), Some(("it uses 1.6 times as much CPU as plan 7, but plan 7 takes 6 times as long".into(), true))));
    p.choose_plan(1);
    assert_eq!(offered(&p), ("Force plan 7…".into(), Some(("plan 9 uses 1.6 times as much CPU, but plan 7 takes 6 times as long".into(), true))));
    // One that saves both is offered, though another saves more CPU.
    let p = planned_by_cpu(&[two[0], two[1], ("8", "1187", "5100", "900", 8)]);
    assert_eq!(offered(&p), ("Force plan 8…".into(), Some(("plan 9 uses 1.6 times as much CPU".into(), false))));
}

/// The plans of a query's variants serve other values each: they are not compared, and a script
/// names the variant, by which the server knows the plan.
#[test]
fn a_variant_s_plan_is_forced_for_the_variant() {
    use kvero_core::query_store::Script;
    let mut p = planned_by_cpu(&[("9", "2002", "9930", "9930", 13), ("7", "2001", "2.1", "2.1", 9)]);
    assert_eq!(offered(&p), ("Force plan 9…".into(), None));
    assert_eq!(p.plans_table().cols[1].title, "Query");
    p.choose_plan(1);
    let o = p.force_offer().unwrap();
    assert_eq!(p.force_script(&o), Script::Force { query: 2001, plan: 7, replica: None });
}

/// Where replicas are told apart, the link says whose plan it is.
#[test]
fn a_replica_s_plan_is_offered_by_its_name() {
    let p = planned(&[("9", "secondary", "9930", "9930", "0", 13), ("7", "secondary", "10", "10", "0", 9), ("7", "primary", "900", "900", "0", 12)]);
    assert_eq!(offered(&p).0, "Force plan 7 (secondary)…");
}

/// A question taken back before its answer came leaves the tab with the answer it had, which is
/// the right one again: nothing else is asked, and nothing comes to replace it.
#[test]
fn a_question_taken_back_is_not_answered() {
    let plans_wait = |p: &StorePage| p.waiting().contains(&PartKind::Plans);
    let two = [("9", "primary", "590", "590", "0", 13), ("7", "primary", "10", "10", "0", 9)];
    let mut p = planned(&two);
    p.show_pane(Pane::Plans);
    assert!(!p.busy());
    p.set_measure(Measure::Cpu, NOW);
    assert!(plans_wait(&p));
    p.set_measure(Measure::Duration, NOW);
    assert!(!plans_wait(&p) && !p.outdated(PartKind::Plans), "{:?}", p.waiting());
    // Hours, whose statement runs already.
    let (mut p, mut n, now) = (planned(&two), 100, Instant::now());
    p.show_pane(Pane::Plans);
    p.set_window(Some(Window::new(FRIDAY_14 - 3_600, FRIDAY_14)));
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_ms"], &[&[1187, 1]]);
    send(&mut p, &mut n, now);
    assert_eq!(p.running_part(), Some(PartKind::Plans));
    p.set_window(None);
    assert!(p.take_cancel() && !p.asking(PartKind::Plans) && !p.outdated(PartKind::Plans));
    // One still waiting for the measure before is no reason not to ask when the tab shows.
    let mut p = listed(Measure::Duration, &[1187], &mut n);
    assert!(plans_wait(&p) && p.pane() == Pane::History);
    p.set_measure(Measure::Cpu, NOW);
    p.show_pane(Pane::Plans);
    assert_eq!(p.part_text(PartKind::Plans).map(|t| t.contains("avg_cpu_ms")), Some(true));
    while send(&mut p, &mut n, now).is_some() {
        answer(&mut p, &["plan_id"], &[&[9]]);
    }
    assert!(!p.outdated(PartKind::Plans));
}

/// A part whose statement failed offers nothing of the answer it had, and "Open as query" opens
/// the statement that failed.
#[test]
fn a_part_that_failed_has_nothing_of_its_last_answer() {
    let (mut p, mut n, now) = (planned(&[("9", "primary", "590", "590", "0", 13), ("7", "primary", "10", "10", "0", 9)]), 100, Instant::now());
    p.show_pane(Pane::Plans);
    assert!(p.force_offer().is_some());
    p.set_measure(Measure::Cpu, NOW);
    while send(&mut p, &mut n, now).is_some() {
        let error = Some(DbError::new(kvero_core::driver::Stage::Query, "no such column"));
        p.event(&RunEvent::Done { summary: Summary { error, ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    }
    assert!(p.force_offer().is_none() && !p.step_plan(1));
    for k in [PartKind::Load, PartKind::List, PartKind::Plans] {
        assert!(p.part_text(k).unwrap().contains("cpu"), "{k:?}");
    }
}

/// Hours picked go with another measure too, where they have fallen out of the range since.
#[test]
fn another_measure_drops_old_hours() {
    let mut p = listed(Measure::Duration, &[1187], &mut 0);
    let friday = SystemTime::UNIX_EPOCH + Duration::from_secs(FRIDAY_14 as u64);
    p.set_window(Some(Window::new(FRIDAY_14 - 7_200, FRIDAY_14 - 3_600)));
    p.set_measure(Measure::Cpu, friday);
    assert!(p.ask().window.is_some());
    p.set_measure(Measure::Duration, friday + Duration::from_secs(86_400));
    assert_eq!(p.ask().window, None);
}

/// Who's answers are of a moment: an old one says so, and one with more rows than show too.
#[test]
fn an_old_answer_of_who_says_so() {
    use super::query::who_notes;
    let said = |who, at, rows| who_notes(Some(who), at, FRIDAY_14, rows).into_iter().map(|n| n.0).collect::<Vec<_>>();
    assert!(said(OneQuery::WhoNow, FRIDAY_14 - 20, 3).is_empty());
    assert_eq!(said(OneQuery::WhoNow, FRIDAY_14 - 180, 3), ["As it was 3 min ago: its button asks again"]);
    assert_eq!(said(OneQuery::Caught, FRIDAY_14, 1_234), ["The first 500 of 1,234 rows: \"Open as query\" in the ⋯ has them all"]);
}

/// Plans shows the one that ran last first, marks one without a run in the hours, and only then
/// has the average over all that is recorded.
#[test]
fn plans_are_of_the_hours_and_the_measure() {
    let titles = |p: &StorePage| p.plans_table().cols.iter().map(|c| c.title.clone()).collect::<Vec<_>>();
    let p = planned(&[("7", "primary", "10", "10", "0", 9), ("9", "primary", "590", "590", "0", 13)]);
    assert_eq!(titles(&p), ["Plan", "Replica", "Runs", "Average", "Longest", "Last run (UTC)"]);
    assert_eq!(p.plans_table().keys(&p.plans), [1, 0], "by their rows");
    assert_eq!(p.plans_title(FRIDAY_14), "Its plans by duration in the last 24 hours");
    let p = planned(&[("9", "primary", "590", "590", "1", 13), ("7", "primary", "NULL", "10", "0", 9)]);
    assert_eq!(titles(&p), ["Plan", "Replica", "Runs", "Average", "Longest", "All time", "Forced", "Last run (UTC)"]);
    let old = &p.plans_table().rows[1].cells;
    assert_eq!((old[2].text.as_str(), old[3].text.as_str(), old[5].text.as_str()), ("–", "–", "10 ms"));
    // Other hours are another question: asked where Plans shows, else once it does.
    let mut p = planned(&[("9", "primary", "590", "590", "0", 13)]);
    p.set_window(Some(Window::new(FRIDAY_14 - 3_600, FRIDAY_14)));
    assert_eq!(p.waiting(), [PartKind::List]);
    p.show_pane(Pane::Plans);
    assert_eq!(p.waiting(), [PartKind::List, PartKind::Plans]);
    p.show_pane(Pane::History);
    p.show_pane(Pane::Plans);
    assert_eq!(p.waiting(), [PartKind::List, PartKind::Plans], "once");
}

/// The arrows go through the plans as the table shows them, where there are several.
#[test]
fn the_arrows_choose_a_plan() {
    let mut p = planned(&[("7", "primary", "10", "10", "0", 9), ("9", "primary", "590", "590", "0", 13)]);
    assert!(p.step_plan(1));
    assert_eq!(p.shown_plan(), Some((7, 0)));
    assert!(p.step_plan(1), "the last stays");
    assert_eq!(p.shown_plan(), Some((7, 0)));
    assert!(p.step_plan(-1));
    assert_eq!(p.shown_plan(), Some((9, 1)));
    assert!(!planned(&[("9", "primary", "590", "590", "0", 13)]).step_plan(1), "the arrows scroll its steps");
}

/// The load reads as a whole until the user chooses a query, and again once they click the one
/// singled out there.
#[test]
fn the_load_singles_out_what_the_user_chose() {
    let now = Instant::now();
    let mut p = listed(Measure::Duration, &[1187, 845], &mut 0);
    assert_eq!((p.chosen(), p.singled()), (Some(1187), None), "the page's own first choice");
    p.choose_on_load(1187, now);
    assert_eq!(p.singled(), Some(1187));
    p.choose_on_load(1187, now);
    assert_eq!((p.chosen(), p.singled()), (Some(1187), None));
    p.choose_on_load(845, now);
    assert_eq!((p.chosen(), p.singled()), (Some(845), Some(845)));
    p.choose(1187, now);
    assert_eq!(p.singled(), Some(1187), "in the list too");
}

/// A store that does not record says so, since when, and what helps; one that does keeps to a
/// word in the header.
#[test]
fn a_store_that_does_not_record_says_so() {
    use super::draw::trouble_line;
    let page = |s: Status| StorePage::new(PageOf { connection: "ms".into(), database: None, name: "shop".into() }, Some(&s));
    let line = |s: Status| page(s).trouble().map(|s| trouble_line(s, FRIDAY_14));
    let newest = Some("2026-12-17 09:00".to_string());
    assert_eq!(line(status()), None);
    assert_eq!(line(Status { mode: Mode::SecondaryOnly, ..status() }), None);
    assert_eq!(line(Status { mode: Mode::Off, ..status() }).as_deref(), Some("Query Store is off"));
    assert_eq!(
        line(Status { mode: Mode::Off, newest: newest.clone(), ..status() }).as_deref(),
        Some("Query Store is off. The last was recorded up to Dec 17 09:00 UTC.")
    );
    assert_eq!(
        line(Status { mode: Mode::Stopped(65536), newest: newest.clone(), ..status() }).as_deref(),
        Some("Not recording: full (20 of 1,000 MB), since 2026-12-17 09:00 UTC")
    );
    assert_eq!(line(Status { may_read: false, ..status() }).as_deref(), Some("This login has no right to read Query Store"));
    assert!(page(Status { mode: Mode::Stopped(65536), newest, ..status() }).trouble().and_then(Status::fix).is_some());
}

/// A refusal comes with what gives the right, as a query's message has it.
#[test]
fn a_refusal_says_what_helps() {
    let mut p = page();
    p.first_show(NOW);
    send(&mut p, &mut 0, Instant::now());
    let mut e = DbError::new(kvero_core::driver::Stage::Query, "VIEW DATABASE STATE permission denied in database 'shop'.");
    e.code = Some(ErrorCode::Number(262));
    p.event(&RunEvent::Done { summary: Summary { error: Some(e), ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    let part = p.part(PartKind::Load);
    assert!(part.help.as_deref().is_some_and(|h| h.contains("VIEW DATABASE")), "{:?}", part.help);
    p.ask_again(NOW);
    send(&mut p, &mut 1, Instant::now());
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    assert!(p.part(PartKind::Load).help.is_none());
}

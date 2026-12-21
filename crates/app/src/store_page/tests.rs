//! The page's rules of asking, without a window: what it asks when it first shows, for another
//! range, measure or hours and for another query; that a new question drops a part's statement
//! while it waits and supersedes it while it runs; that its statements go one at a time; a
//! failure in one part only; and what Esc does.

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
    p.set_measure(Measure::Cpu);
    assert!(p.take_cancel(), "the load under way was for duration");
    assert!(!p.take_cancel(), "cancelled once");
    p.set_measure(Measure::Reads);
    assert_eq!(p.waiting(), [PartKind::Load, PartKind::List], "one statement a part");
    // The cancelled run ends: its part keeps what it showed, and Reads' load goes next.
    p.event(&RunEvent::Done { summary: Summary { cancelled: true, ..Summary::default() }, recorded: false }, kvero_core::driver::Engine::Mssql, NOW);
    assert!(p.part(PartKind::Load).answer.is_none() && p.part(PartKind::Load).error.is_none());
    let (_, sql) = send(&mut p, &mut n, now).unwrap();
    assert!(sql.contains("avg_logical_io_reads"), "{sql}");
    // Waits on a server that cannot measure them is refused.
    let mut old =
        StorePage::new(PageOf { connection: "ms".into(), database: None, name: "shop".into() }, Some(&Status { server: Server::new(13, 0), ..status() }));
    old.set_measure(Measure::Waits);
    assert_eq!(old.ask().measure, Measure::Duration);
}

/// Other hours ask for the list only (and Waits where it shows); another range or measure asks
/// for the chart, the list and History. Esc drops the hours first, then cancels.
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
    assert_eq!(p.escape(), Escaped::Window);
    assert_eq!(p.ask().window, None);
    assert_eq!(p.escape(), Escaped::Cancelled);
    assert!(p.waiting().is_empty());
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
    p.set_measure(measure);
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
    p.plan_change(FRIDAY_14)
}

/// The line under History speaks of what is measured.
#[test]
fn a_plan_s_change_is_told_in_its_measure() {
    let slower = [(8, "plan 7", "10"), (9, "plan 9", "590")];
    let said = |m, rows: &[(u32, &str, &str)]| change(m, rows).unwrap();
    assert_eq!(said(Measure::Duration, &slower), "Plan 9 since 09:00: a run takes 59 times as long as with plan 7");
    assert_eq!(said(Measure::Cpu, &slower), "Plan 9 since 09:00: a run uses 59 times as much CPU as with plan 7");
    assert_eq!(said(Measure::Reads, &slower), "Plan 9 since 09:00: a run reads 59 times as many pages as with plan 7");
    assert_eq!(said(Measure::Waits, &slower), "Plan 9 since 09:00: a run waits 59 times as long as with plan 7");
    let fewer = [(8, "plan 7", "100"), (9, "plan 9", "40")];
    assert_eq!(said(Measure::Reads, &fewer), "Plan 9 since 09:00: a run reads 40 % of the pages it read with plan 7");
    let alike = [(8, "plan 7", "100"), (9, "plan 9", "101")];
    assert_eq!(said(Measure::Cpu, &alike), "Plan 9 since 09:00: a run uses about as much CPU as with plan 7");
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
    assert_eq!(line, "Plan 9 since 09:00: a run takes 5.0 times as long as with plan 7");
    // The last before it, not the one before that.
    let line = change(d, &[(6, "plan 5", "1"), (7, "plan 7", "10"), (9, "plan 9", "50")]).unwrap();
    assert!(line.ends_with("as with plan 7"), "{line}");
    // The primary's one plan is no change by a secondary's.
    assert_eq!(change(d, &[(8, "plan 7", "10"), (9, "plan 7, secondary", "50")]), None);
    let line = change(d, &[(8, "plan 7", "10"), (8, "plan 7, secondary", "10"), (9, "plan 9, secondary", "50")]).unwrap();
    assert_eq!(line, "Plan 9 (secondary) since 09:00: a run takes 5.0 times as long as with plan 7");
    assert_eq!(change(d, &[(8, "plan 7", "10")]), None);
}

/// A time that is not today's has its day: a week's range shows a week of them.
#[test]
fn times_of_another_day_have_it() {
    let hour = 3_600;
    let label = |from: i64, to: i64| window_label(Window::new(from, to), FRIDAY_14);
    assert_eq!(label(FRIDAY_14 - 4 * hour, FRIDAY_14 - 3 * hour), "10:00–11:00");
    assert_eq!(label(FRIDAY_14 - hour, FRIDAY_14), "13:00–now");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14 - 27 * hour), "Dec 17 10:00–11:00");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14), "Dec 17 10:00–now");
    assert_eq!(label(FRIDAY_14 - 28 * hour, FRIDAY_14 - 3 * hour), "Dec 17 10:00–Dec 18 11:00");
    let mut p = listed(Measure::Duration, &[1187], &mut 0);
    let rows: [&[&str]; 2] = [&["2026-12-17 08:00:00.0000000 +00:00", "plan 7", "10"], &["2026-12-17 13:00:00.0000000 +00:00", "plan 9", "10"]];
    answer_texts(&mut p, &[("start_time", ColumnKind::TimestampTz), ("plan_name", ColumnKind::Text), ("avg_ms", ColumnKind::Decimal)], &rows);
    assert_eq!(p.plan_change(FRIDAY_14).as_deref(), Some("Plan 9 since Dec 17 13:00: a run takes about as long as with plan 7"));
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
    p.set_measure(Measure::Cpu);
    assert_eq!(p.load_title(), "Duration by interval, the eight queries with the most", "until CPU's come");
    assert_eq!(p.escape(), Escaped::Cancelled);
    assert_eq!(p.load_title(), "Duration by interval, the eight queries with the most · Ctrl+Enter asks again");
    assert_eq!(p.list_title(FRIDAY_14), "Queries in last 24 hours, by duration · Ctrl+Enter asks again");
    assert!(!p.ask_again(NOW));
    assert_eq!(p.load_title(), "Duration by interval, the eight queries with the most");
    send(&mut p, &mut n, now);
    answer(&mut p, &["start_time", "query", "seconds"], &[]);
    assert_eq!(p.load_title(), "CPU by interval, the eight queries with the most");
    send(&mut p, &mut n, now);
    answer(&mut p, &["query_id", "total_cpu_ms"], &[&[1187, 1]]);
    assert_eq!(p.list_title(FRIDAY_14), "Queries in last 24 hours, by CPU");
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
    use super::draw::nobody;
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
    assert_eq!(titles, ["login_name", "request_ms", "blocking_session", "address", "session_id", "batch"]);
    assert_eq!(who.rows[0].cells[2].text, "");
    p.sort_who(1);
    assert_eq!(who.keys(&p.who), [1, 0, 2], "12000, 900, 80");
    p.sort_who(2);
    assert_eq!(who.keys(&p.who), [1, 2, 0], "51, 9, none");
}

/// A sort follows its column where the narrow list leaves columns out, and the wheel keeps what
/// it moved short of a row.
#[test]
fn sorts_follow_their_column_and_the_wheel_adds_up() {
    use super::table::{Cell, Col, Row};
    let row = |k: i64, v: f64| Row { key: k, cells: vec![Cell::num(k.to_string(), k as f64), Cell::num("", -v), Cell::num("", v)] };
    let wide = Rows { cols: vec![Col::right("query"), Col::right("runs"), Col::right("avg")], rows: vec![row(1, 1.0), row(2, 2.0)] };
    let narrow = Rows {
        cols: vec![Col::right("query"), Col::right("avg")],
        rows: vec![
            Row { key: 1, cells: vec![wide.rows[0].cells[0].clone(), wide.rows[0].cells[2].clone()] },
            Row { key: 2, cells: vec![wide.rows[1].cells[0].clone(), wide.rows[1].cells[2].clone()] },
        ],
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

//! The time range of a tab on Azure Monitor Logs (PLAN-APPINSIGHTS section 3, "The time
//! range"): the bar over the editor and the status line show it; the bar's box, Ctrl+Shift+D and
//! the status line's range open its list, which picks a preset, "set in query", or two times
//! typed into a form that says what will not do; the next run is sent with it, and its result's
//! status line shows the two times it covers; an entry of the history brings its own range back,
//! and the bar lights up for it; the session keeps it. A tab of another engine shows none.
//!
//! On a scripted engine: nothing reaches Azure or runs `az`. `azure_logs` sends a range to a
//! fake query API through the real engine.

use std::time::UNIX_EPOCH;

use kvero::session::{SavedTab, Session};
use kvero::state::MenuLine;
use kvero::time_range::RangeForm;
use kvero_core::driver::{AbsoluteRange, RunRange, TimeRange, UtcTime};
use kvero_engine::TabId;

use super::*;

/// An App Insights profile without a `timespan`: its tabs start with the last day.
const LOGS: &str = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\n";

/// The labels of the list of a tab whose range is one of the presets.
const LISTED: [&str; 11] = [
    "Last 30 minutes", "Last hour", "Last 4 hours", "Last 12 hours", "Last 24 hours", "Last 2 days", "Last 3 days", "Last 7 days", "Last 30 days",
    "Set in query", "Custom…",
];

fn last(secs: u64) -> TimeRange {
    TimeRange::Last(Duration::from_secs(secs))
}

fn at(s: &str) -> UtcTime {
    UtcTime::parse_iso(s).unwrap_or_else(|| panic!("{s}"))
}

/// The range of every `Run` sent to tab `tab`, in order.
fn sent_ranges(r: &Rig, tab: TabId) -> Vec<Option<TimeRange>> {
    r.rec
        .0
        .lock()
        .unwrap()
        .iter()
        .filter_map(|c| match c {
            Command::Run { tab: t, range, .. } if *t == tab => Some(*range),
            _ => None,
        })
        .collect()
}

/// The list that shows: its labels, the one ticked and the one lit.
fn list(r: &Rig) -> (Vec<String>, Option<String>, Option<String>) {
    let items = r.menu_items().expect("the list shows");
    let label = |f: fn(&MenuLine) -> bool| items.iter().find(|m| f(m)).map(|m| m.label.clone());
    (items.iter().map(|m| m.label.clone()).collect(), label(|m| m.ticked), label(|m| m.lit))
}

/// Clicks the middle of `rect`.
fn click_in(r: &mut Rig, rect: kvero_ui::canvas::Rect) {
    r.click(rect.x + rect.w / 2, rect.y + rect.h / 2, MouseButton::Left);
}

/// Runs the editor's block with Ctrl+Enter.
fn run_block(r: &mut Rig, kql: &str) {
    r.focus(Focus::Editor);
    r.set_sql(kql);
    r.key(NamedKey::Enter, M::CONTROL);
}

/// The bar over the editor and the status line show the tab's range; a click on the bar's box
/// opens the list under it, the range ticked and lit, and the arrows and Enter pick another;
/// Ctrl+Shift+D opens the same list from the keyboard, and a click on the status line's range
/// opens it over the status line. Each pick goes with the next run, and the session keeps it.
#[test]
fn the_list_opens_from_the_bar_the_key_and_the_status_line() {
    let Some(mut r) = Rig::builder().connections(LOGS).scripted() else { return };
    let tab = r.tab_id();
    let l = *r.layout();
    assert!(!l.range_bar.is_empty() && !l.range_box.is_empty(), "{l:?}");
    assert_eq!((l.range_bar.bottom(), l.range_bar.x), (l.editor.y, l.editor.x), "the bar is over the editor");
    assert!(l.range_bar.contains(l.range_box.x as f64, l.range_box.y as f64) && l.range_box.bottom() <= l.range_bar.bottom());
    assert_eq!(r.tab().time_range(), Some(TimeRange::default()), "the profile's: one day unless set");
    assert!(r.status().contains(&"last 24 hours".to_string()), "{:?}", r.status());

    // The box: the list under it, the tab's range ticked and lit.
    click_in(&mut r, l.range_box);
    let (labels, ticked, lit) = list(&r);
    assert_eq!(labels, LISTED);
    assert_eq!((ticked.as_deref(), lit.as_deref()), (Some("Last 24 hours"), Some("Last 24 hours")));
    let m = r.menu_rect().unwrap();
    assert!(m.y >= l.range_box.bottom() && m.x == l.range_box.x && m.w >= l.range_box.w, "under the box: {m:?} {:?}", l.range_box);
    assert!(r.no_modal() && r.focused() == Focus::Editor, "a list, not a modal");
    // One up: the last 12 hours.
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::Enter, NONE);
    assert!(r.menu_items().is_none());
    assert_eq!(r.tab().time_range(), Some(last(12 * 3600)));
    assert!(r.status().contains(&"last 12 hours".to_string()), "{:?}", r.status());
    assert_eq!(r.session().tabs[0].range, Some(last(12 * 3600)), "the session keeps it");
    run_block(&mut r, "AppRequests | take 5");
    assert_eq!(sent_ranges(&r, tab), [Some(last(12 * 3600))]);

    // The key: the same list; End is "Custom…", one up "Set in query", which sends none.
    r.chord("D", M::CONTROL | M::SHIFT);
    assert_eq!(list(&r).2.as_deref(), Some("Last 12 hours"));
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(TimeRange::Query));
    assert!(r.status().contains(&"set in query".to_string()), "{:?}", r.status());
    run_block(&mut r, "AppRequests | where TimeGenerated > ago(2h) | take 5");
    assert_eq!(sent_ranges(&r, tab)[1], Some(TimeRange::Query));

    // The status line's range: the list over the status line; Esc closes it, picking nothing.
    let seg = r.status_rect("set in query").expect("the range in the status line");
    click_in(&mut r, seg);
    let (_, ticked, _) = list(&r);
    assert_eq!(ticked.as_deref(), Some("Set in query"));
    assert!(r.menu_rect().unwrap().bottom() <= seg.y, "over the status line");
    r.key(NamedKey::Escape, NONE);
    assert!(r.menu_items().is_none());
    assert_eq!(r.tab().time_range(), Some(TimeRange::Query));
    // Home and Enter pick the first item.
    click_in(&mut r, l.range_box);
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(30 * 60)));
}

/// "Custom…" opens a form for two times, filled with the times the tab's range covers now; a
/// time that is missing or not read, and an end that is not after the start, are said under
/// their field and the form stays; two good times, in any form `UtcTime::parse_iso` reads,
/// become the tab's range, which the bar and the status line show as two UTC times, the list
/// ticks as "Custom…", the form starts from next time, and the next run is sent with.
#[test]
fn custom_times_and_what_will_not_do() {
    let Some(mut r) = Rig::builder().connections(LOGS).scripted() else { return };
    let tab = r.tab_id();
    // The key it had before reopens closed tabs, and says where the list went.
    r.chord("T", M::CONTROL | M::SHIFT);
    assert_eq!(r.notice(), Some("No closed tab to reopen. The list of time ranges is on Ctrl+Shift+D"));
    r.chord("D", M::CONTROL | M::SHIFT);
    r.key(NamedKey::End, NONE);
    assert_eq!(list(&r).2.as_deref(), Some("Custom…"));
    r.key(NamedKey::Enter, NONE);
    let (from, to) = r.modal::<RangeForm>().times();
    let (start, end) = (at(&from), at(&to));
    assert_eq!(end.0 - start.0, 86_400, "the last day: {from} – {to}");
    assert_eq!(end.0 % 60, 0, "to the minute: {to}");
    assert!(!from.contains('T') && !from.ends_with('Z'), "as it is typed: {from}");

    // Typed over the first field: not a time.
    r.chord("a", M::CONTROL);
    r.type_text("yesterday");
    r.key(NamedKey::Enter, NONE);
    let f = r.modal::<RangeForm>();
    assert_eq!(f.messages(), (Some("not a time: write it as 2026-12-02 10:00, in UTC"), None));
    assert_eq!(r.tab().time_range(), Some(TimeRange::default()), "nothing set yet");
    // The end before the start, and the same time twice.
    for (a, b) in [("2026-12-02 10:00", "2026-12-01 10:00"), ("2026-12-02 10:00", "2026-12-02T10:00:00Z")] {
        r.modal_mut::<RangeForm>().set_times(a, b);
        r.key(NamedKey::Enter, NONE);
        assert_eq!(r.modal::<RangeForm>().messages(), (None, Some("the end must come after the start")), "{a} – {b}");
    }
    r.modal_mut::<RangeForm>().set_times("", "2026-12-02 10:00");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.modal::<RangeForm>().messages(), (Some("a time is needed"), None));
    // Set pressed: the first time that will not do takes the keyboard, to be typed again.
    for ((a, b), field) in [(("2026-12-02 10:00", "2026-12-01"), "To (UTC)"), (("", "soon"), "From (UTC)")] {
        r.modal_mut::<RangeForm>().set_times(a, b);
        r.tab_to::<RangeForm>("Set");
        r.key(NamedKey::Enter, NONE);
        assert_eq!(r.modal::<RangeForm>().focused_field(), Some(field), "{a} – {b}");
    }

    // Good times: a date alone is its midnight, an offset is turned into UTC. The Set button,
    // reached by Tab, does what Enter does.
    r.modal_mut::<RangeForm>().set_times("2026-12-01", "2026-12-02T12:30:00+01:00");
    r.tab_to::<RangeForm>("Set");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    let fixed = AbsoluteRange { start: at("2026-12-01T00:00:00Z"), end: at("2026-12-02T11:30:00Z") };
    assert_eq!(r.tab().time_range(), Some(TimeRange::Between(fixed)));
    assert!(r.status().contains(&"2026-12-01 00:00 – 2026-12-02 11:30 UTC".to_string()), "{:?}", r.status());
    run_block(&mut r, "AppRequests | take 5");
    assert_eq!(sent_ranges(&r, tab), [Some(TimeRange::Between(fixed))]);

    // The list ticks "Custom…"; the form starts from the two times. Esc changes nothing.
    r.chord("D", M::CONTROL | M::SHIFT);
    assert_eq!(list(&r).1.as_deref(), Some("Custom…"));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.modal::<RangeForm>().times(), ("2026-12-01 00:00".to_string(), "2026-12-02 11:30".to_string()));
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert_eq!(r.tab().time_range(), Some(TimeRange::Between(fixed)));
}

/// The run is sent with the tab's range; while it runs and after, the status line shows the two
/// times the run was sent with (the relative range made absolute at its start), in place of the
/// words; a range picked after it is the next run's, which the bar shows, while the status line
/// still says what the result covers.
#[test]
fn the_result_shows_the_times_it_covers() {
    let Some(mut r) = Rig::builder().connections(LOGS).scripted() else { return };
    let tab = r.tab_id();
    r.set_time_range(last(3600));
    run_block(&mut r, "AppRequests | summarize count() by Name");
    assert_eq!(sent_ranges(&r, tab), [Some(last(3600))]);
    let run = r.start(tab);
    let now = UNIX_EPOCH + Duration::from_secs(at("2026-12-03T10:00:00Z").0 as u64);
    let ran = RunRange::at(last(3600), now);
    run.send(&mut r, RunEvent::Range(ran));
    let times = "2026-12-03 09:00 – 2026-12-03 10:00 UTC";
    assert_eq!(ran.label(), times);
    assert!(r.status().contains(&times.to_string()), "while it runs: {:?}", r.status());
    run.select(&mut r, "n", &[1, 2, 3]);
    run.done(&mut r);
    let status = r.status();
    assert!(status.contains(&times.to_string()) && !status.contains(&"last hour".to_string()), "{status:?}");
    assert_eq!(r.tab().current_result().and_then(|x| x.range), Some(ran));

    // Another range for the next run: the result's times stay in the status line.
    r.chord("D", M::CONTROL | M::SHIFT);
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(4 * 3600)));
    assert!(r.status().contains(&times.to_string()), "{:?}", r.status());
    // Its range in the status line opens the list too.
    let seg = r.status_rect(times).expect("the result's range in the status line");
    click_in(&mut r, seg);
    assert_eq!(list(&r).1.as_deref(), Some("Last 4 hours"));
    r.key(NamedKey::Escape, NONE);
}

/// An entry of the history keeps the range it ran with: the history list says it, and opening
/// or inserting it (Ctrl+R's list, the sidebar's) makes it the tab's range again, as chosen;
/// the bar's box is lit for a moment and the status line says why. An entry whose range the tab
/// has already changes nothing, and a SQL tab takes no range from one.
#[test]
fn history_brings_the_range_back() {
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let fixed = AbsoluteRange { start: at("2026-12-02T09:00:00Z"), end: at("2026-12-02T13:00:00Z") };
    let mut h = History::open(&history_path(dir.path()), HistoryLimits::default()).unwrap();
    let entry = |sql: &str, chosen: TimeRange| NewHistoryEntry {
        time: SystemTime::now(),
        connection: "logs".into(),
        dialect: kvero_core::driver::Engine::AzureLogs,
        sql: sql.into(),
        duration: Duration::from_millis(40),
        rows: 3,
        error: None,
        source: HistorySource::User,
        range: Some(RunRange { chosen, sent: chosen.absolute(SystemTime::now()) }),
    };
    let four = h.record(&entry("AppDependencies | take 4", last(4 * 3600))).unwrap();
    let in_query = h.record(&entry("AppTraces | where TimeGenerated > ago(1h)", TimeRange::Query)).unwrap();
    h.record(&entry("AppExceptions | take 1", TimeRange::Between(fixed))).unwrap();
    h.record(&entry("AppPageViews | take 24", TimeRange::default())).unwrap();
    drop(h);
    let conns = format!("{LOGS}{}", sqlite_conn("lite", "Lite", "lite.sqlite", ""));
    let Some(mut r) = Rig::builder().folder(dir).connections(&conns).scripted() else { return };
    assert_eq!(r.tab().time_range(), Some(TimeRange::default()));

    // Ctrl+R lists each entry with its range as chosen.
    r.chord("r", M::CONTROL);
    let items: Vec<(String, String)> = r.modal::<HistoryView>().palette.results().map(|(it, _)| (it.text.clone(), it.secondary.clone())).collect();
    let says = |sql: &str, range: &str| items.iter().any(|(t, s)| t == sql && s.starts_with(&format!("3 rows · {range} · ")));
    assert!(says("AppDependencies | take 4", "last 4 hours"), "{items:?}");
    assert!(says("AppTraces | where TimeGenerated > ago(1h)", "set in query"), "{items:?}");
    assert!(says("AppExceptions | take 1", "2026-12-02 09:00 – 2026-12-02 13:00 UTC"), "{items:?}");
    // Inserted: its range is the tab's, the box lit, the status line says why.
    r.type_text("AppDependencies");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().editor().text(), "AppDependencies | take 4");
    assert_eq!(r.tab().time_range(), Some(last(4 * 3600)));
    assert_eq!(r.notice(), Some("Time range: last 4 hours, as the statement ran"));
    assert!(r.range_lit(), "the bar shows the change");
    assert_eq!(r.session().tabs[0].range, Some(last(4 * 3600)), "the session keeps it");
    // The box goes out after a moment, and the window wakes for it.
    let deadline = r.wake_deadline().expect("a wake for the box");
    assert!(deadline <= r.now() + Duration::from_secs(5));
    r.pass(Duration::from_secs(4));
    let later = r.now();
    assert!(r.wake(later), "drawn again");
    assert!(!r.range_lit());

    // The same range again changes nothing and says nothing.
    r.chord("r", M::CONTROL);
    r.type_text("AppDependencies");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(4 * 3600)));
    assert!(!r.range_lit());

    // Two times, from Ctrl+Enter in the list: a new tab on the entry's connection, with them.
    r.chord("r", M::CONTROL);
    r.type_text("AppExceptions");
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!(r.tabs().len(), 2);
    assert_eq!(r.tab().time_range(), Some(TimeRange::Between(fixed)));
    assert!(r.range_lit());

    // The sidebar's history: Enter inserts, and the range comes with it.
    r.sidebar_select(kvero::sidebar::Row::History(in_query));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(TimeRange::Query));
    assert_eq!(r.notice(), Some("Time range: set in query, as the statement ran"));
    r.sidebar_select(kvero::sidebar::Row::History(four));
    r.key(NamedKey::Enter, M::CONTROL);
    assert_eq!((r.tabs().len(), r.tab().time_range()), (3, Some(last(4 * 3600))));

    // A SQL tab takes no range from a KQL entry (Ctrl+Shift+R lists every connection's).
    r.focus(Focus::Editor);
    r.switch_to("Lite");
    assert_eq!(r.tab().time_range(), None);
    r.chord("R", M::CONTROL | M::SHIFT);
    r.type_text("take 24");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), None);
    assert!(!r.range_lit());
}

/// The session keeps each tab's range as chosen and the next run of the app has it back; a tab
/// saved without one (a session from before ranges were kept) takes its profile's, here 90
/// minutes, which its list ticks among the presets.
#[test]
fn the_session_keeps_the_range() {
    let ninety = "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\napp_id = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa\"\ntimespan = \"PT90M\"\n";
    let Some(mut r) = Rig::builder().connections(ninety).scripted() else { return };
    assert_eq!(r.tab().time_range(), Some(last(90 * 60)));
    r.chord("D", M::CONTROL | M::SHIFT);
    let (labels, ticked, _) = list(&r);
    assert_eq!(&labels[..3], ["Last 30 minutes", "Last hour", "Last 90 minutes"]);
    assert_eq!(ticked.as_deref(), Some("Last 90 minutes"));
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(30 * 86_400)));
    r.chord("t", M::CONTROL);
    assert_eq!(r.tab().time_range(), Some(last(90 * 60)), "a new tab: the profile's");
    r.save_session();
    let next = r.next_run();
    let ranges: Vec<_> = next.tabs().iter().map(|t| t.time_range()).collect();
    assert_eq!(ranges, [Some(last(30 * 86_400)), Some(last(90 * 60))]);
    drop(next);

    // A tab saved without one.
    let session = Session { tabs: vec![SavedTab { connection: "logs".into(), text: "AppRequests".into(), ..SavedTab::default() }], ..Session::default() };
    session.save(&r.dir.path().join("state").join("session")).unwrap();
    let next = r.next_run();
    assert_eq!(next.tab().time_range(), Some(last(90 * 60)));
}

/// A tab of a SQL engine has no time range: no bar, nothing in the status line, its runs carry
/// none, and Ctrl+Shift+D only says why. Switched to Azure Monitor Logs it gets the bar and the
/// profile's range, and loses them again switched back.
#[test]
fn a_sql_tab_shows_no_time_range() {
    let conns = format!("{}{LOGS}", sqlite_conn("lite", "Lite", "lite.sqlite", ""));
    let Some(mut r) = Rig::builder().connections(&conns).scripted() else { return };
    sqlite_file(r.dir.path(), "lite.sqlite");
    r.switch_to("Lite");
    let tab = r.tab_id();
    let l = *r.layout();
    assert!(l.range_bar.is_empty() && l.range_box.is_empty(), "{l:?}");
    assert_eq!(r.tab().time_range(), None);
    assert!(!r.status().iter().any(|s| s.contains("last") || s.contains("set in query")), "{:?}", r.status());
    r.chord("D", M::CONTROL | M::SHIFT);
    assert!(r.menu_items().is_none());
    assert_eq!(r.notice(), Some("Only queries on Azure Monitor Logs are sent with a time range"));
    run_block(&mut r, "SELECT 1");
    assert_eq!(sent_ranges(&r, tab), [None]);
    assert_eq!(r.session().tabs[0].range, None);

    r.switch_to("Shop telemetry");
    assert!(!r.layout().range_bar.is_empty());
    assert_eq!(r.tab().time_range(), Some(TimeRange::default()));
    r.switch_to("Lite");
    assert!(r.layout().range_bar.is_empty());
    assert_eq!(r.tab().time_range(), None);
}

//! The time range of a tab on Azure Monitor Logs (PLAN-APPINSIGHTS section 3, "The time
//! range"): the bar over the editor and the status line show it; the bar's box, Ctrl+Shift+D and
//! the status line's range open its list, which picks a preset, "set in query", or two times
//! typed into a form that says what will not do; the next run is sent with it, and its result's
//! status line shows the two times it covers; an entry of the history brings its own range back,
//! and the bar lights up for it; the session keeps it. A tab of another engine shows none. A
//! query that filters on its own time goes without the tab's range ("Set in query"), which the
//! bar says, and a range given for one run (the chart's zoom) goes with it all the same.
//!
//! On a scripted engine: nothing reaches Azure or runs `az`. `azure_logs`, and the tests here of
//! a query that filters on its own time, send a range to a fake query API through the real
//! engine, with a fake `az` (Unix only: it is a shell script).

use std::time::UNIX_EPOCH;

use kvero::session::{SavedTab, Session};
use kvero::state::MenuLine;
use kvero::time_range::RangeForm;
use kvero_core::driver::{AbsoluteRange, RangeAsk, RunRange, TimeRange, UtcTime};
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

/// The range every `Run` sent to tab `tab` asked for, in order.
fn sent_ranges(r: &Rig, tab: TabId) -> Vec<Option<RangeAsk>> {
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
    assert_eq!(sent_ranges(&r, tab), [Some(RangeAsk::Tab(last(12 * 3600)))]);

    // The key: the same list; End is "Custom…", one up "Set in query", which sends none.
    r.chord("D", M::CONTROL | M::SHIFT);
    assert_eq!(list(&r).2.as_deref(), Some("Last 12 hours"));
    r.key(NamedKey::End, NONE);
    r.key(NamedKey::ArrowUp, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(TimeRange::Query));
    assert!(r.status().contains(&"set in query".to_string()), "{:?}", r.status());
    run_block(&mut r, "AppRequests | where TimeGenerated > ago(2h) | take 5");
    assert_eq!(sent_ranges(&r, tab)[1], Some(RangeAsk::Tab(TimeRange::Query)));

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
    assert_eq!(sent_ranges(&r, tab), [Some(RangeAsk::Tab(TimeRange::Between(fixed)))]);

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
    assert_eq!(sent_ranges(&r, tab), [Some(RangeAsk::Tab(last(3600)))]);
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
/// has already changes nothing, and a SQL tab takes no range from one. Nor does an entry sent
/// with no range because its query filtered on its own time: it says "set in query", and the
/// tab's range played no part in it.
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
    let own_time = NewHistoryEntry {
        range: Some(RunRange { chosen: last(7 * 86_400), sent: None }),
        ..entry("AppRequests | where TimeGenerated > ago(2h)", TimeRange::Query)
    };
    let own = h.record(&own_time).unwrap();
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
    assert!(says("AppRequests | where TimeGenerated > ago(2h)", "set in query"), "{items:?}");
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
    r.sidebar_select(kvero::sidebar::Row::History(own));
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(TimeRange::Query), "not the 7 days the tab had then");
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
    assert_eq!(r.notice(), Some("Only queries on Azure Monitor Logs, and those over a Query Store, have a time range"));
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

/// The app with one workspace of a fake query API (Unix only: the fake `az` is a shell
/// script), an hour by default, its queries answered with `answer`; the API and the folder of
/// the fake `az` live as long as the rig.
#[cfg(unix)]
fn fake_logs(answer: impl Fn() -> kvero_testkit::Answer + Send + Sync + 'static) -> Option<(Rig, kvero_testkit::FakeHttps, tempfile::TempDir)> {
    use super::azure_logs::{WS, fake_az, recorded};
    let fake = kvero_testkit::FakeHttps::start(move |req| if req.method == "GET" { recorded("meta-la-cut.json") } else { answer() });
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"PT1H\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let r = Rig::builder().connections(&logs).settings(settings).start()?;
    Some((r, fake, az_dir))
}

/// The bar's box label and its reason, owned, as [`Rig::range_bar`] gives them.
fn bar(label: &str, why: Option<&str>) -> Option<(String, Option<String>)> {
    Some((label.to_string(), why.map(str::to_string)))
}

/// On the fake query API: a query that filters on its own time (a `where` on `TimeGenerated`)
/// is sent without the tab's range, as the portal's "Set in query"; the bar says so and why
/// while it is under the caret, and the tab's range as chosen again once the filter is gone. The
/// range chosen stays the tab's, a pick changes it meanwhile, and a name in a string or a
/// comment does not count. The history says the run went set in query and leaves the tab's
/// range as it is, as it played no part in that run. A selection of blocks of which only some
/// filter on their own time shows the range chosen, and how many go without it. Run all sends
/// each block as it filters, and each result keeps the range it was sent with.
#[cfg(unix)]
#[test]
fn a_query_that_filters_on_time_runs_set_in_query() {
    use super::azure_logs::timespan;
    let Some((mut r, fake, _az)) = fake_logs(|| super::azure_logs::recorded("q-data.json")) else { return };
    let hour = last(3600);
    r.focus(Focus::Editor);
    assert_eq!(r.range_bar(), bar("Last hour", None));

    let filtered = "AppRequests | where TimeGenerated > ago(7d) | summarize count() by Name";
    r.set_sql(filtered);
    assert_eq!(r.range_bar(), bar("Set in query", Some("the query filters on TimeGenerated · chosen: last hour")));
    assert!(r.status().contains(&"set in query".to_string()), "{:?}", r.status());
    r.run_to_end(filtered);
    assert_eq!(timespan(&fake, 0), None, "sent without the tab's range");
    assert_eq!(r.tab().current_result().and_then(|x| x.range), Some(RunRange { chosen: hour, sent: None }));
    assert!(r.status().contains(&"set in query".to_string()), "{:?}", r.status());
    assert_eq!(r.tab().time_range(), Some(hour), "the range chosen stays the tab's");

    // The filter gone: the range chosen shows again, and goes with the run.
    let plain = "AppRequests | summarize count() by Name";
    r.set_sql(plain);
    assert_eq!(r.range_bar(), bar("Last hour", None));
    r.run_to_end(plain);
    let sent = r.tab().current_result().and_then(|x| x.range).and_then(|x| x.sent).expect("sent with the hour");
    assert_eq!(timespan(&fake, 1), Some(sent.iso()));

    // The history: the run that sent none says so, and leaves the tab's range as it is.
    r.set_time_range(last(30 * 86_400));
    r.set_sql("");
    r.chord("r", M::CONTROL);
    let items: Vec<(String, String)> = r.modal::<HistoryView>().palette.results().map(|(it, _)| (it.text.clone(), it.secondary.clone())).collect();
    let line = items.iter().find(|(t, _)| t == filtered).map(|(_, s)| s.clone()).unwrap_or_default();
    assert!(line.contains(" · set in query · "), "{line:?} in {items:?}");
    r.type_text("TimeGenerated");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(30 * 86_400)), "not the range chosen when it ran");
    assert_eq!(r.range_bar(), bar("Set in query", Some("the query filters on TimeGenerated · chosen: last 30 days")));
    r.set_time_range(hour);

    // A pick while the query sets the range: the range chosen changes, the bar names it, and
    // it is the bar's again without the filter. A bracketed name and `between` count too.
    r.set_sql("AppRequests\n| where ['TimeGenerated'] between (ago(2d) .. now())");
    r.chord("D", M::CONTROL | M::SHIFT);
    assert_eq!(list(&r).1.as_deref(), Some("Last hour"), "the range chosen is ticked");
    r.key(NamedKey::ArrowDown, NONE);
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.tab().time_range(), Some(last(4 * 3600)));
    assert_eq!(r.range_bar(), bar("Set in query", Some("the query filters on TimeGenerated · chosen: last 4 hours")));
    r.set_sql("AppRequests // | where TimeGenerated > ago(7d)\n| where Name == 'TimeGenerated > ago(7d)'");
    assert_eq!(r.range_bar(), bar("Last 4 hours", None), "not in a comment or a string");
    r.set_sql(&format!("{filtered}\n\n{plain}"));
    r.active_editor_mut().field_mut().select_all();
    assert_eq!(r.range_bar(), bar("Last 4 hours", Some("1 of 2 blocks filter on TimeGenerated and go without this range")));

    // Run all: the first block without a range, the second with the tab's.
    r.run_to_end(&format!("{filtered}\n\n{plain}"));
    assert_eq!(timespan(&fake, 2), None);
    let sent = timespan(&fake, 3).expect("the second block goes with the tab's range");
    let kept: Vec<Option<String>> = r.tab().results().iter().map(|x| x.range.and_then(|g| g.sent).map(|s| s.iso())).collect();
    assert_eq!(kept, [None, Some(sent)], "each result keeps its own");
}

/// The chart's run over its zoom (Alt+Enter) sends the zoom, though the block filters on its
/// own time: a range given for one run is sent as it is. The tab takes the zoom as its range,
/// and the bar still says the block under the caret sets its own.
#[cfg(unix)]
#[test]
fn a_run_over_a_zoom_keeps_its_range() {
    use super::azure_logs::timespan;
    let Some((mut r, fake, _az)) = fake_logs(|| super::azure_logs::recorded("render-la.json")) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("range timestamp from datetime(2026-01-01) to datetime(2026-01-02) step 6h\n| where timestamp >= datetime(2026-01-01)\n| render timechart");
    assert_eq!(timespan(&fake, 0), None, "the block filters on its own time");
    assert!(r.tab().current_result().expect("a result shows").chart.shown(), "the render hint opens the chart");

    r.focus(Focus::Results);
    let p = r.tab().current_result().unwrap().chart.widget().plot();
    let (y, x0, x1) = (f64::from(p.y + p.h / 2), f64::from(p.x + p.w / 4), f64::from(p.x + 3 * p.w / 4));
    r.send(Input::PointerMove { x: x0, y });
    r.send(Input::Press { x: x0, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: x1, y });
    r.send(Input::Release { x: x1, y, button: MouseButton::Left });
    let zoom = r.tab().current_result().unwrap().chart.zoomed_range().expect("zoomed over times");
    let before = r.tab().run_id();
    r.key(NamedKey::Enter, M::ALT);
    r.pump_until("the run again", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert_eq!(timespan(&fake, 1), Some(zoom.iso()), "the zoom is sent");
    let zoomed = TimeRange::Between(zoom);
    assert_eq!(r.tab().current_result().and_then(|x| x.range), Some(RunRange { chosen: zoomed, sent: Some(zoom) }));
    assert_eq!(r.tab().time_range(), Some(zoomed));
    r.focus(Focus::Editor);
    assert_eq!(r.range_bar().map(|(label, _)| label).as_deref(), Some("Set in query"));
}

/// "Add | where" on a time value in a result writes a filter on the time column into the
/// query, which then runs as Run runs it: set in query, without the tab's range.
#[cfg(unix)]
#[test]
fn a_where_added_on_a_time_value_runs_set_in_query() {
    use super::azure_logs::timespan;
    const ROWS: &str = r#"{"tables":[{"name":"PrimaryResult","columns":[{"name":"TimeGenerated","type":"datetime"},{"name":"Name","type":"string"}],"rows":[["2026-12-01T10:00:00Z","GET /"]]}]}"#;
    let Some((mut r, fake, _az)) = fake_logs(|| kvero_testkit::Answer::json(200, ROWS)) else { return };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | take 1");
    assert!(timespan(&fake, 0).is_some(), "sent with the tab's range");

    // The row opened under itself, the menu of its time.
    r.focus(Focus::Results);
    r.key(NamedKey::Space, NONE);
    let rect = r.tab().current_result().unwrap().grid.line_rect(0, 0).expect("the line of TimeGenerated");
    r.click(rect.x + rect.w / 2, rect.y + rect.h / 2, MouseButton::Right);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|e| e.label).collect();
    let add = labels.iter().find(|l| l.starts_with("Add | where TimeGenerated == ")).cloned().unwrap_or_else(|| panic!("{labels:?}"));
    let before = r.tab().run_id();
    r.menu_pick(&add);
    r.pump_until("the run to start", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert!(r.tab().editor().text().contains("| where TimeGenerated == "), "{}", r.tab().editor().text());
    assert_eq!(timespan(&fake, 1), None, "sent without the tab's range");
    assert_eq!(r.tab().current_result().and_then(|x| x.range), Some(RunRange { chosen: last(3600), sent: None }));
}

//! The chart in the grid's place (PLAN-APPINSIGHTS section 7), on SQLite: F4 and back, the kind
//! a result gets by itself, the filter, Esc, a paused result, Enter and a double click to the
//! grid, F3, Ctrl+C, the chart's menu, a render hint, and the kind kept in the session. Then
//! the extras: a drag that zooms and Alt+Left, log scales from the menu and from a hint, one
//! series alone, Ctrl+Alt+C copying the picture (to the rig's clipboard, never the desktop's),
//! and, on Azure Monitor Logs against a fake server, the zoom made the tab's time range. Last
//! the controls around it: the result strip's switch (Grid, Chart, Split) and pills by mouse,
//! the split view, the selection strip's Open row, the empty chart's buttons, Maximize, Save
//! the picture, and the point and the zoom kept from the grid back to the chart.

use kvero::layout::ChartPane;
use kvero::results::chart::TabChart;
use kvero::results::chart::pane::{Empty, PaneHit};
use kvero::results::chart::setup::SetupHit;
use kvero::results::strip::StripHit;
use kvero::state::Confirm;
use kvero_core::result::chart::{Axis, Combine, Kind, Render, Stacking};
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::KeyInput;
use kvero_ui::widgets::chart::{Figure, PointRef, Reference, XScale};
use kvero_ui::window::Key;

use super::*;

/// Hits per host and hour: a time x (`DATETIME`), a series per host, one y column. Rows in the
/// order inserted: 08:00 a, 08:00 b, 09:00 a, 09:00 b, 10:00 a, 10:00 b.
const HITS: &str = "CREATE TABLE hits (ts DATETIME, host TEXT, n INTEGER);\n\
INSERT INTO hits VALUES ('2026-12-03 08:00:00', 'a', 3), ('2026-12-03 08:00:00', 'b', 7), ('2026-12-03 09:00:00', 'a', 4),\n\
 ('2026-12-03 09:00:00', 'b', 2), ('2026-12-03 10:00:00', 'a', 5), ('2026-12-03 10:00:00', 'b', 6);\n\
SELECT ts, host, n FROM hits;";

/// A rig on a SQLite file, the hits in it and showing.
fn hits() -> Option<Rig> {
    let mut r = Rig::builder().connections(&sqlite_conn("lite", "Lite", "hits.sqlite", "")).start()?;
    sqlite_file(r.dir.path(), "hits.sqlite");
    r.run_to_end(HITS);
    r.focus(Focus::Results);
    Some(r)
}

/// The result that shows.
fn res(r: &Rig) -> &kvero::results::ResultView {
    r.tab().current_result().expect("a result shows")
}

/// The chart's series, by name.
fn series(r: &Rig) -> Vec<String> {
    res(r).chart.widget().data().series.iter().map(|s| s.label.clone()).collect()
}

/// F4 shows the result as a chart and the grid again. A time column makes a time chart, a text
/// x a column chart; the tab's next result opens as a chart too, until F4 or Esc leaves it.
/// The grid's menu shows the chart as F4 does.
#[test]
fn f4_charts_the_result_and_shows_the_grid_again() {
    let Some(mut r) = hits() else { return };
    assert!(!res(&r).chart.shown());
    r.key(NamedKey::F4, NONE);
    assert!(res(&r).chart.shown());
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Time, Stacking::Unstacked)));
    assert_eq!(series(&r), ["a", "b"]);
    assert!(matches!(res(&r).chart.widget().data().x, XScale::Time { .. }));
    assert_eq!(r.tab().chart(), TabChart { on: true, kind: None, split: false, ..Default::default() });
    assert!(r.layout().paused.is_empty());
    r.key(NamedKey::F4, NONE);
    assert!(!res(&r).chart.shown());
    assert!(!r.tab().chart().on);

    // On again, from the editor too; the next result opens as its own default chart.
    r.focus(Focus::Editor);
    r.key(NamedKey::F4, NONE);
    assert!(res(&r).chart.shown());
    r.run_to_end("SELECT host, sum(n) AS total FROM hits GROUP BY host ORDER BY host;");
    assert!(res(&r).chart.shown(), "the tab's results open as charts");
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Column, Stacking::Unstacked)));
    assert_eq!(res(&r).chart.widget().data().x, XScale::Category(vec!["a".into(), "b".into()]));
    assert_eq!(series(&r), ["total"]);

    // Esc leaves the chart for the grid, and the next result opens as a grid.
    r.focus(Focus::Results);
    r.key(NamedKey::Escape, NONE);
    assert!(!res(&r).chart.shown());
    assert!(!r.tab().chart().on);
    r.run_to_end(HITS.rsplit_once('\n').unwrap().1);
    assert!(!res(&r).chart.shown());

    // The grid's menu has it too.
    let body = res(&r).grid.body();
    r.click(body.x + 10, body.y + 4, MouseButton::Right);
    r.menu_pick("Show as a chart");
    assert!(res(&r).chart.shown());

    // Something to chart is needed.
    r.focus(Focus::Editor);
    r.run_to_end("SELECT nope;");
    r.key(NamedKey::F4, NONE);
    assert!(r.notice().unwrap().starts_with("No result to chart"), "{:?}", r.notice());
}

/// Typing filters the chart as it filters the grid: it draws the rows the filter lets through,
/// grouped again as the filter changes. The sort does not count: x goes up. Esc leaves the
/// chart first and clears the filter next, as the Esc chain has it.
#[test]
fn the_filter_decides_the_rows_and_the_sort_does_not() {
    let Some(mut r) = hits() else { return };
    // Sorted by n, descending.
    click_header(&mut r, 2);
    click_header(&mut r, 2);
    assert!(res(&r).is_viewed());
    r.key(NamedKey::F4, NONE);
    let xs = res(&r).chart.widget().data().series[0].xs.clone();
    assert!(xs.windows(2).all(|w| w[0] < w[1]), "{xs:?}");
    assert_eq!(res(&r).chart.widget().data().series[0].ys, [3.0, 4.0, 5.0]);

    r.type_text("b");
    assert_eq!(res(&r).filter_text(), "b");
    assert!(r.layout().filter.h > 0, "the filter strip shows over the chart");
    assert_eq!(series(&r), ["b"]);
    assert_eq!(res(&r).chart.widget().data().series[0].ys, [7.0, 2.0, 6.0]);
    r.key(NamedKey::Backspace, NONE);
    assert_eq!(series(&r), ["a", "b"]);
    r.type_text("a");
    assert_eq!(series(&r), ["a"]);

    // Esc: the chart goes, the filter stays; Esc again clears the filter.
    r.key(NamedKey::Escape, NONE);
    assert!(!res(&r).chart.shown());
    assert_eq!(res(&r).filter_text(), "a");
    r.key(NamedKey::Escape, NONE);
    assert_eq!(res(&r).filter_text(), "");
    assert!(!r.tab().busy());
}

/// A chart of a paused result draws nothing yet: it says so and asks to load the rest, as a
/// sort does; Enter on it asks again. Once every row is here it draws them all, and the paused
/// band, which the chart's own words replace, shows again with the grid of the next paused one.
#[test]
fn a_paused_result_is_charted_once_every_row_is_here() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x, x % 7 AS y FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    r.focus(Focus::Results);
    assert!(!r.layout().paused.is_empty());
    r.key(NamedKey::F4, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::LoadRest { .. })));
    // Cancel: the chart says what it waits for.
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    let said = res(&r).chart.widget().message().unwrap().to_string();
    assert!(said.starts_with("Paused at ") && said.contains("Enter loads the rest"), "{said}");
    assert!(r.layout().paused.is_empty(), "the chart says it, not the band");
    assert!(res(&r).chart.built().is_none());
    // Ctrl+End, which takes the grid to its end and asks for more, does nothing on a chart.
    r.key(NamedKey::End, M::CONTROL);
    assert!(!r.tab().fetch_pending());
    // Enter asks again; loading the rest draws it.
    r.key(NamedKey::Enter, NONE);
    assert!(r.top::<Confirm>().is_some());
    r.confirm_with("Load the rest");
    r.pump_until("all rows", |a| a.tabs()[0].results()[0].set.state() == ResultState::Complete);
    r.pump_now();
    assert_eq!(res(&r).chart.widget().message(), None);
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Line, Stacking::Unstacked)));
    assert_eq!(res(&r).chart.widget().data().series[0].xs.len(), 3000);
    // The status bar no longer says the rest is loading: nothing waited in the grid, yet the
    // load is done.
    r.pump_until("the run's end", |a| a.tabs()[0].results().iter().all(|r| r.set.is_settled()));
    assert_eq!(r.notice(), Some("All 3,000 rows are loaded"));
}

/// The crosshair's point is a row: F3 shows its y cell and follows it, Enter shows the grid
/// with the cursor there (in the sorted view's place), and so does a double click on a point.
#[test]
fn enter_f3_and_a_double_click_go_to_the_points_row() {
    let Some(mut r) = hits() else { return };
    // Sorted by n: display order 3 (2), 0 (3), 2 (4), 4 (5), 5 (6), 1 (7).
    click_header(&mut r, 2);
    r.key(NamedKey::F4, NONE);
    // Right twice: host a's second point, 09:00, row 2.
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(res(&r).chart.selected_cell(), Some((2, 2)));
    r.key(NamedKey::F3, NONE);
    assert!(r.viewer_open());
    r.draw();
    let shown = r.viewer().shown().expect("a cell shows");
    assert_eq!((shown.name.as_str(), shown.text.as_str()), ("n", "4"));
    // Down: host b at the same hour, row 3; the viewer follows.
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(res(&r).chart.selected_cell(), Some((3, 2)));
    assert_eq!(r.viewer().shown().unwrap().text, "2");
    // Enter: the grid, its cursor on row 3, which the sort shows first.
    r.key(NamedKey::Enter, NONE);
    assert!(!res(&r).chart.shown());
    assert!(!r.tab().chart().on);
    let cur = res(&r).grid.cursor();
    assert_eq!((cur.row, cur.col), (0, 2));
    assert_eq!(r.viewer().shown().unwrap().text, "2");

    // A double click on a point: its row. One off the points shows the whole range again.
    r.key(NamedKey::F4, NONE);
    let g = r.layout().grid;
    let (x, y) = ((g.x + g.w / 2) as f64, (g.y + g.h / 2) as f64);
    r.send(Input::PointerMove { x, y });
    let p = res(&r).chart.widget().selected().expect("a point under the pointer");
    let (x, y) = res(&r).chart.widget().point_position(p).expect("drawn");
    r.send(Input::PointerMove { x, y });
    let (row, col) = res(&r).chart.selected_cell().expect("a point under the pointer");
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 2, mods: NONE });
    r.send(Input::Release { x, y, button: MouseButton::Left });
    assert!(!res(&r).chart.shown());
    let cur = res(&r).grid.cursor();
    assert_eq!((res(&r).row_at(cur.row), cur.col), (Some(row), col));
}

/// Ctrl+C copies the chart's data as TSV: x, then a column per series, a line per x in its
/// order; Ctrl+Shift+C with the names first. The status bar says what was copied.
#[test]
fn ctrl_c_copies_the_charts_data() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("2026-12-03 08:00:00\t3\t7\n2026-12-03 09:00:00\t4\t2\n2026-12-03 10:00:00\t5\t6\n"));
    assert_eq!(r.notice(), Some("Copied the chart's data: 3 lines as TSV"));
    r.chord("C", M::CONTROL | M::SHIFT);
    assert!(r.host.clipboard.as_deref().unwrap().starts_with("ts\ta\tb\n2026-12-03 08:00:00\t3\t7\n"), "{:?}", r.host.clipboard);
    // The grid copies its selection again.
    r.key(NamedKey::F4, NONE);
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("2026-12-03 08:00:00\n"));
}

/// A chart with a series per row has a line per row and a column per series: 4,000 rows would
/// copy as 16 million cells, so nothing is built, the clipboard keeps what it had, and the
/// status bar says how large it is and where the rows can be copied.
#[test]
fn a_chart_too_large_to_copy_says_so() {
    let settings = Settings { row_page: 5000, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "many.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "many.sqlite");
    r.run_to_end(
        "CREATE TABLE many (ts DATETIME, host TEXT, n INTEGER);\n\
         INSERT INTO many WITH RECURSIVE c(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM c WHERE i < 3999)\n\
         SELECT datetime('2026-12-03', '+' || i || ' seconds'), 'host ' || i, 1 FROM c;\n\
         SELECT ts, host, n FROM many;",
    );
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(series(&r).len(), 4000);
    r.host.clipboard = Some("before".into());
    r.chord("c", M::CONTROL);
    assert_eq!(r.host.clipboard.as_deref(), Some("before"));
    assert_eq!(
        r.notice(),
        Some(
            "The chart's data is too large to copy: 4,000 lines of 4,001 columns, more than 10,000,000 cells. F4 shows the grid, whose rows copy and export as they are"
        )
    );
}

/// Shift+F4 opens the menu of the kinds with the first that fits lit: picking a kind draws it
/// and is the tab's from then on (the session keeps it, and the next run of the app has it
/// back); the stackings follow for the kinds that stack, then the log scale and More…, the
/// chart's other menu. A right click on the chart opens that other menu.
#[test]
fn the_charts_menu_picks_the_kind_and_the_session_keeps_it() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(r.menu_lit().as_deref(), Some("Time chart"), "the first that fits, lit");
    r.menu_pick("Column chart");
    assert!(res(&r).chart.shown(), "a kind picked shows the chart");
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Column, Stacking::Unstacked)));
    assert_eq!(r.tab().chart(), TabChart { on: true, kind: Some(Kind::Column), split: false, ..Default::default() });
    // The stackings come after the kinds, for a kind that stacks.
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(menu_item(&r, "Unstacked"), Some((true, Some(true))));
    r.menu_pick("Stacked");
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Column, Stacking::Stacked)));
    // A right click on the chart: the chart's menu, without the kinds.
    let g = r.layout().grid;
    r.click(g.x + g.w / 2, g.y + g.h / 2, MouseButton::Right);
    assert_eq!(menu_item(&r, "Time chart"), None);
    assert_eq!(menu_item(&r, "Copy the data"), Some((true, None)));
    r.key(NamedKey::Escape, NONE);
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("Time chart");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Time));
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(menu_item(&r, "Unstacked"), None, "a time chart does not stack");
    r.menu_pick("Bar chart");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Bar));

    // The tab's kind draws the next result where it fits, the default where it does not.
    r.focus(Focus::Editor);
    r.run_to_end("SELECT host, sum(n) AS total FROM hits GROUP BY host;");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Bar));
    assert_eq!(r.session().tabs[0].chart, Some(Kind::Bar));
    r.save_session();
    let next = r.next_run();
    assert_eq!(next.tab().chart(), TabChart { on: false, kind: Some(Kind::Bar), split: false, ..Default::default() });
}

/// A result whose query asks for a chart (KQL's `render`, which a driver attaches) opens as that
/// chart, with the query's titles; `render table` keeps the grid, and a hint coming after the
/// user chose the grid changes nothing.
#[test]
fn a_render_hint_opens_its_chart() {
    let Some(mut r) = hits() else { return };
    let hint = |visualization: &str| Render { visualization: visualization.into(), ..Render::default() };
    r.set_render(Some(Render { title: Some("Hits per host".into()), kind: Some(Ok(Stacking::Stacked)), ..hint("areachart") }));
    assert!(res(&r).chart.shown());
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Area, Stacking::Stacked)));
    assert_eq!(res(&r).chart.widget().data().title, "Hits per host");
    // F4 shows the grid; it is the user's choice from then on.
    r.key(NamedKey::F4, NONE);
    assert!(!res(&r).chart.shown());
    r.set_render(Some(hint("piechart")));
    assert!(!res(&r).chart.shown());

    // A table, or a chart Kvero does not draw.
    r.run_to_end(HITS.rsplit_once('\n').unwrap().1);
    r.set_render(Some(hint("table")));
    assert!(!res(&r).chart.shown());
    r.run_to_end(HITS.rsplit_once('\n').unwrap().1);
    r.set_render(Some(hint("card")));
    assert!(res(&r).chart.shown());
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Time));
    assert!(!res(&r).chart.widget().data().note.is_empty(), "the note says the card is not drawn");
}

/// An hour in ticks, the unit of a time x.
const HOUR: f64 = 3600.0 * 1e7;

/// Drags from `from` to `to` (window pixels) with the left button: press, a move half way, a
/// move there, release.
fn drag(r: &mut Rig, from: (i32, i32), to: (i32, i32)) {
    let ((x0, y0), (x1, y1)) = ((from.0 as f64, from.1 as f64), (to.0 as f64, to.1 as f64));
    r.send(Input::PointerMove { x: x0, y: y0 });
    r.send(Input::Press { x: x0, y: y0, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: (x0 + x1) / 2.0, y: (y0 + y1) / 2.0 });
    r.send(Input::PointerMove { x: x1, y: y1 });
    r.send(Input::Release { x: x1, y: y1, button: MouseButton::Left });
}

/// The chart's plot, in window pixels.
fn plot(r: &Rig) -> Rect {
    res(r).chart.widget().plot()
}

/// Opens the chart's menu from the keyboard: Shift+F4's kinds, then More….
pub fn more_menu(r: &mut Rig) {
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("More…");
}

/// Whether the open menu's item `label` is there and enabled, and its tick.
fn menu_item(r: &Rig, label: &str) -> Option<(bool, Option<bool>)> {
    r.menu_entries().into_iter().find(|it| it.label == label).map(|it| (it.enabled, it.checked))
}

/// A drag across the plot zooms into the range it spans, even when it ends off the chart; the
/// keys stay within that range. Alt+Left zooms out a step, to the whole range at last; the
/// chart's menu has both, and the whole range at once. A drag under the plot, over the x
/// axis's labels, zooms too. The filter keeps the zoom.
#[test]
fn a_drag_zooms_and_alt_left_zooms_out() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    let p = plot(&r);
    // The data run from 08:00 to 10:00: a quarter to three quarters across is 08:30 to 09:30.
    let (y, a, b) = (p.y + p.h / 2, p.x + p.w / 4, p.x + 3 * p.w / 4);
    r.send(Input::PointerMove { x: a as f64, y: y as f64 });
    r.send(Input::Press { x: a as f64, y: y as f64, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: b as f64, y: y as f64 });
    assert!(res(&r).chart.widget().dragging());
    // Let go off the chart (over the tab strip), the drag only measured: no zoom.
    r.send(Input::PointerMove { x: b as f64, y: 2.0 });
    r.send(Input::Release { x: b as f64, y: 2.0, button: MouseButton::Left });
    assert!(!res(&r).chart.widget().dragging());
    assert_eq!(res(&r).chart.widget().zoom(), None);
    r.send(Input::PointerMove { x: a as f64, y: y as f64 });
    r.send(Input::Press { x: a as f64, y: y as f64, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x: b as f64, y: y as f64 });
    r.send(Input::Release { x: b as f64, y: y as f64, button: MouseButton::Left });
    let (lo, hi) = res(&r).chart.widget().zoom().expect("zoomed in");
    let near = |v: f64, want: f64| (v - want).abs() < 0.02 * HOUR;
    assert!(near(lo, 0.5 * HOUR) && near(hi, 1.5 * HOUR), "{} to {} hours", lo / HOUR, hi / HOUR);
    // Home: the first point in the range, host a at 09:00 (row 2); Left goes no further.
    r.key(NamedKey::Home, NONE);
    assert_eq!(res(&r).chart.selected_cell(), Some((2, 2)));
    r.key(NamedKey::ArrowLeft, NONE);
    assert_eq!(res(&r).chart.selected_cell(), Some((2, 2)));
    // The filter keeps the zoom.
    r.type_text("b");
    assert_eq!(series(&r), ["b"]);
    assert_eq!(res(&r).chart.widget().zoom(), Some((lo, hi)));
    r.key(NamedKey::Backspace, NONE);

    // Alt+Left: out to the whole range; the filter does not take Alt and a key.
    r.key(NamedKey::ArrowLeft, M::ALT);
    assert_eq!(res(&r).chart.widget().zoom(), None);
    assert_eq!(res(&r).filter_text(), "");
    // Under the plot, over the labels: a third of the way to the end.
    let under = p.bottom() + 6;
    drag(&mut r, (p.x + p.w / 3, under), (p.right() - 2, under));
    assert!(res(&r).chart.widget().zoom().is_some_and(|(lo, _)| near(lo, 2.0 / 3.0 * HOUR)), "{:?}", res(&r).chart.widget().zoom());
    // Deeper, then the menu: out a step, and the whole range.
    let p = plot(&r);
    drag(&mut r, (p.x + 10, p.y + 10), (p.x + p.w / 2, p.y + 10));
    assert_eq!(res(&r).chart.widget().zoom_depth(), 2);
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Zoom out"), Some((true, None)));
    assert_eq!(menu_item(&r, "Run query for this range"), None, "SQLite has no time range");
    r.menu_pick("Zoom out");
    assert_eq!(res(&r).chart.widget().zoom_depth(), 1);
    drag(&mut r, (p.x + 10, p.y + 10), (p.x + p.w / 2, p.y + 10));
    press_control(&mut r, StripHit::Zoom);
    assert_eq!(res(&r).chart.widget().zoom(), None);
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Zoom out"), None, "only while zoomed");
    r.key(NamedKey::Escape, NONE);
    // Alt+Enter runs again over a zoom on a tab with a time range only.
    r.key(NamedKey::Enter, M::ALT);
    assert!(r.notice().unwrap().starts_with("Only a tab with a time range"), "{:?}", r.notice());
}

/// A zoom's drag whose release never reaches the chart lets go of the pointer: cut short by F4,
/// Esc or Enter (the grid shows), by a switch to another tab, or by the pointer leaving the
/// window, and, when its release went elsewhere, by the next press. That press goes where it
/// lands, and no release zooms the chart.
#[test]
fn a_zoom_drag_cut_short_lets_go_of_the_pointer() {
    let Some(mut r) = hits() else { return };
    /// The button let go where the pointer is.
    fn release(r: &mut Rig, (x, y): (f64, f64)) {
        r.send(Input::Release { x, y, button: MouseButton::Left });
    }
    /// A cut, given where the pointer is.
    type Cut = fn(&mut Rig, (f64, f64));
    // Each cut, and whether it lets go before the press on the editor.
    let cuts: [(&str, Cut, bool); 6] = [
        (
            "F4",
            |r, at| {
                r.key(NamedKey::F4, NONE);
                release(r, at);
                r.key(NamedKey::F4, NONE);
            },
            true,
        ),
        (
            "Esc",
            |r, at| {
                r.key(NamedKey::Escape, NONE);
                release(r, at);
                r.key(NamedKey::F4, NONE);
            },
            true,
        ),
        (
            "Enter",
            |r, at| {
                r.key(NamedKey::Enter, NONE);
                release(r, at);
                r.key(NamedKey::F4, NONE);
            },
            true,
        ),
        (
            "a switch to another tab",
            |r, at| {
                r.chord("t", M::CONTROL);
                release(r, at);
                r.chord("1", M::CONTROL);
            },
            true,
        ),
        ("the pointer leaving the window", |r, _| r.send(Input::PointerLeft), true),
        ("a press, its release lost", |_, _| {}, false),
    ];
    for (what, cut, lets_go) in cuts {
        r.focus(Focus::Results);
        if !res(&r).chart.shown() {
            r.key(NamedKey::F4, NONE);
        }
        let p = plot(&r);
        let (x, y) = ((p.x + p.w / 4) as f64, (p.y + p.h / 2) as f64);
        r.send(Input::PointerMove { x, y });
        r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
        r.send(Input::PointerMove { x: x + 100.0, y });
        assert!(res(&r).chart.widget().dragging());
        cut(&mut r, (x + 100.0, y));
        assert!(res(&r).chart.shown(), "{what}: the chart shows again");
        if lets_go {
            assert!(!res(&r).chart.widget().dragging(), "{what}: the drag still holds the pointer");
        }
        // A click on the editor puts the keyboard there; the chart did not zoom.
        let e = r.layout().editor;
        r.click(e.x + e.w / 2, e.y + e.h / 2, MouseButton::Left);
        assert_eq!(
            (res(&r).chart.widget().dragging(), r.focused(), res(&r).chart.widget().zoom()),
            (false, Focus::Editor, None),
            "{what}: the click on the editor was taken as the drag's release"
        );
    }
}

/// The values on a log scale: from a render hint (`yAxis=log`, and `xAxis=log` over numbers),
/// with the values at zero or below left out and counted; from the chart's menu, ticked, over
/// the hint, and kept as the filter changes.
#[test]
fn log_scales_from_a_hint_and_from_the_menu() {
    let Some(mut r) = hits() else { return };
    r.set_render(Some(Render { visualization: "timechart".into(), y_axis: Some(Ok(Axis::Log)), ..Render::default() }));
    assert!(res(&r).chart.shown());
    assert!(res(&r).chart.widget().y_log());
    assert_eq!(res(&r).chart.widget().data().note, "", "drawn, so nothing to say");
    // The menu turns it off for this result, and the filter keeps that.
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(menu_item(&r, "Log scale for y"), Some((true, Some(true))));
    r.menu_pick("Log scale for y");
    assert!(!res(&r).chart.widget().y_log());
    r.type_text("a");
    assert!(!res(&r).chart.widget().y_log());
    r.key(NamedKey::Backspace, NONE);
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(menu_item(&r, "Log scale for y"), Some((true, Some(false))));
    r.menu_pick("Log scale for y");
    assert!(res(&r).chart.widget().y_log());

    // Zero and below: three of six values are left out, and the chart says so.
    r.focus(Focus::Editor);
    r.run_to_end("SELECT ts, host, n - 4 AS n FROM hits;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("Log scale for y");
    assert_eq!(res(&r).chart.widget().left_out(), 3);
    // Numbers along x on a log scale too, from the hint.
    r.focus(Focus::Editor);
    r.run_to_end("SELECT n * 100 AS bytes, n * n AS ms FROM hits ORDER BY bytes;");
    r.set_render(Some(Render { visualization: "linechart".into(), x_axis: Some(Ok(Axis::Log)), y_axis: Some(Ok(Axis::Log)), ..Render::default() }));
    let w = res(&r).chart.widget();
    assert!(w.x_log() && w.y_log(), "{:?}", w.data().note);
    // Pies have no axis for it: the menu's entry is off.
    r.focus(Focus::Results);
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("Pie chart");
    r.key(NamedKey::F4, M::SHIFT);
    assert_eq!(menu_item(&r, "Log scale for y"), None);
    r.key(NamedKey::Escape, NONE);
}

/// One series alone: Alt+S on the series in focus, again to show them all; Alt and a click on
/// a legend row; the menu of a right click on a row names that series, and has every series
/// back. Without a series in focus, Alt+S says how to get one.
#[test]
fn one_series_alone() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    let hidden = |r: &Rig| (0..2).map(|i| res(r).chart.widget().is_hidden(i)).collect::<Vec<_>>();
    r.chord("s", M::ALT);
    assert!(r.notice().unwrap().starts_with("Alt+S shows the series under the crosshair alone"), "{:?}", r.notice());
    assert_eq!(res(&r).filter_text(), "", "Alt and a letter does not type");
    // Host b in focus, alone, and back.
    r.key(NamedKey::Home, NONE);
    r.key(NamedKey::ArrowDown, NONE);
    r.chord("s", M::ALT);
    assert_eq!(hidden(&r), [true, false]);
    assert_eq!(res(&r).chart.widget().alone_item(), Some(1));
    r.chord("s", M::ALT);
    assert_eq!(hidden(&r), [false, false]);
    // Alt and a click on host a's row.
    let row = res(&r).chart.widget().legend_row(0).expect("a legend");
    let (x, y) = ((row.x + row.w / 2) as f64, (row.y + row.h / 2) as f64);
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: M::ALT });
    r.send(Input::Release { x, y, button: MouseButton::Left });
    assert_eq!(hidden(&r), [false, true]);
    // A right click on host b's row: its own entry, and every series back.
    let row = res(&r).chart.widget().legend_row(1).expect("a legend");
    r.click(row.x + row.w / 2, row.y + row.h / 2, MouseButton::Right);
    assert_eq!(menu_item(&r, "Show b alone"), Some((true, None)));
    r.menu_pick("Show b alone");
    assert_eq!(hidden(&r), [true, false]);
    r.click(row.x + row.w / 2, row.y + row.h / 2, MouseButton::Right);
    r.menu_pick("Show every series");
    assert_eq!(hidden(&r), [false, false]);
}

/// Wakes the app as the window would, every few milliseconds, until the picture asked for is
/// on the clipboard or the status bar says why it is not: its PNG is made on a thread of its
/// own. What was copied.
fn copied_picture(r: &mut Rig) -> Option<(u32, u32, Vec<u8>)> {
    let deadline = Instant::now() + T;
    while r.host.picture.is_none() && !r.notice().is_some_and(|n| n.starts_with("Could not copy the picture")) {
        assert!(Instant::now() < deadline, "timed out waiting for the picture; notice {:?}", r.notice());
        std::thread::sleep(Duration::from_millis(2));
        let now = r.now();
        r.wake(now);
    }
    r.host.picture.clone()
}

/// Ctrl+Alt+C copies the chart as a picture: a PNG the size of the chart, without the crosshair,
/// in place of the clipboard's text; the status bar says how large. The PNG is made off the
/// window's thread, and put on the clipboard as the window wakes. A failed copy says why.
#[test]
fn ctrl_alt_c_copies_the_chart_as_a_picture() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    r.host.clipboard = Some("text before".into());
    r.chord("c", M::CONTROL | M::ALT);
    assert_eq!(r.host.picture, None, "not made on the window's thread");
    assert!(r.wake_deadline().is_some(), "the window wakes for it");
    let (w, h, png) = copied_picture(&mut r).expect("a picture copied");
    assert_eq!(r.host.clipboard, None, "the picture replaces the text");
    let g = r.layout().grid;
    assert!(w as i32 <= g.w && h as i32 <= g.h && w > 200 && h > 100, "{w}x{h} in {g:?}");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!((u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap())), (w, h));
    assert_eq!(r.notice(), Some(format!("Copied the chart as a picture: {w}×{h} PNG").as_str()));
    // With the crosshair on a point, the same picture; Shift as well is the same key.
    r.key(NamedKey::Home, NONE);
    r.host.picture = None;
    r.chord("C", M::CONTROL | M::ALT | M::SHIFT);
    assert_eq!(copied_picture(&mut r).map(|p| p.2), Some(png), "the crosshair is not in it");
    // From the menu.
    r.host.picture = None;
    more_menu(&mut r);
    r.menu_pick("Copy the picture");
    assert!(copied_picture(&mut r).is_some());
    r.host.picture = None;
    r.host.copy_error = Some("wl-copy did not read it within 1s".into());
    r.chord("c", M::CONTROL | M::ALT);
    assert_eq!(copied_picture(&mut r), None);
    assert_eq!(r.notice(), Some("Could not copy the picture: wl-copy did not read it within 1s"));
}

/// Wakes the app as the window would, every few milliseconds, until no picture is being made:
/// copied, failed, or dropped.
fn picture_done(r: &mut Rig) {
    let deadline = Instant::now() + T;
    while r.picture_pending() {
        assert!(Instant::now() < deadline, "timed out waiting for the picture; notice {:?}", r.notice());
        std::thread::sleep(Duration::from_millis(2));
        let now = r.now();
        r.wake(now);
    }
}

/// Ctrl+Alt+C, then Ctrl+C before the PNG is made: the data, copied last, stay on the clipboard,
/// and the status bar goes on saying so; the picture made late is dropped. A Ctrl+Alt+C held
/// down makes its picture once, not again for every repeat of the key.
#[test]
fn a_picture_made_late_does_not_replace_a_later_copy() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    r.chord("c", M::CONTROL | M::ALT);
    assert!(r.picture_pending());
    r.chord("c", M::CONTROL);
    let data = r.host.clipboard.clone();
    assert!(data.as_deref().is_some_and(|t| t.contains('\t')), "the data copied: {data:?}");
    let said = r.notice().map(str::to_string);
    picture_done(&mut r);
    assert_eq!(r.host.picture, None, "the picture asked for before the data replaced them");
    assert_eq!((r.host.clipboard.clone(), r.notice().map(str::to_string)), (data, said));

    // Held down: the first press copies the picture; its repeats ask for nothing more.
    r.chord("c", M::CONTROL | M::ALT);
    assert!(copied_picture(&mut r).is_some());
    r.host.picture = None;
    let repeat = Input::Key(KeyInput { key: Key::Character("c".into()), text: None, mods: M::CONTROL | M::ALT, repeat: true });
    for _ in 0..3 {
        r.send(repeat.clone());
        assert!(!r.picture_pending(), "a repeat of the key makes the picture again");
    }
}

/// On Azure Monitor Logs (a fake query API serving an answer A1 recorded, a fake `az`), the
/// times a chart is zoomed into become the tab's time range, in whole seconds, and the query
/// runs again with them as its timespan: from the chart's menu or with Alt+Enter. Not zoomed,
/// Alt+Enter says to zoom first.
#[cfg(unix)]
#[test]
fn the_zoom_becomes_the_tabs_time_range_and_runs_again() {
    use super::azure_logs::{WS, fake_az, recorded, timespan};
    use kvero_core::driver::TimeRange;
    use kvero_testkit::FakeHttps;

    let fake = FakeHttps::start(|req| recorded(if req.method == "GET" { "meta-la-cut.json" } else { "render-la.json" }));
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"P1D\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    r.focus(Focus::Editor);
    r.run_to_end("range t from datetime(2026-01-01) to datetime(2026-01-02) step 6h | render timechart");
    assert!(res(&r).chart.shown(), "the render hint opens the chart");
    assert!(matches!(res(&r).chart.widget().data().x, XScale::Time { .. }));
    r.focus(Focus::Results);
    let posts = |fake: &FakeHttps| fake.requests().iter().filter(|q| q.method == "POST").count();
    assert_eq!(posts(&fake), 1);
    r.key(NamedKey::Enter, M::ALT);
    assert!(r.notice().unwrap().starts_with("Zoom into a range of times first"), "{:?}", r.notice());
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Run query for this range"), None, "only while zoomed");
    r.key(NamedKey::Escape, NONE);

    // 2026-01-01 00:00 to 2026-01-02 00:00: the middle half is 06:00 to 18:00, near enough.
    let p = plot(&r);
    drag(&mut r, (p.x + p.w / 4, p.y + p.h / 2), (p.x + 3 * p.w / 4, p.y + p.h / 2));
    let range = res(&r).chart.zoomed_range().expect("zoomed over times");
    let near = |t: i64, want: &str| (t - kvero_core::driver::UtcTime::parse_iso(want).unwrap().0).abs() < 20 * 60;
    assert!(near(range.start.0, "2026-01-01T06:00:00Z") && near(range.end.0, "2026-01-01T18:00:00Z"), "{}", range.label());
    let before = r.tab().run_id();
    more_menu(&mut r);
    r.menu_pick("Run query for this range");
    r.pump_until("the run again", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert_eq!(r.tab().time_range(), Some(TimeRange::Between(range)));
    assert_eq!(posts(&fake), 2);
    assert_eq!(timespan(&fake, 1), Some(range.iso()), "the zoomed range is the timespan sent");
    let run_range = r.tab().current_result().and_then(|res| res.range).expect("the result keeps its range");
    assert_eq!(run_range.chosen, TimeRange::Between(range));

    // Alt+Enter, zoomed again in the new result's chart.
    r.focus(Focus::Results);
    let p = plot(&r);
    drag(&mut r, (p.x + 4, p.y + p.h / 2), (p.x + p.w / 2, p.y + p.h / 2));
    let second = res(&r).chart.zoomed_range().expect("zoomed over times");
    let before = r.tab().run_id();
    r.key(NamedKey::Enter, M::ALT);
    r.pump_until("the run again", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert_eq!(timespan(&fake, 2), Some(second.iso()));
    assert_eq!(r.tab().time_range(), Some(TimeRange::Between(second)));
}

/// An answer of the fake query API to `req`: a row every six hours of the timespan the request
/// asks for (without one, of 2026-01-01), of host web-6, its value the hour of the day plus ten
/// for each day since 1970 mod 7, so that the same hour of another day differs. After `slow`
/// it waits, for a cancel.
#[cfg(unix)]
fn rows_in_timespan(req: &kvero_testkit::Recorded, slow: bool) -> kvero_testkit::Answer {
    use super::azure_logs::recorded;
    if req.method == "GET" {
        return recorded("meta-la-cut.json");
    }
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    if body["query"].as_str().is_some_and(|q| q.starts_with("Usage |")) {
        return recorded("usage-la.json");
    }
    let range = body["timespan"].as_str().unwrap_or("2026-01-01T00:00:00Z/2026-01-02T00:00:00Z");
    let range = kvero_core::driver::AbsoluteRange::parse(range).expect("a timespan");
    let step = 6 * 3600;
    let mut rows = Vec::new();
    let mut at = range.start.0.div_euclid(step) * step;
    while at <= range.end.0 {
        if at >= range.start.0 {
            let t = kvero_core::driver::UtcTime(at).iso();
            let v = at.div_euclid(86_400) % 7 * 10 + at.rem_euclid(86_400) / 3600;
            rows.push(format!(r#"["{t}","web-6",{v}]"#));
        }
        at += step;
    }
    let json = format!(
        r#"{{"tables":[{{"name":"PrimaryResult","columns":[{{"name":"t","type":"datetime"}},{{"name":"s","type":"string"}},{{"name":"v","type":"long"}}],"rows":[{}]}}]}}"#,
        rows.join(",")
    );
    let answer = kvero_testkit::Answer::json(200, json);
    if slow { answer.delay(Duration::from_secs(10)) } else { answer }
}

/// On Azure Monitor Logs, a chart over time compares with the day or the week before: its
/// block runs once more over its run's range moved back, sent as that run's timespan while the
/// tab's range stays, and that run's series are drawn under the chart's, named so, every row of
/// it (its pages of two rows each are fetched as they pause). Chosen again it goes; a run of it
/// under way is cancelled with Esc. A result whose query sets its own times is not offered it.
/// The history does not keep the comparison's runs.
#[cfg(unix)]
#[test]
fn compare_with_the_day_or_the_week_before() {
    use super::azure_logs::{WS, fake_az, timespan};
    use kvero::results::chart::shifted::Shift;
    use kvero_core::driver::{AbsoluteRange, TimeRange, UtcTime};
    use kvero_testkit::FakeHttps;
    use std::sync::atomic::{AtomicBool, Ordering};

    let slow = Arc::new(AtomicBool::new(false));
    let slow_too = slow.clone();
    let fake = FakeHttps::start(move |req| rows_in_timespan(req, slow_too.load(Ordering::SeqCst)));
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"P1D\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), row_page: 2, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | summarize v = count() by bin(TimeGenerated, 6h), s");
    let rows = res(&r).set.rows();
    assert!(rows > 2, "the grid fetched every page: {rows}");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Time, Stacking::Unstacked)));
    assert_eq!(series(&r), ["web-6"]);
    let sent = res(&r).range.and_then(|x| x.sent).expect("the run sent a range");
    let key = res(&r).key();
    let queries = |fake: &FakeHttps| fake.requests().iter().filter(|q| q.method == "POST" && !String::from_utf8_lossy(&q.body).contains("Usage |")).count();
    assert_eq!(queries(&fake), 1);

    // The day before: its own run, over the range a day back, drawn dashed under the chart.
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the day before"), Some((true, Some(false))));
    assert_eq!(menu_item(&r, "Compare with the week before"), Some((true, Some(false))));
    r.menu_pick("Compare with the day before");
    r.pump_until("the comparison", |r| r.tab().comparing().is_none());
    assert_eq!(queries(&fake), 2);
    let day = AbsoluteRange { start: UtcTime(sent.start.0 - 86_400), end: UtcTime(sent.end.0 - 86_400) };
    assert_eq!(timespan(&fake, 1), Some(day.iso()), "the range a day back is the timespan sent");
    assert_eq!(r.tab().time_range(), Some(TimeRange::Last(Duration::from_secs(86_400))), "the tab's range stays");
    assert_eq!(r.tab().results().len(), 1);
    assert_eq!(res(&r).key(), key, "the result stays the one that shows");
    assert_eq!(res(&r).chart.shifted(), Some(Shift::Day));
    assert_eq!(res(&r).chart.widget().previous_series(), ["web-6 (a day before)"]);
    assert_eq!(r.notice(), Some(format!("Dashed: a day before ({rows} rows)").as_str()), "every page of it");
    let history = History::open(&history_path(r.dir.path()), HistoryLimits::default()).unwrap();
    assert_eq!(history.len(), Ok(1), "the history keeps the user's run, not the comparison");
    drop(history);
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the day before"), Some((true, Some(true))));
    r.menu_pick("Compare with the day before");
    assert!(!res(&r).chart.widget().has_previous() && res(&r).chart.shifted().is_none(), "turned off");
    assert_eq!(queries(&fake), 2);

    // The week before, slow: it runs (the tab is busy), and Esc cancels it.
    slow.store(true, Ordering::SeqCst);
    more_menu(&mut r);
    r.menu_pick("Compare with the week before");
    assert_eq!(r.tab().comparing(), Some((key, Shift::Week)));
    assert!(r.tab().activity().running());
    assert!(r.status().iter().any(|s| s == "comparing with the week before… · Esc cancels"), "{:?}", r.status());
    r.pump_until("the request", |_| queries(&fake) == 3);
    let week = AbsoluteRange { start: UtcTime(sent.start.0 - 7 * 86_400), end: UtcTime(sent.end.0 - 7 * 86_400) };
    assert_eq!(timespan(&fake, 2), Some(week.iso()));
    r.focus(Focus::Editor);
    r.key(NamedKey::Escape, NONE);
    r.pump_until("the cancel", |r| r.tab().comparing().is_none());
    assert_eq!(r.notice(), Some("Compare with the week before: cancelled"));
    assert!(!res(&r).chart.widget().has_previous() && !r.tab().busy());
    slow.store(false, Ordering::SeqCst);
    r.focus(Focus::Results);
    more_menu(&mut r);
    r.menu_pick("Compare with the week before");
    r.pump_until("the comparison", |r| r.tab().comparing().is_none());
    assert_eq!(res(&r).chart.widget().previous_series(), ["web-6 (a week before)"]);
    assert_eq!(timespan(&fake, 3), Some(week.iso()));

    // Run again, the result is a new one, without it. Its query setting its own times, the
    // range is not sent and nothing would move back: not offered.
    // (The grid shows while it runs, and fetches its pages.)
    r.key(NamedKey::F4, NONE);
    r.set_time_range(TimeRange::Query);
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | where TimeGenerated > ago(1d) | summarize v = count() by bin(TimeGenerated, 6h), s");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert!(res(&r).chart.shown());
    assert!(res(&r).range.is_some_and(|x| x.sent.is_none()), "{:?}", res(&r).range);
    assert!(!res(&r).chart.widget().has_previous());
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the day before"), None);
    assert_eq!(menu_item(&r, "Compare with the week before"), None);
}

/// A chart from where the profile connected before it was pointed at another workspace does
/// not compare with the day or the week before: its block run again would read the new
/// workspace and draw its data under the old one's. Not offered, and chosen from a menu that
/// opened before the change, nothing is sent.
#[cfg(unix)]
#[test]
fn no_comparison_from_before_the_profile_moved() {
    use super::azure_logs::{WS, fake_az};
    use kvero_testkit::FakeHttps;

    let fake = FakeHttps::start(|req| rows_in_timespan(req, false));
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"P1D\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    r.focus(Focus::Editor);
    r.run_to_end("AppRequests | summarize v = count() by bin(TimeGenerated, 6h), s");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    let queries = |fake: &FakeHttps| fake.requests().iter().filter(|q| q.method == "POST" && !String::from_utf8_lossy(&q.body).contains("Usage |")).count();
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the day before"), Some((true, Some(false))));

    let text = std::fs::read_to_string(connections_path(r.dir.path())).unwrap();
    r.rewrite_config(&text.replace(WS, "11111111-2222-4333-8444-555555555555"));
    assert!(res(&r).profile.changed());
    r.menu_pick("Compare with the day before");
    assert!(r.tab().comparing().is_none() && !r.tab().busy());
    assert!(r.notice().is_some_and(|n| n.starts_with("This result came from where the connection's profile connected before")), "{:?}", r.notice());
    r.settle(Duration::from_millis(200));
    assert_eq!(queries(&fake), 1, "nothing sent");
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the day before"), None);
    assert_eq!(menu_item(&r, "Compare with the week before"), None);
}

/// A tab reopened with its chart writes it into the statement it ran from. Reopened after its
/// text changed since, the chart is not written into the statement that took the old one's
/// place (the reopened editor counts its text's versions from the start, so a version the
/// result was good for can name the new text): the result's statement is nowhere in the text,
/// so the menu does not offer to write it.
#[test]
fn a_reopened_tab_writes_its_chart_only_into_its_statement() {
    let Some(mut r) = hits() else { return };
    // A tab of its own, whose editor's versions start where the reopened one's do.
    r.chord("t", M::CONTROL);
    r.focus(Focus::Editor);
    r.run_to_end("SELECT ts, n FROM hits;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    let reopen = |r: &mut Rig| {
        r.focus(Focus::Editor);
        r.chord("w", M::CONTROL);
        r.chord("T", M::CONTROL | M::SHIFT);
        assert!(r.tab().current_result().is_some(), "it came back with its result");
        r.focus(Focus::Results);
        assert!(res(r).chart.shown());
    };

    reopen(&mut r);
    more_menu(&mut r);
    r.menu_pick("Write the chart into the query");
    let written = r.active_editor_mut().text();
    assert!(written.starts_with("SELECT ts, n FROM hits;\n-- render "), "{written}");

    let other = "SELECT host, n FROM hits WHERE n > 2;";
    r.set_sql(other);
    reopen(&mut r);
    assert!(res(&r).source.is_none(), "its statement is not in the text");
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Write the chart into the query"), None);
    assert_eq!(r.active_editor_mut().text(), other);
}

/// After Run all over two blocks, Alt+Enter on the zoomed chart of the second block's result
/// runs that block alone over the zoom, not the whole text; its new result shows, as the chart
/// it was (the kind picked for it from the menu, over its render hint).
#[cfg(unix)]
#[test]
fn alt_enter_after_run_all_runs_the_zoomed_results_block_alone() {
    use super::azure_logs::{WS, fake_az, recorded, timespan};
    use kvero_testkit::FakeHttps;

    let fake = FakeHttps::start(|req| recorded(if req.method == "GET" { "meta-la-cut.json" } else { "render-la.json" }));
    let az_dir = tempfile::tempdir().unwrap();
    let logs = format!(
        "[[connection]]\nid = \"logs\"\nname = \"Shop telemetry\"\nengine = \"azure-logs\"\nworkspace = \"{WS}\"\nendpoint = \"{}\"\ntls_ca = \"{}\"\ntimespan = \"P1D\"\n",
        fake.url(),
        fake.ca_file().display()
    );
    let settings = Settings { azure_cli: Some(fake_az(az_dir.path())), ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&logs).settings(settings).start() else { return };
    r.focus(Focus::Editor);
    let first = "range t from datetime(2026-01-01) to datetime(2026-01-02) step 6h | render timechart";
    let second = "range t from datetime(2026-02-01) to datetime(2026-02-02) step 6h | render timechart";
    r.run_to_end(&format!("{first}\n\n{second}"));
    let posts = |fake: &FakeHttps| fake.requests().iter().filter(|q| q.method == "POST").count();
    assert_eq!(posts(&fake), 2, "a request per block");
    assert_eq!(r.tab().results().len(), 2);
    r.show_result(1);
    r.focus(Focus::Results);
    assert!(res(&r).chart.shown());
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("Area chart");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Area));
    let p = plot(&r);
    drag(&mut r, (p.x + p.w / 4, p.y + p.h / 2), (p.x + 3 * p.w / 4, p.y + p.h / 2));
    let range = res(&r).chart.zoomed_range().expect("zoomed over times");

    let before = r.tab().run_id();
    r.key(NamedKey::Enter, M::ALT);
    r.pump_until("the run again", move |r| r.tab().run_id() != before);
    r.wait_run();
    assert_eq!(posts(&fake), 3, "the zoomed result's block alone runs again");
    assert_eq!(timespan(&fake, 2), Some(range.iso()));
    assert_eq!(r.tab().run_sql(), Some(second));
    assert_eq!(r.tab().view(), View::Result(0));
    assert_eq!(res(&r).sql, second);
    assert!(res(&r).chart.shown(), "its new result shows as a chart");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Area));
    assert_eq!(res(&r).chart.widget().zoom(), None, "over its whole range");
}

// The result strip, the split view and the chart's pane (charts plan 1.1 to 1.5, 6.1, 6.5) ----

/// Where control `hit` of the result strip was drawn.
fn control(r: &Rig, hit: StripHit) -> Rect {
    r.tab().result_tabs().controls.rect(hit).unwrap_or_else(|| panic!("{hit:?} is not in the strip"))
}

/// Whether the result strip shows control `hit`.
fn has_control(r: &Rig, hit: StripHit) -> bool {
    r.tab().result_tabs().controls.rect(hit).is_some()
}

/// A left click in the middle of `rect`.
fn click_in(r: &mut Rig, rect: Rect) {
    r.click(rect.x + rect.w / 2, rect.y + rect.h / 2, MouseButton::Left);
}

/// A left click on control `hit` of the result strip.
fn press_control(r: &mut Rig, hit: StripHit) {
    let rect = control(r, hit);
    click_in(r, rect);
}

/// A left click on button `hit` of the chart's pane.
fn click_pane(r: &mut Rig, hit: PaneHit) {
    let b = res(r).chart.pane_button(hit).unwrap_or_else(|| panic!("{hit:?} is not in the chart's pane"));
    click_in(r, b);
}

/// The result strip's switch shows the grid, the chart, or both, by mouse as F4 does by key;
/// the kind and stacking pills open their menus, the Log y chip puts y on a log scale. Over the
/// grid only the switch and Maximize show; the stacking pill only for a kind that stacks.
/// While the chart has the keys, the status bar says what they do.
#[test]
fn the_strip_switches_the_view_and_picks_the_kind_by_mouse() {
    let Some(mut r) = hits() else { return };
    assert!(has_control(&r, StripHit::View(ChartPane::Split)) && has_control(&r, StripHit::Maximize));
    assert!(!has_control(&r, StripHit::Kind) && !has_control(&r, StripHit::More));
    press_control(&mut r, StripHit::View(ChartPane::Alone));
    assert_eq!(res(&r).chart.pane(), ChartPane::Alone);
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Time, Stacking::Unstacked)));
    assert_eq!(r.layout().chart, r.layout().grid);
    assert!(r.tab().chart().on);
    assert!(r.status().iter().any(|s| s == "opens the row"), "{:?}", r.status());

    press_control(&mut r, StripHit::Kind);
    assert_eq!(menu_item(&r, "Time chart"), Some((true, Some(true))));
    r.menu_pick("Column chart");
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Column, Stacking::Unstacked)));
    assert_eq!(r.tab().chart().kind, Some(Kind::Column));
    press_control(&mut r, StripHit::Stacking);
    assert_eq!(menu_item(&r, "Unstacked"), Some((true, Some(true))));
    r.menu_pick("Stacked");
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Column, Stacking::Stacked)));
    press_control(&mut r, StripHit::LogY);
    assert!(res(&r).chart.widget().y_log());
    press_control(&mut r, StripHit::LogY);
    assert!(!res(&r).chart.widget().y_log());
    press_control(&mut r, StripHit::Kind);
    r.menu_pick("Line chart");
    assert!(!has_control(&r, StripHit::Stacking), "a line chart does not stack");
    // The ⋯ opens the chart's menu, which leaves the strip's controls to the strip.
    press_control(&mut r, StripHit::More);
    assert_eq!(menu_item(&r, "Chart setup…"), Some((true, None)));
    assert_eq!(menu_item(&r, "Line chart"), None);
    assert_eq!(menu_item(&r, "Log scale for y"), None);
    r.key(NamedKey::Escape, NONE);

    press_control(&mut r, StripHit::View(ChartPane::None));
    assert!(!res(&r).chart.shown());
    assert!(!r.tab().chart().on);
    assert!(r.layout().chart.is_empty());
    assert!(!r.status().iter().any(|s| s == "menu"), "the grid's keys now: {:?}", r.status());
}

/// Split shows the chart over the grid, with a divider between them that drags. The chart
/// has the keys first, and the grid's cursor follows its crosshair; a click on the grid gives
/// the grid the keys, a click on the chart gives them back. The tab keeps the split for F4 and
/// for its next result.
#[test]
fn the_split_view_shows_the_chart_over_the_grid() {
    let Some(mut r) = hits() else { return };
    press_control(&mut r, StripHit::View(ChartPane::Split));
    assert_eq!(res(&r).chart.pane(), ChartPane::Split);
    assert_eq!(r.tab().chart(), TabChart { on: true, kind: None, split: true, ..Default::default() });
    let l = *r.layout();
    assert!(!l.chart.is_empty() && l.chart.bottom() < l.grid.y, "{:?} over {:?}", l.chart, l.grid);
    assert_eq!((l.chart.x, l.chart.w), (l.grid.x, l.grid.w));
    assert!(res(&r).chart.has_keys());

    // Right twice: host a at 09:00, row 2; the grid's cursor goes there too.
    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    assert_eq!(res(&r).chart.selected_cell(), Some((2, 2)));
    let cur = res(&r).grid.cursor();
    assert_eq!((cur.row, cur.col), (2, 2));

    // A click on the grid: it has the keys, and Down moves its cursor; the crosshair follows,
    // onto the point of the cursor's row.
    let body = res(&r).grid.body();
    r.click(body.x + body.w / 2, body.y + 2, MouseButton::Left);
    assert!(!res(&r).chart.has_keys() && res(&r).chart.shown());
    let row = res(&r).grid.cursor().row;
    r.key(NamedKey::ArrowDown, NONE);
    assert_eq!(res(&r).grid.cursor().row, row + 1);
    let at = res(&r).row_at(row + 1);
    assert_eq!(res(&r).chart.selected_cell().map(|c| c.0), at, "the crosshair on the grid's row");
    assert!(res(&r).chart.picked(r.theme()).is_some(), "the selection strip names it");
    // A click on the chart gives it them back.
    let p = plot(&r);
    r.click(p.x + p.w / 2, p.y + p.h / 2, MouseButton::Left);
    assert!(res(&r).chart.has_keys());

    // The divider drags: the chart grows by as much.
    let h = r.layout().chart.h;
    let (x, y) = ((l.chart.x + l.chart.w / 2) as f64, l.chart.bottom() as f64);
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: NONE });
    r.send(Input::PointerMove { x, y: y + 40.0 });
    r.send(Input::Release { x, y: y + 40.0, button: MouseButton::Left });
    assert_eq!(r.layout().chart.h, h + 40);

    // F4: the grid alone; F4 again: split as before. The next result opens split.
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.pane(), ChartPane::None);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.pane(), ChartPane::Split);
    r.run_to_end("SELECT host, sum(n) AS total FROM hits GROUP BY host ORDER BY host;");
    assert_eq!(res(&r).chart.pane(), ChartPane::Split);
    // Esc with the chart's keys: the grid alone.
    r.focus(Focus::Results);
    r.key(NamedKey::Escape, NONE);
    assert_eq!(res(&r).chart.pane(), ChartPane::None);
}

/// The tab's results to come open as the chart the user last showed, whichever way it came: a
/// kind picked for a result that its render hint showed alone makes them open alone, though the
/// split view was the tab's before.
#[test]
fn the_tabs_results_open_as_the_chart_last_shown() {
    let Some(mut r) = hits() else { return };
    press_control(&mut r, StripHit::View(ChartPane::Split));
    press_control(&mut r, StripHit::View(ChartPane::None));
    assert_eq!(r.tab().chart(), TabChart { on: false, kind: None, split: true, ..Default::default() });
    let select = HITS.rsplit_once('\n').unwrap().1;
    r.run_to_end(select);
    r.set_render(Some(Render { visualization: "timechart".into(), ..Render::default() }));
    assert_eq!(res(&r).chart.pane(), ChartPane::Alone, "the hint shows the chart alone");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, M::SHIFT);
    r.menu_pick("Column chart");
    assert_eq!(r.tab().chart(), TabChart { on: true, kind: Some(Kind::Column), split: false, ..Default::default() });
    r.run_to_end(select);
    assert_eq!(res(&r).chart.pane(), ChartPane::Alone);
}

/// Picking the categories' order on a chart opened by a render hint adopts the chart for the tab,
/// as picking its kind does: the next unhinted result stays charted.
#[test]
fn picking_order_on_a_hinted_chart_keeps_the_next_result_charted() {
    let Some(mut r) = hits() else { return };
    press_control(&mut r, StripHit::View(ChartPane::Split));
    press_control(&mut r, StripHit::View(ChartPane::None));
    assert_eq!(r.tab().chart(), TabChart { on: false, kind: None, split: true, ..Default::default() });
    let categories = "SELECT host, sum(n) AS total FROM hits GROUP BY host ORDER BY host;";
    r.run_to_end(categories);
    r.set_render(Some(Render { visualization: "columnchart".into(), ..Render::default() }));
    assert_eq!(res(&r).chart.pane(), ChartPane::Alone, "the hint shows the chart alone");
    assert!(!r.tab().chart().on, "a render hint alone does not turn charts on for the tab");
    r.focus(Focus::Results);
    more_menu(&mut r);
    r.menu_pick("Smallest first");
    assert_eq!(r.tab().chart(), TabChart { on: true, kind: None, split: false, ..Default::default() });
    r.run_to_end(categories);
    assert_eq!(res(&r).chart.pane(), ChartPane::Alone, "the next unhinted result stays charted");
}

/// The selection strip under the plot names the point picked (its series, x, value and row)
/// and has Open row, which does what Enter does, and Show alone; with nothing picked it says
/// how to pick one. In the split view Open row keeps the chart and gives the grid the keys.
#[test]
fn the_selection_strip_names_the_point_and_opens_its_row() {
    let Some(mut r) = hits() else { return };
    let theme = kvero_ui::theme::Theme::default();
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.picked(&theme), None);
    assert!(res(&r).chart.pane_button(PaneHit::OpenRow).is_none(), "nothing to open");
    assert!(res(&r).chart.pane_rect().bottom() > plot(&r).bottom(), "the strip is under the plot");

    r.key(NamedKey::ArrowRight, NONE);
    r.key(NamedKey::ArrowRight, NONE);
    let picked = res(&r).chart.picked(&theme).expect("a point is picked");
    assert_eq!((picked.series.as_str(), picked.value.as_str(), picked.row), ("a", "n = 4", Some(3)));
    assert!(picked.x.contains("09:00"), "{}", picked.x);

    // Show alone, and every series again.
    click_pane(&mut r, PaneHit::Alone);
    assert_eq!(res(&r).chart.widget().alone_item(), Some(0));
    click_pane(&mut r, PaneHit::Alone);
    assert_eq!(res(&r).chart.widget().alone_item(), None);

    // Open row: the grid, its cursor on the point's row and column.
    click_pane(&mut r, PaneHit::OpenRow);
    assert!(!res(&r).chart.shown());
    assert!(!r.tab().chart().on);
    let cur = res(&r).grid.cursor();
    assert_eq!((cur.row, cur.col), (2, 2));

    // Split: the chart stays, the grid has the keys on the row.
    press_control(&mut r, StripHit::View(ChartPane::Split));
    r.key(NamedKey::ArrowRight, NONE);
    let (row, col) = res(&r).chart.selected_cell().expect("a point");
    click_pane(&mut r, PaneHit::OpenRow);
    assert_eq!(res(&r).chart.pane(), ChartPane::Split);
    assert!(!res(&r).chart.has_keys());
    let cur = res(&r).grid.cursor();
    assert_eq!((res(&r).row_at(cur.row), cur.col), (Some(row), col));
}

/// Where there is no chart the pane says why, with buttons that lead on: a paused result
/// loads every row (without asking again) or shows the grid; a result with nothing to chart
/// opens the chart's setup (its menu for now); a filter that lets no row through clears.
#[test]
fn the_empty_chart_says_why_with_buttons_that_lead_on() {
    let settings = Settings { row_page: 200, ..Settings::default() };
    let Some(mut r) = Rig::builder().connections(&sqlite_conn("lite", "Lite", "big.sqlite", "")).settings(settings).start() else { return };
    sqlite_file(r.dir.path(), "big.sqlite");
    r.editor_mut(0).set_text("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x, x % 7 AS y FROM c");
    r.key(NamedKey::Enter, M::CONTROL | M::SHIFT);
    r.pump_until("the first page", |a| a.tabs()[0].session_state() == TabState::Paused);
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    r.key(NamedKey::Escape, NONE);
    assert!(r.no_modal());
    assert!(matches!(res(&r).chart.empty(), Some(Empty::Paused(_))));
    click_pane(&mut r, PaneHit::Grid);
    assert!(!res(&r).chart.shown());
    r.key(NamedKey::F4, NONE);
    r.key(NamedKey::Escape, NONE);
    click_pane(&mut r, PaneHit::LoadRest);
    assert!(r.no_modal(), "the button is the answer");
    r.pump_until("all rows", |a| a.tabs()[0].results()[0].set.state() == ResultState::Complete);
    r.pump_now();
    assert_eq!(res(&r).chart.empty(), None);
    assert_eq!(res(&r).chart.drawn(), Some((Kind::Line, Stacking::Unstacked)));

    // Nothing to chart: text alone.
    r.run_to_end("SELECT 'x' AS a, 'y' AS b;");
    assert!(matches!(res(&r).chart.empty(), Some(Empty::NoChart { .. })), "{:?}", res(&r).chart.empty());
    r.focus(Focus::Results);
    click_pane(&mut r, PaneHit::Setup);
    assert!(r.setup_open(), "the chart setup");
    r.key(NamedKey::Escape, NONE);
    assert!(!r.setup_open());

    // A filter that lets nothing through.
    r.run_to_end("SELECT x, x % 7 AS y FROM (SELECT 1 AS x UNION ALL SELECT 2);");
    r.focus(Focus::Results);
    assert_eq!(res(&r).chart.empty(), None);
    r.type_text("zzz");
    assert_eq!(res(&r).chart.empty(), Some(&Empty::NoRow));
    click_pane(&mut r, PaneHit::ClearFilter);
    assert_eq!(res(&r).filter_text(), "");
    assert_eq!(res(&r).chart.empty(), None);
}

/// Maximize: the results take the editor's room and the bars over it, and give it back by
/// the same button or as the editor takes the keys. Resting on the button says what it does.
#[test]
fn maximize_gives_the_results_the_editors_room() {
    let Some(mut r) = hits() else { return };
    let content = r.layout().content;
    let m = control(&r, StripHit::Maximize);
    r.send(Input::PointerMove { x: (m.x + 2) as f64, y: (m.y + 2) as f64 });
    let due = r.wake_deadline().expect("the tooltip is waited for");
    r.pass(Duration::from_millis(600));
    r.wake(due.max(r.now()));
    assert_eq!(r.tooltip(), Some("Maximize the results pane"));
    click_in(&mut r, m);
    assert_eq!(r.tooltip(), None, "a click hides it");
    assert!(r.results_maximized());
    assert!(r.layout().editor.is_empty());
    assert_eq!(r.layout().results, content);
    press_control(&mut r, StripHit::Maximize);
    assert!(!r.results_maximized());
    assert!(!r.layout().editor.is_empty());

    press_control(&mut r, StripHit::Maximize);
    r.focus(Focus::Editor);
    assert!(!r.results_maximized(), "the editor taking the keys brings it back");
    assert!(!r.layout().editor.is_empty());
}

/// Save the picture writes the chart as drawn to a PNG file through the path prompt, adding
/// .png, and asks before it replaces a file.
#[test]
fn save_the_picture_writes_a_png() {
    let Some(mut r) = hits() else { return };
    let d = r.dir.path().to_path_buf();
    r.key(NamedKey::F4, NONE);
    more_menu(&mut r);
    r.menu_pick("Save the picture…");
    let p = r.modal::<PathPrompt>();
    assert!(p.message().contains(".png is added"), "{}", p.message());
    assert!(p.text().ends_with(".png"), "{}", p.text());
    r.modal_mut::<PathPrompt>().set_text(&d.join("hits").display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let png = std::fs::read(d.join("hits.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    assert!(r.notice().is_some_and(|n| n.starts_with("Saved the chart as")), "{:?}", r.notice());

    std::fs::write(d.join("hits.png"), b"old").unwrap();
    more_menu(&mut r);
    r.menu_pick("Save the picture…");
    r.modal_mut::<PathPrompt>().set_text(&d.join("hits.png").display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(matches!(r.top::<Confirm>(), Some(Confirm::PictureOverwrite { .. })));
    r.confirm_with("Replace");
    assert!(r.no_modal());
    assert!(std::fs::read(d.join("hits.png")).unwrap().starts_with(b"\x89PNG"));
}

/// From the grid back to the chart, the point picked and the zoom are as they were; the
/// strip shows the zoom's range, whose Reset shows the whole range again.
#[test]
fn back_to_the_chart_keeps_the_point_and_the_zoom() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    assert!(!has_control(&r, StripHit::Zoom));
    let p = plot(&r);
    drag(&mut r, (p.x + 2, p.y + p.h / 2), (p.x + p.w / 2 + 5, p.y + p.h / 2));
    let zoom = res(&r).chart.widget().zoom().expect("zoomed in");
    r.key(NamedKey::ArrowRight, NONE);
    let cell = res(&r).chart.selected_cell().expect("a point");
    let label = res(&r).chart.zoom_label().expect("the zoom's range");
    assert!(label.starts_with("3 Dec · 08:00"), "{label}");
    assert!(has_control(&r, StripHit::Zoom));

    r.key(NamedKey::F4, NONE);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.widget().zoom(), Some(zoom));
    assert_eq!(res(&r).chart.selected_cell(), Some(cell));

    press_control(&mut r, StripHit::Zoom);
    assert_eq!(res(&r).chart.widget().zoom(), None);
    assert!(!has_control(&r, StripHit::Zoom));
}

// Charts plan phase B: the kinds that fit, the setup, the hint comment, the pane's kind
// buttons, filtering by a click, the figure, the time zone, Other, comparing, SVG.

/// Hits per host as text x and numbers: three rows per host, so x repeats.
const PER_HOST: &str = "SELECT host, n FROM hits;";

/// Shows the tooltip of what is at `at` once the pointer rested there.
fn rest_on(r: &mut Rig, at: Rect) -> Option<String> {
    r.send(Input::PointerMove { x: f64::from(at.x + at.w / 2), y: f64::from(at.y + at.h / 2) });
    let due = r.wake_deadline()?;
    r.pass(Duration::from_millis(600));
    r.wake(due.max(r.now()));
    r.tooltip().map(str::to_string)
}

/// Where the chart widget shows a hand (a click acts there) that is no legend row, and `pick`
/// takes: the legend's figure, the axes' titles.
fn clickable(r: &Rig, pick: impl Fn(Rect, i32, i32) -> bool) -> Option<(i32, i32)> {
    let w = res(r).chart.widget();
    let (c, p) = (w.rect(), w.plot());
    (c.y..c.bottom()).step_by(2).flat_map(|y| (c.x..c.right()).step_by(2).map(move |x| (x, y))).find(|&(x, y)| {
        let (fx, fy) = (f64::from(x), f64::from(y));
        w.cursor_icon(fx, fy) == kvero_ui::window::CursorIcon::Pointer && w.legend_item_at(fx, fy).is_none() && pick(p, x, y)
    })
}

/// The strip's kind menu greys the kinds the result cannot draw, after those it can, and says
/// why once the pointer rests on one. The ⋯ menu keeps every kind.
#[test]
fn the_kind_menu_greys_what_does_not_fit_and_says_why() {
    let Some(mut r) = hits() else { return };
    r.run_to_end(PER_HOST);
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Column));
    press_control(&mut r, StripHit::Kind);
    let items = r.menu_entries();
    assert_eq!(menu_item(&r, "Time chart").map(|i| i.0), Some(false), "text gives no time x");
    let first_off = items.iter().position(|it| !it.enabled).expect("a greyed kind");
    assert!(items[first_off..].iter().all(|it| !it.enabled), "the kinds that fit come first: {items:?}");
    let at = r.menu_item_rect("Time chart").expect("drawn");
    let tip = rest_on(&mut r, at).expect("the reason shows");
    assert!(tip.contains("time"), "{tip}");
    r.key(NamedKey::Escape, NONE);
}

/// The chart setup of a raw `SELECT host, n`: x is host, the values n; host cannot hold the
/// values (it is text, the tooltip says); x repeats, so the points can be combined, which the
/// tab keeps for its next results and the session with it.
#[test]
fn the_chart_setup_combines_a_raw_select() {
    let Some(mut r) = hits() else { return };
    r.run_to_end(PER_HOST);
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.widget().data().series[0].xs.len(), 6, "a point per row");
    press_control(&mut r, StripHit::Setup);
    assert!(r.setup_open());
    let m = r.setup_model().unwrap();
    assert_eq!((m.x, m.ys.clone(), m.series.clone()), (Some(0), vec![1], vec![]));
    assert!(m.y_ok[0].is_some() && m.combine_shown && m.combine.is_none(), "{m:?}");
    assert!(m.note.contains("repeats"), "{}", m.note);
    let host_y = r.setup_rect(SetupHit::Y(0)).unwrap();
    assert!(rest_on(&mut r, host_y).is_some_and(|t| t.contains("host")), "{:?}", r.tooltip());

    let sum = r.setup_rect(SetupHit::Combine(Some(Combine::Sum))).unwrap();
    click_in(&mut r, sum);
    assert!(r.setup_open(), "a pick leaves it open");
    let d = res(&r).chart.widget().data();
    assert_eq!(d.series[0].ys.to_vec(), [12.0, 15.0], "a = 3+4+5, b = 7+2+6");
    assert!(d.title.starts_with("sum of n"), "{}", d.title);
    assert_eq!(r.tab().chart().columns.combine, Some(Combine::Sum));
    let done = r.setup_rect(SetupHit::Done).unwrap();
    click_in(&mut r, done);
    assert!(!r.setup_open());

    // The next result of the tab is combined too; the session keeps it.
    r.run_to_end(PER_HOST);
    assert_eq!(res(&r).chart.widget().data().series[0].ys.len(), 2);
    assert_eq!(r.session().tabs[0].chart_columns.combine, Some(Combine::Sum));
}

/// A SQL statement asks for its chart in a comment; "Write the chart into the query" puts the
/// chart that shows there (in the place of the hint it has), and the next run draws it so.
#[test]
fn the_sql_hint_and_writing_the_chart_into_the_query() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT host, SUM(n) AS n FROM hits GROUP BY host\n-- render piechart with (title=\"Hits\")\n;");
    assert!(res(&r).chart.shown(), "the hint opens the chart");
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Pie));
    assert_eq!(res(&r).chart.widget().data().title, "Hits");

    r.run_to_end("SELECT ts, host, n FROM hits;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    press_control(&mut r, StripHit::Kind);
    r.menu_pick("Column chart");
    more_menu(&mut r);
    r.menu_pick("Write the chart into the query");
    let text = r.active_editor_mut().text();
    assert!(text.starts_with("SELECT ts, host, n FROM hits;\n-- render columnchart"), "{text}");
    assert_eq!(text.lines().count(), 2, "{text}");
    // Written again: the comment is replaced, not added to.
    more_menu(&mut r);
    r.menu_pick("Write the chart into the query");
    assert_eq!(r.active_editor_mut().text(), text);

    // The grid for the tab's results, yet the hint opens the chart.
    r.key(NamedKey::F4, NONE);
    assert!(!r.tab().chart().on);
    r.run_to_end(&text);
    assert!(res(&r).chart.shown());
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Column));
    assert!(res(&r).set.render().is_some());
}

/// Where the kind asked for does not draw, the pane offers the kinds that do as buttons.
#[test]
fn the_empty_chart_offers_the_kinds_that_fit() {
    let Some(mut r) = hits() else { return };
    r.run_to_end(PER_HOST);
    r.focus(Focus::Results);
    r.set_render(Some(Render { visualization: "timechart".into(), ..Render::default() }));
    let Some(Empty::NoChart { kinds, .. }) = res(&r).chart.empty() else { panic!("{:?}", res(&r).chart.empty()) };
    assert_eq!(kinds.first(), Some(&Kind::Column), "{kinds:?}");
    click_pane(&mut r, PaneHit::Kind(Kind::Column));
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Column));
    assert_eq!(res(&r).chart.empty(), None);
}

/// Ctrl+click on a column filters the result by its category; the filter finds the text in any
/// column, which the status bar says.
#[test]
fn a_ctrl_click_filters_by_the_category() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT host, SUM(n) AS n FROM hits GROUP BY host ORDER BY host;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Column));
    let p = PointRef { series: 0, index: 1 };
    let (x, y) = res(&r).chart.widget().point_position(p).expect("drawn");
    let (x, y) = (x, y + 4.0);
    r.send(Input::PointerMove { x, y });
    r.send(Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: M::CONTROL });
    r.send(Input::Release { x, y, button: MouseButton::Left });
    assert_eq!(res(&r).filter_text(), "b");
    assert!(r.notice().is_some_and(|n| n.contains("any column")), "{:?}", r.notice());
    r.pump_now();
    assert_eq!(series(&r), ["n"]);
    assert_eq!(res(&r).chart.widget().data().series[0].ys, [15.0], "b alone");
}

/// The legend's figure opens a menu of the figures; the ⋯ menu draws a reference line.
#[test]
fn the_figure_menu_and_a_reference_line() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    let row = res(&r).chart.widget().legend_row(0).expect("a legend");
    let (x, y) = clickable(&r, |p, x, y| x > p.right() && y < row.y).expect("the legend's figure");
    r.click(x, y, MouseButton::Left);
    let labels: Vec<String> = r.menu_entries().into_iter().map(|it| it.label).collect();
    let offered: Vec<String> = res(&r).chart.widget().figures().into_iter().map(|(_, name)| name.to_string()).collect();
    assert_eq!(labels, offered);
    r.menu_pick("Max");
    assert_eq!(res(&r).chart.widget().figure(), Figure::Max);

    more_menu(&mut r);
    r.menu_pick("Line at P95");
    assert_eq!(res(&r).chart.widget().reference(), Some(Reference::P95));
    more_menu(&mut r);
    r.menu_pick("No reference line");
    assert_eq!(res(&r).chart.widget().reference(), None);
    // A value typed in; a word is not one, and leaves the line as it was.
    more_menu(&mut r);
    r.menu_pick("Line at a value…");
    r.type_text("4,5");
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal());
    assert_eq!(res(&r).chart.widget().reference(), Some(Reference::Value(4.5)));
    more_menu(&mut r);
    r.menu_pick("Line at a value…");
    r.key(NamedKey::End, NONE);
    r.type_text("x");
    r.key(NamedKey::Enter, NONE);
    assert_eq!(r.notice(), Some("Not a number: \"4.5x\""));
    assert_eq!(res(&r).chart.widget().reference(), Some(Reference::Value(4.5)));
}

/// A click on x's title over times offers UTC and local time; the ⋯ menu has both too.
#[test]
fn times_in_utc_or_local_time() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    assert!(!res(&r).chart.widget().local_time(), "UTC first");
    let (x, y) = clickable(&r, |p, x, y| y > p.bottom() && x > p.x).expect("x's title");
    r.click(x, y, MouseButton::Left);
    assert_eq!(menu_item(&r, "UTC"), Some((true, Some(true))));
    r.menu_pick("Local time");
    assert!(res(&r).chart.widget().local_time());
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Times in local time"), Some((true, Some(true))));
    r.menu_pick("Times in UTC");
    assert!(!res(&r).chart.widget().local_time());
}

/// Hundreds of categories fold their small ones into Other, which the title line says; the
/// ⋯ menu shows every one, and orders them.
#[test]
fn small_categories_fold_into_other() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM c WHERE i < 600) SELECT 'k' || i AS k, i AS n FROM c;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    assert_eq!(res(&r).chart.drawn().map(|d| d.0), Some(Kind::Column));
    assert!(res(&r).chart.folded() > 0);
    let d = res(&r).chart.widget().data();
    assert!(d.other && d.series[0].xs.len() < 600, "{}", d.series[0].xs.len());
    assert!(d.note.contains("Other"), "{}", d.note);
    more_menu(&mut r);
    r.menu_pick("Show every category");
    assert_eq!(res(&r).chart.widget().data().series[0].xs.len(), 600);
    assert_eq!(res(&r).chart.folded(), 0);
    more_menu(&mut r);
    r.menu_pick("Largest first");
    assert_eq!(res(&r).chart.drawn_chart().map(|c| c.categories[0].clone()), Some("k600".to_string()));
}

/// The same statement run again: its chart can draw the run before under it.
#[test]
fn compare_with_the_run_before() {
    let Some(mut r) = hits() else { return };
    r.key(NamedKey::F4, NONE);
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Compare with the run before"), None, "no run before");
    r.key(NamedKey::Escape, NONE);
    r.run_to_end("SELECT ts, host, n FROM hits;");
    r.run_to_end("SELECT ts, host, n FROM hits;");
    more_menu(&mut r);
    r.menu_pick("Compare with the run before");
    assert!(res(&r).chart.widget().has_previous());
    assert!(res(&r).chart.comparing());
}

/// Save the picture as SVG writes the chart as shapes and text to an .svg file.
#[test]
fn save_the_picture_as_svg() {
    let Some(mut r) = hits() else { return };
    let d = r.dir.path().to_path_buf();
    r.key(NamedKey::F4, NONE);
    more_menu(&mut r);
    r.menu_pick("Save the picture as SVG…");
    let p = r.modal::<PathPrompt>();
    assert!(p.text().ends_with(".svg"), "{}", p.text());
    r.modal_mut::<PathPrompt>().set_text(&d.join("hits").display().to_string());
    r.key(NamedKey::Enter, NONE);
    assert!(r.no_modal(), "{:?}", r.notice());
    let svg = std::fs::read_to_string(d.join("hits.svg")).unwrap();
    assert!(svg.contains("<svg"), "{}", &svg[..svg.len().min(200)]);
}

/// The setup's roles are one at a time: a column picked as a value names series no longer, as
/// one picked as x is a value no longer. The keyboard works the setup: Tab and the arrows move
/// a focus ring over what can be pressed, Space presses it, Enter on Done closes, Esc closes.
#[test]
fn the_setup_keeps_roles_apart_and_works_by_the_keyboard() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT ts, n, n % 2 AS odd FROM hits;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    press_control(&mut r, StripHit::Setup);
    let odd = 2;
    // Both numbers are values at first; `odd` out of them, it names the series.
    assert_eq!(r.setup_model().unwrap().ys, [1, odd]);
    r.setup_press(SetupHit::Y(odd));
    assert_eq!(r.setup_model().unwrap().ys, [1]);
    r.setup_press(SetupHit::Series(odd));
    let m = r.setup_model().unwrap();
    assert_eq!((m.ys.clone(), m.series.clone()), (vec![1], vec![odd]), "{m:?}");
    r.setup_press(SetupHit::Y(odd));
    let m = r.setup_model().unwrap();
    assert_eq!((m.ys.clone(), m.series.clone()), (vec![1, odd], vec![]), "a value, and no longer a series: {m:?}");

    // The keys: nothing has the ring until a key moves it.
    assert_eq!(r.setup_focus(), None);
    r.key(NamedKey::Tab, NONE);
    let first = r.setup_focus().expect("Tab puts the ring on the first");
    assert!(matches!(first, SetupHit::X(_)), "{first:?}");
    r.key(NamedKey::ArrowDown, NONE);
    assert!(matches!(r.setup_focus(), Some(SetupHit::Y(_))), "{:?}", r.setup_focus());
    // On the value `odd`, Space takes it out of the values again.
    while r.setup_focus() != Some(SetupHit::Y(odd)) {
        r.key(NamedKey::ArrowRight, NONE);
    }
    r.key(NamedKey::Space, NONE);
    assert_eq!(r.setup_model().unwrap().ys, [1]);
    assert!(r.setup_open(), "Space leaves it open");
    r.key(NamedKey::Tab, M::SHIFT);
    assert_ne!(r.setup_focus(), Some(SetupHit::Y(odd)), "Shift+Tab goes back");
    for _ in 0..30 {
        if r.setup_focus() == Some(SetupHit::Done) {
            break;
        }
        r.key(NamedKey::Tab, NONE);
    }
    assert_eq!(r.setup_focus(), Some(SetupHit::Done));
    r.key(NamedKey::Enter, NONE);
    assert!(!r.setup_open(), "Enter on Done closes");
    press_control(&mut r, StripHit::Setup);
    r.key(NamedKey::Escape, NONE);
    assert!(!r.setup_open());
}

/// A pie chart draws one value column: a value chip picks it in the place of the one before
/// (added after it, it would be left out and the chips would not change), and the pie draws it.
#[test]
fn a_pies_value_chip_picks_its_one_column() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT host, SUM(n) AS n, COUNT(*) AS c FROM hits GROUP BY host;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    press_control(&mut r, StripHit::Kind);
    r.menu_pick("Pie chart");
    press_control(&mut r, StripHit::Setup);
    let (n, c) = (1, 2);
    let m = r.setup_model().unwrap();
    assert!(m.one_value, "{m:?}");
    assert_eq!(m.ys, [n]);
    r.setup_press(SetupHit::Y(c));
    assert_eq!(r.setup_model().unwrap().ys, [c], "c in the place of n");
    let drawn = res(&r).chart.drawn_chart().unwrap();
    assert_eq!(drawn.y_columns, [c]);
    assert!(drawn.notes.iter().all(|n| !n.contains("left out")), "{:?}", drawn.notes);
    // The column that is the pie's stays: a pie needs one.
    r.setup_press(SetupHit::Y(c));
    assert_eq!(r.setup_model().unwrap().ys, [c]);
    r.setup_press(SetupHit::Y(n));
    assert_eq!(r.setup_model().unwrap().ys, [n]);
    assert_eq!(res(&r).chart.drawn_chart().unwrap().y_columns, [n]);
}

/// An MCP tab's query is the agent's: its chart setup has no "Write into the query", the chart's
/// menu no "Write the chart into the query", and asked for all the same, nothing is written.
#[test]
fn an_mcp_tabs_chart_is_not_written_into_its_query() {
    use super::mcp::{MCP_CONNECTIONS, grant};
    let Some(mut r) = Rig::builder().connections(MCP_CONNECTIONS).mcp("/home/me/shop").scripted() else { return };
    grant(&mut r, "Shop dev", "dev");
    assert!(r.tab().is_mcp());
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    press_control(&mut r, StripHit::Setup);
    assert!(!r.setup_model().unwrap().can_write);
    assert_eq!(r.setup_rect(SetupHit::Write), None);
    let before = r.active_editor_mut().text();
    r.setup_press(SetupHit::Write);
    assert_eq!(r.active_editor_mut().text(), before);
    assert!(r.notice().is_some_and(|n| n.starts_with("An MCP tab's query")), "{:?}", r.notice());
    r.key(NamedKey::Escape, NONE);
    more_menu(&mut r);
    assert_eq!(menu_item(&r, "Write the chart into the query"), None);
}

/// Two statements on one line: the chart written for the first goes on a line of its own after
/// its `;`, which the second does not read; the next run draws the first so, the second as it
/// would anyway.
#[test]
fn a_hint_for_the_first_of_two_statements_on_a_line_is_its_own() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT host, n FROM hits; SELECT ts, n FROM hits;");
    r.show_result(0);
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    press_control(&mut r, StripHit::Kind);
    r.menu_pick("Pie chart");
    more_menu(&mut r);
    r.menu_pick("Write the chart into the query");
    let text = r.active_editor_mut().text();
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("SELECT host, n FROM hits;"), "{text}");
    assert!(lines.next().is_some_and(|l| l.starts_with("-- render piechart")), "{text}");
    assert_eq!(lines.next(), Some("SELECT ts, n FROM hits;"), "{text}");
    // Written again: the same.
    more_menu(&mut r);
    r.menu_pick("Write the chart into the query");
    assert_eq!(r.active_editor_mut().text(), text);
    r.run_to_end(&text);
    assert!(r.tab().results()[0].set.render().is_some(), "the first reads it");
    assert!(r.tab().results()[1].set.render().is_none(), "the second does not");
}

/// Ctrl+Enter on a statement whose hint stands on the comment line after it, where "Write the
/// chart into the query" puts it, reads the hint as "run all" does: Ctrl+Enter sends the
/// statement without that line, and the hint is read in the editor's text around it.
#[test]
fn ctrl_enter_reads_the_hint_after_the_statement() {
    let Some(mut r) = hits() else { return };
    r.focus(Focus::Editor);
    let text = "SELECT host, SUM(n) AS n FROM hits GROUP BY host;\n-- render piechart\n";
    r.set_sql(text);
    r.key(NamedKey::Home, M::CONTROL);
    let before = r.tab().run_id();
    r.key(NamedKey::Enter, M::CONTROL);
    r.pump_until("the run to start", move |r| r.tab().run_id() != before);
    r.wait_run();
    let read = r.tab().results()[0].set.render().map(|x| x.visualization.clone());
    // Run all reads it.
    r.run_to_end(text);
    let all = r.tab().results()[0].set.render().map(|x| x.visualization.clone());
    assert_eq!((read, all), (Some("piechart".to_string()), Some("piechart".to_string())));
}

/// "Write the chart into the query" after the text changed since the run: the statement is
/// found among the text's own statements, never as its text inside a string; where it is no
/// statement any more, or the comment would land in a comment the text ends in, nothing is
/// written and the notice says why.
#[test]
fn writing_the_chart_finds_its_statement_not_its_text_in_a_string() {
    let Some(mut r) = hits() else { return };
    r.run_to_end("SELECT host, n FROM hits;");
    r.focus(Focus::Results);
    r.key(NamedKey::F4, NONE);
    let write = |r: &mut Rig, text: &str| {
        r.set_sql(text);
        more_menu(r);
        r.menu_pick("Write the chart into the query");
        r.active_editor_mut().text()
    };
    let moved = "SELECT 'SELECT host, n FROM hits' AS q;\nSELECT host, n FROM hits;";
    let written = write(&mut r, moved);
    let lines: Vec<_> = written.lines().collect();
    assert_eq!(lines[..2], ["SELECT 'SELECT host, n FROM hits' AS q;", "SELECT host, n FROM hits;"], "{written}");
    assert!(lines.get(2).is_some_and(|l| l.starts_with("-- render ")), "{written}");

    let changed = "SELECT 'SELECT host, n FROM hits' AS q;\nSELECT host, n FROM hits WHERE n > 0;";
    assert_eq!(write(&mut r, changed), changed, "not into the string");
    assert!(r.notice().is_some_and(|n| n.starts_with("The statement changed")), "{:?}", r.notice());

    let open = "SELECT host, n FROM hits; /* not closed";
    assert_eq!(write(&mut r, open), open);
    assert!(r.notice().is_some_and(|n| n.starts_with("The chart's comment would change what runs")), "{:?}", r.notice());
}

use std::sync::Arc;
use std::time::Instant;

use super::*;
use crate::results::{BACKGROUND_ROWS, ResultOrigin, ResultView};
use kvero_core::driver::ColumnKind;
use kvero_core::result::chart::{Axis, Legend, Render, build};
use kvero_core::result::{ChunkBuilder, ResultState};
use kvero_ui::widgets::chart::{ChartKind, Stacking as Stack, XScale, axis};

/// A complete result of `columns` and `rows`, each cell text (`None` for NULL) or a number, as
/// its column's kind says: numbers are given as text and pushed as integers or floats.
fn result(columns: &[(&str, ColumnKind)], rows: &[&[Option<&str>]]) -> ResultSet {
    let mut set = ResultSet::new(columns.iter().map(|(n, k)| Column::new(*n, "", *k)).collect());
    let mut b = ChunkBuilder::new(columns.len());
    for row in rows {
        for (cell, (_, kind)) in row.iter().zip(columns) {
            match (cell, kind) {
                (None, _) => b.push_null(),
                (Some(v), ColumnKind::Integer) => b.push_i64(v.parse().unwrap()),
                (Some(v), ColumnKind::Float) => b.push_f64(v.parse().unwrap()),
                (Some(v), _) => b.push_text(v),
            }
        }
        b.end_row();
    }
    if let Some(c) = b.take() {
        set.push(c);
    }
    set.set_state(ResultState::Complete);
    set
}

/// Requests per host over three hours: a time x, a series per host, one y column.
fn per_host() -> ResultSet {
    result(
        &[("ts", ColumnKind::Timestamp), ("host", ColumnKind::Text), ("n", ColumnKind::Integer)],
        &[
            &[Some("2026-12-03 10:00:00"), Some("a"), Some("5")],
            &[Some("2026-12-03 08:00:00"), Some("a"), Some("3")],
            &[Some("2026-12-03 08:00:00"), Some("b"), Some("7")],
            &[Some("2026-12-03 09:00:00"), Some("b"), None],
        ],
    )
}

const HOUR: f64 = 3600.0 * 1e7;

/// A time x: lines over times from the earliest, a series per host in the order they come,
/// gaps as NaN, the axes named after the x column and the one y column (the legend names the
/// hosts), and the points in core's order, so the widget's point is core's point.
#[test]
fn a_time_chart_as_the_widget_draws_it() {
    let set = per_host();
    let c = build(&set, None, Choice::default()).unwrap();
    assert_eq!(c.kind, Kind::Time);
    let d = data_of(&c, set.columns(), &[]);
    assert_eq!(d.kind, ChartKind::Line);
    assert_eq!(d.x, XScale::Time { base: axis::ticks_of(2026, 12, 3, 8, 0, 0) });
    assert_eq!(d.series.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    assert_eq!(d.series[0].xs, [0.0, 2.0 * HOUR], "sorted by x");
    assert_eq!(d.series[0].ys, [3.0, 5.0]);
    assert_eq!(d.series[1].xs, [0.0, HOUR]);
    assert!(d.series[1].ys[0] == 7.0 && d.series[1].ys[1].is_nan(), "a NULL is a gap");
    assert_eq!((d.x_title.as_str(), d.y_title.as_str(), d.title.as_str()), ("ts", "n", "n by ts, per host"), "the heading from the columns");
    assert!(d.legend_visible && d.note.is_empty());
    for (s, ds) in c.series.iter().zip(&d.series) {
        assert_eq!(s.points.iter().map(|p| p.x).collect::<Vec<_>>(), ds.xs);
    }
}

/// A text x gives a column chart over categories in the order they come; a number x a line
/// chart over numbers; with one series and no series column, the legend names the y column, so
/// the y axis has no title.
#[test]
fn text_and_number_x() {
    let set = result(&[("city", ColumnKind::Text), ("orders", ColumnKind::Integer)], &[&[Some("Zürich"), Some("3")], &[Some("Kraków"), Some("1")]]);
    let c = build(&set, None, Choice::default()).unwrap();
    let d = data_of(&c, set.columns(), &[]);
    assert_eq!((c.kind, d.kind), (Kind::Column, ChartKind::Column));
    assert_eq!(d.x, XScale::Category(vec!["Zürich".into(), "Kraków".into()]));
    assert_eq!(d.series[0].xs, [0.0, 1.0]);
    assert_eq!((d.series[0].label.as_str(), d.y_title.as_str()), ("orders", ""));

    let set = result(&[("x", ColumnKind::Float), ("y", ColumnKind::Integer)], &[&[Some("2.5"), Some("1")], &[Some("1"), Some("4")]]);
    let c = build(&set, None, Choice::default()).unwrap();
    let d = data_of(&c, set.columns(), &[]);
    assert_eq!((c.kind, d.kind, &d.x), (Kind::Line, ChartKind::Line, &XScale::Number));
    assert_eq!((d.series[0].xs.clone(), d.series[0].ys.clone()), (vec![1.0, 2.5], vec![4.0, 1.0]));
}

/// Every kind as the widget's: a time chart and a line chart are lines; the others as they are.
/// A pie's slices are named by its first column also when that holds numbers. Stacking goes
/// over as asked.
#[test]
fn kinds_and_stacking() {
    let set = result(
        &[("x", ColumnKind::Integer), ("y", ColumnKind::Integer), ("z", ColumnKind::Integer)],
        &[&[Some("1"), Some("2"), Some("3")], &[Some("2"), Some("4"), Some("1")]],
    );
    let want = [
        (Kind::Line, ChartKind::Line),
        (Kind::Area, ChartKind::Area),
        (Kind::Column, ChartKind::Column),
        (Kind::Bar, ChartKind::Bar),
        (Kind::Scatter, ChartKind::Scatter),
        (Kind::Pie, ChartKind::Pie),
    ];
    for (kind, widget) in want {
        let c = build(&set, None, Choice { kind: Some(kind), stacking: Some(Stacking::Stacked100), ..Choice::default() }).unwrap();
        let d = data_of(&c, set.columns(), &[]);
        assert_eq!(d.kind, widget, "{kind:?}");
        let stacked = if kind.stacks() { Stack::Stacked100 } else { Stack::Unstacked };
        assert_eq!(d.stacking, stacked, "{kind:?}");
        if kind == Kind::Pie {
            assert_eq!(d.x, XScale::Category(vec!["1".into(), "2".into()]));
            assert_eq!(d.series.len(), 1);
            assert_eq!(d.series[0].ys, [2.0, 4.0]);
        } else {
            assert_eq!(d.x, XScale::Number, "{kind:?}");
            assert_eq!(d.series.len(), 2, "{kind:?}");
        }
    }
    let c = build(&set, None, Choice { kind: Some(Kind::Column), stacking: Some(Stacking::Stacked), ..Choice::default() }).unwrap();
    assert_eq!(data_of(&c, set.columns(), &[]).stacking, Stack::Stacked);
}

/// What the query asks for: its title, the axes' titles, the legend hidden, the y range, a log
/// scale; core's notes and the app's after them on one line.
#[test]
fn render_properties_and_notes() {
    let mut set = per_host();
    let render = Render {
        visualization: "timechart".into(),
        title: Some("Requests".into()),
        x_title: Some("When".into()),
        y_title: Some("How many".into()),
        legend: Some(Ok(Legend::Hidden)),
        y_min: Some(0.0),
        y_max: Some(10.0),
        y_axis: Some(Ok(Axis::Log)),
        ..Render::default()
    };
    set.set_render(Some(Arc::new(render)));
    let c = build(&set, None, Choice::default()).unwrap();
    let d = data_of(&c, set.columns(), &["The result stopped early.".to_string()]);
    assert_eq!((d.title.as_str(), d.x_title.as_str(), d.y_title.as_str()), ("Requests", "When", "How many"));
    assert!(!d.legend_visible);
    assert_eq!((d.y_min, d.y_max), (Some(0.0), Some(10.0)));
    assert_eq!((d.x_log, d.y_log), (false, true));
    assert_eq!(d.note, "The result stopped early.");
}

/// The data as TSV: x, then a column per series, a line per x in its order; a series with two
/// points at one x takes two lines there, a gap is an empty cell; times in full, in UTC.
/// With the names first on request, quoted where a spreadsheet needs it.
#[test]
fn the_data_as_tsv() {
    let set = per_host();
    let c = build(&set, None, Choice::default()).unwrap();
    let (tsv, lines) = chart_tsv(&c, true).unwrap();
    assert_eq!(tsv, "ts\ta\tb\n2026-12-03 08:00:00\t3\t7\n2026-12-03 09:00:00\t\t\n2026-12-03 10:00:00\t5\t\n");
    assert_eq!(lines, 3);

    let set = result(&[("x", ColumnKind::Float), ("y", ColumnKind::Float)], &[&[Some("1"), Some("0.5")], &[Some("2"), Some("4")], &[Some("1"), Some("1.25")]]);
    let c = build(&set, None, Choice { kind: Some(Kind::Scatter), stacking: None, ..Choice::default() }).unwrap();
    assert_eq!(chart_tsv(&c, false), Ok(("1\t0.5\n1\t1.25\n2\t4\n".to_string(), 3)));

    let set = result(&[("name", ColumnKind::Text), ("n", ColumnKind::Integer)], &[&[Some("tab\there"), Some("2")], &[Some("x"), Some("1")]]);
    let c = build(&set, None, Choice { kind: Some(Kind::Pie), stacking: None, ..Choice::default() }).unwrap();
    assert_eq!(chart_tsv(&c, true).unwrap().0, "name\tn\n\"tab\there\"\t2\nx\t1\n");
}

/// A series per row makes as many lines as columns: past [`TSV_CELLS`] nothing is built, and
/// what the copy would have been is said instead.
#[test]
fn a_sparse_chart_is_too_large_to_copy() {
    let texts: Vec<[String; 2]> = (0..4000).map(|i| [format!("2026-12-03 {:02}:{:02}:{:02}", i / 3600, i / 60 % 60, i % 60), format!("host {i}")]).collect();
    let rows: Vec<Vec<Option<&str>>> = texts.iter().map(|[ts, host]| vec![Some(ts.as_str()), Some(host.as_str()), Some("1")]).collect();
    let rows: Vec<&[Option<&str>]> = rows.iter().map(Vec::as_slice).collect();
    let set = result(&[("ts", ColumnKind::Timestamp), ("host", ColumnKind::Text), ("n", ColumnKind::Integer)], &rows);
    let c = build(&set, None, Choice::default()).unwrap();
    assert_eq!(c.series.len(), 4000);
    assert_eq!(chart_tsv(&c, false), Err(TooLarge { lines: 4000, columns: 4001 }));
}

/// The view of a result: hidden until F4, the tab's charts or a render hint open it; it waits
/// for a paused result, saying so; grouped once for the rows the filter lets through (not again
/// for the same ones); the tab's kind tried first, the default where it does not fit; and the
/// point under the crosshair is the row it came from.
#[test]
fn the_view_follows_the_result() {
    let mut set = per_host();
    set.set_state(ResultState::Paused);
    let mut r = ResultView::new(set, ResultOrigin::of_sql("SELECT …"));
    assert!(!r.sync_chart(TabChart::default(), false) && !r.chart.shown());
    r.chart.show(true);
    r.sync_chart(TabChart::default(), false);
    assert!(r.chart.widget().message().unwrap().starts_with("Paused at 4 rows: a chart draws every row."), "{:?}", r.chart.widget().message());
    assert!(r.chart.built().is_none());
    r.sync_chart(TabChart::default(), true);
    assert!(r.chart.widget().message().unwrap().starts_with("Loading"), "{:?}", r.chart.widget().message());

    r.set.set_state(ResultState::Complete);
    assert!(r.sync_chart(TabChart::default(), false));
    assert_eq!(r.chart.widget().message(), None);
    assert_eq!(r.chart.drawn(), Some((Kind::Time, Stacking::Unstacked)));
    assert!(!r.sync_chart(TabChart::default(), false), "nothing changed: not grouped again");
    // Left, Right: the first point of the first series is row 1 (08:00, host a, n = 3).
    r.chart.widget.step(1);
    assert_eq!(r.chart.selected_cell(), Some((1, 2)));
    r.chart.widget.step(1);
    assert_eq!(r.chart.selected_cell(), Some((0, 2)));
    r.chart.widget.step_series(1);
    assert_eq!(r.chart.selected_cell(), Some((2, 2)), "host b at 08:00, the nearer of its points with a value");

    // The filter: host b's rows only.
    r.filter.set_text("b");
    r.filter_changed(Instant::now());
    r.sync_chart(TabChart::default(), false);
    let d = r.chart.widget().data();
    assert_eq!(d.series.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["b"]);

    // The tab's kind first; a kind that does not fit gives the default.
    r.clear_filter();
    r.sync_chart(TabChart { on: true, kind: Some(Kind::Scatter), split: false, ..Default::default() }, false);
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Scatter));
    // A pie takes its sizes from the second column, which holds text here.
    r.sync_chart(TabChart { on: true, kind: Some(Kind::Pie), split: false, ..Default::default() }, false);
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Time));
    let text = result(&[("city", ColumnKind::Text), ("n", ColumnKind::Integer)], &[&[Some("a"), Some("1")]]);
    let mut t = ResultView::new(text, ResultOrigin::of_sql(""));
    t.sync_chart(TabChart { on: true, kind: Some(Kind::Time), split: false, ..Default::default() }, false);
    assert!(t.chart.shown(), "the tab's charts open it");
    assert_eq!(t.chart.drawn().map(|d| d.0), Some(Kind::Column), "no time column: the default kind");
    // The user's pick is the result's own, and an error says what is missing.
    t.chart.pick_kind(Kind::Time);
    t.sync_chart(TabChart::default(), false);
    assert!(t.chart.widget().message().unwrap().starts_with("This result has no time column"), "{:?}", t.chart.widget().message());
    assert!(t.chart.tsv(false).is_none());

    // Enter: the grid again, its cursor going to the point's row (in the view's order).
    r.chart.widget.home();
    assert!(r.chart_to_grid());
    assert!(!r.chart.shown());
    assert!(r.chart.to_grid.is_some());
}

/// A render hint opens the result as its chart, a hint of `table` as the grid, the tab's
/// charts notwithstanding; once the user chose, a hint coming later changes nothing.
#[test]
fn a_render_hint_opens_its_chart() {
    let hinted = |visualization: &str| {
        let mut set = per_host();
        set.set_render(Some(Arc::new(Render { visualization: visualization.into(), ..Render::default() })));
        ResultView::new(set, ResultOrigin::of_sql(""))
    };
    let mut r = hinted("columnchart");
    r.sync_chart(TabChart::default(), false);
    assert!(r.chart.shown());
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Column));
    // The tab's kind does not count against a hint.
    let mut r = hinted("barchart");
    r.sync_chart(TabChart { on: true, kind: Some(Kind::Line), split: false, ..Default::default() }, false);
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Bar));
    let mut r = hinted("table");
    r.sync_chart(TabChart { on: true, kind: None, split: false, ..Default::default() }, false);
    assert!(!r.chart.shown());

    let mut r = ResultView::new(per_host(), ResultOrigin::of_sql(""));
    r.chart.show(false);
    r.sync_chart(TabChart::default(), false);
    r.set.set_render(Some(Arc::new(Render { visualization: "barchart".into(), ..Render::default() })));
    r.sync_chart(TabChart::default(), false);
    assert!(!r.chart.shown(), "the user chose the grid");
}

/// A complete result of `rows` rows, too many to group on the window thread: x counting up,
/// y the remainder of x by 13.
fn large(rows: u64) -> ResultSet {
    let mut set = ResultSet::new(vec![Column::new("x", "", ColumnKind::Integer), Column::new("y", "", ColumnKind::Integer)]);
    let mut b = ChunkBuilder::new(2);
    for i in 0..rows as i64 {
        b.push_i64(i);
        b.push_i64(i % 13);
        b.end_row();
        if b.is_full() {
            set.push(b.take().unwrap());
        }
    }
    if let Some(c) = b.take() {
        set.push(c);
    }
    set.set_state(ResultState::Complete);
    set
}

/// Polls `r` until its chart's thread answers.
fn chart_answer(r: &mut ResultView) {
    let until = Instant::now() + std::time::Duration::from_secs(30);
    while !r.poll_view(Instant::now()) {
        assert!(Instant::now() < until, "the chart's thread answers");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A large result is grouped on a thread of its own: meanwhile the chart says so and the status
/// bar's work names it; then it draws, and the same rows are not grouped again.
#[test]
fn a_large_result_is_grouped_off_the_window_thread() {
    let rows = BACKGROUND_ROWS + 10;
    let mut r = ResultView::new(large(rows), ResultOrigin::of_sql(""));
    r.chart.show(true);
    assert!(r.sync_chart(TabChart::default(), false));
    assert!(r.chart.working());
    assert_eq!(r.view_work(), Some("charting…"));
    assert!(r.chart.widget().message().unwrap().starts_with("Grouping 50,010 rows"), "{:?}", r.chart.widget().message());
    chart_answer(&mut r);
    assert!(!r.chart.working() && r.view_work().is_none());
    assert_eq!(r.chart.widget().message(), None);
    assert_eq!(r.chart.drawn(), Some((Kind::Line, Stacking::Unstacked)));
    assert_eq!(r.chart.widget().data().series[0].xs.len(), rows as usize);
    assert!(!r.sync_chart(TabChart::default(), false), "grouped for these rows already");
    assert!(!r.chart.working());
}

/// Grouping that ends without a chart (its work panicked, in a debug build) says so in place
/// of the chart drawn before, which was for other rows, and does not wait for ever. The same
/// rows are not grouped again at once; other rows, or another chart of them, are.
#[test]
fn grouping_that_fails_says_so_and_is_not_asked_again() {
    let mut r = ResultView::new(large(BACKGROUND_ROWS + 10), ResultOrigin::of_sql(""));
    r.chart.show(true);
    r.sync_chart(TabChart::default(), false);
    chart_answer(&mut r);
    assert!(r.chart.drawn().is_some());
    r.chart.grouping.threads = Latest::new("test", Threads::EachAsk, |_: GroupAsk, _: &dyn Fn() -> bool| None);
    r.chart.pick_stacking(Stacking::Stacked);
    assert!(r.sync_chart(TabChart::default(), false));
    assert!(r.chart.working());
    chart_answer(&mut r);
    assert!(!r.chart.working() && r.view_work().is_none());
    assert_eq!(r.chart.empty(), Some(&Empty::NotGrouped("50,010".into())));
    assert_eq!(r.chart.drawn(), None, "the chart of the rows before is gone");
    assert!(!r.poll_view(Instant::now()), "the window looks again, every frame");
    assert!(!r.sync_chart(TabChart::default(), false), "not asked again for the same");
    assert!(!r.chart.working());
    r.chart.pick_stacking(Stacking::Stacked100);
    assert!(r.sync_chart(TabChart::default(), false));
    assert!(r.chart.working(), "another chart of the rows is asked for");
    chart_answer(&mut r);
    r.chart.pick_stacking(Stacking::Stacked);
    r.sync_chart(TabChart::default(), false);
    assert!(r.chart.working(), "the one that failed is asked for again once another was");
}

/// A series keeps its colour when the filter leaves others out: the colours go by the legend of
/// the whole result, grouped beside the filtered chart when that was never drawn, else learnt
/// from it. The menu's log scale stays over the filter. A zoom over times is whole seconds, from
/// the second its start falls in to the one after its end.
#[test]
fn colours_log_and_zoom_over_the_filter() {
    let colours = |r: &ResultView| r.chart.widget().data().colors.clone();
    let mut r = ResultView::new(per_host(), ResultOrigin::of_sql(""));
    r.chart.show(true);
    r.filter.set_text("b");
    r.filter_changed(Instant::now());
    r.sync_chart(TabChart::default(), false);
    assert_eq!(r.chart.widget().data().series.len(), 1);
    assert_eq!(colours(&r), [1], "host b is the whole result's second series");
    r.clear_filter();
    r.sync_chart(TabChart::default(), false);
    assert_eq!(colours(&r), [0, 1]);
    assert!(r.chart.toggle_log_y());
    r.filter.set_text("a");
    r.filter_changed(Instant::now());
    r.sync_chart(TabChart::default(), false);
    assert_eq!(colours(&r), [0]);
    assert!(r.chart.widget().y_log(), "the menu's log scale stays over the filter");
    assert!(!r.chart.toggle_log_y() && !r.chart.widget().y_log());
    // A name the whole result's legend does not have takes the places after it.
    let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(colors(&names(&["c", "a", "d"]), &names(&["a", "b"])), [2, 0, 3]);

    // Host a's points are at 08:00 and 10:00; zoomed into 08:30:00.25 to a tick past 09:00.
    assert_eq!(r.chart.zoomed_range(), None, "not zoomed");
    assert!(r.chart.widget_mut().zoom_to(0.5 * HOUR + 2.5e6, HOUR + 1.0));
    let range = r.chart.zoomed_range().expect("zoomed over times");
    assert_eq!(range, AbsoluteRange::parse("2026-12-03T08:30:00Z/2026-12-03T09:00:01Z").unwrap());
    assert_eq!(range.label(), "2026-12-03 08:30:00 – 2026-12-03 09:00:01 UTC");
    // Zoomed into less than a second (within the zoom before): a second.
    assert!(r.chart.widget_mut().zoom_to(0.5 * HOUR + 3e6, 0.5 * HOUR + 3e6 + 1.0));
    assert_eq!(r.chart.zoomed_range(), AbsoluteRange::parse("2026-12-03T08:30:00Z/2026-12-03T08:30:01Z"));
    // Numbers along x: no times to zoom into.
    let set = result(&[("x", ColumnKind::Integer), ("y", ColumnKind::Integer)], &[&[Some("1"), Some("1")], &[Some("9"), Some("2")]]);
    let mut n = ResultView::new(set, ResultOrigin::of_sql(""));
    n.chart.show(true);
    n.sync_chart(TabChart::default(), false);
    assert!(n.chart.widget_mut().zoom_to(2.0, 5.0));
    assert_eq!(n.chart.zoomed_range(), None);
}

/// One time, at the start of the year 1 (.NET's `DateTime.MinValue`) or the end of 9999
/// (`MaxValue`): the axis pads it by an hour either side, so a zoom reaches past what
/// `UtcTime` holds. The zoomed range stays within it, its end after its start, so that as the
/// tab's range it reads back from the session and the history.
#[test]
fn a_zoom_past_the_year_1_or_9999_stays_within_utc_time() {
    use kvero_core::driver::TimeRange;
    for (when, lo, hi) in [("0001-01-01 00:30:00", -HOUR, 0.0), ("9999-12-31 23:30:00", 0.0, HOUR), ("0001-01-01 00:00:00", -HOUR, -0.5 * HOUR)] {
        let set = result(&[("ts", ColumnKind::Timestamp), ("n", ColumnKind::Integer)], &[&[Some(when), Some("5")]]);
        let mut r = ResultView::new(set, ResultOrigin::of_sql(""));
        r.chart.show(true);
        r.sync_chart(TabChart::default(), false);
        assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Time));
        assert!(r.chart.widget_mut().zoom_to(lo, hi));
        let range = r.chart.zoomed_range().expect("zoomed over times");
        assert!(UtcTime::MIN <= range.start && range.start < range.end && range.end <= UtcTime::MAX, "{when}: {:?} to {:?}", range.start, range.end);
        let key = TimeRange::Between(range).key();
        assert_eq!(TimeRange::parse(&key), Some(TimeRange::Between(range)), "{when}: {key} reads back");
    }
}

/// A result of `n` rows: a text of distinct values (an order's customer), a number and a time.
/// Its time chart has a series per row, its pie a slice per row.
fn distinct_names(n: usize) -> ResultSet {
    let mut set = ResultSet::new(vec![
        Column::new("email", "", ColumnKind::Text),
        Column::new("amount", "", ColumnKind::Integer),
        Column::new("created_at", "", ColumnKind::Timestamp),
    ]);
    let mut b = ChunkBuilder::new(3);
    for i in 0..n {
        let s = i as i64 * 37;
        b.push_text(&format!("customer{i}@example.com"));
        b.push_i64(s % 1000 + 1);
        b.push_text(&format!("2026-11-{:02} {:02}:{:02}:{:02}", 1 + s / 86_400 % 28, s / 3600 % 24, s / 60 % 60, s % 60));
        b.end_row();
        if b.is_full() {
            set.push(b.take().unwrap());
        }
    }
    if let Some(c) = b.take() {
        set.push(c);
    }
    set.set_state(ResultState::Complete);
    set
}

/// F4 on 40,000 rows whose text column holds a value per row makes a series per row, and a pie
/// of them a slice per row: grouped on the window thread (under the rows for a thread of its
/// own), and every item's colour looked up by its name. Neither holds the window long: the
/// bound is generous, for a debug build on a busy machine, and far under what a lookup
/// growing with the square of the items takes.
#[test]
fn many_series_or_slices_take_the_window_thread_briefly() {
    let n = 40_000;
    for kind in [None, Some(Kind::Pie)] {
        let mut r = ResultView::new(distinct_names(n), ResultOrigin::of_sql(""));
        r.chart.show(true);
        if let Some(kind) = kind {
            r.chart.pick_kind(kind);
            // Every slice, none folded into Other: each its own colour.
            r.chart.show_every_category(true);
        }
        let t = Instant::now();
        r.sync_chart(TabChart::default(), false);
        let took = t.elapsed();
        assert!(!r.chart.working(), "grouped on the window thread");
        assert_eq!(r.chart.drawn().map(|d| d.0), Some(kind.unwrap_or(Kind::Time)));
        assert_eq!(r.chart.widget().items(), n);
        assert_eq!(r.chart.widget().data().colors.len(), n);
        assert!(took.as_secs_f64() < 3.0, "{kind:?}: {n} items held the window thread {took:?}");
    }
    let names: Vec<String> = (0..200_000).map(|i| format!("operation-{i:06}")).collect();
    let t = Instant::now();
    let c = colors(&names, &names);
    assert!(t.elapsed().as_secs_f64() < 3.0, "200,000 colours took {:?}", t.elapsed());
    assert!(c.iter().enumerate().all(|(i, &c)| c == i));
}

/// SQLite's `count(*)` has no declared type: the chart learns that it holds numbers from its
/// values. A filter typed letter by letter that matches no row for a moment leaves the chart
/// saying so, and its zoom for when rows match again: a zoom stays over the filter.
#[test]
fn a_filter_that_matches_nothing_for_a_moment_keeps_the_zoom() {
    let mut set = ResultSet::new(vec![Column::new("ts", "", ColumnKind::Timestamp), Column::new("count(*)", "", ColumnKind::Other)]);
    let mut b = ChunkBuilder::new(2);
    for (ts, n) in [("2026-12-03 08:00:00", 3), ("2026-12-03 09:00:00", 5), ("2026-12-03 10:00:00", 4), ("2026-12-03 11:00:00", 7)] {
        b.push_text(ts);
        b.push_i64(n);
        b.end_row();
    }
    set.push(b.take().unwrap());
    set.set_state(ResultState::Complete);
    let mut r = ResultView::new(set, ResultOrigin::of_sql(""));
    r.chart.show(true);
    r.sync_chart(TabChart::default(), false);
    assert!(r.chart.widget_mut().zoom_to(0.5 * HOUR, 2.5 * HOUR));
    let zoom = r.chart.widget().zoom();
    let filter = |r: &mut ResultView, typed: &str| {
        r.filter.set_text(typed);
        r.filter_changed(Instant::now());
        r.sync_chart(TabChart::default(), false);
    };
    filter(&mut r, "2026-12-03 0");
    assert_eq!(r.chart.widget().message(), None);
    filter(&mut r, "2026-12-03 0x");
    assert!(r.chart.widget().message().is_some_and(|m| m.starts_with("Nothing to chart")), "{:?}", r.chart.widget().message());
    assert_eq!(r.chart.widget().zoom(), zoom, "the zoom stays while nothing matches");
    assert_eq!(r.chart.zoomed_range(), None, "no bogus year-0001 range while nothing matches");
    assert_eq!(r.chart.drawn(), None);
    assert!(r.chart.tsv(true).is_none());
    filter(&mut r, "2026-12-03 0");
    assert_eq!(r.chart.widget().message(), None);
    assert_eq!(r.chart.widget().zoom(), zoom, "and when rows match again");
    assert!(r.chart.zoomed_range().is_some_and(|z| z.start.0 > 0));
    assert_eq!(r.chart.widget().data().series[0].label, "count(*)");
}

/// The split view's grid cursor names a point: its row in the series of its column, else the
/// first series that has the row; a row in no series names none.
#[test]
fn a_grid_cell_names_its_point() {
    let mut r = ResultView::new(per_host(), ResultOrigin::of_sql(""));
    r.sync_chart(TabChart { on: true, kind: None, split: true, ..Default::default() }, false);
    assert_eq!(r.chart.pane(), ChartPane::Split);
    // Core's order: host a at 08:00 (row 1), 10:00 (row 0); host b at 08:00 (row 2), 09:00 (row 3).
    assert_eq!(r.chart.point_of_cell(0, 2), Some(PointRef { series: 0, index: 1 }));
    assert_eq!(r.chart.point_of_cell(2, 0), Some(PointRef { series: 1, index: 0 }));
    assert_eq!(r.chart.point_of_cell(9, 2), None);
    // Enter in the split view: the chart stays, the grid takes the keys on the row.
    r.chart.widget.home();
    assert!(r.chart_to_grid());
    assert_eq!(r.chart.pane(), ChartPane::Split);
    assert!(!r.chart.has_keys());
}

/// `set` drawn as a chart as `choice` asks.
fn charted(set: ResultSet, choice: Choice) -> ResultView {
    let mut r = ResultView::new(set, ResultOrigin::of_sql(""));
    r.chart.edit_choice(|c| *c = choice);
    r.sync_chart(TabChart::default(), false);
    assert!(r.chart.drawn_chart().is_some(), "{:?}", r.chart.widget().message());
    r
}

/// Filtering by a legend item or a point looks for a value that cells hold: the one column
/// naming the series, not the legend's "a: n" or "a, x", which no cell holds; a slice's or a
/// category's name; and nothing where no one value stands for it (Other, several columns
/// naming the series, a point over times).
#[test]
fn a_filter_looks_for_a_value_cells_hold() {
    let target = |column: &str, value: &str| Some(FilterTarget { column: column.into(), value: value.into() });
    let p = |series, index| Some(PointRef { series, index });
    let r = charted(per_host(), Choice::default());
    assert_eq!(r.chart.filter_target(Some(1), None), target("host", "b"));
    assert_eq!(r.chart.filter_target(None, p(0, 0)), target("host", "a"));
    assert_eq!(r.chart.filter_text(Some(0), None).as_deref(), Some("a"));

    // Two y columns: the legend says "a: n", the filter looks for "a".
    let two_ys = result(
        &[("ts", ColumnKind::Timestamp), ("host", ColumnKind::Text), ("n", ColumnKind::Integer), ("m", ColumnKind::Integer)],
        &[&[Some("2026-12-03 08:00:00"), Some("a"), Some("1"), Some("2")], &[Some("2026-12-03 08:00:00"), Some("b"), Some("3"), Some("4")]],
    );
    let r = charted(two_ys.clone(), Choice::default());
    assert_eq!(r.chart.widget().data().series[0].label, "a: n");
    assert_eq!(r.chart.filter_target(Some(3), None), target("host", "b"));
    assert_eq!(r.chart.filter_target(None, p(1, 0)), target("host", "a"));
    // No column names the series: their names are columns' names, no value of a cell.
    let r = charted(two_ys.clone(), Choice { series: Some(Vec::new()), ..Choice::default() });
    assert_eq!(r.chart.filter_target(Some(0), None), None);
    assert_eq!(r.chart.filter_target(None, p(0, 0)), None, "a point over times");

    // Two columns name the series ("a, x"): no one value; a column over text filters by its
    // category instead.
    let three = result(
        &[("region", ColumnKind::Text), ("host", ColumnKind::Text), ("disk", ColumnKind::Text), ("n", ColumnKind::Integer)],
        &[&[Some("eu"), Some("a"), Some("x"), Some("1")], &[Some("us"), Some("b"), Some("y"), Some("2")]],
    );
    let r = charted(three, Choice { kind: Some(Kind::Column), series: Some(vec!["host".into(), "disk".into()]), ..Choice::default() });
    assert_eq!(r.chart.widget().data().series[0].label, "a, x");
    assert_eq!(r.chart.filter_target(Some(0), None), None);
    assert_eq!(r.chart.filter_target(None, p(1, 0)), target("region", "us"));

    // A pie's slice, by legend item (slices in the order of x) or by point.
    let sales = result(&[("city", ColumnKind::Text), ("n", ColumnKind::Integer)], &[&[Some("Zürich"), Some("3")], &[Some("Kraków"), Some("1")]]);
    let r = charted(sales, Choice { kind: Some(Kind::Pie), ..Choice::default() });
    assert_eq!(r.chart.filter_target(Some(1), None), target("city", "Kraków"));
    assert_eq!(r.chart.filter_target(None, p(0, 0)), target("city", "Zürich"));

    // Other stands for many categories.
    let mut r = charted(many_categories(40), Choice::default());
    r.chart.room = (60, 300);
    r.chart.refold();
    let c = r.chart.drawn_chart().unwrap();
    assert!(c.other > 0);
    let other = c.series[0].points.len() - 1;
    assert_eq!(r.chart.filter_target(None, p(0, other)), None);
    assert_eq!(r.chart.filter_target(None, p(0, 0)).map(|t| t.column), Some("city".into()));
}

/// `n` cities with an order count each, the larger ones first.
fn many_categories(n: usize) -> ResultSet {
    let rows: Vec<(String, String)> = (0..n).map(|i| (format!("city{i}"), (n - i).to_string())).collect();
    let rows: Vec<[Option<&str>; 2]> = rows.iter().map(|(c, v)| [Some(c.as_str()), Some(v.as_str())]).collect();
    let rows: Vec<&[Option<&str>]> = rows.iter().map(|r| r.as_slice()).collect();
    result(&[("city", ColumnKind::Text), ("orders", ColumnKind::Integer)], &rows)
}

/// The tab's kind and columns of another result: where its columns are not this result's, its
/// kind is still tried before the default kind.
#[test]
fn the_tabs_kind_is_kept_when_its_columns_do_not_fit() {
    let mut r = ResultView::new(per_host(), ResultOrigin::of_sql(""));
    let tab = TabChart { on: true, kind: Some(Kind::Bar), columns: Choice { x_column: Some("region".into()), ..Choice::default() }, ..Default::default() };
    r.sync_chart(tab, false);
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Bar));
    // With columns that fit, both are taken.
    let mut r = ResultView::new(per_host(), ResultOrigin::of_sql(""));
    let tab = TabChart { on: true, kind: Some(Kind::Bar), columns: Choice { series: Some(Vec::new()), ..Choice::default() }, ..Default::default() };
    r.sync_chart(tab, false);
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Bar));
    assert!(r.chart.drawn_chart().unwrap().series_columns.is_empty());
}

/// Columns fold into Other by the room the pane has in logical pixels: not before it was drawn,
/// then as it is drawn, at any scale alike, and again only when the room keeps another number of
/// columns.
#[test]
fn columns_fold_by_the_room_drawn() {
    use kvero_ui::text::Text;
    use kvero_ui::theme::Theme;
    let (Some(mut text), theme) = (Text::for_test(14.0), Theme::default()) else { return };
    let mut r = charted(many_categories(300), Choice::default());
    assert_eq!(r.chart.drawn().map(|d| d.0), Some(Kind::Column));
    assert_eq!(r.chart.folded(), 0, "the room is not known before the pane is drawn");
    let mut draw = |r: &mut ResultView, w: i32, scale: f32| {
        let h = 300;
        let mut ui = Ui { text: &mut text, theme: &theme, scale, now: Instant::now(), glide: false };
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        r.chart.draw(&mut c, &mut ui, Rect::new(0, 0, w, h), false);
        r.chart.drawn_chart().unwrap().categories.len()
    };
    // 400 logical pixels hold 99 columns of 4: 96 and Other.
    assert_eq!(draw(&mut r, 400, 1.0), 97);
    assert_eq!(r.chart.folded(), 300 - 96);
    assert!(r.chart.widget().data().other);
    assert_eq!(draw(&mut r, 800, 2.0), 97, "the same at twice the scale");
    // A little wider keeps as many: not folded again, so the point picked stays.
    r.chart.widget.step(1);
    let picked = r.chart.widget().cursor_point();
    assert!(picked.is_some());
    assert_eq!(draw(&mut r, 820, 2.0), 97);
    assert_eq!(r.chart.widget().cursor_point(), picked);
    assert_eq!(draw(&mut r, 1000, 1.0), 193, "wider: more columns, folded again from every one");
    assert_eq!(draw(&mut r, 1300, 1.0), 257);
    assert_eq!(draw(&mut r, 1600, 1.0), 300, "every one fits: none folded");
    assert_eq!(r.chart.folded(), 0);
    // The menu's every category: none folded whatever the room.
    r.chart.show_every_category(true);
    r.sync_chart(TabChart::default(), false);
    assert_eq!(draw(&mut r, 400, 1.0), 300);
}

/// A re-run keeps of a result only its chart for "Compare with the run before", not the result:
/// the result of the same statement takes it, if it draws the same columns.
#[test]
fn the_run_before_leaves_its_chart_only() {
    let mut first = charted(per_host(), Choice::default());
    let before = first.chart.for_next_run(true).expect("its chart of every row");
    // Taken, it is built again when synced.
    first.sync_chart(TabChart::default(), false);
    assert!(first.chart.drawn_chart().is_some(), "built again after its chart was taken");
    let mut second = charted(per_host(), Choice::default());
    second.chart.set_before(before.clone());
    assert!(second.chart.can_compare());
    assert!(second.chart.toggle_compare());
    // Other columns: nothing to compare with.
    let mut other = charted(per_host(), Choice { series: Some(Vec::new()), ..Choice::default() });
    other.chart.set_before(before);
    assert!(!other.chart.can_compare() && !other.chart.toggle_compare());
    // A filtered chart is not of every row.
    second.filter.set_text("b");
    second.filter_changed(Instant::now());
    second.sync_chart(TabChart::default(), false);
    assert!(second.chart.for_next_run(false).is_none());
}

/// The same block run a day before is grouped as the chart was, its times moved forward a day
/// onto the chart's, and drawn under it with its series named so; in place of the run before,
/// and the run before in its place.
#[test]
fn the_day_before_is_drawn_on_the_charts_times() {
    let mut r = charted(per_host(), Choice::default());
    let day_before = result(
        &[("ts", ColumnKind::Timestamp), ("host", ColumnKind::Text), ("n", ColumnKind::Integer)],
        &[&[Some("2026-12-02 08:00:00"), Some("a"), Some("2")], &[Some("2026-12-02 09:00:00"), Some("b"), Some("4")]],
    );
    assert_eq!(r.chart.set_shifted(Shift::Day, Shift::Day.secs(), &day_before), Ok(true));
    assert_eq!(r.chart.shifted(), Some(Shift::Day));
    assert_eq!(r.chart.widget().previous_series(), ["a (a day before)", "b (a day before)"]);
    let drawn = r.chart.drawn_chart().unwrap().time_base;
    let (_, moved) = r.chart.shifted.as_ref().unwrap();
    assert_eq!(moved.chart.time_base, drawn, "08:00 a day before is drawn at 08:00");
    // The run before takes its place, and it the run before's.
    let before = charted(per_host(), Choice::default()).chart.for_next_run(true).unwrap();
    r.chart.set_before(before);
    assert!(r.chart.toggle_compare());
    assert_eq!((r.chart.shifted(), r.chart.widget().previous_name()), (None, None));
    assert_eq!(r.chart.set_shifted(Shift::Week, Shift::Week.secs(), &day_before), Ok(true));
    assert!(!r.chart.comparing());
    assert_eq!(r.chart.widget().previous_name(), Some("a week before"));
    // Turned off, nothing is drawn under the chart.
    r.chart.clear_shifted();
    assert!(r.chart.shifted().is_none() && !r.chart.widget().has_previous());
    // No rows that day: on, with nothing to draw.
    let none = result(&[("ts", ColumnKind::Timestamp), ("host", ColumnKind::Text), ("n", ColumnKind::Integer)], &[]);
    assert_eq!(r.chart.set_shifted(Shift::Day, Shift::Day.secs(), &none), Ok(false));
    assert_eq!(r.chart.shifted(), Some(Shift::Day));
    assert!(r.chart.widget().previous_series().is_empty());
    // A result of other columns gives no chart.
    let other = result(&[("host", ColumnKind::Text), ("n", ColumnKind::Integer)], &[&[Some("a"), Some("1")]]);
    assert!(r.chart.set_shifted(Shift::Day, Shift::Day.secs(), &other).is_err());
}

/// Several value columns and no column naming series: the legend is headed "Values".
#[test]
fn a_legend_of_value_columns_has_a_title() {
    let two_ys = result(
        &[("ts", ColumnKind::Timestamp), ("n", ColumnKind::Integer), ("m", ColumnKind::Integer)],
        &[&[Some("2026-12-03 08:00:00"), Some("1"), Some("2")]],
    );
    let r = charted(two_ys, Choice::default());
    assert_eq!(r.chart.widget().data().legend_title, "Values");
    let r = charted(per_host(), Choice::default());
    assert_eq!(r.chart.widget().data().legend_title, "host");
}

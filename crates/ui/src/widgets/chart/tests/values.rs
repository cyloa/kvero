//! Durations: how they are said, at the edges of their rounding too, an axis of them on a linear
//! and a log scale, and every place the chart writes a value.

use super::*;
use crate::widgets::chart::values::{log_ticks, ticks};

/// A duration has the unit and the digits that suit its size.
#[test]
fn durations_are_said_in_the_unit_of_their_size() {
    let said = [
        (-5.0, "0 ms"),
        (0.0, "0 ms"),
        (0.001, "<0.01 ms"),
        (0.42, "0.42 ms"),
        (0.4, "0.40 ms"),
        (1.0, "1.0 ms"),
        (4.2, "4.2 ms"),
        (10.0, "10 ms"),
        (417.0, "417 ms"),
        (1_000.0, "1.0 s"),
        (30_000.0, "30.0 s"),
        (60_000.0, "1.0 min"),
        (204_000.0, "3.4 min"),
        (3_600_000.0, "1.0 h"),
        (7_560_000.0, "2.1 h"),
        (47.0 * 3_600_000.0, "47.0 h"),
        (48.0 * 3_600_000.0, "2.0 days"),
        (84.0 * 3_600_000.0, "3.5 days"),
        (f64::NAN, "–"),
        (f64::INFINITY, "–"),
    ];
    for (ms, want) in said {
        assert_eq!(duration(ms), want, "{ms}");
    }
}

/// What rounds up to the end of a unit's range is said as the next one says it.
#[test]
fn a_duration_that_rounds_up_takes_the_next_unit() {
    let (s, min, h) = (1_000.0, 60_000.0, 3_600_000.0);
    let said = [
        (0.0049, "<0.01 ms"),
        (0.005, "0.01 ms"),
        (0.994, "0.99 ms"),
        (0.996, "1.0 ms"),
        (9.94, "9.9 ms"),
        (9.96, "10 ms"),
        (999.4, "999 ms"),
        (999.6, "1.0 s"),
        (59.94 * s, "59.9 s"),
        (59.96 * s, "1.0 min"),
        (59.94 * min, "59.9 min"),
        (59.96 * min, "1.0 h"),
        (47.94 * h, "47.9 h"),
        (47.96 * h, "2.0 days"),
    ];
    for (ms, want) in said {
        assert_eq!(duration(ms), want, "{ms}");
    }
}

fn labels(t: &[(f64, String)]) -> Vec<&str> {
    t.iter().map(|t| t.1.as_str()).collect()
}

/// An axis of durations counts in one unit, that of its largest value, in round steps of it and
/// with no digits it does not need, whatever unit the data is in.
#[test]
fn an_axis_of_durations_counts_in_one_unit() {
    let both = (true, true);
    // Up to 43 minutes, in seconds: not 500, 1,000, 1,500 seconds.
    let (lo, hi, t) = ticks(0.0, 2_600.0, 7, 1_000.0, both);
    assert_eq!(labels(&t), ["0", "10 min", "20 min", "30 min", "40 min", "50 min"]);
    assert_eq!((lo, hi, t[1].0), (0.0, 3_000.0, 600.0), "at their place in the data");
    let on = |hi: f64, max: usize| ticks(0.0, hi, max, 1.0, both).2.into_iter().map(|t| t.1).collect::<Vec<_>>();
    assert_eq!(on(0.03, 4), ["0", "0.01 ms", "0.02 ms", "0.03 ms"]);
    assert_eq!(on(7.0, 4), ["0", "2 ms", "4 ms", "6 ms", "8 ms"]);
    assert_eq!(on(430.0, 5), ["0", "100 ms", "200 ms", "300 ms", "400 ms", "500 ms"]);
    assert_eq!(on(950.0, 5), ["0", "0.2 s", "0.4 s", "0.6 s", "0.8 s", "1 s"], "a second is not 1000 ms");
    assert_eq!(on(1_400.0, 3), ["0", "0.5 s", "1 s", "1.5 s"]);
    assert_eq!(on(55_000.0, 4), ["0", "15 s", "30 s", "45 s", "60 s"]);
    assert_eq!(on(80_000.0, 3), ["0", "0.5 min", "1 min", "1.5 min"]);
    assert_eq!(on(58.0 * 60_000.0, 3), ["0", "20 min", "40 min", "60 min"]);
    assert_eq!(on(9.0 * 3_600_000.0, 5), ["0", "2 h", "4 h", "6 h", "8 h", "10 h"]);
    assert_eq!(on(40.0 * 3_600_000.0, 3), ["0", "15 h", "30 h", "45 h"]);
    assert_eq!(on(72.0 * 3_600_000.0, 4), ["0", "1 day", "2 days", "3 days"]);
    assert_eq!(on(86_400_000.0 * 2_500.0, 3), ["0", "1,000 days", "2,000 days", "3,000 days"]);
    // Zoomed in on a line: from where it is, not from zero; an end the data fixes stays.
    let (lo, hi, t) = ticks(31_200.0, 33_900.0, 4, 1.0, both);
    assert_eq!((lo, hi, labels(&t)), (31_000.0, 34_000.0, vec!["31 s", "32 s", "33 s", "34 s"]));
    let (lo, hi, t) = ticks(0.0, 25_000.0, 4, 1.0, (false, false));
    assert_eq!((lo, hi, labels(&t)), (0.0, 25_000.0, vec!["0", "10 s", "20 s"]));
    // Whatever the range, the ticks are few and tell themselves apart, and the ends hold it.
    for k in 0..4_000 {
        let hi = 10f64.powf(k as f64 / 100.0 - 25.0);
        for lo in [0.0, hi * 0.3, hi * 0.97, -hi] {
            for max in [2, 5, 9] {
                let (a, b, t) = ticks(lo, hi, max, 1_000.0, both);
                assert!(a <= lo + hi * 1e-6 && b >= hi * (1.0 - 1e-6), "{lo}..{hi}: {a}..{b}");
                assert!((2..=max + 3).contains(&t.len()), "{lo}..{hi} in {max}: {t:?}");
                assert!(t.windows(2).all(|w| w[0].1 != w[1].1 && w[0].0 < w[1].0), "{t:?}");
            }
        }
    }
    let (_, hi, _) = ticks(0.0, f64::MAX, 4, 1_000.0, both);
    assert!(hi.is_finite());
}

/// On a log axis the ticks are the round durations of every unit the range runs through, fewer
/// of them where there is less room, and a short range has the steps of a linear axis.
#[test]
fn a_log_axis_of_durations_runs_through_the_units() {
    let both = (true, true);
    let (lo, hi, t) = log_ticks(8.0, 4_000_000.0, 7, 1.0, both);
    assert_eq!(labels(&t), ["1 ms", "10 ms", "100 ms", "1 s", "10 s", "1 min", "10 min", "1 h", "1 day"]);
    assert_eq!((lo, hi), (1.0, 86_400_000.0));
    let (_, _, t) = log_ticks(0.4, 90.0, 8, 1_000.0, both);
    assert_eq!(labels(&t), ["200 ms", "500 ms", "1 s", "2 s", "5 s", "10 s", "20 s", "30 s", "1 min", "2 min"], "of data in seconds");
    // Fewer ticks, counted from a second, on the same axis: it does not grow to where the next
    // of them would be.
    for (max, want) in [(6, vec!["10 ms", "1 s", "1 min", "1 h"]), (3, vec!["1 ms", "1 s", "10 min"])] {
        let (lo, hi, t) = log_ticks(8.0, 4_000_000.0, max, 1.0, both);
        assert_eq!((lo, hi, labels(&t)), (1.0, 86_400_000.0, want));
    }
    let (_, _, t) = log_ticks(1_050.0, 1_900.0, 5, 1.0, both);
    assert_eq!(labels(&t), ["1 s", "1.2 s", "1.4 s", "1.6 s", "1.8 s", "2 s"]);
    let (_, _, t) = log_ticks(86_400_000.0, 86_400_000.0 * 900.0, 8, 1.0, both);
    assert_eq!(labels(&t), ["1 day", "10 days", "100 days", "1,000 days"]);
    for (lo, hi) in [(1e-300, 1e300), (1e-320, 1e-310), (1e200, f64::MAX), (1.0, 1.0 + 1e-9)] {
        for max in [2, 5, 9] {
            let (a, b, t) = log_ticks(lo, hi, max, 1_000.0, both);
            assert!(t.len() >= 2, "{lo}..{hi} in {max}: {t:?}");
            assert!(a > 0.0 && a <= lo * (1.0 + 1e-6) && b >= hi * (1.0 - 1e-6) && b.is_finite() && t.len() <= max + 4, "{lo}..{hi}: {a}..{b} {t:?}");
        }
    }
}

/// Columns of two series, in seconds: 90 and 30 at the first, 1,800 and 1,200 at the second.
fn columns(stacking: Stacking) -> ChartData {
    let s = |label: &str, ys: Vec<f64>| SeriesData { label: label.into(), xs: vec![0.0, 1.0], ys };
    ChartData {
        kind: ChartKind::Column,
        stacking,
        x: XScale::Category(vec!["x".into(), "y".into()]),
        series: vec![s("a", vec![90.0, 1_800.0]), s("b", vec![30.0, 1_200.0])],
        ..ChartData::default()
    }
}

/// Told that its values are durations, the chart says every one so: the legend's figures (not a
/// count), the totals over the columns, the tooltip, the point in words, a drag's measures and
/// the axis; told that they are numbers again, as before.
#[test]
fn every_value_reads_as_a_duration() {
    let Some(mut rig) = Rig::new(columns(Stacking::Stacked), 800, 400) else { return };
    let numbers = rig.buf.clone();
    rig.chart.set_values(Values::Seconds);
    assert_eq!(rig.chart.svg_size(), None, "to be drawn first");
    rig.draw();
    assert_eq!((rig.chart.legend_value(0).as_str(), rig.chart.legend_value(1).as_str()), ("31.5 min", "20.5 min"));
    rig.chart.set_figure(Some(Figure::Avg));
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "15.8 min");
    rig.chart.set_figure(Some(Figure::Count));
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "2", "a count is a number");
    rig.chart.set_figure(None);
    rig.draw();
    let totals = |rig: &mut Rig| {
        let mut ui = Ui { text: &mut rig.text, theme: &rig.theme, scale: 1.0, now: Instant::now(), glide: false };
        rig.chart.bar_values(&mut ui).into_iter().map(|v| v.text).collect::<Vec<_>>()
    };
    assert_eq!(totals(&mut rig), ["2.0 min", "50.0 min"]);
    let (_, rows) = rig.chart.tooltip(Pt { series: 0, index: 0 });
    assert_eq!(rows.iter().map(|r| r.value.as_str()).collect::<Vec<_>>(), ["1.5 min", "30.0 s"]);
    assert_eq!(rig.chart.describe(PointRef { series: 1, index: 1 }).expect("a point").value, "20.0 min");
    let ticks: Vec<String> = rig.chart.layout.axes().val_ticks.iter().map(|t| t.1.clone()).collect();
    assert_eq!(ticks, ["0", "10 min", "20 min", "30 min", "40 min", "50 min"]);
    let cat = rig.chart.layout.axes().cat;
    let said = rig.chart.measure(Drag { from: cat.px(-0.4), to: cat.px(1.4), inside: true });
    assert_eq!(said[1], "a: avg 15.8 min · max 30.0 min");
    // From nothing, the change is a duration too, a fall with its minus.
    assert_eq!((rig.chart.change_text(90.0).as_str(), rig.chart.change_text(-90.0).as_str()), ("1.5 min", "\u{2212}1.5 min"));
    rig.chart.set_values(Values::Millis);
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "1.9 s");
    rig.chart.set_values(Values::Number);
    rig.draw();
    assert!(rig.buf == numbers, "as numbers again");
    // Stacked to 100 % the axis is in shares, the values are durations still.
    rig.chart.set_data(columns(Stacking::Stacked100));
    rig.chart.set_values(Values::Seconds);
    rig.draw();
    assert_eq!(rig.chart.layout.axes().val_ticks.last().map(|t| t.1.as_str()), Some("100%"));
    assert_eq!(rig.chart.tooltip(Pt { series: 0, index: 0 }).1[0].value, "1.5 min (75%)");
}

/// The run before, a reference line and a pie's slices are said as durations too.
#[test]
fn what_is_drawn_beside_the_values_is_a_duration_too() {
    let line = |y: f64| SeriesData { label: "a".into(), xs: (0..5).map(f64::from).collect(), ys: vec![y; 5] };
    let data = ChartData { series: vec![line(250.0)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data.clone(), 700, 360) else { return };
    rig.chart.set_values(Values::Millis);
    rig.chart.set_previous(Some(ChartData { series: vec![line(200.0)], ..data }));
    rig.draw();
    let (_, rows) = rig.chart.tooltip(Pt { series: 0, index: 2 });
    assert_eq!((rows[0].value.as_str(), rows[0].before.as_deref()), ("250 ms", Some("before 200 ms · +25 %")));
    let pie = ChartData { kind: ChartKind::Pie, ..columns(Stacking::Unstacked) };
    let Some(mut rig) = Rig::new(pie, 500, 360) else { return };
    rig.chart.set_values(Values::Seconds);
    rig.draw();
    assert_eq!(rig.chart.tooltip(Pt { series: 0, index: 1 }).1[0].value, "30.0 min (95%)");
}

/// One duration alone has room around it by its own size and none below zero, on a log axis and
/// zoomed in the ticks are durations too.
#[test]
fn an_axis_of_durations_holds_one_value_a_log_scale_and_a_zoom() {
    let of =
        |ys: Vec<f64>| ChartData { series: vec![SeriesData { label: "a".into(), xs: (0..ys.len()).map(|i| i as f64).collect(), ys }], ..ChartData::default() };
    let said = |rig: &Rig| rig.chart.layout.axes().val_ticks.iter().map(|t| t.1.clone()).collect::<Vec<_>>();
    let Some(mut rig) = Rig::new(of(vec![0.002]), 600, 320) else { return };
    rig.chart.set_values(Values::Seconds);
    rig.draw();
    let (lo, hi) = rig.chart.shown.y_range;
    assert!(lo > 0.0 && lo < 0.002 && hi > 0.002 && hi < 0.003, "{lo}..{hi}");
    assert!(said(&rig).iter().all(|s| s.ends_with(" ms")), "{:?}", said(&rig));
    rig.chart.set_data(of(vec![0.0, 0.0]));
    rig.draw();
    assert_eq!(rig.chart.shown.y_range, (0.0, 1.0), "none below zero");
    rig.chart.set_data(of(vec![0.02, 0.5, 3.0, 45.0, 700.0, 5_000.0]));
    rig.chart.set_y_log(true);
    rig.draw();
    let log = said(&rig);
    assert!(["100 ms", "1 s", "10 s", "1 min", "10 min", "1 h"].iter().all(|s| log.contains(&s.to_string())), "{log:?}");
    let minor = &rig.chart.layout.axes().val_minor;
    assert!(minor.iter().all(|v| !rig.chart.layout.axes().val_ticks.iter().any(|t| (t.0 / v - 1.0).abs() < 1e-9)), "{minor:?}");
    rig.chart.set_y_log(false);
    assert!(rig.chart.zoom_to(0.0, 2.0));
    rig.draw();
    assert_eq!(said(&rig), ["0", "1 s", "2 s", "3 s"]);
}

/// The one series' figure in the title line has room for a value at the crosshair that is longer
/// than itself.
#[test]
fn a_short_duration_leaves_room_for_a_longer_one_at_the_crosshair() {
    let xs: Vec<f64> = (0..5).map(|k| (k * HOUR) as f64).collect();
    let series = vec![SeriesData { label: "a".into(), xs, ys: vec![2_962_000.0, 1.0, 2.0, 3.0, 4.0] }];
    let data = ChartData { x: XScale::Time { base: ticks_of(2026, 12, 3, 0, 0, 0) }, series, ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 320) else { return };
    rig.chart.set_values(Values::Millis);
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "4.0 ms");
    let mut width = |s: &str| rig.text.measure(s, layout::LEGEND_NUM).ceil() as i32;
    let (short, long) = (width("4.0 ms"), width("49.4 min"));
    assert!(short < long && rig.chart.layout.figure_at.w >= long, "{} for {long}", rig.chart.layout.figure_at.w);
}

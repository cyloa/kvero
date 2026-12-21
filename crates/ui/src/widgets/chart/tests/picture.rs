//! The picture: kept between frames, the same with the reduction as without, stacks, log
//! scales, categories' names, clipping, awkward data, and the SVG document.

use super::zoom::drag;
use super::*;

/// Values next to zero that lie closer together than the smallest normal float (about 1e-308)
/// draw: their axis is one step across them, where a step of 1, 2 or 5 times a power of ten
/// cannot be had. Each of these ranges hung the search for that power.
#[test]
fn ranges_next_to_zero_draw() {
    for (range, max) in [(5e-324, 5), (1e-320, 5), (4e-308, 5), (1e-310, 2), (2e-308, 1)] {
        let s = nice_step(range, max);
        assert!(s.is_finite() && s > 0.0 && range / s <= max as f64 + 1e-9, "{range} in {max}: {s}");
    }
    assert_eq!(nice_step(5e-324, 5), 5e-324);
    assert!((nice_step(6e-307, 5) / 2e-307 - 1.0).abs() < 1e-9, "a normal range keeps its steps of 1, 2 and 5");
    let tiny = |kind, y_max, y_log| ChartData {
        kind,
        x: XScale::Number,
        series: vec![SeriesData { label: "tiny".into(), xs: vec![0.0, 1e-320], ys: vec![5e-324, 1e-320] }],
        y_max,
        y_log,
        ..ChartData::default()
    };
    for data in [tiny(ChartKind::Line, None, false), tiny(ChartKind::Scatter, Some(1e-321), false), tiny(ChartKind::Line, None, true)] {
        let Some(rig) = Rig::new(data, 400, 300) else { return };
        let (lo, hi) = rig.chart.shown.y_range;
        assert!(lo.is_finite() && hi.is_finite() && hi > lo, "{:?}", rig.chart.shown.y_range);
    }
}

/// An idle chart draws nothing again: frames that only move the crosshair copy the picture;
/// the reduction is made again only for the data, the series shown or the width.
#[test]
fn the_picture_is_kept_between_frames() {
    let data = ChartData { series: vec![walk("a", 20_000, 0.0, 1.0, 100.0, 1)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 640, 360) else { return };
    assert_eq!(rig.chart.work_done(), (1, 1));
    rig.draw();
    let p = rig.at(Pt { series: 0, index: 9_000 });
    rig.send(Input::PointerMove { x: p.0, y: p.1 });
    rig.draw();
    rig.key(NamedKey::ArrowRight);
    rig.draw();
    assert_eq!(rig.chart.work_done(), (1, 1), "hover and keys draw over the kept picture");
    // A new theme draws the picture again from the same reduction.
    rig.theme = Theme::of(crate::theme::LATTE);
    rig.draw();
    assert_eq!(rig.chart.work_done(), (2, 1));
    // Taller only: the same reduction; wider: a new one.
    rig.h = 400;
    rig.buf = vec![0; (rig.w * rig.h) as usize];
    rig.draw();
    assert_eq!(rig.chart.work_done(), (3, 1));
    rig.w = 700;
    rig.buf = vec![0; (rig.w * rig.h) as usize];
    rig.draw();
    assert_eq!(rig.chart.work_done(), (4, 2));
    assert!(rig.chart.reduced.series[0].points.len() <= 4 * rig.chart.layout.plot.w as usize + 4);
}

/// 50,000 points reduced draw the picture all of them draw: nearly every pixel the same, and
/// none far off.
#[test]
fn the_reduction_draws_the_same_picture() {
    let data = ChartData { series: vec![walk("a", 50_000, 0.0, 1.0, 100.0, 5), walk("b", 50_000, 0.0, 1.0, 60.0, 6)], ..ChartData::default() };
    let Some(mut reduced) = Rig::new(data.clone(), 500, 300) else { return };
    let Some(mut full) = Rig::new(data, 500, 300) else { return };
    full.chart.set_reduction(false);
    full.draw();
    reduced.draw();
    let (differ, far) = snapshots::difference(&reduced.buf, &full.buf);
    assert!(differ < reduced.buf.len() / 100, "{differ} pixels differ");
    assert!(far < reduced.buf.len() / 1000, "{far} pixels differ much");
}

/// Stacks: each series from the top of those before, negatives down from zero for bars, and
/// to 100% every slot fills the axis.
#[test]
fn stacks_add_up() {
    let s = |label: &str, ys: Vec<f64>| SeriesData { label: label.into(), xs: (0..ys.len()).map(|i| i as f64).collect(), ys };
    let data = ChartData {
        kind: ChartKind::Column,
        stacking: Stacking::Stacked,
        x: XScale::Category(vec!["x".into(), "y".into(), "z".into()]),
        series: vec![s("a", vec![1.0, 2.0, -1.0]), s("b", vec![3.0, f64::NAN, -2.0]), s("c", vec![1.0, 1.0, 4.0])],
        ..ChartData::default()
    };
    let mut chart = Chart::new();
    chart.set_data(data);
    chart.update_view();
    let st = |chart: &Chart, s: usize| chart.stacks[s].clone().unwrap();
    assert_eq!((st(&chart, 1).lo, st(&chart, 1).hi), (vec![1.0, 2.0, -3.0], vec![4.0, 2.0, -1.0]));
    assert_eq!((st(&chart, 2).lo, st(&chart, 2).hi), (vec![4.0, 2.0, 0.0], vec![5.0, 3.0, 4.0]));
    assert_eq!(chart.shown.y_range, (-3.0, 5.0));
    chart.set_kind(ChartKind::Column, Stacking::Stacked100);
    chart.update_view();
    let hi = st(&chart, 2).hi;
    assert!((hi[0] - 100.0).abs() < 1e-9 && (hi[1] - 100.0).abs() < 1e-9 && (hi[2] - 400.0 / 7.0).abs() < 1e-9, "{hi:?}");
    // Hidden, a series adds nothing.
    chart.set_hidden(0, true);
    chart.update_view();
    assert!(chart.stacks[0].is_none());
    assert_eq!(st(&chart, 2).lo[0], 75.0);
}

/// A message instead of a chart, and nothing to chart without series.
#[test]
fn a_message_draws_instead() {
    let Some(mut rig) = Rig::new(ChartData::default(), 400, 200) else { return };
    assert_eq!(rig.chart.work_done(), (0, 0), "no picture without series");
    rig.chart.set_data(ChartData { series: vec![walk("a", 10, 0.0, 1.0, 1.0, 1)], ..ChartData::default() });
    rig.chart.set_message(Some("no numeric column for y".into()));
    rig.draw();
    assert_eq!(rig.chart.work_done(), (0, 0));
    assert_eq!(rig.key(NamedKey::ArrowRight), Reply::Ignored);
    assert!(rig.count(rig.theme.fg_muted) > 0, "the message is drawn");
}

/// Log ticks: the powers of ten with 2 and 5 between while they fit, every power, then every
/// second or third; the ends round out to them.
#[test]
fn log_ticks_fall_on_powers_of_ten() {
    assert_eq!(log_ticks(1.0, 1000.0, LogStep::OneTwoFive), [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0]);
    assert_eq!(log_ticks(0.03, 0.6, LogStep::OneTwoFive), [0.05, 0.1, 0.2, 0.5]);
    assert_eq!(log_ticks(3.0, 4.0, LogStep::OneTwoFive), Vec::<f64>::new());
    assert_eq!(log_step(1.0, 1000.0, 10), LogStep::OneTwoFive);
    assert_eq!(log_step(1.0, 1000.0, 9), LogStep::Decades(1));
    assert_eq!(log_step(1.0, 1e6, 8), LogStep::Decades(1));
    assert_eq!(log_step(1e-3, 1e12, 6), LogStep::Decades(3));
    assert_eq!(log_ticks(1e-3, 1e12, LogStep::Decades(3)), [1e-3, 1.0, 1e3, 1e6, 1e9, 1e12]);
    assert_eq!(log_round_out(3.0, 70.0, LogStep::OneTwoFive), (2.0, 100.0));
    assert_eq!(log_round_out(2.0, 50.0, LogStep::OneTwoFive), (2.0, 50.0), "a tick is its own end");
    assert_eq!(log_round_out(0.03, 7.0, LogStep::Decades(1)), (0.01, 10.0));
    assert_eq!(log_round_out(5.0, 5e4, LogStep::Decades(2)), (1.0, 1e6));
    assert_eq!([0.01, 0.5, 2000.0, 1e6].map(si), ["0.01", "0.5", "2k", "1M"]);
    // Within a decade the powers say little: steps as on a linear axis.
    let labels = |lo, hi, max| log_labels(lo, hi, log_step(lo, hi, max), max).into_iter().map(|t| t.1).collect::<Vec<_>>();
    assert_eq!(labels(100.0, 200.0, 6), ["100", "120", "140", "160", "180", "200"]);
    assert_eq!(labels(1.0, 1000.0, 4), ["1", "10", "100", "1k"]);
    assert_eq!(labels(0.2, 5.0, 10), ["0.2", "0.5", "1", "2", "5"]);
    // A log map: decades evenly apart, and back.
    let m = layout::Map { d0: 1.0, d1: 1000.0, p0: 0.0, p1: 300.0, log: true };
    assert_eq!([1.0, 10.0, 100.0, 1000.0].map(|v| m.px(v).round()), [0.0, 100.0, 200.0, 300.0]);
    assert!((m.value(150.0) - 10f64.powf(1.5)).abs() < 1e-9);
    assert_eq!(m.px(0.0), -300.0, "zero lies an axis's length under it, not at an infinity");
}

/// On a log axis the values at zero and below are set aside, the title line says how many, and
/// the ticks are powers of ten; back on a linear axis every value is there again. A log x sets
/// aside the points whose x is at zero or below.
#[test]
fn a_log_scale_leaves_out_zero_and_below() {
    let ys = vec![0.0, -1.0, 1.0, 10.0, 100.0, f64::NAN, 1000.0];
    let data = ChartData { series: vec![SeriesData { label: "a".into(), xs: (0..7).map(f64::from).collect(), ys: ys.clone() }], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 600, 360) else { return };
    assert!(rig.chart.set_y_log(true));
    rig.draw();
    assert!(rig.chart.y_log());
    assert_eq!(rig.chart.left_out(), 2);
    assert_eq!(rig.chart.shown.y_range, (1.0, 1000.0));
    assert!(rig.chart.note().ends_with("2 points at 0 or below left out of the log scale."), "{}", rig.chart.note());
    let ticks: Vec<&str> = rig.chart.layout.axes().val_ticks.iter().map(|(_, s)| s.as_str()).collect();
    assert_eq!(ticks.first(), Some(&"1"));
    assert_eq!(ticks.last(), Some(&"1k"));
    assert!(ticks.contains(&"100"), "{ticks:?}");
    // The crosshair passes over what is set aside.
    rig.key(NamedKey::Home);
    assert_eq!(rig.chart.selected().map(|p| p.index), Some(2));
    // Hidden, a series' points are not counted.
    rig.chart.set_hidden(0, true);
    rig.draw();
    assert_eq!(rig.chart.left_out(), 0);
    rig.chart.set_hidden(0, false);
    assert!(rig.chart.set_y_log(false));
    rig.draw();
    assert_eq!(rig.chart.data().series[0].ys[..5], ys[..5], "every value again");
    assert_eq!(rig.chart.left_out(), 0);
    assert!(rig.chart.note().is_empty());
    // A pie has no log axis: its slices keep their sizes.
    rig.chart.set_y_log(true);
    rig.chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
    assert!(!rig.chart.y_log() && rig.chart.data().series[0].ys[2] == 1.0);

    // x on a log scale: numbers on a line chart; a column chart's x stays linear.
    let data = ChartData {
        x_log: true,
        series: vec![SeriesData { label: "b".into(), xs: vec![-1.0, 0.0, 1.0, 10.0, 100.0], ys: vec![1.0, 2.0, 3.0, 4.0, 5.0] }],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 600, 360) else { return };
    assert!(rig.chart.x_log());
    assert_eq!(rig.chart.shown.x_range, (1.0, 100.0));
    assert_eq!(rig.chart.left_out(), 2);
    let px: Vec<f64> = [1.0, 10.0, 100.0].iter().map(|&x| rig.chart.layout.axes().cat.px(x)).collect();
    assert!(((px[1] - px[0]) - (px[2] - px[1])).abs() < 1e-6, "decades evenly apart: {px:?}");
    rig.chart.set_kind(ChartKind::Column, Stacking::Unstacked);
    rig.draw();
    assert!(!rig.chart.x_log());
    assert_eq!(rig.chart.left_out(), 0);
}

/// Names that do not fit across their columns are cut short while that keeps enough of them,
/// then turned to read upward, every one while a line's height fits, and only then every k-th,
/// the first and the last always.
#[test]
fn category_names_turn_before_they_drop() {
    let chart_of = |n: usize, name: &dyn Fn(usize) -> String, w: i32| {
        let data = ChartData {
            kind: ChartKind::Column,
            x: XScale::Category((0..n).map(name).collect()),
            series: vec![SeriesData { label: "n".into(), xs: (0..n).map(|i| i as f64).collect(), ys: vec![1.0; n] }],
            legend_visible: false,
            ..ChartData::default()
        };
        Rig::new(data, w, 400)
    };
    // Short names, room enough: across, all.
    let Some(rig) = chart_of(6, &|i| format!("c{i}"), 600) else { return };
    assert_eq!((rig.chart.layout.axes().cat_turned, rig.chart.layout.axes().cat_ticks.len()), (0, 6));
    // Long names over 30 columns: turned, all of them.
    let long = |i: usize| format!("a rather long region name {i}");
    let Some(rig) = chart_of(30, &long, 700) else { return };
    let l = &rig.chart.layout;
    let ax = l.axes();
    assert!(ax.cat_turned > 0, "turned");
    assert_eq!(ax.cat_ticks.len(), 30, "every name");
    assert!(l.plot.bottom() + ax.cat_turned <= rig.h, "the names fit under the plot");
    assert!(rig.count(rig.theme.fg_muted) > 0);
    // 300 columns: every k-th, the first and the last kept.
    let Some(rig) = chart_of(300, &long, 700) else { return };
    let ticks: Vec<f64> = rig.chart.layout.axes().cat_ticks.iter().map(|t| t.0).collect();
    assert!(ticks.len() < 300 && ticks.len() > 10, "{}", ticks.len());
    assert_eq!((ticks[0], ticks[ticks.len() - 1]), (0.0, 299.0));
    // Zoomed in on a few: they have room again.
    let Some(mut rig) = chart_of(300, &|i| format!("c{i}"), 700) else { return };
    rig.chart.zoom_to(10.0, 14.0);
    rig.draw();
    let names: Vec<&str> = rig.chart.layout.axes().cat_ticks.iter().map(|t| t.1.as_str()).collect();
    assert_eq!(names, ["c10", "c11", "c12", "c13", "c14"]);
    assert_eq!(rig.chart.layout.axes().cat_turned, 0);

    assert_eq!(layout::every_kth((0..10).collect(), 3), [0, 3, 6, 9]);
    assert_eq!(layout::every_kth((0..11).collect(), 3), [0, 3, 6, 10], "the last in the place of one too near it");
    assert_eq!(layout::every_kth((0..13).collect(), 3), [0, 3, 6, 9, 12]);
    assert_eq!(layout::every_kth((0..2).collect(), 5), [0, 1]);
}

/// The picture to copy is the chart as drawn without the crosshair and the tooltip, and
/// there is none while a message shows.
#[test]
fn the_picture_leaves_out_the_crosshair() {
    let data = ChartData { series: vec![walk("a", 50, 0.0, 1.0, 10.0, 4)], title: "Picture".into(), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 500, 300) else { return };
    let (w, h, plain) = rig.chart.picture().map(|(w, h, p)| (w, h, p.to_vec())).expect("drawn");
    assert_eq!((w, h), (500, 300));
    assert_eq!(plain, rig.buf, "nothing over it yet");
    let p = rig.at(Pt { series: 0, index: 20 });
    rig.send(Input::PointerMove { x: p.0, y: p.1 });
    rig.draw();
    assert_ne!(rig.buf, plain, "the crosshair and the tooltip are drawn");
    assert_eq!(rig.chart.picture().map(|(_, _, p)| p.to_vec()), Some(plain), "but not into the picture");
    rig.chart.set_message(Some("nothing".into()));
    assert!(rig.chart.picture().is_none());
}

/// Lines and areas cut to the clip, widened by more than a line reaches ([`clip`]), draw within
/// it what they draw whole: lines that leave it and come back, areas that reach past its sides.
#[test]
fn clipping_leaves_what_shows_as_it_is() {
    let (w, h) = (200, 150);
    let clip = Rect::new(30, 20, 140, 100);
    let bounds = clip::Bounds::around(clip, 4.0);
    let draw = |f: &dyn Fn(&mut Canvas)| {
        let mut buf = vec![0u32; (w * h) as usize];
        let mut c = Canvas::new(&mut buf, w, h);
        c.set_clip(clip);
        f(&mut c);
        buf
    };
    let near = |a: &[u32], b: &[u32]| a.iter().zip(b).all(|(p, q)| (p & 0xff).abs_diff(q & 0xff) <= 2);
    let mut rng = Rng::new(7);
    for case in 0..400 {
        let n = 1 + (rng.next() * 7.0) as usize;
        let pts: Vec<(f64, f64)> = (0..n).map(|_| (rng.next() * 600.0 - 200.0, rng.next() * 450.0 - 150.0)).collect();
        let small: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (x as f32, y as f32)).collect();
        let (whole, cut) = (draw(&|c| c.polyline(&small, 2.0, 0xffffff)), draw(&|c| c.polylines(&clip::line(&pts, bounds), 2.0, 0xffffff)));
        assert!(near(&whole, &cut), "case {case}: the line through {pts:?}");
        let (whole, cut) = (draw(&|c| c.fill_polygon(&small, 0xffffff, 255)), draw(&|c| c.fill_polygon(&clip::polygon(&pts, bounds), 0xffffff, 255)));
        assert!(near(&whole, &cut), "case {case}: the area within {pts:?}");
    }
    // Cut, a line far off the clip on both sides is the part across it, its ends on the box.
    let parts = clip::line(&[(-2e9, 50.0), (100.0, 70.0), (2e9, 90.0)], bounds);
    assert_eq!(parts.len(), 1);
    assert_eq!((parts[0][0].0, parts[0][2].0), (26.0, 174.0));
    assert!(clip::line(&[(-2e9, 50.0), (-1e9, 70.0)], bounds).is_empty(), "wholly off it");
}

/// More categories than the plot has pixel columns (or rows, for bars across): the names kept,
/// turned under columns or down the side of bars, stand their letters' height (turned) or a
/// line's height (down the side) apart at least, as
/// they do with fewer categories, the first and the last among them.
#[test]
fn names_of_many_categories_keep_a_line_apart() {
    for kind in [ChartKind::Column, ChartKind::Bar] {
        for n in [300usize, 2_000, 10_000] {
            let data = ChartData {
                kind,
                x: XScale::Category((0..n).map(|i| format!("region {i}")).collect()),
                series: vec![SeriesData { label: "n".into(), xs: (0..n).map(|i| i as f64).collect(), ys: vec![1.0; n] }],
                legend_visible: false,
                ..ChartData::default()
            };
            let Some(rig) = Rig::new(data, 900, 400) else { return };
            let l = &rig.chart.layout;
            let ax = l.axes();
            assert_eq!(ax.cat_turned > 0, kind == ChartKind::Column, "{kind:?}, {n} categories: turned under columns");
            let line = {
                let mut text = Text::for_test(14.0).expect("the rig had one");
                let ui = Ui { text: &mut text, theme: &rig.theme, scale: 1.0, now: Instant::now(), glide: false };
                ui.line_h(layout::TICK_FACE)
            };
            let px: Vec<f64> = ax.cat_ticks.iter().map(|t| ax.cat.px(t.0)).collect();
            let gap = px.windows(2).map(|w| w[1] - w[0]).fold(f64::INFINITY, f64::min);
            // Turned names need only as much room across as their letters are tall.
            let line = if kind == ChartKind::Column { line as f64 * layout::TURNED_INK } else { line as f64 };
            assert!(gap >= line, "{kind:?}, {n} categories: {} names kept, {gap:.1} px apart, a line is {line} px", px.len());
            assert_eq!((ax.cat_ticks[0].0, ax.cat_ticks[px.len() - 1].0), (0.0, (n - 1) as f64), "{kind:?}, {n}: the first and the last");
        }
    }
}

/// Every kind and stacking, on linear and log scales, over awkward data (nothing but gaps, one
/// point, one x, nothing above zero, infinities, the years 1 and 9999, an empty series): drawn,
/// hovered, stepped through with the keys and zoomed, without a panic (a debug build checks
/// the pixel arithmetic for overflow too).
#[test]
fn awkward_data_draws_without_a_panic() {
    let nan = f64::NAN;
    let year9999 = ticks_of(9999, 12, 31, 23, 0, 0);
    let one = |xs: Vec<f64>, ys: Vec<f64>| vec![SeriesData { label: "a".into(), xs, ys }];
    let sets: Vec<(&str, XScale, Vec<SeriesData>)> = vec![
        ("all gaps", XScale::Number, one(vec![1.0, 2.0, 3.0], vec![nan; 3])),
        ("one point", XScale::Number, one(vec![5.0], vec![7.0])),
        ("one x", XScale::Number, one(vec![1.0, 1.0, 1.0], vec![3.0, 3.0, 3.0])),
        ("nothing above zero", XScale::Number, one(vec![1.0, 2.0, 3.0], vec![0.0, -1.0, -5.0])),
        ("infinities", XScale::Number, one(vec![1.0, nan, 3.0, f64::INFINITY], vec![f64::INFINITY, 1.0, f64::NEG_INFINITY, 2.0])),
        ("x below zero", XScale::Number, one(vec![-3.0, -2.0, -1.0], vec![1.0, 2.0, 3.0])),
        ("the year 1", XScale::Time { base: 0 }, one(vec![0.0], vec![1.0])),
        ("the years 1 to 9999", XScale::Time { base: 0 }, one(vec![0.0, year9999 as f64], vec![1.0, 2.0])),
        ("the year 9999", XScale::Time { base: year9999 }, one(vec![0.0, HOUR as f64 / 2.0], vec![1.0, 2.0])),
        ("categories", XScale::Category(vec!["x".into(), "y".into()]), one(vec![0.0, 1.0], vec![0.0, nan])),
        (
            "an empty series",
            XScale::Number,
            vec![SeriesData { label: "a".into(), xs: vec![], ys: vec![] }, SeriesData { label: "b".into(), xs: vec![1.0], ys: vec![1.0] }],
        ),
    ];
    let kinds = [ChartKind::Line, ChartKind::Area, ChartKind::Column, ChartKind::Bar, ChartKind::Pie, ChartKind::Scatter];
    let Some(mut rig) = Rig::new(ChartData::default(), 500, 300) else { return };
    for (name, x, series) in &sets {
        for kind in kinds {
            for stacking in [Stacking::Unstacked, Stacking::Stacked, Stacking::Stacked100] {
                for log in [false, true] {
                    rig.chart = Chart::new();
                    rig.chart.set_data(ChartData { kind, stacking, x: x.clone(), series: series.clone(), x_log: log, y_log: log, ..ChartData::default() });
                    rig.draw();
                    for (px, py) in [(10.0, 10.0), (250.0, 150.0), (400.0, 200.0), (120.0, 280.0)] {
                        rig.send(Input::PointerMove { x: px, y: py });
                        rig.draw();
                    }
                    for k in [NamedKey::Home, NamedKey::ArrowRight, NamedKey::ArrowDown, NamedKey::End, NamedKey::ArrowLeft] {
                        rig.key(k);
                        rig.draw();
                    }
                    let p = rig.chart.layout.plot;
                    drag(&mut rig, p.x as f64 + 3.0, p.right() as f64 - 3.0);
                    drag(&mut rig, p.x as f64 + 10.0, p.x as f64 + 30.0);
                    rig.chart.zoom_to(-1e300, 1e300);
                    rig.draw();
                    rig.chart.set_y_log(!log);
                    rig.draw();
                    assert!(rig.chart.rect().w > 0, "{name}, {kind:?} {stacking:?}, log {log}: drawn");
                }
            }
        }
    }
}

/// The chart as SVG: the shapes of its marks and its text, escaped.
#[test]
fn the_chart_as_svg() {
    let data = ChartData {
        kind: ChartKind::Area,
        series: vec![walk("a <b>", 50, 0.0, 1.0, 10.0, 1), walk("c & d", 50, 0.0, 1.0, 20.0, 2), walk("e\u{1}f\u{ffff}", 50, 0.0, 1.0, 30.0, 3)],
        title: "Areas".into(),
        ..ChartData::default()
    };
    let mut chart = Chart::new();
    chart.set_data(data.clone());
    assert_eq!(chart.svg_size(), None, "not drawn yet");
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    assert_eq!(chart.svg(&mut rig.text, &Theme::default()), None, "not drawn yet");
    let svg = rig.chart.svg(&mut rig.text, &rig.theme).expect("drawn");
    assert!(svg.starts_with("<svg") && svg.trim_end().ends_with("</svg>"));
    assert!(svg.contains("a &lt;b&gt;") && svg.contains("c &amp; d"));
    // What XML 1.0 cannot hold: a control character as the space the picture draws.
    assert!(svg.contains("e f\u{fffd}") && !svg.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r')), "{svg}");
    assert!(svg.contains("linearGradient") && svg.contains("<path"));
    assert!(svg.contains(">Areas</text>"));
}

/// Growing a chart with panels vertically brings more panels into view and reduces and paints
/// their series even when the plot's width stays the same.
#[test]
fn taller_panels_reduce_and_paint_new_series() {
    let series: Vec<SeriesData> = (0..4)
        .map(|k| SeriesData { label: format!("s{k}"), xs: (0..200).map(f64::from).collect(), ys: (0..200).map(|i| 20.0 + ((i + k * 7) % 60) as f64).collect() })
        .collect();
    let data = ChartData { kind: ChartKind::Line, panels: true, legend_visible: false, series, ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 600, 200) else { return };
    let short_plot_w = rig.chart.layout.plot.w;
    assert_eq!(rig.chart.layout.axes().panels.len(), 2, "two panels fit at short height");
    assert!(rig.chart.reduced.series[2].points.is_empty());
    assert!(rig.chart.reduced.series[3].points.is_empty());

    rig.h = 360;
    rig.buf = vec![0; (rig.w * rig.h) as usize];
    rig.draw();
    assert_eq!(rig.chart.layout.plot.w, short_plot_w, "plot width stayed the same");
    assert_eq!(rig.chart.layout.axes().panels.len(), 4, "all four panels fit now");
    for s in 2..4 {
        assert!(!rig.chart.reduced.series[s].points.is_empty(), "series {s} was reduced");
        assert!(rig.count(rig.chart.item_color(&rig.theme, s)) > 0, "series {s} was painted");
    }
}

/// Changing the data or kind invalidates SVG export until the chart is drawn again, so
/// exporting before the next draw never reads stale reductions out of bounds.
#[test]
fn svg_waits_for_draw_after_mutation() {
    let data = ChartData { kind: ChartKind::Line, series: vec![walk("a", 100, 0.0, 1.0, 10.0, 1), walk("b", 100, 0.0, 1.0, 20.0, 2)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 600, 300) else { return };
    assert!(rig.chart.svg_size().is_some());
    assert!(rig.chart.svg(&mut rig.text, &rig.theme).is_some());

    // Replace with the same number of series but far fewer points: must not panic or export stale.
    let shorter = ChartData { kind: ChartKind::Line, series: vec![walk("a", 5, 0.0, 1.0, 10.0, 1), walk("b", 5, 0.0, 1.0, 20.0, 2)], ..ChartData::default() };
    rig.chart.set_data(shorter);
    assert_eq!(rig.chart.svg_size(), None);
    assert_eq!(rig.chart.svg(&mut rig.text, &rig.theme), None);

    rig.draw();
    assert!(rig.chart.svg(&mut rig.text, &rig.theme).is_some());

    // Switching to a pie before drawing also waits for the next draw.
    rig.chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
    assert_eq!(rig.chart.svg_size(), None);
    assert_eq!(rig.chart.svg(&mut rig.text, &rig.theme), None);
}

/// The values over a chart's columns never touch each other, lie on another column's bars or
/// leave the chart: where the columns are narrow for them the largest have theirs and others are
/// left out, where there is room every one has.
#[test]
fn values_over_narrow_columns_keep_apart() {
    let mut rng = Rng::new(5);
    let ys: Vec<f64> = (0..12).map(|_| (rng.next() * 9_000.0 + 1_000.0).round() + 0.5).collect();
    let half: Vec<f64> = ys.iter().map(|y| y / 2.0).collect();
    let s = |label: &str| SeriesData { label: label.into(), xs: (0..12).map(f64::from).collect(), ys: half.clone() };
    let largest = ys.iter().copied().fold(0.0, f64::max);
    for (kind, stacking) in [(ChartKind::Column, Stacking::Stacked), (ChartKind::Column, Stacking::Unstacked), (ChartKind::Bar, Stacking::Stacked)] {
        let series = if stacking == Stacking::Stacked { vec![s("a"), s("b")] } else { vec![SeriesData { ys: ys.clone(), ..s("a") }] };
        let data = ChartData { kind, stacking, x: XScale::Category((0..12).map(|i| format!("c{i}")).collect()), series, ..ChartData::default() };
        for (w, h) in [(1_400, 420), (620, 420), (420, 420), (300, 420), (620, 130)] {
            let Some(mut rig) = Rig::new(data.clone(), w, h) else { return };
            let mut ui = Ui { text: &mut rig.text, theme: &rig.theme, scale: 1.0, now: Instant::now(), glide: false };
            let kept = rig.chart.bar_values(&mut ui);
            let what = format!("{kind:?} {stacking:?} {w}x{h}");
            if (w, h) == (1_400, 420) {
                assert_eq!(kept.len(), 12, "{what}: room for all");
            }
            assert!(kept.iter().any(|v| (v.value - largest).abs() < 1e-6), "{what}: the largest has its own");
            for (i, a) in kept.iter().enumerate() {
                assert!(a.at.x >= 0 && a.at.right() <= w, "{what}: {} within the chart", a.text);
                if kind == ChartKind::Column {
                    let next = kept[i + 1..].iter().filter(|b| a.at.y < b.at.bottom() - 4 && b.at.y < a.at.bottom() - 4);
                    next.for_each(|b| assert!(b.at.x > a.at.right(), "{what}: {} and {}", a.text, b.text));
                    // Along the text's middle, no bar under it but its own column's, which it stands over.
                    let y = a.at.y + a.at.h / 2;
                    for p in 0..12 {
                        let (c0, c1, _, v1) = rig.chart.bar_span(Pt { series: rig.chart.data.series.len() - 1, index: p }).expect("a bar");
                        let over = f64::from(a.at.x) < c1 && f64::from(a.at.right()) > c0;
                        assert!(!over || v1 > f64::from(y), "{what}: {} on column {p}", a.text);
                    }
                }
            }
        }
    }
}

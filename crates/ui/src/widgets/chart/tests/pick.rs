//! Picking: the point under the pointer and the keys' crosshair, a pie's slices, what the
//! tooltip says of a point, and the presses the caller is asked about.

use super::*;

/// Binary search finds the nearest point with a value, either side, past gaps.
#[test]
fn nearest_point_by_binary_search() {
    let xs = [0.0, 1.0, 2.0, 3.0, 10.0];
    let ys = [5.0, f64::NAN, f64::NAN, 1.0, 2.0];
    assert_eq!(nearest(&xs, &ys, -4.0), Some(0));
    assert_eq!(nearest(&xs, &ys, 0.4), Some(0));
    assert_eq!(nearest(&xs, &ys, 1.4), Some(0), "the gap's nearest value");
    assert_eq!(nearest(&xs, &ys, 1.8), Some(3));
    assert_eq!(nearest(&xs, &ys, 6.4), Some(3));
    assert_eq!(nearest(&xs, &ys, 6.6), Some(4));
    assert_eq!(nearest(&xs, &ys, 99.0), Some(4));
    assert_eq!(nearest(&[], &[], 1.0), None);
    assert_eq!(nearest(&[1.0], &[f64::NAN], 1.0), None);
}

/// Hover finds the point under the pointer on the full series, and the selected point is
/// given as the data had it, before sorting; the tooltip lists the series at that x.
#[test]
fn hover_selects_the_point_under_the_pointer() {
    // Points out of order: the chart sorts them, the selected point is the caller's index.
    let xs = vec![4.0, 0.0, 3.0, 1.0, 2.0];
    let data = ChartData {
        series: vec![
            SeriesData { label: "a".into(), xs: xs.clone(), ys: vec![40.0, 0.0, 30.0, 10.0, 20.0] },
            SeriesData { label: "b".into(), xs, ys: vec![4.0, 0.0, 3.0, 1.0, 2.0] },
        ],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 600, 300) else { return };
    let (x, y) = rig.at(Pt { series: 0, index: 3 });
    assert_eq!(rig.send(Input::PointerMove { x: x + 3.0, y: y - 2.0 }), Reply::Redraw);
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 0, index: 2 }), "x = 3 was third in the data");
    let (heading, rows) = rig.chart.tooltip(rig.chart.pointer.hover.unwrap());
    assert_eq!(heading, "3");
    assert_eq!(rows.iter().map(|r| (r.label.as_str(), r.value.as_str(), r.focus)).collect::<Vec<_>>(), [("a", "30", true), ("b", "3", false)]);
    // Near series b's line at the same x, b is in focus.
    let (bx, by) = rig.at(Pt { series: 1, index: 3 });
    rig.send(Input::PointerMove { x: bx, y: by + 1.0 });
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 1, index: 2 }));
    assert_eq!(rig.send(Input::PointerMove { x: bx, y: by + 1.0 }), Reply::Handled, "the same point: nothing to draw");
    // Off the plot and gone.
    assert_eq!(rig.send(Input::PointerMove { x: 595.0, y: 5.0 }), Reply::Redraw);
    assert_eq!(rig.chart.selected(), None);
    rig.send(Input::PointerMove { x, y });
    assert_eq!(rig.send(Input::PointerLeft), Reply::Redraw);
    assert_eq!(rig.chart.selected(), None);
}

/// The keys move from point to point (past gaps) and series to series, and Home and End go to
/// the ends; a click pins the pointer's point for the keys, a double click activates it.
#[test]
fn keys_move_the_crosshair() {
    let data = ChartData {
        series: vec![
            SeriesData { label: "a".into(), xs: vec![0.0, 1.0, 2.0, 3.0], ys: vec![1.0, f64::NAN, 3.0, 4.0] },
            SeriesData { label: "b".into(), xs: vec![0.5, 2.5], ys: vec![2.0, 2.0] },
        ],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 600, 300) else { return };
    let sel = |rig: &Rig| rig.chart.selected().map(|p| (p.series, p.index));
    assert_eq!(rig.key(NamedKey::ArrowRight), Reply::Redraw);
    assert_eq!(sel(&rig), Some((0, 0)), "the first point to start");
    rig.key(NamedKey::ArrowRight);
    assert_eq!(sel(&rig), Some((0, 2)), "over the gap");
    rig.key(NamedKey::ArrowDown);
    assert_eq!(sel(&rig), Some((1, 1)), "b's point nearest x = 2");
    assert_eq!(rig.key(NamedKey::ArrowDown), Reply::Handled, "no series below");
    rig.key(NamedKey::ArrowUp);
    rig.key(NamedKey::End);
    assert_eq!(sel(&rig), Some((0, 3)));
    assert_eq!(rig.key(NamedKey::ArrowRight), Reply::Handled, "the end");
    rig.key(NamedKey::Home);
    assert_eq!(sel(&rig), Some((0, 0)));
    assert_eq!(rig.key(NamedKey::Enter), Reply::Ignored, "Enter is the caller's");
    let (x, y) = rig.at(Pt { series: 1, index: 0 });
    let press = |clicks| Input::Press { x, y, button: MouseButton::Left, clicks, mods: ModifiersState::empty() };
    assert_eq!(rig.send(press(1)), Reply::Redraw);
    rig.send(Input::PointerLeft);
    assert_eq!(sel(&rig), Some((1, 0)), "the click is the keyboard's point now");
    assert_eq!(rig.send(press(2)), Reply::Action(ChartAction::Activate(PointRef { series: 1, index: 0 })));
}

/// A pie: wedges from the first series' values, the hovered slice and its share.
#[test]
fn pie_slices_are_picked_by_angle() {
    let data = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category(vec!["north".into(), "south".into(), "east".into()]),
        series: vec![SeriesData { label: "sales".into(), xs: vec![0.0, 1.0, 2.0], ys: vec![50.0, 25.0, 25.0] }],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 600, 400) else { return };
    assert_eq!(rig.chart.items(), 3);
    let Ring { centre: (cx, cy), radius: r, .. } = rig.chart.layout.ring();
    // Clockwise from the top: north fills the right half, south the bottom left; the ring's
    // hole picks nothing.
    rig.chart.hover(cx + r * 0.8, cy);
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 0, index: 0 }));
    rig.chart.hover(cx + r * 0.3, cy);
    assert_eq!(rig.chart.selected(), None, "the hole");
    rig.chart.hover(cx - r * 0.8, cy + r * 0.3);
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 0, index: 1 }));
    let (heading, rows) = rig.chart.tooltip(rig.chart.pointer.hover.unwrap());
    assert_eq!((heading.as_str(), rows[0].value.as_str()), ("south", "25 (25%)"));
    rig.key(NamedKey::ArrowRight);
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 0, index: 2 }));
    assert!(rig.chart.toggle(0));
    rig.draw();
    let Ring { centre: (cx, cy), radius: r, .. } = rig.chart.layout.ring();
    rig.chart.hover(cx + r * 0.8, cy);
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 0, index: 1 }), "south fills the right half now");
}

/// Fourth review regressions: tiny/zoomed tick labels stay distinct, extreme f64/time ticks
/// never panic or emit NaN, multi-decade log axes stay logarithmic, zoomed hover/keyboard
/// stay in view, non-positive zoom drops on x_log, and pie charts ignore negative crowding
/// and handle large slice sums.
#[test]
fn axis_zoom_pick_and_pie_edge_cases() {
    // H7: tiny step and zoomed large-number ticks are distinct, never all "0" or "1M".
    let tiny = [axis::tick_label(5e-7, 5e-7), axis::tick_label(1e-6, 5e-7), axis::tick_label(1.5e-6, 5e-7)];
    assert_ne!(tiny[0], "0");
    assert_ne!(tiny[0], tiny[1]);
    assert_ne!(tiny[1], tiny[2]);
    let big = [axis::tick_label(1_000_000.0, 0.5), axis::tick_label(1_000_000.5, 0.5), axis::tick_label(1_000_001.0, 0.5)];
    assert_ne!(big[0], big[1]);
    assert_ne!(big[1], big[2]);

    // H8 & H9: extreme time ticks and extreme f64 ticks never panic or emit NaN.
    let ts = axis::time_step(0, 8_000_000_000_000_000_000, |_| 2.0);
    let _ = axis::time_ticks(0, 8_000_000_000_000_000_000, ts);
    let _ = axis::time_ticks(i64::MAX - axis::HOUR, i64::MAX, axis::TimeStep { unit: axis::TimeUnit::Hour, n: 1 });
    let step = axis::nice_step(1.7e308, 1);
    assert!(step.is_finite());
    assert!(axis::ticks_between(1.0, 1.7e308, step).iter().all(|v| v.is_finite()));
    assert!(axis::ticks_between(1e20, 2e20, 1.0).is_empty());

    // M13: multi-decade Decades(n) log step does not fall back to linear ticks.
    let step = axis::log_step(1.0, 1e10, 2);
    assert!(matches!(step, axis::LogStep::Decades(_)));
    let labels = axis::log_labels(1.0, 1e10, step, 2);
    assert!(labels.iter().all(|&(v, _)| v <= 1e10 && (v.log10().round() - v.log10()).abs() < 1e-6), "{labels:?}");

    // L9: subnormal log ticks and extreme log_round_out stay finite.
    let (d, u) = axis::log_round_out(1e-320, 1e-315, axis::LogStep::Decades(1));
    assert!(d > 0.0 && u >= d && u.is_finite());
    let (d2, u2) = axis::log_round_out(1e-200, 1e308, axis::LogStep::Decades(100));
    assert!(d2 > 0.0 && u2.is_finite());

    // H10 & H11: zoomed hover picks in-view point, keyboard skips empty series, x_log drops
    // non-positive zoom.
    let data = ChartData {
        kind: ChartKind::Line,
        x_log: true,
        series: vec![
            SeriesData { label: "empty".into(), xs: vec![1.0], ys: vec![f64::NAN] },
            SeriesData { label: "real".into(), xs: vec![0.0, 10.0, 20.0], ys: vec![1.0, 2.0, 3.0] },
        ],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 640, 360) else { return };
    rig.chart.set_kind(ChartKind::Column, Stacking::Unstacked);
    assert!(rig.chart.zoom_to(-5.0, 18.0));
    rig.chart.set_kind(ChartKind::Line, Stacking::Unstacked);
    assert_eq!(rig.chart.zoom(), None, "non-positive zoom must be dropped on x_log");
    assert!(rig.chart.zoom_to(2.0, 18.0));
    rig.draw();
    assert!(rig.chart.home());
    assert_eq!(rig.chart.selected(), Some(PointRef { series: 1, index: 1 }));

    // M15: pie with 25 huge negative slices still shows positive slices, and huge positive
    // slices split cleanly instead of zero-angle wedges.
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for i in 0..25 {
        xs.push(i as f64);
        ys.push(-1000.0);
    }
    xs.push(25.0);
    ys.push(10.0);
    let pie_data = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category((0..26).map(|i| format!("s{i}")).collect()),
        series: vec![SeriesData { label: "v".into(), xs, ys }],
        ..ChartData::default()
    };
    let Some(mut pie) = Rig::new(pie_data, 400, 300) else { return };
    pie.draw();
    assert!(!pie.chart.is_hidden(25), "positive slice must not be crowded out by negative slices");

    let big_pie = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category(vec!["a".into(), "b".into()]),
        series: vec![SeriesData { label: "v".into(), xs: vec![0.0, 1.0], ys: vec![1e308, 1e308] }],
        ..ChartData::default()
    };
    let Some(mut big) = Rig::new(big_pie, 400, 300) else { return };
    big.draw();
    let w = big.chart.wedges();
    assert_eq!(w.len(), 2);
    assert!((w[0].2 - w[0].1 - std::f64::consts::PI).abs() < 1e-6, "{w:?}");
}

/// The tooltip lists the largest values first, the one in focus pinned among at most ten,
/// and says how many more there are.
#[test]
fn the_tooltip_sorts_and_caps() {
    let series = (0..14).map(|k| SeriesData { label: format!("s{k:02}"), xs: vec![0.0, 1.0, 2.0], ys: vec![k as f64, 100.0 + k as f64, k as f64] }).collect();
    let data = ChartData { series, legend_visible: false, ..ChartData::default() };
    let Some(rig) = Rig::new(data, 700, 360) else { return };
    let p = Pt { series: 2, index: 1 };
    let (_, rows) = rig.chart.tooltip(p);
    let values: Vec<f64> = rows.iter().map(|r| r.v).collect();
    assert!(values.windows(2).all(|w| w[0] >= w[1]), "largest first: {values:?}");
    assert_eq!(rows[0].label, "s13");
    let (kept, more) = super::super::pick::capped(&rows, overlay::TIP_ROWS);
    assert_eq!((kept.len(), more), (10, 4));
    assert!(kept.iter().any(|r| r.focus && r.label == "s02"), "the one in focus stays");
    assert_eq!(kept.iter().filter(|r| r.focus).count(), 1);
    // Numbers on x: the heading names the axis.
    let data = ChartData { series: vec![walk("a", 5, 0.0, 1_000.0, 1.0, 1)], x_title: "bytes".into(), ..ChartData::default() };
    let Some(rig) = Rig::new(data, 700, 360) else { return };
    assert_eq!(rig.chart.tooltip(Pt { series: 0, index: 2 }).0, "bytes: 2,000");
}

/// `select` puts the crosshair on a point the caller names (shown again if hidden, the zoom
/// moved over to it), `cursor_point` gives it back, `describe` says it in words.
#[test]
fn select_and_describe_a_point() {
    let a = SeriesData { label: "a".into(), xs: vec![3.0, 1.0, 2.0, 0.0], ys: vec![30.0, 10.0, 2_000.0, 0.0] };
    let b = walk("b", 100, 0.0, 1.0, 5.0, 2);
    let data = ChartData { series: vec![a, b], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    // Given unsorted: index 2 is x 2.
    assert!(rig.chart.select(PointRef { series: 0, index: 2 }));
    assert_eq!(rig.chart.cursor_point(), Some(PointRef { series: 0, index: 2 }));
    let info = rig.chart.describe(PointRef { series: 0, index: 2 }).expect("a point");
    assert_eq!(info, PointInfo { item: 0, series: "a".into(), x: "2".into(), value: "2,000".into() });
    assert_eq!(rig.chart.describe(PointRef { series: 0, index: 9 }), None);
    // Hidden, then selected: shown again; outside the zoom: the zoom moves to it, as wide.
    assert!(rig.chart.zoom_to(10.0, 20.0));
    rig.chart.set_hidden(1, true);
    rig.draw();
    let width = rig.chart.zoom().map(|(lo, hi)| hi - lo).unwrap();
    assert!(rig.chart.select(PointRef { series: 1, index: 80 }));
    assert!(!rig.chart.is_hidden(1));
    let (lo, hi) = rig.chart.zoom().expect("still zoomed");
    assert!(lo <= 80.0 && 80.0 <= hi, "{lo}..{hi}");
    assert!(((hi - lo) - width).abs() < 1e-6);
    // A pie's slice: its name and value.
    let pie = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category(vec!["north".into(), "south".into()]),
        series: vec![SeriesData { label: "sales".into(), xs: vec![0.0, 1.0], ys: vec![3_000.0, 1_000.0] }],
        ..ChartData::default()
    };
    let Some(rig) = Rig::new(pie, 600, 400) else { return };
    let info = rig.chart.describe(PointRef { series: 0, index: 1 }).expect("a slice");
    assert_eq!((info.item, info.series.as_str(), info.x.as_str(), info.value.as_str()), (1, "sales", "south", "1,000"));
}

/// Ctrl and a click on a bar or a legend row ask the caller to filter; a press on an axis's
/// title or the legend's figure asks for their menus; a double click on a legend row shows
/// that item alone, undoing what its first click did.
#[test]
fn presses_ask_the_caller() {
    let regions = vec!["North".to_string(), "South".into(), "East".into()];
    let series = (0..3).map(|k| SeriesData { label: format!("{}", 2024 + k), xs: vec![0.0, 1.0, 2.0], ys: vec![10.0, 20.0 + k as f64, 30.0] }).collect();
    let data =
        ChartData { kind: ChartKind::Column, x: XScale::Category(regions), series, x_title: "region".into(), y_title: "sales".into(), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 900, 400) else { return };
    let bar = rig.at(Pt { series: 1, index: 1 });
    let below = (bar.0, bar.1 + 6.0);
    rig.send(Input::PointerMove { x: below.0, y: below.1 });
    match click(&mut rig, below, 1, ModifiersState::CONTROL) {
        Reply::Action(ChartAction::Filter { item, point }) => {
            assert_eq!(item, Some(1));
            assert_eq!(point, Some(PointRef { series: 1, index: 1 }));
        }
        other => panic!("{other:?}"),
    }
    let row = rig.chart.legend_row(2).expect("a row");
    let mid = (row.x as f64 + 30.0, (row.y + row.h / 2) as f64);
    assert_eq!(click(&mut rig, mid, 1, ModifiersState::CONTROL), Reply::Action(ChartAction::Filter { item: Some(2), point: None }));
    let x_title = rig.chart.layout.axes().x_title_at;
    let at = (x_title.x as f64 + 2.0, x_title.y as f64 + 2.0);
    assert!(matches!(click(&mut rig, at, 1, ModifiersState::empty()), Reply::Action(ChartAction::AxisTitle { x: true, .. })));
    let y_title = rig.chart.layout.axes().y_title_at;
    let at = (y_title.x as f64 + 2.0, y_title.y as f64 + 2.0);
    assert!(matches!(click(&mut rig, at, 1, ModifiersState::empty()), Reply::Action(ChartAction::AxisTitle { x: false, .. })));
    let f = rig.chart.layout.figure_at;
    let at = (f.x as f64 + 2.0, f.y as f64 + 2.0);
    assert!(matches!(click(&mut rig, at, 1, ModifiersState::empty()), Reply::Action(ChartAction::FigureMenu { .. })));
    // A double click: the first hides it, the second shows it alone.
    click(&mut rig, mid, 1, ModifiersState::empty());
    assert!(rig.chart.is_hidden(2));
    click(&mut rig, mid, 2, ModifiersState::empty());
    assert_eq!(rig.chart.alone_item(), Some(2));
    assert!(!rig.chart.is_hidden(2));
}

/// The pill of the crosshair's x hides the labels of x it would crowd, whole, and leaves the
/// others; the tooltip keeps off the axis under the plot.
#[test]
fn the_crosshair_pill_hides_the_labels_beside_it() {
    let data = ChartData { series: (0..12).map(|k| walk(&format!("s{k}"), 200, 0.0, 1.0, 50.0, k)).collect(), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 800, 300) else { return };
    let plain = rig.buf.clone();
    // At x = 108 the pill stands just beside the label of 100, which it would crowd.
    let p = Pt { series: 0, index: 108 };
    let (x, y) = rig.at(p);
    rig.chart.hover(x, y);
    rig.draw();
    let (l, t, w) = (rig.chart.layout.clone(), rig.theme.clone(), rig.w);
    let px = |buf: &[u32], x: i32, y: i32| buf[(y * w + x) as usize];
    // The pill: its edge in the accent, under the plot.
    let below = l.plot.bottom() + 2..rig.h;
    let edge: Vec<(i32, i32)> = below.clone().flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| px(&rig.buf, x, y) == t.accent).collect();
    let (x0, x1) = (edge.iter().map(|e| e.0).min().expect("a pill"), edge.iter().map(|e| e.0).max().unwrap());
    let (y0, y1) = (edge.iter().map(|e| e.1).min().unwrap(), edge.iter().map(|e| e.1).max().unwrap());
    // Its rounded edge, anti-aliased, lies a few pixels outside its pixels in the accent.
    let in_pill = |x: i32, y: i32| (x0 - 4..=x1 + 4).contains(&x) && (y0..=y1).contains(&y);
    let mut covered = 0;
    // The labels near the pill (further off, the tooltip's shadow may dim them).
    for (v, _) in &l.axes().cat_ticks {
        let c = l.axes().cat.px(*v).round() as i32;
        if c < x0 - 60 || c > x1 + 60 {
            continue;
        }
        // Around a label's middle, in the rows of the labels: ink there is the label's (the
        // tooltip's faint shadow aside).
        let far = |p: u32| [0, 8, 16].iter().any(|&sh| ((p >> sh) & 0xff).abs_diff((t.bg >> sh) & 0xff) > 40);
        let ink = |buf: &[u32]| {
            (y0..=y1).flat_map(|y| (c - 12..c + 12).map(move |x| (x, y))).filter(|&(x, y)| x >= 0 && x < w && !in_pill(x, y) && far(px(buf, x, y))).count()
        };
        let (before, now) = (ink(&plain), ink(&rig.buf));
        assert!(now == 0 || now == before, "a label at {c} shows in part: {now} of {before}");
        covered += usize::from(before > 0 && now == 0);
    }
    assert!(covered > 0, "the labels by the pill were covered");
    // The tooltip's panel (a long run of its surface's colour) does not reach under the plot.
    for y in below {
        let run = (0..w).filter(|&x| !in_pill(x, y)).fold((0, 0), |(run, most), x| {
            let run = if px(&rig.buf, x, y) == t.raised { run + 1 } else { 0 };
            (run, most.max(run))
        });
        assert!(run.1 < 30, "the tooltip in row {y}");
    }
}

/// The tooltip stays within the plot, off the legend at its right and the axes: beside the
/// point away from the pointer, on the other side where that has no room, pushed in where
/// neither has; only one wider than the plot may use the whole chart.
#[test]
fn the_tooltip_stays_within_the_plot() {
    let plot = Rect::new(40, 20, 600, 300);
    let bounds = Rect::new(0, 0, 900, 360);
    let inside = |r: Rect| r.x >= plot.x && r.right() <= plot.right() && r.y >= plot.y && r.bottom() <= plot.bottom();
    // A point at the plot's right end, the pointer at its left: the right has no room (the
    // legend is there), so it goes left.
    let r = overlay::place_tooltip(plot, bounds, (635, 100), (160, 80), false, 14);
    assert!(inside(r) && r.right() <= 635, "{r:?}");
    // At its left end with the pointer at the right: on the right.
    let r = overlay::place_tooltip(plot, bounds, (45, 100), (160, 80), true, 14);
    assert!(inside(r) && r.x >= 45, "{r:?}");
    // In the middle of a narrow plot where neither side has room: pushed in, still inside.
    let narrow = Rect::new(40, 20, 200, 300);
    let r = overlay::place_tooltip(narrow, bounds, (140, 100), (150, 80), true, 14);
    assert!(r.x >= narrow.x && r.right() <= narrow.right(), "{r:?}");
    // Far below the plot (a fixed axis): at the plot's bottom edge.
    let r = overlay::place_tooltip(plot, bounds, (300, 2_000), (160, 80), true, 14);
    assert_eq!(r.bottom(), plot.bottom());
    // At twice the scale, everything doubled, the same holds.
    let (plot2, bounds2) = (Rect::new(80, 40, 1200, 600), Rect::new(0, 0, 1800, 720));
    let r = overlay::place_tooltip(plot2, bounds2, (1270, 200), (320, 160), false, 28);
    assert!(r.x >= plot2.x && r.right() <= plot2.right() && r.right() <= 1270, "{r:?}");
    // Wider than the plot: within the chart.
    let r = overlay::place_tooltip(narrow, bounds, (140, 100), (400, 80), true, 14);
    assert!(r.x >= bounds.x && r.right() <= bounds.right(), "{r:?}");
}

/// With the run before drawn, the tooltip gives the focused series' value then and the change
/// since; the drag's pill falls with a real minus and says one phrase either way.
#[test]
fn the_tooltip_compares_with_the_run_before() {
    let now = SeriesData { label: "web".into(), xs: (0..10).map(f64::from).collect(), ys: vec![100.0; 10] };
    let other = SeriesData { label: "api".into(), xs: (0..10).map(f64::from).collect(), ys: vec![50.0; 10] };
    let data = ChartData { series: vec![now, other], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data.clone(), 900, 360) else { return };
    assert!(rig.chart.tooltip(Pt { series: 0, index: 4 }).1.iter().all(|r| r.before.is_none()), "no run before");
    let mut before = data.clone();
    before.series[0].ys = vec![125.0; 10];
    rig.chart.set_previous(Some(before));
    rig.draw();
    let (_, rows) = rig.chart.tooltip(Pt { series: 0, index: 4 });
    let web = rows.iter().find(|r| r.item == 0).unwrap();
    assert_eq!(web.before.as_deref(), Some("before 125 · \u{2212}20 %"));
    assert!(rows.iter().find(|r| r.item == 1).unwrap().before.is_none(), "only the series in focus");
    assert_eq!(axis::signed_percent(12.4), "+12 %");
    assert_eq!(axis::signed_percent(-18.0), "\u{2212}18 %");
    assert_eq!(axis::signed_percent(0.2), "0 %");
}

/// A run with a name (the same block a day before) names its series with it, in the tooltip
/// and in the line above the chart; matched by the series' own names, as the run before is.
#[test]
fn a_run_with_a_name_names_its_series() {
    let line = |label: &str, y: f64| SeriesData { label: label.into(), xs: (0..10).map(f64::from).collect(), ys: vec![y; 10] };
    let data = ChartData { series: vec![line("web-6", 180.0)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data.clone(), 900, 360) else { return };
    let before = ChartData { series: vec![line("web-6", 160.0), line("web-9", 1.0)], ..data.clone() };
    rig.chart.set_previous_named(Some(before.clone()), Some("a day before"));
    rig.draw();
    assert_eq!(rig.chart.previous_name(), Some("a day before"));
    assert_eq!(rig.chart.previous_series(), ["web-6 (a day before)"], "only the series this run has");
    let (_, rows) = rig.chart.tooltip(Pt { series: 0, index: 4 });
    assert_eq!(rows[0].before.as_deref(), Some("web-6 (a day before) 160 · +13 %"));
    assert_eq!(rig.chart.note(), "Dashed: web-6 (a day before).");
    // Two series: the line names the run.
    let two = ChartData { series: vec![line("web-6", 180.0), line("web-9", 2.0)], ..data.clone() };
    rig.chart.set_data(two);
    rig.chart.set_previous_named(Some(before.clone()), Some("a day before"));
    rig.draw();
    assert_eq!(rig.chart.previous_series(), ["web-6 (a day before)", "web-9 (a day before)"]);
    assert_eq!(rig.chart.note(), "Dashed: each series a day before.");
    // Without a name it is the run before, and taken away, nothing.
    rig.chart.set_previous(Some(before));
    assert_eq!((rig.chart.previous_name(), rig.chart.previous_series()[0].as_str()), (None, "web-6"));
    assert_eq!(rig.chart.note(), "");
    rig.chart.set_previous_named(None, None);
    assert!(rig.chart.previous_series().is_empty() && !rig.chart.has_previous());
}

/// The pixel row the reference line is drawn along, in window pixels: of the rows where the
/// frame differs from the same frame without the line, the one that differs most (the line
/// crosses the plot, its pill is a short way along it). None where the frame has no line.
fn reference_row(rig: &mut Rig) -> Option<i32> {
    rig.draw();
    let with = rig.buf.clone();
    let reference = rig.chart.reference();
    rig.chart.set_reference(None);
    rig.draw();
    rig.chart.set_reference(reference);
    let w = rig.w as usize;
    let differ = |y: usize| with[y * w..][..w].iter().zip(&rig.buf[y * w..][..w]).filter(|(a, b)| a != b).count();
    (0..rig.h as usize).map(|y| (y as i32, differ(y))).filter(|&(_, n)| n > 0).max_by_key(|&(_, n)| n).map(|(y, _)| y)
}

/// The reference line of the one series shown is drawn with no crosshair too, and always at
/// the value of the rows shown: after the filter changed the rows (which takes the crosshair
/// away) at the new rows' median, never at the one worked out for the rows before.
#[test]
fn the_reference_line_follows_the_rows_shown() {
    let series = |pts: &[(f64, f64)]| SeriesData { label: "a".into(), xs: pts.iter().map(|p| p.0).collect(), ys: pts.iter().map(|p| p.1).collect() };
    let all: Vec<(f64, f64)> = (0..=10).map(|k| (f64::from(k), f64::from(k) * 10.0)).collect();
    let data = ChartData { series: vec![series(&all)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data.clone(), 700, 360) else { return };
    let row = |rig: &Rig, v: f64| rig.chart.val_of(0).px(v).round() as i32 + rig.chart.rect.y;
    rig.chart.set_reference(Some(Reference::Median));
    assert_eq!(reference_row(&mut rig), Some(row(&rig, 50.0)), "drawn without a crosshair");
    let (x, y) = rig.at(Pt { series: 0, index: 3 });
    rig.chart.hover(x, y);
    assert_eq!(reference_row(&mut rig), Some(row(&rig, 50.0)), "the series in focus");
    // The filter keeps five rows over the same range of values, whose median is 20.
    let kept = [all[0], all[1], all[2], all[3], all[10]];
    rig.chart.set_data(ChartData { series: vec![series(&kept)], ..data });
    let drawn = reference_row(&mut rig);
    assert_eq!(rig.chart.shown.y_range, (0.0, 100.0));
    assert_eq!(drawn, Some(row(&rig, 20.0)), "the new rows' median");
}

/// On a pie chart, `select` only accepts positive slices of the first series: other series and
/// zero or negative slices are rejected, and drawing an empty pie keeps its empty message.
#[test]
fn pie_select_rejects_other_series_and_non_positive_slices() {
    let data = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category(vec!["zero".into(), "neg".into(), "pos".into()]),
        series: vec![
            SeriesData { label: "first".into(), xs: vec![0.0, 1.0, 2.0], ys: vec![0.0, -1.0, 10.0] },
            SeriesData { label: "second".into(), xs: vec![0.0, 1.0, 2.0, 3.0, 4.0], ys: vec![1.0, 2.0, 3.0, 4.0, 5.0] },
        ],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 600, 400) else { return };
    assert!(!rig.chart.select(PointRef { series: 1, index: 4 }), "second series with index past series 0");
    assert!(!rig.chart.select(PointRef { series: 1, index: 0 }), "second series rejected");
    assert!(!rig.chart.select(PointRef { series: 0, index: 0 }), "zero slice rejected");
    assert!(!rig.chart.select(PointRef { series: 0, index: 1 }), "negative slice rejected");
    assert_eq!(rig.chart.cursor_point(), None);
    assert!(rig.chart.select(PointRef { series: 0, index: 2 }), "positive slice accepted");
    assert_eq!(rig.chart.cursor_point(), Some(PointRef { series: 0, index: 2 }));
    rig.draw();
}

/// Switching to a pie before the next draw clears axis hover cursors over stale overview,
/// figure, and axis title rects.
#[test]
fn cursor_icon_ignores_stale_axes_after_switching_to_pie() {
    use crate::window::CursorIcon;

    let data = ChartData {
        kind: ChartKind::Line,
        x_title: "time".into(),
        y_title: "value".into(),
        series: vec![walk("a", 50, 0.0, 1.0, 10.0, 1), walk("b", 50, 0.0, 1.0, 20.0, 2)],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    assert!(rig.chart.zoom_to(10.0, 30.0));
    rig.draw();
    let overview = rig.chart.layout.axes().overview;
    let x_title = rig.chart.layout.axes().x_title_at;
    let figure = rig.chart.layout.figure_at;
    assert!(!overview.is_empty() && !x_title.is_empty() && !figure.is_empty());
    let mid = |r: Rect| (r.x as f64 + r.w as f64 / 2.0, r.y as f64 + r.h as f64 / 2.0);
    assert_eq!(rig.chart.cursor_icon(mid(overview).0, mid(overview).1), CursorIcon::Grab);
    assert_eq!(rig.chart.cursor_icon(mid(x_title).0, mid(x_title).1), CursorIcon::Pointer);
    assert_eq!(rig.chart.cursor_icon(mid(figure).0, mid(figure).1), CursorIcon::Pointer);

    rig.chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
    assert_eq!(rig.chart.cursor_icon(mid(overview).0, mid(overview).1), CursorIcon::Default);
    assert_eq!(rig.chart.cursor_icon(mid(x_title).0, mid(x_title).1), CursorIcon::Default);
    assert_eq!(rig.chart.cursor_icon(mid(figure).0, mid(figure).1), CursorIcon::Default);
}

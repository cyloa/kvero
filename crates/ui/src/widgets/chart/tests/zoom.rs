//! Zooming: a drag along x and its release, the wheel's zoom and pan, zooming out, and what
//! a zoom costs and draws.

use super::*;

/// A press at `from`, the pointer dragged to `to`, released: x in window pixels, at the plot's
/// middle height.
pub(super) fn drag(rig: &mut Rig, from: f64, to: f64) -> Reply<ChartAction> {
    let y = (rig.chart.layout.plot.y + rig.chart.layout.plot.h / 2) as f64;
    rig.send(Input::Press { x: from, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
    rig.send(Input::PointerMove { x: (from + to) / 2.0, y });
    rig.send(Input::PointerMove { x: to, y });
    let r = rig.send(Input::Release { x: to, y, button: MouseButton::Left });
    rig.draw();
    r
}

/// A drag over the plot zooms into the range it spans; the values' axis follows what shows
/// there (where the line crosses the plot's edges too), the reduction is made again for that
/// range alone, and Alt+Left steps back out, to the whole range at last. A drag too short to
/// mean a range is a click.
#[test]
fn a_drag_zooms_and_alt_left_zooms_out() {
    let n = 100_000;
    let data = ChartData { series: vec![walk("a", n, 0.0, 1.0, 100.0, 9)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    let whole = rig.chart.shown.x_range;
    let plot = rig.chart.layout.plot;
    let px = |rig: &Rig, x: f64| rig.chart.layout.axes().cat.px(x);
    assert_eq!(rig.chart.work_done().1, 1);
    // Too short: nothing.
    let at = px(&rig, 50_000.0);
    drag(&mut rig, at, at + 3.0);
    assert_eq!(rig.chart.zoom(), None);
    assert!(!rig.chart.dragging());
    // From 20,000 to 30,000.
    let (a, b) = (px(&rig, 20_000.0), px(&rig, 30_000.0));
    let want = (rig.chart.layout.axes().cat.value(a), rig.chart.layout.axes().cat.value(b));
    assert_eq!(drag(&mut rig, b, a), Reply::Redraw, "either way round");
    assert_eq!(rig.chart.zoom(), Some(want));
    assert_eq!(rig.chart.shown.x_range, want);
    assert_eq!(rig.chart.work_done().1, 2, "reduced again for the range");
    // The reduction: of the points in the range and one either side, the same as reducing them
    // alone; at most four per pixel column.
    let s = &rig.chart.data.series[0];
    let first = s.xs.partition_point(|&x| x < want.0) - 1;
    let last = s.xs.partition_point(|&x| x <= want.1);
    let kept = &rig.chart.reduced.series[0].points;
    assert!(kept.iter().all(|&i| (first..=last).contains(&(i as usize))), "only the range's points");
    assert!(kept.len() <= 4 * plot.w as usize + 8, "{} kept", kept.len());
    let l = &rig.chart.layout;
    let ax = l.axes();
    let mut alone = Vec::new();
    reduce::line(&s.xs[first..=last], &s.ys[first..=last], |x| ax.cat.px(x).floor() as i64, &mut alone);
    assert_eq!(kept, &alone.iter().map(|&i| i + first as u32).collect::<Vec<_>>());
    // The values' axis: what shows in the range, and where the line crosses its ends.
    let (lo, hi) = s.ys[first + 1..last].iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &y| (lo.min(y), hi.max(y)));
    let (lo, hi) = [crossing(s, want.0), crossing(s, want.1)].iter().fold((lo, hi), |(lo, hi), &y| (lo.min(y), hi.max(y)));
    assert_eq!(rig.chart.shown.y_range, (lo, hi));
    // Keys stay in the range: Home is its first point.
    rig.key(NamedKey::Home);
    assert_eq!(rig.chart.pointer.cursor.map(|p| p.index), Some(first + 1));
    rig.key(NamedKey::ArrowLeft);
    assert_eq!(rig.chart.pointer.cursor.map(|p| p.index), Some(first + 1), "not past the range's start");
    // Deeper, then out a step and out to the whole range.
    let (c, d) = (px(&rig, 22_000.0), px(&rig, 23_000.0));
    drag(&mut rig, c, d);
    assert_eq!(rig.chart.zoom_depth(), 2);
    let alt = ModifiersState::ALT;
    assert_eq!(rig.send(Input::named(NamedKey::ArrowLeft, alt)), Reply::Redraw);
    assert_eq!(rig.chart.zoom(), Some(want));
    assert_eq!(rig.send(Input::named(NamedKey::ArrowLeft, alt)), Reply::Redraw);
    rig.draw();
    assert_eq!((rig.chart.zoom(), rig.chart.shown.x_range), (None, whole));
    assert_eq!(rig.send(Input::named(NamedKey::ArrowLeft, alt)), Reply::Handled, "nothing more to zoom out of");
    // Under the plot, over the x axis's labels, a drag zooms too.
    let y = (plot.bottom() + 6) as f64;
    rig.send(Input::Press { x: px(&rig, 60_000.0), y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
    assert!(rig.chart.dragging());
    rig.send(Input::PointerMove { x: px(&rig, 70_000.0), y });
    rig.send(Input::Release { x: px(&rig, 70_000.0), y, button: MouseButton::Left });
    assert!(rig.chart.zoom().is_some_and(|(a, b)| (a - 60_000.0).abs() < 300.0 && (b - 70_000.0).abs() < 300.0), "{:?}", rig.chart.zoom());
    assert!(rig.chart.zoom_reset());
}

/// A drag whose release will not come ends without zooming: when the pointer leaves the
/// window, or when the caller ends it.
#[test]
fn a_drag_ends_without_its_release() {
    let data = ChartData { series: vec![walk("a", 1_000, 0.0, 1.0, 100.0, 9)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    let p = rig.chart.layout.plot;
    let (x, y) = ((p.x + p.w / 4) as f64, (p.y + p.h / 2) as f64);
    let press = Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
    rig.send(press.clone());
    rig.send(Input::PointerMove { x: x + 200.0, y });
    assert!(rig.chart.dragging());
    assert_eq!(rig.send(Input::PointerLeft), Reply::Redraw, "the band goes");
    assert!(!rig.chart.dragging());
    assert_eq!(rig.send(Input::Release { x: x + 200.0, y, button: MouseButton::Left }), Reply::Ignored);
    assert_eq!(rig.chart.zoom(), None);
}

/// A zoom on categories takes them whole; a zoom over times stays on the same times when the
/// data comes again from another base (the filter), and goes with a pie.
#[test]
fn zooms_on_categories_and_over_new_data() {
    let names: Vec<String> = (0..10).map(|i| format!("c{i}")).collect();
    let data = ChartData {
        kind: ChartKind::Column,
        x: XScale::Category(names),
        series: vec![SeriesData { label: "n".into(), xs: (0..10).map(f64::from).collect(), ys: (1..=10).map(f64::from).collect() }],
        ..ChartData::default()
    };
    let mut chart = Chart::new();
    chart.set_data(data);
    assert!(chart.zoom_to(2.3, 5.6));
    assert_eq!(chart.zoom(), Some((2.5, 5.5)), "the categories whose middle it spans");
    assert!(chart.zoom_to(3.1, 3.2));
    assert_eq!(chart.zoom(), Some((2.5, 3.5)), "at least one");
    chart.update_view();
    assert_eq!(chart.shown.y_range, (0.0, 4.0), "from zero to c3's value");
    assert!(!chart.zoom_to(2.6, 3.4), "the range shown already");

    let base = ticks_of(2026, 12, 3, 8, 0, 0);
    let series = |from: i64| vec![SeriesData { label: "t".into(), xs: (0..10).map(|k| (k * HOUR - from) as f64).collect(), ys: vec![1.0; 10] }];
    let mut chart = Chart::new();
    chart.set_data(ChartData { x: XScale::Time { base }, series: series(0), ..ChartData::default() });
    assert!(chart.zoom_to((2 * HOUR) as f64, (4 * HOUR) as f64));
    // The same rows less the first hour: the base moves an hour on.
    chart.set_data(ChartData { x: XScale::Time { base: base + HOUR }, series: series(HOUR), ..ChartData::default() });
    assert_eq!(chart.zoom(), Some((HOUR as f64, (3 * HOUR) as f64)));
    chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
    assert_eq!(chart.zoom(), None);
    assert!(!chart.zoom_to(0.0, 1.0), "a pie has no x");
}

/// Zoomed between two hourly points, down to a millisecond and below, the points either side
/// are billions of pixels off the plot: a line still crosses all of it, flat or sloped, alone
/// or stacked, and no kind overflows its pixel arithmetic (a debug build checks).
#[test]
fn a_deep_zoom_draws_the_line_across_the_plot() {
    let hour = HOUR as f64;
    let xs: Vec<f64> = (0..24).map(|k| k as f64 * hour).collect();
    let series = vec![
        SeriesData { label: "flat".into(), xs: xs.clone(), ys: vec![5.0; 24] },
        SeriesData { label: "sloped".into(), xs, ys: (0..24).map(|k| (k % 5) as f64).collect() },
    ];
    let mid = 10.5 * hour;
    let kinds = [
        (ChartKind::Line, Stacking::Unstacked),
        (ChartKind::Area, Stacking::Unstacked),
        (ChartKind::Area, Stacking::Stacked),
        (ChartKind::Scatter, Stacking::Unstacked),
        (ChartKind::Column, Stacking::Unstacked),
        (ChartKind::Column, Stacking::Stacked),
    ];
    for (kind, stacking) in kinds {
        let data = ChartData { kind, stacking, x: XScale::Time { base: 0 }, series: series.clone(), ..ChartData::default() };
        let Some(mut rig) = Rig::new(data, 600, 300) else { return };
        let plot_w = rig.chart.layout.plot.w as usize;
        // A second, a millisecond, ten microseconds (in ticks of 100 ns).
        for span in [1e7, 1e4, 1e2] {
            rig.chart.zoom_reset();
            assert!(rig.chart.zoom_to(mid - span / 2.0, mid + span / 2.0));
            rig.draw();
            let p = rig.chart.layout.plot;
            for (x, y) in [(p.x + 5, p.y + p.h / 2), (p.right() - 5, p.y + 5)] {
                rig.send(Input::PointerMove { x: x as f64, y: y as f64 });
                rig.draw();
            }
            rig.key(NamedKey::Home);
            rig.draw();
            if matches!(kind, ChartKind::Line | ChartKind::Area) {
                for s in 0..2 {
                    let n = columns_with(&rig, rig.chart.item_color(&rig.theme, s));
                    assert!(n > plot_w * 9 / 10, "{kind:?} {stacking:?} over {span} ticks: series {s} crosses {n} of {plot_w} columns");
                }
            }
        }
    }
}

/// Zoomed into 200 of 500,000 points, a step further in or out costs what the range holds,
/// whatever the kind: a stacked chart's stacks, which the zoom does not change, are not made
/// again, and bars are drawn and named for the range alone. Each kind's step is timed against
/// the same chart of 4,000 points zoomed as far, the two in turn, so whatever else the machine
/// does weighs on both alike.
#[test]
fn a_zoom_step_costs_what_the_range_holds() {
    let kinds = [
        (ChartKind::Area, Stacking::Stacked),
        (ChartKind::Column, Stacking::Stacked),
        (ChartKind::Column, Stacking::Unstacked),
        (ChartKind::Bar, Stacking::Unstacked),
        (ChartKind::Bar, Stacking::Stacked100),
    ];
    // Two series of `n` points, zoomed into 400 of them in the middle.
    let rig = |kind, stacking, n: usize| {
        let series: Vec<SeriesData> = (0..2).map(|s| walk(&format!("s{s}"), n, 0.0, 1.0, 100.0, s as u64 + 1)).collect();
        let mut rig = Rig::new(ChartData { kind, stacking, series, ..ChartData::default() }, 1600, 900)?;
        let mid = (n / 2) as f64;
        assert!(rig.chart.zoom_to(mid, mid + 400.0));
        rig.draw();
        Some((rig, mid))
    };
    for (kind, stacking) in kinds {
        let (Some(mut many), Some(mut few)) = (rig(kind, stacking, 250_000), rig(kind, stacking, 2_000)) else { return };
        let stacks = many.0.chart.stacks.made();
        let mut steps = [Vec::new(), Vec::new()];
        for i in 0..12 {
            for ((rig, mid), times) in [&mut many, &mut few].into_iter().zip(&mut steps) {
                let t = Instant::now();
                assert!(if i % 2 == 0 { rig.chart.zoom_to(*mid + 100.0, *mid + 300.0) } else { rig.chart.zoom_out() });
                rig.draw();
                times.push(t.elapsed());
            }
        }
        assert_eq!(many.0.chart.stacks.made(), stacks, "{kind:?} {stacking:?}: the stacks were made again for a zoom");
        let [many_ms, few_ms] = steps.map(|mut t| {
            t.sort();
            t[t.len() / 2].as_secs_f64() * 1000.0
        });
        eprintln!("{kind:?} {stacking:?}: a zoom step to 200 points takes {many_ms:.3} ms over 500,000 points, {few_ms:.3} ms over 4,000");
        assert!(many_ms < few_ms * 3.0, "{kind:?} {stacking:?}: a zoom step takes {many_ms:.3} ms over 500,000 points, {few_ms:.3} ms over 4,000");
    }
}

/// Zoomed in, bars are drawn for the points in the range and those either side (at their x,
/// all of them): the same picture as the data cut to a few points past the range gives, wide
/// bars and bars a pixel wide alike, side by side and stacked, upright and across.
#[test]
fn zoomed_bars_are_those_of_the_range() {
    let n = 3_000;
    let series: Vec<SeriesData> = (0..2)
        .map(|s| {
            let mut w = walk(&format!("s{s}"), n, 0.0, 1.0, 20.0, s + 3);
            // Some below zero; at the x either side of the narrow range, two points each, the
            // first the taller.
            w.ys.iter_mut().step_by(7).for_each(|y| *y = -*y);
            for k in [1_000, 1_041] {
                w.xs[k + 1] = w.xs[k];
                (w.ys[k], w.ys[k + 1]) = (60.0, 10.0);
            }
            w
        })
        .collect();
    let cut = |from: usize, to: usize| -> Vec<SeriesData> {
        series.iter().map(|s| SeriesData { label: s.label.clone(), xs: s.xs[from..to].to_vec(), ys: s.ys[from..to].to_vec() }).collect()
    };
    for (kind, stacking) in [
        (ChartKind::Column, Stacking::Unstacked),
        (ChartKind::Column, Stacking::Stacked),
        (ChartKind::Bar, Stacking::Unstacked),
        (ChartKind::Bar, Stacking::Stacked100),
    ] {
        // 40 points, bars wide; 2,000, a pixel or less each.
        for (lo, hi) in [(1_000.3, 1_040.6), (500.4, 2_500.7)] {
            let picture = |series: Vec<SeriesData>| {
                let data = ChartData { kind, stacking, series, legend_visible: false, ..ChartData::default() };
                let mut rig = Rig::new(data, 640, 360)?;
                assert!(rig.chart.zoom_to(lo, hi));
                rig.draw();
                // The overview under the axis shows the whole range, which the cut data lacks.
                let o = rig.chart.layout.axes().overview;
                let mut picture = rig.chart.picture().map(|p| p.2.to_vec())?;
                for y in (o.y - 2..o.bottom() + 2).filter(|_| !o.is_empty()) {
                    picture[(y * 640) as usize..][..640].fill(0);
                }
                Some(picture)
            };
            let Some(whole) = picture(series.clone()) else { return };
            let near = picture(cut(lo as usize - 3, hi as usize + 4)).expect("drawn");
            assert!(whole == near, "{kind:?} {stacking:?} zoomed to {lo}..{hi}: {} pixels differ", snapshots::difference(&whole, &near).0);
        }
    }
}

/// Ctrl and the wheel zoom around the pointer, Shift and the wheel pan, a double click on the
/// empty plot shows the whole range again; a drag let go off the plot only measured.
#[test]
fn the_wheel_zooms_and_pans() {
    let data = ChartData { series: vec![walk("a", 1_000, 0.0, 1.0, 100.0, 4)], legend_visible: false, ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 800, 360) else { return };
    let plot = rig.chart.layout.plot;
    let at = rig.chart.layout.axes().cat.px(250.0);
    let y = (plot.y + plot.h / 2) as f64;
    rig.send(Input::PointerMove { x: at, y });
    let r = rig.send(Input::WheelLines { x: 0.0, y: 1.0, mods: ModifiersState::CONTROL });
    assert_eq!(r, Reply::Redraw);
    rig.draw();
    let (lo, hi) = rig.chart.zoom().expect("zoomed in");
    assert!(lo < 250.0 && 250.0 < hi && hi - lo < 999.0 * 0.85, "{lo}..{hi}");
    // Around the pointer: 250 stays where it was.
    assert!((rig.chart.layout.axes().cat.px(250.0) - at).abs() < 1.5);
    // Shift pans right by a share of the range, as wide.
    rig.send(Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::SHIFT });
    rig.draw();
    let (lo2, hi2) = rig.chart.zoom().expect("still zoomed");
    assert!(lo2 > lo && ((hi2 - lo2) - (hi - lo)).abs() < 1e-6, "{lo}..{hi} to {lo2}..{hi2}");
    // Zoomed, the overview shows under the axis; a press on it pans.
    assert!(!rig.chart.layout.axes().overview.is_empty());
    // Ctrl and the wheel back out: the whole range again.
    for _ in 0..10 {
        rig.send(Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::CONTROL });
        rig.draw();
    }
    assert_eq!(rig.chart.zoom(), None);
    assert!(rig.chart.layout.axes().overview.is_empty());
    // A double click on the empty plot resets a zoom; on a point it activates the point.
    assert!(rig.chart.zoom_to(100.0, 200.0));
    rig.draw();
    let empty = (rig.chart.layout.plot.x as f64 + 3.0, rig.chart.layout.plot.y as f64 + 3.0);
    rig.send(Input::PointerMove { x: empty.0, y: empty.1 });
    let r = click(&mut rig, empty, 2, ModifiersState::empty());
    assert_eq!(r, Reply::Redraw);
    assert_eq!(rig.chart.zoom(), None);
    rig.draw();
    let point = rig.at(Pt { series: 0, index: 500 });
    rig.send(Input::PointerMove { x: point.0, y: point.1 });
    assert!(matches!(click(&mut rig, point, 2, ModifiersState::empty()), Reply::Action(ChartAction::Activate(_))));
    // A drag let go off the chart measures and does not zoom.
    rig.draw();
    let (a, b) = (rig.chart.layout.axes().cat.px(300.0), rig.chart.layout.axes().cat.px(600.0));
    rig.send(Input::Press { x: a, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() });
    rig.send(Input::PointerMove { x: b, y: -40.0 });
    assert!(rig.chart.dragging());
    let Gesture::Zoom(drag) = rig.chart.gesture else { panic!("a zoom is dragged") };
    assert!(!drag.inside);
    rig.draw();
    assert!(rig.chart.measure(drag).iter().any(|l| l.contains("let go to measure")));
    rig.send(Input::Release { x: b, y: -40.0, button: MouseButton::Left });
    assert_eq!(rig.chart.zoom(), None, "let go off the plot");
    assert!(!rig.chart.dragging());
}

/// The overview's line stays on the scale of its thumb: hiding a series that reaches further
/// along x than the first one shown narrows the whole range, and the line is drawn again over
/// the range left, its last point where the thumb's map puts its last x.
#[test]
fn the_overview_follows_the_series_shown() {
    let base = 1_800_000_000 * axis::SECOND;
    let data = ChartData {
        x: XScale::Time { base },
        series: vec![walk("a", 100, 0.0, axis::MINUTE as f64, 100.0, 1), walk("b", 200, 0.0, axis::MINUTE as f64, 50.0, 2)],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    assert!(rig.chart.zoom_to((10 * axis::MINUTE) as f64, (20 * axis::MINUTE) as f64));
    rig.draw();
    let end = |rig: &Rig| {
        let (a, b) = rig.chart.shown.full_x;
        let last = *rig.chart.data.series[0].xs.last().unwrap();
        ((last - a) / (b - a), f64::from(rig.chart.overview.last().expect("a line").0))
    };
    let (want, drawn) = end(&rig);
    assert!((want - 0.5).abs() < 0.01 && (drawn - want).abs() < 1e-3, "{drawn} for {want}");
    assert!(rig.chart.set_hidden(1, true));
    rig.draw();
    assert!(!rig.chart.layout.axes().overview.is_empty(), "still zoomed");
    let (want, drawn) = end(&rig);
    assert!((want - 1.0).abs() < 1e-9 && (drawn - want).abs() < 1e-3, "{drawn} for {want}");
}

/// A chart that picks reports the range a drag spans and does not zoom into it: on columns, the
/// columns whose middle the drag covers, up to where the one after the last would stand; a drag
/// that covers no column's middle picks nothing. The range it is given back is shaded over those
/// columns, and the series the caller chose stays singled out while the pointer singles out none.
#[test]
fn a_chart_that_picks_reports_the_range_and_does_not_zoom() {
    let column = |label: &str, k: f64| SeriesData { label: label.into(), xs: (0..24).map(|i| f64::from(i) * 10.0).collect(), ys: vec![k; 24] };
    let data = ChartData {
        kind: ChartKind::Column,
        stacking: Stacking::Stacked,
        series: vec![column("a", 1.0), column("b", 2.0), column("c", 3.0)],
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    rig.chart.set_picks(true);
    let px = |rig: &Rig, x: f64| rig.chart.layout.axes().cat.px(x);
    // From just before the middle of the column at 50 to just after the one at 80.
    let (a, b) = (px(&rig, 48.0), px(&rig, 82.0));
    assert_eq!(drag(&mut rig, a, b), Reply::Action(ChartAction::Picked { from: 50.0, to: 90.0 }));
    assert_eq!(rig.chart.zoom(), None, "it does not zoom");
    // Between two middles: no column.
    let (a, b) = (px(&rig, 52.0), px(&rig, 58.0));
    assert_eq!(drag(&mut rig, a, b), Reply::Redraw);
    // Given back, the range is shaded over its columns' whole width.
    rig.chart.set_shaded(Some((50.0, 90.0)));
    assert_eq!(rig.chart.shaded_span((50.0, 90.0)), Some((45.0, 85.0)));
    assert_eq!(rig.chart.shaded_span((51.0, 59.0)), None, "no column in it");
    let shaded = rig.chart.picture().map(|(_, _, p)| p.to_vec());
    rig.draw();
    assert_eq!(rig.chart.picture().map(|(_, _, p)| p.to_vec()), shaded, "the shade is drawn over the picture, not into it");
    // The chosen series is singled out, the one under the pointer first.
    rig.chart.set_chosen(Some(1));
    rig.send(Input::PointerLeft);
    assert_eq!(rig.chart.single_out(), Some(1));
    rig.chart.set_chosen(Some(7));
    assert_eq!(rig.chart.single_out(), None, "a series it does not have");
    // A chart that does not pick zooms, as before.
    rig.chart.set_picks(false);
    let (a, b) = (px(&rig, 48.0), px(&rig, 82.0));
    assert_eq!(drag(&mut rig, a, b), Reply::Redraw);
    assert!(rig.chart.zoom().is_some());
}

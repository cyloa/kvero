//! The legend: hiding and showing items, one alone, its colours, its scroll, its figures,
//! the names at the lines' ends, and what it says of a click.

use super::*;

/// A click on a legend row hides its series and another shows it again; a hidden series is
/// not drawn and the others keep their colours. Past twenty series only the twenty largest
/// show at first.
#[test]
fn legend_hides_and_shows_series() {
    let series = (0..25).map(|k| walk(&format!("s{k}"), 50, 0.0, 1.0, 10.0 + k as f64, k)).collect();
    let data = ChartData { series, ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 900, 700) else { return };
    let hidden: Vec<usize> = (0..25).filter(|&i| rig.chart.is_hidden(i)).collect();
    assert_eq!(hidden, [0, 1, 2, 3, 4], "the five smallest totals");
    let color = Chart::color(&rig.theme, 7);
    assert!(rig.count(color) > 0);
    // The rows are 7's, centred; a click there hides it.
    let row = |rig: &Rig, item: usize| {
        let l = &rig.chart.layout;
        ((l.legend.x + l.legend.w / 2) as f64, (l.legend_top + (item - rig.chart.pointer.legend_scroll) as i32 * l.legend_row + l.legend_row / 2) as f64)
    };
    let (x, y) = row(&rig, 7);
    assert_eq!(rig.chart.legend_item_at(x, y), Some(7));
    let press = Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::empty() };
    assert_eq!(rig.send(press.clone()), Reply::Redraw);
    assert!(rig.chart.is_hidden(7));
    rig.draw();
    let swatch_only = rig.count(color);
    assert!(swatch_only < 200, "only the legend's ring is in 7's colour: {swatch_only}");
    assert!(rig.count(Chart::color(&rig.theme, 8)) > 200, "8 keeps its colour");
    rig.send(press);
    assert!(!rig.chart.is_hidden(7));
    // A hidden one switched on.
    assert!(rig.chart.toggle(2));
    assert!(!rig.chart.is_hidden(2));
    assert!(!rig.chart.set_hidden(2, false), "already shown");
}

/// The palette's colours: by item, the same whatever else is hidden.
#[test]
fn colours_follow_the_series() {
    let t = Theme::default();
    assert_eq!(Chart::color(&t, 3), t.series[3]);
    assert_eq!(Chart::color(&t, 23), t.series[3], "past the palette they start over");
}

/// One series alone: Alt and a click on its legend row, Alt+S on the series in focus, or the
/// method; the same again shows what showed before. A click that hides or shows a series
/// makes the choice the user's.
#[test]
fn one_series_alone_and_back() {
    let data = ChartData { series: (0..4).map(|k| walk(&format!("s{k}"), 30, 0.0, 1.0, 10.0 * (k + 1) as f64, k)).collect(), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 800, 400) else { return };
    let hidden = |rig: &Rig| (0..4).map(|i| rig.chart.is_hidden(i)).collect::<Vec<_>>();
    rig.chart.set_hidden(3, true);
    assert!(rig.chart.alone(1));
    assert_eq!(hidden(&rig), [true, false, true, true]);
    assert_eq!(rig.chart.alone_item(), Some(1));
    assert!(rig.chart.alone(2), "another alone");
    assert_eq!(hidden(&rig), [true, true, false, true]);
    assert!(rig.chart.alone(2), "the same: back");
    assert_eq!(hidden(&rig), [false, false, false, true], "as before the first");
    assert_eq!(rig.chart.alone_item(), None);
    // Alt and a click on a legend row.
    rig.draw();
    let l = rig.chart.layout.clone();
    let (x, y) = ((l.legend.x + l.legend.w / 2) as f64, (l.legend_top + l.legend_row / 2) as f64);
    let alt_click = Input::Press { x, y, button: MouseButton::Left, clicks: 1, mods: ModifiersState::ALT };
    assert_eq!(rig.send(alt_click.clone()), Reply::Redraw);
    assert_eq!(hidden(&rig), [false, true, true, true]);
    rig.send(alt_click);
    assert_eq!(hidden(&rig), [false, false, false, true]);
    // Alt+S on the series in focus; a plain click on a row then is the user's own choice.
    rig.key(NamedKey::Home);
    rig.key(NamedKey::ArrowDown);
    assert_eq!(rig.chart.focus_item(), Some(1));
    assert_eq!(rig.send(Input::chord("s", ModifiersState::ALT)), Reply::Redraw);
    assert_eq!(hidden(&rig), [true, false, true, true]);
    assert!(rig.chart.toggle(0));
    assert_eq!(rig.chart.alone_item(), None);
    assert!(rig.chart.show_all());
    assert_eq!(hidden(&rig), [false; 4], "with none alone, every series");
    // A right click on a row names it for the menu.
    let (x, y) = ((l.legend.x + l.legend.w / 2) as f64, (l.legend_top + l.legend_row * 2 + l.legend_row / 2) as f64);
    let menu = rig.send(Input::Press { x, y, button: MouseButton::Right, clicks: 1, mods: ModifiersState::empty() });
    assert_eq!(menu, Reply::Action(ChartAction::Menu { at: (x as i32, y as i32), item: Some(2) }));
    assert_eq!(rig.chart.item_name(2), "s2");
}

/// The colour of a legend item is the one the data gives it, its place in the whole result:
/// a series the filter kept keeps its colour.
#[test]
fn colours_by_the_index_the_data_gives() {
    let data = ChartData { series: vec![walk("b", 40, 0.0, 1.0, 50.0, 1), walk("d", 40, 0.0, 1.0, 20.0, 2)], colors: vec![1, 3], ..ChartData::default() };
    let Some(rig) = Rig::new(data, 600, 300) else { return };
    let t = &rig.theme;
    assert_eq!((rig.chart.item_color(t, 0), rig.chart.item_color(t, 1)), (t.series[1], t.series[3]));
    assert_eq!(rig.chart.item_color(t, 5), t.series[5], "past the list, by place");
    assert!(rig.count(t.series[1]) > 100 && rig.count(t.series[3]) > 100);
    assert_eq!(rig.count(t.series[0]), 0, "not the first colour");
}

/// A turn of the wheel over a long legend draws the legend again, not the chart under it: no
/// new picture is made, and the legend drawn over what was under it is what drawing the
/// whole picture at that scroll gives.
#[test]
fn scrolling_the_legend_draws_the_legend_alone() {
    let series: Vec<SeriesData> = (0..40).map(|s| walk(&format!("series {s}"), 300, 0.0, 1.0, 20.0 + s as f64, s + 1)).collect();
    for (kind, stacking) in [(ChartKind::Column, Stacking::Stacked), (ChartKind::Line, Stacking::Unstacked), (ChartKind::Bar, Stacking::Unstacked)] {
        let data = ChartData { kind, stacking, series: series.clone(), title: "Legend".into(), x_title: "x".into(), ..ChartData::default() };
        let Some(mut rig) = Rig::new(data, 700, 320) else { return };
        let l = rig.chart.layout.legend;
        let (x, y) = ((l.x + l.w / 2) as f64, (l.y + l.h / 2) as f64);
        rig.send(Input::PointerMove { x, y });
        rig.draw();
        let (work, top) = (rig.chart.work_done(), rig.chart.picture().map(|p| p.2.to_vec()));
        assert_eq!(rig.send(Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::empty() }), Reply::Redraw);
        rig.draw();
        assert_eq!(rig.chart.pointer.legend_scroll, 3);
        assert_eq!(rig.chart.work_done(), work, "{kind:?}: the picture was made again for the legend");
        let scrolled = rig.chart.picture().map(|p| p.2.to_vec());
        assert_ne!(scrolled, top, "{kind:?}: the legend scrolled");
        rig.chart.image.forget();
        rig.draw();
        assert_eq!(rig.chart.picture().map(|p| p.2.to_vec()), scrolled, "{kind:?}: as drawn whole");
    }
}

/// The legend's figures follow the kind (Last for lines, Total for columns, Count for dots),
/// can be switched, and are worked out over the range shown: a zoom changes them.
#[test]
fn legend_figures_follow_the_zoom() {
    let s = SeriesData { label: "a".into(), xs: (0..10).map(f64::from).collect(), ys: (1..=10).map(f64::from).collect() };
    let data = ChartData { series: vec![s.clone(), walk("b", 10, 0.0, 1.0, 5.0, 3)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    assert_eq!(rig.chart.figure(), Figure::Last);
    assert_eq!(rig.chart.legend_value(0), "10");
    rig.chart.set_figure(Some(Figure::Total));
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "55");
    assert!(rig.chart.zoom_to(1.5, 4.5));
    rig.draw();
    // 3 + 4 + 5: the points from 2 to 4.
    assert_eq!(rig.chart.legend_value(0), "12");
    for (figure, want) in [(Figure::Avg, "4"), (Figure::Min, "3"), (Figure::Max, "5"), (Figure::Count, "3"), (Figure::Last, "5")] {
        rig.chart.set_figure(Some(figure));
        rig.draw();
        assert_eq!(rig.chart.legend_value(0), want, "{figure:?}");
    }
    rig.chart.set_figure(None);
    rig.chart.set_kind(ChartKind::Column, Stacking::Unstacked);
    assert_eq!(rig.chart.figure(), Figure::Total);
    rig.chart.set_kind(ChartKind::Scatter, Stacking::Unstacked);
    assert_eq!(rig.chart.figure(), Figure::Count);
    // Thousands apart, in the legend's numbers.
    let big = SeriesData { label: "big".into(), xs: vec![0.0, 1.0], ys: vec![1_000.0, 1_234_567.0] };
    let Some(mut rig) = Rig::new(ChartData { series: vec![big], ..ChartData::default() }, 700, 360) else { return };
    rig.draw();
    assert_eq!(rig.chart.legend_value(0), "1,234,567");
}

/// The names at the lines' ends stand a line apart where the lines end together, within the
/// plot, in the order of the lines' ends.
#[test]
fn names_at_line_ends_keep_apart() {
    let series: Vec<SeriesData> = (0..5)
        .map(|k| SeriesData { label: format!("host-{k}"), xs: (0..50).map(f64::from).collect(), ys: (0..50).map(|i| (i as f64) + k as f64 * 0.01).collect() })
        .collect();
    let data = ChartData { series, ..ChartData::default() };
    let Some(rig) = Rig::new(data, 1000, 400) else { return };
    assert!(rig.chart.layout.axes().end_names > 0, "named at their ends");
    let mut ys: Vec<i32> = rig.chart.end_names.iter().map(|e| e.1).collect();
    assert_eq!(ys.len(), 5);
    ys.sort();
    let line = ys.windows(2).map(|w| w[1] - w[0]).min().unwrap_or(0);
    assert!(line >= 14, "a line apart: {ys:?}");
    let plot = rig.chart.layout.plot;
    assert!(ys.iter().all(|&y| y >= plot.y && y <= plot.bottom()), "{ys:?} within {plot:?}");
    // Nine series: too many to name; one: its figure goes in the title line instead.
    let many = (0..9).map(|k| walk(&format!("s{k}"), 20, 0.0, 1.0, 5.0, k)).collect();
    let Some(rig) = Rig::new(ChartData { series: many, ..ChartData::default() }, 1000, 400) else { return };
    assert_eq!(rig.chart.layout.axes().end_names, 0);
    let one = ChartData { series: vec![walk("only", 20, 0.0, 1.0, 5.0, 1)], ..ChartData::default() };
    let Some(rig) = Rig::new(one, 1000, 400) else { return };
    assert!(rig.chart.layout.heading.is_some() && rig.chart.layout.legend.is_empty());
    let mut spread_out = vec![(0, 100), (1, 100), (2, 101), (3, 300)];
    draw::spread(&mut spread_out, 10, 0, 1000);
    assert_eq!(spread_out, [(0, 100), (1, 110), (2, 120), (3, 300)]);
    let mut at_bottom = vec![(0, 95), (1, 99)];
    draw::spread(&mut at_bottom, 10, 0, 100);
    assert_eq!(at_bottom, [(0, 90), (1, 100)]);
}

/// Hovering a legend row singles its series out: the picture washed, that series drawn
/// again; leaving puts the picture back.
#[test]
fn hovering_a_legend_row_singles_out_its_series() {
    let series = (0..4).map(|k| walk(&format!("s{k}"), 200, 0.0, 1.0, 50.0 + 10.0 * k as f64, k)).collect();
    let Some(mut rig) = Rig::new(ChartData { series, ..ChartData::default() }, 900, 400) else { return };
    let plain = rig.buf.clone();
    let row = rig.chart.legend_row(2).expect("a row");
    rig.send(Input::PointerMove { x: row.x as f64 + 30.0, y: (row.y + row.h / 2) as f64 });
    assert_eq!(rig.chart.focus(), Some(2));
    assert_eq!(rig.chart.single_out(), Some(2));
    rig.draw();
    assert_ne!(rig.buf, plain);
    let plot = rig.chart.layout.plot;
    let in_plot = |rig: &Rig, color: u32| {
        (plot.y..plot.bottom()).flat_map(|y| (plot.x..plot.right()).map(move |x| (x, y))).filter(|&(x, y)| rig.buf[(y * rig.w + x) as usize] == color).count()
    };
    assert!(in_plot(&rig, Chart::color(&rig.theme, 2)) > 0, "drawn again in its colour");
    assert_eq!(in_plot(&rig, Chart::color(&rig.theme, 0)), 0, "the others washed");
    rig.send(Input::PointerLeft);
    rig.draw();
    assert_eq!(rig.buf, plain);
}

/// Stacked to 100 %, the legend's total is each series' share of the whole and a count is
/// not offered; elsewhere every figure is.
#[test]
fn a_chart_stacked_to_100_offers_shares() {
    let series = |a: f64, b: f64| {
        vec![SeriesData { label: "a".into(), xs: vec![0.0, 1.0], ys: vec![a, a] }, SeriesData { label: "b".into(), xs: vec![0.0, 1.0], ys: vec![b, b] }]
    };
    let data = ChartData { kind: ChartKind::Column, x: XScale::Category(vec!["x".into(), "y".into()]), series: series(30.0, 10.0), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data.clone(), 900, 360) else { return };
    assert_eq!(rig.chart.figures().len(), Figure::ALL.len());
    assert_eq!(rig.chart.legend_value(0), "60");
    rig.chart.set_data(ChartData { stacking: Stacking::Stacked100, ..data });
    rig.chart.set_figure(Some(Figure::Count));
    rig.draw();
    let figures = rig.chart.figures();
    assert!(figures.contains(&(Figure::Total, "Share")) && !figures.iter().any(|f| f.0 == Figure::Count), "{figures:?}");
    assert_eq!(rig.chart.figure(), Figure::Total, "a count asked for falls back");
    assert_eq!(rig.chart.figure_label(), "Share ▾");
    assert_eq!((rig.chart.legend_value(0).as_str(), rig.chart.legend_value(1).as_str()), ("75%", "25%"));
}

/// The legend says under its rows what a click does, in one line, or in a few where it is
/// narrow, and not where its rows fill it.
#[test]
fn the_legend_says_what_a_click_does() {
    let series = (0..3).map(|k| walk(&format!("s{k}"), 20, 0.0, 1.0, 10.0, k)).collect();
    let Some(rig) = Rig::new(ChartData { series, ..ChartData::default() }, 900, 360) else { return };
    let l = &rig.chart.layout;
    assert!(!l.legend_foot_lines.is_empty(), "under a short legend");
    let said = l.legend_foot_lines.join(" ").to_lowercase().replace(" · ", " ");
    assert_eq!(said, "click hides double click shows alone", "{:?}", l.legend_foot_lines);
    assert!(l.legend_foot.y >= l.legend_top + 3 * l.legend_row && l.legend_foot.bottom() <= l.legend.bottom());
    let series = (0..40).map(|k| walk(&format!("s{k}"), 20, 0.0, 1.0, 10.0, k)).collect();
    let Some(rig) = Rig::new(ChartData { series, ..ChartData::default() }, 900, 360) else { return };
    assert!(rig.chart.layout.legend_foot_lines.is_empty(), "not under a legend that scrolls");
}

/// The names at the lines' ends get the room their longest name needs in bold (as when singled
/// out), so none is cut short while the chart is wide.
#[test]
fn names_at_line_ends_are_not_cut() {
    let names = ["requests", "dependencies", "failures"];
    let series = names.iter().enumerate().map(|(k, n)| walk(n, 50, 0.0, 1.0, 100.0 * (k + 1) as f64, k as u64)).collect();
    let Some(mut rig) = Rig::new(ChartData { series, ..ChartData::default() }, 900, 420) else { return };
    let room = rig.chart.layout.axes().end_names;
    assert!(room > 0, "named at their ends");
    let ui = Ui { text: &mut rig.text, theme: &rig.theme, scale: 1.0, now: Instant::now(), glide: false };
    let bold = ui.text.measure("dependencies", crate::text::Face::SmallBold).ceil() as i32;
    assert!(room - ui.px(layout::END_NAME_INSET) >= bold, "{room} for {bold}");
}

/// A few categories cut short each keep their name under their column, none dropped for the
/// gap between them.
#[test]
fn names_cut_short_all_show() {
    let names: Vec<String> =
        ["Amsterdam-Noord", "Rotterdam Centrum", "Den Haag Mariahoeve", "Utrecht Overvecht"].iter().map(|n| format!("{n} and around")).collect();
    let data = ChartData {
        kind: ChartKind::Column,
        x: XScale::Category(names),
        series: vec![SeriesData { label: "n".into(), xs: (0..4).map(f64::from).collect(), ys: vec![50.0, 57.0, 89.0, 12.0] }],
        legend_visible: false,
        ..ChartData::default()
    };
    let Some(rig) = Rig::new(data, 420, 380) else { return };
    let l = &rig.chart.layout;
    let ax = l.axes();
    assert_eq!(ax.cat_turned, 0, "across, cut short");
    // Ink under each column's middle, in the labels' row.
    let y = l.plot.bottom() + 8;
    for (x, _) in &ax.cat_ticks {
        let p = ax.cat.px(*x).round() as i32;
        let ink = (y..y + 10).flat_map(|y| (p - 15..p + 15).map(move |x| (x, y))).filter(|&(x, y)| rig.buf[(y * rig.w + x) as usize] != rig.theme.bg).count();
        assert!(ink > 0, "a name under the column at {p}");
    }
}

/// Restoring the previous hidden set via `alone` / `show_all` clears the cursor when its series
/// becomes hidden again.
#[test]
fn show_all_clears_cursor_on_rehidden_series() {
    let data = ChartData { series: vec![walk("s0", 20, 0.0, 1.0, 10.0, 1), walk("s1", 20, 0.0, 1.0, 20.0, 2)], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    assert!(rig.chart.set_hidden(0, true));
    assert!(rig.chart.alone(0));
    assert!(rig.chart.select(PointRef { series: 0, index: 5 }));
    assert_eq!(rig.chart.cursor_point(), Some(PointRef { series: 0, index: 5 }));
    assert!(rig.chart.alone(0), "restores previous hidden state where series 0 was hidden");
    assert!(rig.chart.is_hidden(0));
    assert_eq!(rig.chart.cursor_point(), None);
}

/// Scrolling the legend is a no-op when the legend is laid out inline over the plot.
#[test]
fn inline_legend_does_not_scroll() {
    let data = ChartData { series: (0..3).map(|k| walk(&format!("s{k}"), 20, 0.0, 1.0, 10.0 * (k + 1) as f64, k)).collect(), ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 240) else { return };
    assert!(!rig.chart.layout.inline.is_empty(), "short pane uses inline legend");
    assert!(rig.chart.layout.legend.is_empty());
    let before = rig.chart.picture().map(|p| p.2.to_vec());
    assert!(!rig.chart.scroll_legend(1));
    assert_eq!(rig.chart.pointer.legend_scroll, 0);
    rig.draw();
    assert_eq!(rig.chart.picture().map(|p| p.2.to_vec()), before);
}

/// The point at a place is of the column there; the legend and what is outside the plot have
/// none, wherever the crosshair stands.
#[test]
fn the_legend_has_no_point() {
    let data = ChartData { kind: ChartKind::Column, series: (0..3).map(|k| walk(&format!("s{k}"), 3, 0.0, 1.0, 10.0, k)).collect(), ..ChartData::default() };
    let Some(rig) = Rig::new(data, 700, 360) else { return };
    let plot = rig.chart.layout.plot;
    let (x, y) = ((plot.x + plot.w / 2) as f64, (plot.y + plot.h * 3 / 4) as f64);
    assert!(rig.chart.point_at(x, y).is_some());
    let row = rig.chart.legend_row(2).expect("a row");
    assert_eq!(rig.chart.point_at((row.x + row.w / 2) as f64, (row.y + row.h / 2) as f64), None);
    assert_eq!(rig.chart.point_at(-5.0, -5.0), None);
}

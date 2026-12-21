//! A chart that is a part of a page, which chooses a series and picks hours with it: the
//! legend's clicks, no menus, the grey series, picking with the keys, and how the others look
//! beside a chosen one.

use super::*;
use crate::theme::{LATTE, SERIES_CONTRAST, contrast};
use crate::window::CursorIcon;

const NONE: ModifiersState = ModifiersState::empty();

/// Stacked columns, one every 10 from 0 on, of `n` series.
fn columns(n: usize) -> ChartData {
    let series =
        (0..n).map(|k| SeriesData { label: format!("s{k}"), xs: (0..12).map(|i| f64::from(i) * 10.0).collect(), ys: vec![1.0 + k as f64; 12] }).collect();
    ChartData { kind: ChartKind::Column, stacking: Stacking::Stacked, series, x_title: "x".into(), y_title: "y".into(), ..ChartData::default() }
}

fn row(rig: &Rig, item: usize) -> (f64, f64) {
    let r = rig.chart.legend_row(item).expect("a row");
    (f64::from(r.x + 30), f64::from(r.y + r.h / 2))
}

fn middle(r: Rect) -> (f64, f64) {
    (f64::from(r.x) + f64::from(r.w) / 2.0, f64::from(r.y) + f64::from(r.h) / 2.0)
}

/// Where the legend chooses, a click on a row tells the caller and hides nothing, Ctrl and a
/// click hides and shows, and Alt or a double click shows the series alone; what was hidden
/// stays so. The line under the rows says it.
#[test]
fn a_click_in_the_legend_chooses() {
    let Some(mut rig) = Rig::new(columns(4), 900, 400) else { return };
    let hidden = |rig: &Rig| (0..4).map(|i| rig.chart.is_hidden(i)).collect::<Vec<_>>();
    // A click that hid a series before is not undone by a later double click.
    let at = row(&rig, 1);
    click(&mut rig, at, 1, NONE);
    assert_eq!(hidden(&rig), [false, true, false, false], "hides, as the chart is made");
    rig.chart.set_chooses(true);
    rig.draw();
    // The count of those shown stands over the rows once one is hidden, and moves them.
    let at = row(&rig, 1);
    assert_eq!(rig.chart.layout.legend_foot_lines.join(" "), "Click chooses Double click shows alone Ctrl+click hides");
    assert_eq!(click(&mut rig, at, 1, NONE), Reply::Action(ChartAction::Chosen { item: 1 }), "a hidden one too");
    assert_eq!(hidden(&rig), [false, true, false, false]);
    assert_eq!(click(&mut rig, at, 1, ModifiersState::CONTROL), Reply::Redraw);
    assert_eq!(hidden(&rig), [false; 4], "shown again");
    rig.chart.set_hidden(1, true);
    rig.draw();
    let at = row(&rig, 2);
    assert_eq!(click(&mut rig, at, 1, NONE), Reply::Action(ChartAction::Chosen { item: 2 }));
    assert_eq!(click(&mut rig, at, 2, NONE), Reply::Redraw);
    assert_eq!((rig.chart.alone_item(), hidden(&rig)), (Some(2), vec![true, true, false, true]));
    click(&mut rig, at, 1, NONE);
    click(&mut rig, at, 2, NONE);
    assert_eq!((rig.chart.alone_item(), hidden(&rig)), (None, vec![false, true, false, false]), "what showed before, 1 hidden still");
    assert_eq!(click(&mut rig, at, 1, ModifiersState::ALT), Reply::Redraw);
    assert_eq!(rig.chart.alone_item(), Some(2));
    assert_eq!(rig.chart.cursor_icon(at.0, at.1), CursorIcon::Pointer);
}

/// For a caller without menus the figure says no "▾" and gives no action, nor do the titles or
/// Ctrl and a click, which are what they are elsewhere: a press beside the plot, a plain click.
#[test]
fn without_menus_there_is_nothing_to_open() {
    let Some(mut rig) = Rig::new(columns(3), 900, 400) else { return };
    let places = |rig: &Rig| [rig.chart.layout.figure_at, rig.chart.layout.axes().x_title_at, rig.chart.layout.axes().y_title_at].map(middle);
    assert_eq!(rig.chart.figure_label(), "Total ▾");
    for (x, y) in places(&rig) {
        assert_eq!(rig.chart.cursor_icon(x, y), CursorIcon::Pointer);
    }
    rig.chart.set_menus(false);
    rig.draw();
    assert_eq!(rig.chart.figure_label(), "Total");
    for (x, y) in places(&rig) {
        assert_eq!(rig.chart.cursor_icon(x, y), CursorIcon::Default);
        assert!(!matches!(click(&mut rig, (x, y), 1, NONE), Reply::Action(_)));
    }
    let bar = rig.at(Pt { series: 1, index: 4 });
    assert_eq!(click(&mut rig, (bar.0, bar.1 + 6.0), 1, ModifiersState::CONTROL), Reply::Redraw);
    assert_eq!(rig.chart.cursor_point(), Some(PointRef { series: 1, index: 4 }), "as a plain click");
    let at = row(&rig, 1);
    assert_eq!(click(&mut rig, at, 1, ModifiersState::CONTROL), Reply::Redraw);
    assert!(rig.chart.is_hidden(1), "in the legend too");
    // A right click is the caller's still.
    let menu = Input::Press { x: bar.0, y: bar.1, button: MouseButton::Right, clicks: 1, mods: NONE };
    assert!(matches!(rig.send(menu), Reply::Action(ChartAction::Menu { .. })));
}

/// The series that stands for all others is drawn in Other's grey wherever its colour shows, in
/// a picture and in an SVG, and in its own again when none does.
#[test]
fn the_series_of_all_others_is_grey() {
    for theme in [Theme::default(), Theme::of(LATTE)] {
        let Some(mut rig) = Rig::new(columns(3), 900, 400) else { return };
        rig.theme = theme;
        let (own, grey) = (Chart::color(&rig.theme, 2), rig.theme.fg_faint);
        rig.draw();
        assert!(rig.count(own) > 2_000);
        rig.chart.set_neutral(Some(2));
        assert_eq!(rig.chart.item_color(&rig.theme, 2), grey);
        assert_eq!(rig.chart.svg_size(), None, "to be drawn first");
        rig.draw();
        assert_eq!(rig.count(own), 0, "neither its bars nor its swatch");
        assert!(rig.count(grey) > 2_000);
        let svg = rig.chart.svg(&mut rig.text, &rig.theme).expect("drawn");
        assert!(svg.contains(&format!("#{grey:06x}")) && !svg.contains(&format!("#{own:06x}")));
        rig.chart.set_neutral(None);
        rig.draw();
        assert!(rig.count(grey) <= 2_000);
        // A pie's items are slices, which it says nothing of.
        rig.chart.set_neutral(Some(2));
        rig.chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
        assert_eq!(rig.chart.item_color(&rig.theme, 2), own);
    }
}

fn picked(from: f64, to: f64) -> Reply<ChartAction> {
    Reply::Action(ChartAction::Picked { from, to })
}

/// Space picks the column under the crosshair, and Shift with Left and Right everything from the
/// column the first of them started at, in a drag's convention; without a crosshair they put
/// one where the arrows do.
#[test]
fn the_keys_pick_columns() {
    let Some(mut rig) = Rig::new(columns(3), 900, 400) else { return };
    let shift = |rig: &mut Rig, key: NamedKey| rig.send(Input::named(key, ModifiersState::SHIFT));
    let (left, right) = (NamedKey::ArrowLeft, NamedKey::ArrowRight);
    let index = |rig: &Rig| rig.chart.cursor_point().map(|p| p.index);
    // On a chart that does not pick these are what they were.
    assert_eq!(rig.key(NamedKey::Space), Reply::Ignored);
    assert_eq!((shift(&mut rig, right), index(&rig)), (Reply::Redraw, Some(0)));
    assert_eq!((shift(&mut rig, right), index(&rig)), (Reply::Redraw, Some(1)));
    rig.chart.set_data(columns(3));
    rig.chart.set_picks(true);
    rig.draw();
    // Without a crosshair: only that.
    assert_eq!((rig.key(NamedKey::Space), index(&rig)), (Reply::Redraw, Some(0)));
    assert_eq!(rig.key(NamedKey::Space), picked(0.0, 10.0));
    rig.chart.set_data(columns(3));
    assert_eq!((shift(&mut rig, left), index(&rig)), (Reply::Redraw, Some(11)), "at the end going left");
    assert_eq!(shift(&mut rig, right), picked(110.0, 120.0), "nowhere to go: its own column");
    // Out from a column, back over it and to the other side.
    rig.key(NamedKey::Home);
    for _ in 0..4 {
        rig.key(right);
    }
    assert_eq!(shift(&mut rig, right), picked(40.0, 60.0), "the crosshair's own column with it");
    assert_eq!(shift(&mut rig, right), picked(40.0, 70.0));
    assert_eq!(shift(&mut rig, left), picked(40.0, 60.0));
    assert_eq!(shift(&mut rig, left), picked(40.0, 50.0));
    assert_eq!(shift(&mut rig, left), picked(30.0, 50.0));
    assert_eq!(rig.key(NamedKey::Space), picked(30.0, 40.0), "the one under the crosshair");
    assert_eq!(shift(&mut rig, right), picked(30.0, 50.0), "and on from there");
    // The pointer coming over another column does not move what is being extended.
    let (x, y) = rig.at(Pt { series: 0, index: 9 });
    rig.send(Input::PointerMove { x, y: y + 3.0 });
    assert_eq!(rig.chart.selected().map(|p| p.index), Some(9));
    assert_eq!(shift(&mut rig, right), picked(30.0, 60.0));
    // Other keys with these, and Ctrl or Alt with Space, are the caller's.
    assert_eq!(rig.send(Input::named(NamedKey::Space, ModifiersState::CONTROL)), Reply::Ignored);
    assert_eq!(rig.key(NamedKey::Enter), Reply::Ignored);
    // Zoomed in, a pick stays in the range shown.
    assert!(rig.chart.zoom_to(25.0, 65.0));
    rig.draw();
    rig.key(NamedKey::End);
    assert_eq!(shift(&mut rig, right), picked(60.0, 70.0));
}

/// A pick being extended ends with a plain arrow, Home or End, new data, a click or a drag on the
/// plot and a new choice of the caller's: the next starts at the crosshair.
#[test]
fn a_pick_by_the_keys_ends_with_what_moves_the_crosshair() {
    let Some(mut rig) = Rig::new(columns(3), 900, 400) else { return };
    rig.chart.set_picks(true);
    let right = |rig: &mut Rig| rig.send(Input::named(NamedKey::ArrowRight, ModifiersState::SHIFT));
    let start = |rig: &mut Rig| {
        rig.key(NamedKey::Home);
        rig.key(NamedKey::ArrowRight);
        right(rig);
        assert_eq!(right(rig), picked(10.0, 40.0));
    };
    start(&mut rig);
    rig.key(NamedKey::ArrowRight);
    assert_eq!(right(&mut rig), picked(40.0, 60.0), "a plain arrow");
    start(&mut rig);
    rig.key(NamedKey::ArrowRight);
    rig.key(NamedKey::ArrowLeft);
    assert_eq!(right(&mut rig), picked(30.0, 50.0), "back where it was");
    start(&mut rig);
    rig.key(NamedKey::ArrowDown);
    assert_eq!(right(&mut rig), picked(30.0, 50.0), "another series");
    start(&mut rig);
    rig.key(NamedKey::End);
    assert_eq!(right(&mut rig), picked(110.0, 120.0), "End");
    start(&mut rig);
    let (x, y) = rig.at(Pt { series: 0, index: 6 });
    click(&mut rig, (x, y + 3.0), 1, NONE);
    assert_eq!(right(&mut rig), picked(60.0, 80.0), "a click");
    start(&mut rig);
    let px = |rig: &Rig, x: f64| rig.chart.layout.axes().cat.px(x);
    let (a, b) = (px(&rig, 48.0), px(&rig, 82.0));
    assert_eq!(zoom::drag(&mut rig, a, b), picked(50.0, 90.0));
    assert_eq!(right(&mut rig), picked(50.0, 70.0), "a drag, from where it was pressed");
    start(&mut rig);
    rig.chart.set_chosen(Some(1));
    assert_eq!(rig.chart.cursor_point(), None);
    assert_eq!(right(&mut rig), Reply::Redraw, "a crosshair first");
    assert_eq!(right(&mut rig), picked(0.0, 20.0), "a choice");
    start(&mut rig);
    rig.chart.set_chosen(Some(1));
    assert_eq!(right(&mut rig), picked(10.0, 50.0), "the same choice again changes nothing");
    rig.chart.set_data(columns(3));
    rig.draw();
    assert_eq!((right(&mut rig), right(&mut rig)), (Reply::Redraw, picked(0.0, 20.0)), "new data");
    // The crosshair's series hidden, the crosshair goes and the pick with it.
    start(&mut rig);
    rig.chart.set_hidden(0, true);
    assert_eq!((right(&mut rig), right(&mut rig)), (Reply::Redraw, picked(0.0, 20.0)));
}

/// On a line the keys pick x: one point's own, or from the one the pick started at to the
/// crosshair's. A pie has none to pick.
#[test]
fn the_keys_pick_x_on_a_line() {
    let data = ChartData { series: vec![SeriesData { label: "a".into(), xs: vec![1.0, 2.5, 4.0], ys: vec![1.0, 2.0, 3.0] }], ..ChartData::default() };
    let Some(mut rig) = Rig::new(data, 700, 360) else { return };
    rig.chart.set_picks(true);
    rig.key(NamedKey::ArrowRight);
    assert_eq!(rig.key(NamedKey::Space), picked(1.0, 1.0));
    assert_eq!(rig.send(Input::named(NamedKey::ArrowRight, ModifiersState::SHIFT)), picked(1.0, 2.5));
    rig.chart.set_kind(ChartKind::Pie, Stacking::Unstacked);
    rig.draw();
    assert_eq!(rig.key(NamedKey::Space), Reply::Ignored);
    assert_eq!(rig.send(Input::named(NamedKey::ArrowRight, ModifiersState::SHIFT)), Reply::Redraw, "the first slice");
}

/// Under a series the caller chose the others keep about 2:1 with the background, whatever their
/// colour and the theme, and less than the chosen one has, which stays as it was; under the
/// pointer they are washed further, as on every chart.
#[test]
fn beside_a_chosen_series_the_others_can_be_read() {
    for theme in [Theme::default(), Theme::of(LATTE)] {
        for c in theme.series.into_iter().chain([theme.fg_faint]) {
            let (own, left) = (contrast(c, theme.bg), contrast(draw::quiet(c, theme.bg), theme.bg));
            assert!((1.98..2.6).contains(&left), "{c:06x}: {left} of {own}");
            assert!(left < SERIES_CONTRAST * 0.87, "{c:06x}: {left} is near a chosen one's");
        }
        let Some(mut rig) = Rig::new(columns(4), 900, 400) else { return };
        rig.theme = theme;
        rig.draw();
        // The middle of each series' part of a column, as drawn.
        let at: Vec<(i32, i32)> = (0..4)
            .map(|s| {
                let (c0, c1, v0, v1) = rig.chart.bar_span(Pt { series: s, index: 5 }).expect("a bar");
                (((c0 + c1) / 2.0) as i32, ((v0 + v1) / 2.0) as i32)
            })
            .collect();
        let seen = |rig: &Rig| at.iter().map(|&(x, y)| contrast(rig.buf[(y * rig.w + x) as usize], rig.theme.bg)).collect::<Vec<_>>();
        let full = seen(&rig);
        rig.chart.set_chosen(Some(1));
        rig.draw();
        let chosen = seen(&rig);
        let (x, y) = row(&rig, 1);
        rig.send(Input::PointerMove { x, y });
        rig.draw();
        let hovered = seen(&rig);
        assert_eq!((chosen[1], hovered[1]), (full[1], full[1]), "in its own colour");
        for s in [0, 2, 3] {
            assert!((1.98..2.6).contains(&chosen[s]), "{s}: {}", chosen[s]);
            assert!(hovered[s] < 1.75, "{s} under the pointer: {}", hovered[s]);
        }
        rig.send(Input::PointerLeft);
        rig.draw();
        assert_eq!(seen(&rig), chosen, "and back");
    }
}

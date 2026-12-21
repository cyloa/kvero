//! Offscreen snapshots of a chart of durations that the user chooses in and picks from: the load
//! by query and one query's history. Written with the other charts' (see `snapshots`):
//! `cargo test -p kvero-ui load_snapshots -- --ignored`.

use super::*;
use crate::widgets::snapshots::{Shot, clear, snap};

/// The time each of a few queries took per slot of `step` ticks, `n` of them, with all others
/// last: `level` is about what the first takes, in the unit the chart is told.
fn load(n: usize, step: i64, level: f64) -> ChartData {
    let names = ["query 41", "query 7", "query 1204", "query 88", "query 302", "All others"];
    let series = names
        .iter()
        .enumerate()
        .map(|(k, name)| {
            let mut rng = Rng::new(300 + k as u64);
            let share = [1.0, 0.7, 0.45, 0.4, 0.3, 0.6][k];
            let busy = |i: usize| 0.55 + 0.45 * (i as f64 / n as f64 * std::f64::consts::TAU).sin();
            let ys = (0..n).map(|i| level * share * busy(i) * (0.5 + rng.next())).collect();
            SeriesData { label: name.to_string(), xs: (0..n).map(|i| (i as i64 * step) as f64).collect(), ys }
        })
        .collect();
    ChartData {
        kind: ChartKind::Column,
        stacking: Stacking::Stacked,
        x: XScale::Time { base: ticks_of(2026, 12, 3, 0, 0, 0) },
        series,
        legend_title: "query".into(),
        y_title: "duration".into(),
        ..ChartData::default()
    }
}

/// A chart as a page of its own shows one: it chooses and picks, has no menus, and its last
/// series is all others.
fn page_chart(data: ChartData, values: Values) -> Chart {
    let mut chart = Chart::new();
    let others = data.series.iter().position(|s| s.label == "All others");
    chart.set_data(data);
    chart.set_values(values);
    chart.set_picks(true);
    chart.set_chooses(true);
    chart.set_menus(false);
    chart.set_neutral(others);
    chart
}

fn draw(s: &mut Shot, c: &mut Canvas, chart: &mut Chart, r: Rect) {
    let mut ui = s.ui();
    chart.draw(c, &mut ui, r);
}

#[test]
#[ignore]
fn load_snapshots() {
    // A day by the hour, in seconds: as it is, and with a query chosen and hours picked.
    snap("chart-load-day", 1300, 400, |s, c| {
        clear(s, c);
        let mut chart = page_chart(load(24, HOUR, 700.0), Values::Seconds);
        draw(s, c, &mut chart, s.r(0, 0, 650, 400));
        let mut chart = page_chart(load(24, HOUR, 700.0), Values::Seconds);
        chart.set_chosen(Some(2));
        chart.set_shaded(Some(((9 * HOUR) as f64, (13 * HOUR) as f64)));
        draw(s, c, &mut chart, s.r(650, 0, 650, 400));
    });
    // The same with another query chosen, one with the chosen one hovered in the legend, whose
    // wash is the pointer's.
    snap("chart-load-chosen", 1300, 400, |s, c| {
        clear(s, c);
        let mut chart = page_chart(load(24, HOUR, 700.0), Values::Seconds);
        chart.set_chosen(Some(0));
        draw(s, c, &mut chart, s.r(0, 0, 650, 400));
        let mut chart = page_chart(load(24, HOUR, 700.0), Values::Seconds);
        let r = s.r(650, 0, 650, 400);
        chart.set_chosen(Some(0));
        draw(s, c, &mut chart, r);
        if let Some(row) = chart.legend_row(1) {
            chart.hover(f64::from(row.x + 30), f64::from(row.y + row.h / 2));
        }
        draw(s, c, &mut chart, r);
    });
    // Twelve columns and fewer, with their totals: wide, narrow and narrower.
    snap("chart-load-totals", 1300, 360, |s, c| {
        clear(s, c);
        for (x, w, n) in [(0, 600, 12), (600, 380, 12), (980, 320, 9)] {
            let mut chart = page_chart(load(n, 2 * HOUR, 700.0), Values::Seconds);
            draw(s, c, &mut chart, s.r(x, 0, w, 360));
        }
    });
    // A pick by the keys: the crosshair, what it shows of its column, and the range shaded.
    snap("chart-load-keys", 900, 420, |s, c| {
        clear(s, c);
        let mut chart = page_chart(load(24, HOUR, 700.0), Values::Seconds);
        let r = s.r(0, 0, 900, 420);
        draw(s, c, &mut chart, r);
        let shift = ModifiersState::SHIFT;
        for (key, mods) in [(NamedKey::ArrowRight, ModifiersState::empty()); 6].into_iter().chain([(NamedKey::ArrowRight, shift); 4]) {
            if let Reply::Action(ChartAction::Picked { from, to }) = s.send(|ui, host| chart.handle(ui, host, &Input::named(key, mods))) {
                chart.set_shaded(Some((from, to)));
            }
        }
        draw(s, c, &mut chart, r);
    });
    // One query's history: milliseconds, on a linear axis, on a log one over a wide range, and
    // hours in seconds.
    snap("chart-load-history", 1350, 320, |s, c| {
        clear(s, c);
        let line = |level: f64, spread: f64, seed: u64| {
            let mut rng = Rng::new(seed);
            let ys = (0..60).map(|k| level * 10f64.powf((rng.next() - 0.5) * spread + if k > 40 { spread / 2.0 } else { 0.0 })).collect();
            let series = vec![SeriesData { label: "average".into(), xs: (0..60).map(|k| (k * HOUR) as f64).collect(), ys }];
            ChartData { x: XScale::Time { base: ticks_of(2026, 12, 3, 0, 0, 0) }, series, title: "Duration".into(), ..ChartData::default() }
        };
        let mut chart = page_chart(line(420.0, 0.3, 7), Values::Millis);
        draw(s, c, &mut chart, s.r(0, 0, 450, 320));
        let mut chart = page_chart(ChartData { y_log: true, ..line(2_500.0, 3.0, 8) }, Values::Millis);
        let r = s.r(450, 0, 450, 320);
        draw(s, c, &mut chart, r);
        if let Some((x, y)) = chart.point_px(Pt { series: 0, index: 44 }) {
            chart.hover(x + f64::from(r.x), y + f64::from(r.y));
        }
        draw(s, c, &mut chart, r);
        let mut chart = page_chart(line(9_000.0, 0.6, 9), Values::Seconds);
        draw(s, c, &mut chart, s.r(900, 0, 450, 320));
    });
}

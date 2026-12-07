//! Offscreen snapshots of charts: every kind, stacked and not, many series, one point, gaps,
//! time axes over minutes, days and months, a crosshair from the pointer and from the keys,
//! a zoom being dragged and zoomed in, log scales, one series alone, crowded categories,
//! 500,000 points beside the same points unreduced; thirty series with one singled out, names
//! at the lines' ends in local time (also written as SVG), the legend in one line and in the
//! title line, panels, Top N and Other with a donut, the run before with a reference line,
//! and a drag that only measures. In the dark theme, the light one
//! (Catppuccin Latte) and the dark one at scale 2, written with the other widgets' snapshots
//! (see `widgets::snapshots`): `cargo test -p kvero-ui chart_snapshots -- --ignored`.

use super::*;
use crate::widgets::snapshots::{Shot, clear, dir, snap};

/// The pixels that differ between two pictures of the same size, and of those the ones that
/// differ by more than a quarter in some channel.
pub(in crate::widgets::chart) fn difference(a: &[u32], b: &[u32]) -> (usize, usize) {
    let (mut differ, mut far) = (0, 0);
    for (&p, &q) in a.iter().zip(b) {
        match apart(p, q) {
            0 => {}
            d => {
                differ += 1;
                far += usize::from(d > 64);
            }
        }
    }
    (differ, far)
}

/// How far apart two pixels are: the most any channel differs by.
fn apart(p: u32, q: u32) -> u32 {
    [0, 8, 16].iter().map(|&sh| ((p >> sh) & 0xff).abs_diff((q >> sh) & 0xff)).max().unwrap_or(0)
}

fn chart_of(data: ChartData) -> Chart {
    let mut chart = Chart::new();
    chart.set_data(data);
    chart
}

fn draw(s: &mut Shot, c: &mut Canvas, chart: &mut Chart, r: Rect) {
    let mut ui = s.ui();
    chart.draw(c, &mut ui, r);
}

/// Draws `chart` into `r`, puts the pointer on point `p` (sorted) and draws it again.
fn hovered(s: &mut Shot, c: &mut Canvas, chart: &mut Chart, r: Rect, p: Pt) {
    draw(s, c, chart, r);
    if let Some((x, y)) = chart.point_px(p) {
        chart.hover(x + r.x as f64, y + r.y as f64);
    }
    draw(s, c, chart, r);
}

/// A series over time: `n` points `step` ticks apart from the base, a random walk.
fn over_time(label: &str, n: usize, step: i64, y0: f64, seed: u64) -> SeriesData {
    walk(label, n, 0.0, step as f64, y0, seed)
}

/// Requests per minute and the like, which move about a level and keep above zero.
fn traffic(label: &str, n: usize, step: i64, level: f64, seed: u64) -> SeriesData {
    let mut rng = Rng::new(seed);
    let mut s = SeriesData { label: label.into(), ..SeriesData::default() };
    let mut y = level;
    for k in 0..n {
        let daily = (k as f64 / n as f64 * std::f64::consts::TAU * 2.0).sin() * level * 0.3;
        y += (level + daily - y) * 0.2 + (rng.next() - 0.5) * level * 0.25;
        s.xs.push((k as i64 * step) as f64);
        s.ys.push(y.max(0.0).round());
    }
    s
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
#[ignore]
fn chart_snapshots() {
    let base = ticks_of(2026, 12, 3, 8, 0, 0);
    // Minutes: three series over two hours, a title, a note and both axes' titles, hovered.
    snap("chart-time-minutes", 900, 420, |s, c| {
        clear(s, c);
        let data = ChartData {
            x: XScale::Time { base },
            series: vec![traffic("requests", 120, MINUTE, 900.0, 1), traffic("dependencies", 120, MINUTE, 420.0, 2), traffic("failures", 120, MINUTE, 35.0, 3)],
            title: "Requests per minute".into(),
            note: "ySplit=panels is drawn as one chart.".into(),
            x_title: "timestamp (UTC)".into(),
            y_title: "count".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        let r = s.r(0, 0, 900, 420);
        hovered(s, c, &mut chart, r, Pt { series: 1, index: 70 });
    });
    // Days: hourly over ten days, with gaps (a run of missing hours, a lone point between two).
    snap("chart-time-days", 900, 380, |s, c| {
        clear(s, c);
        let mut a = traffic("eu-west", 240, axis::HOUR, 120.0, 4);
        let mut b = traffic("us-east", 240, axis::HOUR, 80.0, 5);
        for k in 60..90 {
            a.ys[k] = f64::NAN;
        }
        for k in (150..160).chain(161..170) {
            b.ys[k] = f64::NAN;
        }
        let data = ChartData {
            x: XScale::Time { base: ticks_of(2026, 11, 26, 0, 0, 0) },
            series: vec![a, b],
            title: "Sessions, with gaps".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 900, 380));
    });
    // Months: daily over fourteen months, as an area from zero.
    snap("chart-time-months", 900, 360, |s, c| {
        clear(s, c);
        let data = ChartData {
            kind: ChartKind::Area,
            x: XScale::Time { base: ticks_of(2025, 10, 1, 0, 0, 0) },
            series: vec![traffic("active users", 425, axis::DAY, 12_000.0, 6)],
            title: "Active users per day".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 900, 360));
    });
    // Numbers on x, few points (each with a dot), values in millions.
    snap("chart-line-number", 900, 360, |s, c| {
        clear(s, c);
        let a = walk("p50", 30, 0.0, 25_000.0, 2.4e6, 7);
        let b = walk("p95", 30, 0.0, 25_000.0, 4.1e6, 8);
        let data =
            ChartData { series: vec![a, b], title: "Latency by payload size".into(), x_title: "bytes".into(), y_title: "ns".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 900, 360));
    });
    // Areas: overlapping, stacked and stacked to 100%, side by side.
    snap("chart-area", 1260, 380, |s, c| {
        clear(s, c);
        let series =
            || (0..4).map(|k| traffic(["web", "api", "worker", "cron"][k], 96, 30 * MINUTE, 400.0 / (k + 1) as f64, 10 + k as u64)).collect::<Vec<_>>();
        for (i, (stacking, title)) in
            [(Stacking::Unstacked, "Areas"), (Stacking::Stacked, "Stacked"), (Stacking::Stacked100, "Stacked to 100%")].into_iter().enumerate()
        {
            let data = ChartData { kind: ChartKind::Area, stacking, x: XScale::Time { base }, series: series(), title: title.into(), ..ChartData::default() };
            let mut chart = chart_of(data);
            draw(s, c, &mut chart, s.r(i as i32 * 420, 0, 420, 380));
        }
    });
    // Columns over categories: side by side (with a negative value), stacked, stacked to 100%.
    snap("chart-columns", 1260, 380, |s, c| {
        clear(s, c);
        let regions = names(&["North", "South", "East", "West", "Central", "Islands"]);
        let series = |neg: bool| {
            (0..3)
                .map(|k| {
                    let mut rng = Rng::new(20 + k as u64);
                    let ys = (0..6).map(|i| if neg && k == 2 && i == 3 { -140.0 } else { (rng.next() * 300.0 + 40.0).round() }).collect();
                    SeriesData { label: ["2024", "2025", "2026"][k].into(), xs: (0..6).map(|i| i as f64).collect(), ys }
                })
                .collect::<Vec<_>>()
        };
        for (i, (stacking, title)) in
            [(Stacking::Unstacked, "Columns"), (Stacking::Stacked, "Stacked"), (Stacking::Stacked100, "Stacked to 100%")].into_iter().enumerate()
        {
            let data = ChartData {
                kind: ChartKind::Column,
                stacking,
                x: XScale::Category(regions.clone()),
                series: series(i == 0),
                title: title.into(),
                ..ChartData::default()
            };
            let mut chart = chart_of(data);
            draw(s, c, &mut chart, s.r(i as i32 * 420, 0, 420, 380));
        }
    });
    // Bars across: side by side and stacked, the second hovered.
    snap("chart-bars", 1100, 420, |s, c| {
        clear(s, c);
        let teams = names(&["Payments", "Search", "Checkout", "Identity", "Notifications", "Reporting and analytics", "Billing", "Mobile"]);
        let series = || {
            (0..2)
                .map(|k| {
                    let mut rng = Rng::new(30 + k as u64);
                    SeriesData {
                        label: ["errors", "warnings"][k].into(),
                        xs: (0..8).map(|i| i as f64).collect(),
                        ys: (0..8).map(|_| (rng.next() * 900.0).round()).collect(),
                    }
                })
                .collect::<Vec<_>>()
        };
        let data = ChartData {
            kind: ChartKind::Bar,
            x: XScale::Category(teams.clone()),
            series: series(),
            title: "Bars".into(),
            x_title: "team".into(),
            y_title: "messages".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 550, 420));
        let data = ChartData {
            kind: ChartKind::Bar,
            stacking: Stacking::Stacked,
            x: XScale::Category(teams),
            series: series(),
            title: "Stacked".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(550, 0, 550, 420), Pt { series: 1, index: 2 });
    });
    // Pies: seven slices with one hovered, and a single slice.
    snap("chart-pie", 1000, 380, |s, c| {
        clear(s, c);
        let browsers = names(&["Chrome", "Safari", "Edge", "Firefox", "Samsung Internet", "Opera", "Other"]);
        let data = ChartData {
            kind: ChartKind::Pie,
            x: XScale::Category(browsers),
            series: vec![SeriesData {
                label: "sessions".into(),
                xs: (0..7).map(|i| i as f64).collect(),
                ys: vec![6_510.0, 1_830.0, 1_290.0, 640.0, 330.0, 210.0, 190.0],
            }],
            title: "Sessions by browser".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(0, 0, 560, 380), Pt { series: 0, index: 1 });
        let data = ChartData {
            kind: ChartKind::Pie,
            x: XScale::Category(names(&["all"])),
            series: vec![SeriesData { label: "n".into(), xs: vec![0.0], ys: vec![42.0] }],
            title: "One slice".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(560, 0, 440, 380));
    });
    // Dots: two clouds, one dot hovered.
    snap("chart-scatter", 900, 400, |s, c| {
        clear(s, c);
        let cloud = |label: &str, n: usize, cx: f64, cy: f64, seed: u64| {
            let mut rng = Rng::new(seed);
            let mut s = SeriesData { label: label.into(), ..SeriesData::default() };
            for _ in 0..n {
                let (u, v) = (rng.next() + rng.next() + rng.next() - 1.5, rng.next() + rng.next() + rng.next() - 1.5);
                s.xs.push(cx + u * 300.0);
                s.ys.push(cy + v * 80.0 + u * 60.0);
            }
            s
        };
        let data = ChartData {
            kind: ChartKind::Scatter,
            series: vec![cloud("cache hit", 300, 800.0, 120.0, 40), cloud("cache miss", 300, 1500.0, 420.0, 41)],
            title: "Duration by size".into(),
            x_title: "response size (bytes)".into(),
            y_title: "duration (ms)".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(0, 0, 900, 400), Pt { series: 1, index: 150 });
    });
    // Many series: thirty, twenty drawn, the legend scrolled; hovered, the tooltip lists all
    // twenty.
    snap("chart-many-series", 1000, 460, |s, c| {
        clear(s, c);
        let series = (0..30).map(|k| traffic(&format!("instance-{k:02}"), 60, 5 * MINUTE, 50.0 + 12.0 * k as f64, 50 + k)).collect();
        let data = ChartData { x: XScale::Time { base }, series, title: "Requests per instance".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        let r = s.r(0, 0, 1000, 460);
        draw(s, c, &mut chart, r);
        chart.scroll_legend(4);
        let first = chart.visible_series().next().unwrap_or(0);
        hovered(s, c, &mut chart, r, Pt { series: first, index: 30 });
    });
    // One point: a line, a column and a dot.
    snap("chart-one-point", 1200, 300, |s, c| {
        clear(s, c);
        let one = || vec![SeriesData { label: "count".into(), xs: vec![0.0], ys: vec![17.0] }];
        for (i, kind) in [ChartKind::Line, ChartKind::Column, ChartKind::Scatter].into_iter().enumerate() {
            let x = if kind == ChartKind::Column { XScale::Category(names(&["only"])) } else { XScale::Time { base } };
            let data = ChartData { kind, x, series: one(), title: format!("{kind:?}, one point"), ..ChartData::default() };
            let mut chart = chart_of(data);
            draw(s, c, &mut chart, s.r(i as i32 * 400, 0, 400, 300));
        }
    });
    // The keys: columns over time with the crosshair moved by Right and Down; a stacked area
    // with it at the end.
    snap("chart-keys", 1200, 380, |s, c| {
        clear(s, c);
        let series = |n: usize| (0..3).map(|k| traffic(["2xx", "4xx", "5xx"][k], n, axis::HOUR, 300.0 / (k * 3 + 1) as f64, 60 + k as u64)).collect::<Vec<_>>();
        let data =
            ChartData { kind: ChartKind::Column, x: XScale::Time { base }, series: series(12), title: "Status codes per hour".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        let r = s.r(0, 0, 600, 380);
        draw(s, c, &mut chart, r);
        for k in [NamedKey::ArrowRight, NamedKey::ArrowRight, NamedKey::ArrowRight, NamedKey::ArrowDown] {
            s.send(|ui, host| chart.handle(ui, host, &Input::named(k, ModifiersState::empty())));
        }
        draw(s, c, &mut chart, r);
        let data = ChartData {
            kind: ChartKind::Area,
            stacking: Stacking::Stacked,
            x: XScale::Time { base },
            series: series(48),
            title: "Stacked, at End".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        let r = s.r(600, 0, 600, 380);
        draw(s, c, &mut chart, r);
        for k in [NamedKey::ArrowRight, NamedKey::End] {
            s.send(|ui, host| chart.handle(ui, host, &Input::named(k, ModifiersState::empty())));
        }
        draw(s, c, &mut chart, r);
    });
    // 500,000 points: reduced on the left, every point on the right; they should look the same.
    snap("chart-500k", 1300, 420, |s, c| {
        clear(s, c);
        let data = ChartData {
            x: XScale::Time { base },
            series: vec![over_time("cpu", 500_000, SECOND, 100.0, 70), over_time("memory", 500_000, SECOND, 60.0, 71)],
            title: "500,000 points".into(),
            ..ChartData::default()
        };
        let mut reduced = chart_of(data.clone());
        let mut full = chart_of(ChartData { title: "every point".into(), ..data });
        full.set_reduction(false);
        let (a, b) = (s.r(0, 0, 650, 420), s.r(650, 0, 650, 420));
        draw(s, c, &mut reduced, a);
        draw(s, c, &mut full, b);
    });
    // Zoom: a drag across 500,000 points over a day, the band showing; then zoomed into what
    // it spans, the values' axis following, the reduction made for that range alone.
    snap("chart-zoomed", 1300, 400, |s, c| {
        clear(s, c);
        let data = ChartData {
            x: XScale::Time { base },
            series: vec![traffic("requests", 86_400, SECOND, 900.0, 80), traffic("failures", 86_400, SECOND, 120.0, 81)],
            title: "A day by the second".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data.clone());
        let r = s.r(0, 0, 650, 400);
        draw(s, c, &mut chart, r);
        let (a, b) = (chart.layout.axes().cat.px((10 * axis::HOUR) as f64), chart.layout.axes().cat.px((13 * axis::HOUR) as f64));
        let y = (chart.layout.plot.y + chart.layout.plot.h / 2) as f64;
        let none = ModifiersState::empty();
        s.send(|ui, host| chart.handle(ui, host, &Input::Press { x: a + r.x as f64, y: y + r.y as f64, button: MouseButton::Left, clicks: 1, mods: none }));
        s.send(|ui, host| chart.handle(ui, host, &Input::PointerMove { x: b + r.x as f64, y: y + r.y as f64 }));
        draw(s, c, &mut chart, r);
        let mut zoomed = chart_of(ChartData { title: "Zoomed into 18:00 to 21:00".into(), ..data });
        let r = s.r(650, 0, 650, 400);
        draw(s, c, &mut zoomed, r);
        zoomed.zoom_to((10 * axis::HOUR) as f64, (13 * axis::HOUR) as f64);
        hovered(s, c, &mut zoomed, r, Pt { series: 0, index: 11 * 3600 + 1234 });
    });
    // Log scales: durations over five decades with a few zeros left out; columns on a log y;
    // dots with both axes log.
    snap("chart-log", 1260, 380, |s, c| {
        clear(s, c);
        let mut rng = Rng::new(90);
        let mut slow = SeriesData { label: "duration".into(), ..SeriesData::default() };
        for k in 0..200 {
            slow.xs.push((k as i64 * 5 * MINUTE) as f64);
            let v = 10f64.powf(rng.next() * 2.0 + (k as f64 / 200.0) * 3.0);
            slow.ys.push(if k % 37 == 5 { 0.0 } else { v.round() });
        }
        let data = ChartData { x: XScale::Time { base }, series: vec![slow], title: "Durations (ms)".into(), y_log: true, ..ChartData::default() };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 420, 380));
        let data = ChartData {
            kind: ChartKind::Column,
            x: XScale::Category(names(&["GET /", "POST /login", "GET /api", "GET /static", "PUT /cart"])),
            series: vec![SeriesData { label: "calls".into(), xs: (0..5).map(f64::from).collect(), ys: vec![182_000.0, 950.0, 41_000.0, 3.0, 12.0] }],
            title: "Calls by route, log y".into(),
            y_log: true,
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(420, 0, 420, 380));
        let mut rng = Rng::new(91);
        let mut dots = SeriesData { label: "requests".into(), ..SeriesData::default() };
        for _ in 0..400 {
            let size = 10f64.powf(1.0 + rng.next() * 5.0);
            dots.xs.push(size.round());
            dots.ys.push((size.powf(0.6) * (0.5 + rng.next())).max(0.1));
        }
        let data = ChartData {
            kind: ChartKind::Scatter,
            series: vec![dots],
            title: "Both axes log".into(),
            x_title: "bytes".into(),
            y_title: "ms".into(),
            x_log: true,
            y_log: true,
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(840, 0, 420, 380));
    });
    // One series alone, the others greyed in the legend; the colours are those the whole
    // result gives (a filter left out the first two), so they are not the palette's first.
    snap("chart-alone", 1100, 400, |s, c| {
        clear(s, c);
        let series =
            (0..5).map(|k| traffic(["web-1", "web-2", "api-1", "api-2", "worker"][k], 96, 15 * MINUTE, 200.0 + 90.0 * k as f64, 100 + k as u64)).collect();
        let data = ChartData { x: XScale::Time { base }, series, title: "Requests per instance".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        let r = s.r(0, 0, 550, 400);
        draw(s, c, &mut chart, r);
        chart.alone(2);
        hovered(s, c, &mut chart, r, Pt { series: 2, index: 50 });
        let series =
            (2..5).map(|k| traffic(["web-1", "web-2", "api-1", "api-2", "worker"][k], 96, 15 * MINUTE, 200.0 + 90.0 * k as f64, 100 + k as u64)).collect();
        let data = ChartData { x: XScale::Time { base }, series, colors: vec![2, 3, 4], title: "Filtered: the same colours".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(550, 0, 550, 400));
    });
    // Crowded categories: long names cut short; turned to read upward, every second where a
    // line's height does not fit; 200 of them, every k-th with the first and the last.
    snap("chart-narrow-categories", 1260, 380, |s, c| {
        clear(s, c);
        let column = |n: usize, name: &dyn Fn(usize) -> String, title: &str| {
            let mut rng = Rng::new(n as u64);
            ChartData {
                kind: ChartKind::Column,
                x: XScale::Category((0..n).map(name).collect()),
                series: vec![SeriesData {
                    label: "n".into(),
                    xs: (0..n).map(|i| i as f64).collect(),
                    ys: (0..n).map(|_| (rng.next() * 90.0 + 10.0).round()).collect(),
                }],
                title: title.into(),
                legend_visible: false,
                ..ChartData::default()
            }
        };
        let cities =
            ["Amsterdam-Noord", "Rotterdam Centrum", "Den Haag Mariahoeve", "Utrecht Overvecht", "Eindhoven Strijp", "Groningen Paddepoel", "Maastricht Wyck"];
        let mut chart = chart_of(column(4, &|i| format!("{} and around", cities[i]), "Cut short"));
        draw(s, c, &mut chart, s.r(0, 0, 420, 380));
        let mut chart = chart_of(column(24, &|i| format!("{} {}", cities[i % 7], i / 7 + 1), "Turned"));
        draw(s, c, &mut chart, s.r(420, 0, 420, 380));
        let mut chart = chart_of(column(200, &|i| format!("host-{i:03}.example"), "200 hosts"));
        draw(s, c, &mut chart, s.r(840, 0, 420, 380));
    });
    // Nothing to chart: the caller's message.
    snap("chart-message", 600, 200, |s, c| {
        clear(s, c);
        let mut chart = chart_of(ChartData { series: vec![walk("a", 3, 0.0, 1.0, 1.0, 1)], ..ChartData::default() });
        chart.set_message(Some("No numeric column for y".into()));
        draw(s, c, &mut chart, s.r(0, 0, 600, 200));
    });
    // Thirty series, one singled out from its point: the plot washed, that series drawn again
    // over it, its legend row lit, the tooltip at ten rows.
    snap("chart-singled-out", 1000, 460, |s, c| {
        clear(s, c);
        let series = (0..30).map(|k| traffic(&format!("instance-{k:02}"), 60, 5 * MINUTE, 50.0 + 12.0 * k as f64, 50 + k)).collect();
        let data = ChartData { x: XScale::Time { base }, series, title: "Requests per instance".into(), legend_title: "host".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(0, 0, 1000, 460), Pt { series: 7, index: 30 });
    });
    // Five series named at their lines' ends, kept apart where they crowd; the crosshair with
    // its pills, the legend's values at it, in local time two hours ahead of UTC.
    snap("chart-end-names", 1000, 400, |s, c| {
        clear(s, c);
        let series = (0..5)
            .map(|k| traffic(["web-1", "web-2", "web-3", "api", "worker"][k], 96, 15 * MINUTE, [300.0, 310.0, 320.0, 150.0, 40.0][k], 120 + k as u64))
            .collect();
        let data = ChartData {
            x: XScale::Time { base },
            series,
            title: "Requests per host".into(),
            legend_title: "host".into(),
            x_title: "timestamp (UTC)".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        chart.set_fixed_offset(Some(2 * 3600));
        hovered(s, c, &mut chart, s.r(0, 0, 1000, 400), Pt { series: 3, index: 40 });
        // The same as SVG, beside the pictures.
        let ui = s.ui();
        let light = ui.theme.light;
        if let Some(svg) = chart.svg(ui.text, ui.theme) {
            let _ = std::fs::write(dir().join(format!("chart-end-names-{}.svg", if light { "light" } else { "dark" })), svg);
        }
    });
    // A short pane with three series: the legend in one line over the plot; one series: its
    // figure in the title line.
    snap("chart-short-legend", 1200, 240, |s, c| {
        clear(s, c);
        let series = (0..3).map(|k| traffic(["2xx", "4xx", "5xx"][k], 96, 15 * MINUTE, 300.0 / (k * 3 + 1) as f64, 130 + k as u64)).collect();
        let data = ChartData { x: XScale::Time { base }, series, title: "Status codes".into(), legend_title: "status".into(), ..ChartData::default() };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 700, 240));
        let data = ChartData {
            kind: ChartKind::Area,
            x: XScale::Time { base },
            series: vec![traffic("requests", 96, 15 * MINUTE, 900.0, 133)],
            title: "Requests".into(),
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(700, 0, 500, 240));
    });
    // Panels: four series of very different sizes, each on its own axis, one crosshair across.
    snap("chart-panels", 1000, 480, |s, c| {
        clear(s, c);
        let series = (0..4)
            .map(|k| traffic(["requests", "dependencies", "exceptions", "failures"][k], 120, MINUTE, [9000.0, 2400.0, 60.0, 8.0][k], 140 + k as u64))
            .collect();
        let data = ChartData { kind: ChartKind::Area, x: XScale::Time { base }, series, title: "Panels".into(), panels: true, ..ChartData::default() };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(0, 0, 1000, 480), Pt { series: 2, index: 70 });
    });
    // Top N and Other: columns with the last category folded, drawn grey; a donut with an
    // Other slice and one slice pulled out.
    snap("chart-other", 1200, 380, |s, c| {
        clear(s, c);
        let cats = names(&["GET /", "POST /login", "GET /api", "GET /static", "PUT /cart", "Other"]);
        let data = ChartData {
            kind: ChartKind::Column,
            x: XScale::Category(cats.clone()),
            series: vec![SeriesData { label: "calls".into(), xs: (0..6).map(f64::from).collect(), ys: vec![1820.0, 950.0, 410.0, 300.0, 120.0, 640.0] }],
            title: "Top 5 routes and Other".into(),
            other: true,
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        draw(s, c, &mut chart, s.r(0, 0, 600, 380));
        let data = ChartData {
            kind: ChartKind::Pie,
            x: XScale::Category(cats),
            series: vec![SeriesData { label: "calls".into(), xs: (0..6).map(f64::from).collect(), ys: vec![1820.0, 950.0, 410.0, 300.0, 120.0, 640.0] }],
            title: "Calls by route".into(),
            legend_title: "route".into(),
            other: true,
            ..ChartData::default()
        };
        let mut chart = chart_of(data);
        hovered(s, c, &mut chart, s.r(600, 0, 600, 380), Pt { series: 0, index: 0 });
    });
    // The run before dashed under this one, a P95 line for the series in focus; a drag let go
    // off the plot measures only.
    snap("chart-compare", 1300, 400, |s, c| {
        clear(s, c);
        let now: Vec<SeriesData> = (0..2).map(|k| traffic(["web", "api"][k], 96, 15 * MINUTE, 300.0 / (k + 1) as f64, 150 + k as u64)).collect();
        let before: Vec<SeriesData> = (0..2).map(|k| traffic(["web", "api"][k], 96, 15 * MINUTE, 260.0 / (k + 1) as f64, 160 + k as u64)).collect();
        let data = ChartData { x: XScale::Time { base }, series: now.clone(), title: "Against the run before".into(), ..ChartData::default() };
        let mut chart = chart_of(data.clone());
        chart.set_previous(Some(ChartData { series: before, ..data.clone() }));
        chart.set_reference(Some(Reference::P95));
        hovered(s, c, &mut chart, s.r(0, 0, 650, 400), Pt { series: 0, index: 60 });
        let mut chart = chart_of(ChartData { title: "Measuring".into(), ..data });
        let r = s.r(650, 0, 650, 400);
        draw(s, c, &mut chart, r);
        let (a, b) = (chart.layout.axes().cat.px((10 * axis::HOUR) as f64), chart.layout.axes().cat.px((16 * axis::HOUR) as f64));
        let y = (chart.layout.plot.y + chart.layout.plot.h / 2) as f64;
        let none = ModifiersState::empty();
        s.send(|ui, host| chart.handle(ui, host, &Input::Press { x: a + r.x as f64, y: y + r.y as f64, button: MouseButton::Left, clicks: 1, mods: none }));
        s.send(|ui, host| chart.handle(ui, host, &Input::PointerMove { x: b + r.x as f64, y: (r.bottom() + 40) as f64 }));
        draw(s, c, &mut chart, r);
    });
    eprintln!(
        "chart snapshots in {}",
        std::env::var("KVERO_SNAPSHOT_DIR").unwrap_or_else(|_| std::env::temp_dir().join("kvero-widget-snapshots").display().to_string())
    );
}

/// 500,000 points reduced and all of them, drawn apart and compared: how many pixels differ,
/// printed, and where, as `chart-500k-difference.ppm` beside the snapshots (the full picture
/// with the pixels that differ a little in yellow, by more than a quarter in red):
/// `cargo test -p kvero-ui reduced_and_full -- --ignored --nocapture`.
///
/// They differ along the lines' edges only. All of a column's points cover its lowest to its
/// highest pixel at every x within the column, the four kept ones on one slant across it, so
/// the anti-aliased edge of a line two pixels wide falls a little differently there; at about
/// a thousand points per column that is a few hundred pixels.
#[test]
#[ignore]
fn reduced_and_full_compared() {
    let data = ChartData {
        x: XScale::Time { base: ticks_of(2026, 12, 3, 8, 0, 0) },
        series: vec![over_time("cpu", 500_000, SECOND, 100.0, 70), over_time("memory", 500_000, SECOND, 60.0, 71)],
        ..ChartData::default()
    };
    let Some(mut reduced) = Rig::new(data.clone(), 650, 420) else { return };
    let Some(mut full) = Rig::new(data, 650, 420) else { return };
    full.chart.set_reduction(false);
    full.draw();
    reduced.draw();
    let (differ, far) = difference(&reduced.buf, &full.buf);
    let total = reduced.buf.len();
    eprintln!("500,000 points, 650x420: {differ} of {total} pixels differ ({:.2}%), {far} by more than a quarter", differ as f64 * 100.0 / total as f64);
    let marked: Vec<u32> = full
        .buf
        .iter()
        .zip(&reduced.buf)
        .map(|(&q, &p)| match apart(p, q) {
            0 => q,
            1..=64 => 0xffd700,
            _ => 0xff2020,
        })
        .collect();
    std::fs::write(dir().join("chart-500k-difference.ppm"), crate::window::ppm(&marked, 650, 420)).unwrap();
    assert!(differ < total / 20, "{differ} pixels differ");
    assert!(far < total / 200, "{far} pixels differ much");
}

/// Every kind as an SVG beside its picture: lines over time with their names at the ends,
/// numbers on log scales, areas, columns and bars across side by side, stacked and stacked to
/// 100%, a pie, dots, panels, the run before, one series in the title line, the legend in one
/// line, a long legend, items hidden, Other, turned names and a zoom with its overview. In the
/// dark theme and the light one at scale 2, as `chart-svg-<case>-<variant>.svg` and `.ppm`:
/// `cargo test -p kvero-ui chart_svgs -- --ignored`.
#[test]
#[ignore]
fn chart_svgs() {
    let base = ticks_of(2026, 12, 3, 8, 0, 0);
    let regions = names(&["North", "South", "East", "West", "Central", "Islands"]);
    let by_region = |neg: bool| -> Vec<SeriesData> {
        (0..3)
            .map(|k| {
                let mut rng = Rng::new(20 + k as u64);
                let ys = (0..6).map(|i| if neg && k == 2 && i == 3 { -140.0 } else { (rng.next() * 300.0 + 40.0).round() }).collect();
                SeriesData { label: ["2024", "2025", "2026"][k].into(), xs: (0..6).map(|i| i as f64).collect(), ys }
            })
            .collect()
    };
    let over = |n: usize| -> Vec<SeriesData> {
        (0..4).map(|k| traffic(["web", "api", "worker", "cron"][k], n, 30 * MINUTE, 400.0 / (k + 1) as f64, 10 + k as u64)).collect()
    };
    // Each case: its name, its data, its size, and what is done to it once it has its data.
    type Then = fn(&mut Chart, &ChartData);
    let none: Then = |_, _| {};
    let mut cases: Vec<(String, ChartData, (i32, i32), Then)> = Vec::new();
    for (name, stacking) in [("unstacked", Stacking::Unstacked), ("stacked", Stacking::Stacked), ("stacked100", Stacking::Stacked100)] {
        let area =
            ChartData { kind: ChartKind::Area, stacking, x: XScale::Time { base }, series: over(96), title: format!("Area {name}"), ..ChartData::default() };
        cases.push((format!("area-{name}"), area, (700, 380), none));
        for kind in [ChartKind::Column, ChartKind::Bar] {
            let data = ChartData {
                kind,
                stacking,
                x: XScale::Category(regions.clone()),
                series: by_region(name == "unstacked"),
                title: format!("{kind:?} {name}"),
                x_title: "region".into(),
                y_title: "sales".into(),
                ..ChartData::default()
            };
            cases.push((format!("{}-{name}", format!("{kind:?}").to_lowercase()), data, (700, 380), none));
        }
    }
    let lines: Vec<SeriesData> = (0..5)
        .map(|k| traffic(["web-1", "web-2", "web-3", "api", "worker"][k], 96, 15 * MINUTE, [300.0, 310.0, 320.0, 150.0, 40.0][k], 120 + k as u64))
        .collect();
    let line = ChartData {
        x: XScale::Time { base },
        series: lines.clone(),
        title: "Requests per host".into(),
        note: "A note.".into(),
        legend_title: "host".into(),
        x_title: "timestamp (UTC)".into(),
        y_title: "count".into(),
        ..ChartData::default()
    };
    cases.push(("line-time".into(), line.clone(), (900, 400), none));
    cases.push(("hidden".into(), line.clone(), (900, 400), |c, _| {
        c.set_hidden(1, true);
    }));
    let two = ChartData { series: lines[..2].to_vec(), title: "Two".into(), ..line };
    cases.push(("previous".into(), two.clone(), (700, 380), |c, d| {
        let before = d.series.iter().map(|s| SeriesData { ys: s.ys.iter().map(|y| y * 0.8).collect(), ..s.clone() }).collect();
        c.set_previous(Some(ChartData { series: before, ..d.clone() }));
    }));
    cases.push(("zoomed".into(), two, (700, 380), |c, _| {
        c.zoom_to((10 * axis::HOUR) as f64, (16 * axis::HOUR) as f64);
    }));
    let mut rng = Rng::new(91);
    let mut dots = SeriesData { label: "requests".into(), ..SeriesData::default() };
    for _ in 0..200 {
        let size = 10f64.powf(1.0 + rng.next() * 5.0);
        dots.xs.push(size.round());
        dots.ys.push((size.powf(0.6) * (0.5 + rng.next())).max(0.1));
    }
    let log = ChartData { series: vec![dots.clone()], title: "Log both".into(), x_log: true, y_log: true, x_title: "bytes".into(), ..ChartData::default() };
    cases.push(("line-log".into(), log, (700, 380), none));
    let scatter =
        ChartData { kind: ChartKind::Scatter, series: vec![dots, walk("other", 100, 10.0, 900.0, 300.0, 3)], title: "Dots".into(), ..ChartData::default() };
    cases.push(("scatter".into(), scatter, (700, 380), none));
    let cats = names(&["GET /", "POST /login", "GET /api", "GET /static", "PUT /cart", "Other"]);
    let calls = SeriesData { label: "calls".into(), xs: (0..6).map(f64::from).collect(), ys: vec![1820.0, 950.0, 410.0, 300.0, 120.0, 640.0] };
    let pie = ChartData {
        kind: ChartKind::Pie,
        x: XScale::Category(cats.clone()),
        series: vec![calls.clone()],
        title: "Calls by route".into(),
        legend_title: "route".into(),
        other: true,
        ..ChartData::default()
    };
    cases.push(("pie".into(), pie, (700, 380), none));
    let other = ChartData {
        kind: ChartKind::Column,
        x: XScale::Category(cats),
        series: vec![calls],
        title: "Top 5 and Other".into(),
        other: true,
        ..ChartData::default()
    };
    cases.push(("column-other".into(), other, (600, 380), none));
    let panels = ChartData { kind: ChartKind::Area, x: XScale::Time { base }, series: over(120), title: "Panels".into(), panels: true, ..ChartData::default() };
    cases.push(("panels".into(), panels, (900, 480), none));
    let short =
        ChartData { x: XScale::Time { base }, series: over(96)[..3].to_vec(), title: "Short".into(), legend_title: "job".into(), ..ChartData::default() };
    cases.push(("short-legend".into(), short, (700, 240), none));
    let many = (0..30).map(|k| traffic(&format!("instance-{k:02}"), 60, 5 * MINUTE, 50.0 + 12.0 * k as f64, 50 + k)).collect();
    let many = ChartData { x: XScale::Time { base }, series: many, title: "Thirty".into(), legend_title: "host".into(), ..ChartData::default() };
    cases.push(("many".into(), many, (1000, 460), |c, _| {
        c.scroll_legend(3);
    }));
    let cities =
        ["Amsterdam-Noord", "Rotterdam Centrum", "Den Haag Mariahoeve", "Utrecht Overvecht", "Eindhoven Strijp", "Groningen Paddepoel", "Maastricht Wyck"];
    let turned = ChartData {
        kind: ChartKind::Column,
        x: XScale::Category((0..24).map(|i| format!("{} {}", cities[i % 7], i / 7 + 1)).collect()),
        series: vec![SeriesData { label: "n".into(), xs: (0..24).map(f64::from).collect(), ys: (0..24).map(|i| f64::from(i * 7 % 90 + 10)).collect() }],
        title: "Turned".into(),
        ..ChartData::default()
    };
    cases.push(("turned".into(), turned, (500, 380), none));
    let single = ChartData { kind: ChartKind::Area, x: XScale::Time { base }, series: over(96)[..1].to_vec(), title: "One".into(), ..ChartData::default() };
    cases.push(("single".into(), single, (600, 300), none));
    for (variant, theme, scale) in [("dark", Theme::default(), 1.0f32), ("light-2x", Theme::of(crate::theme::LATTE), 2.0)] {
        let Some(mut text) = Text::for_test(14.0 * scale) else { return };
        for (name, data, (w, h), then) in &cases {
            let (pw, ph) = ((*w as f32 * scale) as i32, (*h as f32 * scale) as i32);
            let mut chart = chart_of(data.clone());
            then(&mut chart, data);
            let mut buf = vec![theme.bg; (pw * ph) as usize];
            let mut c = Canvas::new(&mut buf, pw, ph);
            let mut ui = Ui { text: &mut text, theme: &theme, scale, now: Instant::now(), glide: false };
            chart.draw(&mut c, &mut ui, Rect::new(0, 0, pw, ph));
            if let Some((w, h, pixels)) = chart.picture() {
                std::fs::write(dir().join(format!("chart-svg-{name}-{variant}.ppm")), crate::window::ppm(pixels, w as u32, h as u32)).unwrap();
            }
            if let Some(svg) = chart.svg(&mut text, &theme) {
                std::fs::write(dir().join(format!("chart-svg-{name}-{variant}.svg")), svg).unwrap();
            }
        }
    }
}

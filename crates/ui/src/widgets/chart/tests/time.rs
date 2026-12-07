//! Times shown in the local zone or at a fixed or switching offset, and what the time axis
//! is called.

use super::*;

/// A time axis in local time: its ticks, the tooltip and the axis's title shift by the
/// offset given, the data does not.
#[test]
fn local_time_shifts_the_labels() {
    let base = ticks_of(2026, 12, 3, 8, 0, 0);
    let data = ChartData {
        x: XScale::Time { base },
        series: vec![SeriesData { label: "a".into(), xs: (0..5).map(|k| (k * axis::HOUR) as f64).collect(), ys: vec![1.0, 2.0, 3.0, 4.0, 5.0] }],
        x_title: "timestamp (UTC)".into(),
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 900, 360) else { return };
    let p = Pt { series: 0, index: 1 };
    assert_eq!(rig.chart.tooltip(p).0, "3 Dec 09:00");
    assert_eq!(rig.chart.x_title(), "timestamp (UTC)");
    let utc: Vec<String> = rig.chart.layout.axes().cat_ticks.iter().map(|t| t.1.clone()).collect();
    rig.chart.set_fixed_offset(Some(2 * 3600 + 1800));
    rig.draw();
    assert!(rig.chart.local_time());
    assert_eq!(rig.chart.tooltip(p).0, "3 Dec 11:30");
    assert_eq!(rig.chart.x_title(), "timestamp (local)");
    let local: Vec<String> = rig.chart.layout.axes().cat_ticks.iter().map(|t| t.1.clone()).collect();
    assert_ne!(utc, local);
    assert!(local.iter().any(|t| t == "11:00" || t == "12:00"), "{local:?}");
    // The ticks still fall on round local times, within the data.
    for (x, _) in &rig.chart.layout.axes().cat_ticks {
        assert!((0.0..=(4 * axis::HOUR) as f64).contains(x));
    }
    let info = rig.chart.describe(PointRef { series: 0, index: 1 }).expect("a point");
    assert_eq!(info.x, "3 Dec 11:30");
    assert_eq!(rig.chart.format_time(base), "3 Dec 10:30");
    rig.chart.set_local_time(false);
    assert!(!rig.chart.local_time());
    assert_eq!(rig.chart.format_time(base + 30 * axis::SECOND), "3 Dec 08:00:30");
}

/// Local time across a change of the clocks: each time is shifted by the offset of its own
/// moment, not by today's, so times before the change keep winter time and those after get
/// summer time, and the ticks stay on round hours of the wall clock on both sides.
#[test]
fn local_time_follows_daylight_saving_per_time() {
    // Central Europe on 29 Mar 2026: 01:00 UTC is 02:00 winter time and 03:00 summer time.
    let change = ticks_of(2026, 3, 29, 1, 0, 0);
    let base = ticks_of(2026, 3, 28, 20, 0, 0);
    let data = ChartData {
        x: XScale::Time { base },
        series: vec![SeriesData { label: "a".into(), xs: (0..10).map(|k| (k * axis::HOUR) as f64).collect(), ys: (0..10).map(f64::from).collect() }],
        x_title: "ts".into(),
        ..ChartData::default()
    };
    let Some(mut rig) = Rig::new(data, 900, 360) else { return };
    rig.chart.set_switching_offset(axis::unix_secs(change), 3600, 7200);
    rig.draw();
    // 00:00 UTC is 01:00 winter time; 02:00 UTC is 04:00 summer time.
    assert_eq!(rig.chart.format_time(ticks_of(2026, 3, 29, 0, 0, 0)), "29 Mar 01:00");
    assert_eq!(rig.chart.format_time(ticks_of(2026, 3, 29, 2, 0, 0)), "29 Mar 04:00");
    assert_eq!(rig.chart.tooltip(Pt { series: 0, index: 2 }).0, "28 Mar 23:00");
    assert_eq!(rig.chart.tooltip(Pt { series: 0, index: 7 }).0, "29 Mar 05:00");
    // Every tick names the wall clock at the time it stands on.
    let ticks = rig.chart.layout.axes().cat_ticks.clone();
    assert!(ticks.len() >= 3, "{ticks:?}");
    for (x, label) in &ticks {
        let at = base + *x as i64;
        let wall = rig.chart.format_time(at);
        if label.contains(':') {
            assert!(wall.ends_with(label.as_str()), "{label} at {wall}");
        }
    }
}

/// A time axis with no name says "Time" with its zone, not the zone alone.
#[test]
fn an_unnamed_time_axis_says_time() {
    let data =
        ChartData { x: XScale::Time { base: ticks_of(2026, 12, 3, 0, 0, 0) }, series: vec![walk("a", 5, 0.0, HOUR as f64, 1.0, 1)], ..ChartData::default() };
    let Some(rig) = Rig::new(data, 900, 360) else { return };
    assert_eq!(rig.chart.x_title(), "Time (UTC)");
}

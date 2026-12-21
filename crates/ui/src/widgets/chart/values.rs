//! What the values measure, and durations as people say them: `417 ms`, `3.4 min`, `2.1 h`, in
//! place of `204,000`. The ticks of an axis of durations fall on round numbers of a unit (every
//! 10 minutes, not every 1,000 seconds): one unit for the whole axis on a linear scale, and on a
//! log scale, which runs through several, the round durations of each (`100 ms`, `1 s`, `10 s`,
//! `1 min`).

use super::layout::Map;
use super::{Chart, Stack, axis};

/// What the values measure, which says how they are written ([`Chart::set_values`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Values {
    /// Numbers: their thousands apart, and with SI suffixes along the axis.
    #[default]
    Number,
    /// Durations in seconds.
    Seconds,
    /// Durations in milliseconds.
    Millis,
}

/// The milliseconds in a second, a minute, an hour and a day.
const SECOND: f64 = 1_000.0;
const MINUTE: f64 = 60.0 * SECOND;
const HOUR: f64 = 60.0 * MINUTE;
const DAY: f64 = 24.0 * HOUR;

/// A duration of `ms` milliseconds in the unit that suits its size, with the digits that tell
/// durations of that size apart: `0.42 ms`, `4.2 ms`, `417 ms`, `30.0 s`, `3.4 min`, `2.1 h`,
/// `3.5 days`. Below zero counts as zero, and what is above it but too small to show is
/// `<0.01 ms`. One that rounds up to the next unit is said in that (`1.0 s`, never `1000 ms`).
pub fn duration(ms: f64) -> String {
    if !ms.is_finite() {
        return "–".into();
    }
    if ms <= 0.0 {
        return "0 ms".into();
    }
    if ms < 0.005 {
        return "<0.01 ms".into();
    }
    // Per step of size: its unit, where it ends (in that unit) and its digits after the point.
    const STEPS: [(f64, &str, f64, i32); 6] =
        [(1.0, "ms", 1.0, 2), (1.0, "ms", 10.0, 1), (1.0, "ms", 1_000.0, 0), (SECOND, "s", 60.0, 1), (MINUTE, "min", 60.0, 1), (HOUR, "h", 48.0, 1)];
    for (unit, name, end, digits) in STEPS {
        let p = 10f64.powi(digits);
        let v = (ms / unit * p).round() / p;
        if v < end {
            return format!("{v:.*} {name}", digits as usize);
        }
    }
    format!("{:.1} days", ms / DAY)
}

/// The units an axis of durations counts in, the shortest first: its milliseconds, its name, and
/// up to how many of them the axis stays in it. Seconds end at 60 and minutes at 60, which read
/// well as an axis's end; milliseconds end before 1,000, which is a second.
const UNITS: [(f64, &str, f64); 5] = [(1.0, "ms", 1_000.0), (SECOND, "s", 60.0), (MINUTE, "min", 60.0), (HOUR, "h", 48.0), (DAY, "days", f64::INFINITY)];
const MS: usize = 0;
const DAYS: usize = 4;

/// The steps of a second, a minute or an hour and more that an axis takes: those that divide 60.
const COUNTS: [f64; 8] = [1.0, 2.0, 5.0, 10.0, 15.0, 20.0, 30.0, 60.0];

/// The step of an axis over `lo..hi` of unit `unit`, in at most `max` steps: 1, 2 and 5 times a
/// power of ten, but the [`COUNTS`] for whole seconds, minutes and hours.
fn step_of(unit: usize, lo: f64, hi: f64, max: usize) -> f64 {
    let rough = (hi - lo) / max.max(1) as f64;
    let counts = (MS + 1..DAYS).contains(&unit) && rough > 0.5 * (1.0 + 1e-9);
    let count = COUNTS.into_iter().find(|&s| counts && s >= rough * (1.0 - 1e-9));
    count.unwrap_or_else(|| axis::nice_step_range(lo, hi, max))
}

/// The label of `v` of unit `unit` on an axis of ticks `step` apart: as many digits after the
/// point as the step needs and none more (`10 min`, `0.5 s`, `1 day`), and zero without a unit.
/// `long`, for an axis past a million or of steps too small to write out, as a number's axis
/// says them.
fn label(v: f64, step: f64, unit: usize, long: bool) -> String {
    if v.abs() < step * 1e-9 {
        return "0".into();
    }
    let number = match axis::decimals(step).filter(|_| !long) {
        Some(d) => axis::thousands(&axis::trimmed(format!("{v:.d$}"))),
        None => axis::tick_label(v, step),
    };
    let name = if unit == DAYS && number.trim_start_matches('-') == "1" { "day" } else { UNITS[unit].1 };
    format!("{number} {name}")
}

/// The ends and the ticks (each with its label) of a value axis.
pub(super) type Ticks = (f64, f64, Vec<(f64, String)>);

/// The ends and ticks of a linear axis of durations over `lo..hi`, for at most `max` steps, where
/// a value of one is `ms` milliseconds: in one unit, the one that suits its largest value. The
/// ends are rounded out to a tick where `round` says so (the lower one, the upper one).
pub(super) fn ticks(lo: f64, hi: f64, max: usize, ms: f64, round: (bool, bool)) -> Ticks {
    let largest = lo.abs().max(hi.abs()) * ms;
    // A hair past its end is still the unit's, but a second is one.
    let mut unit = UNITS.iter().position(|&(u, _, end)| if u < SECOND { largest < end } else { largest / u <= end * (1.0 + 1e-9) }).unwrap_or(DAYS);
    loop {
        // How much of the data one of the unit is.
        let per = UNITS[unit].0 / ms;
        let (a, b) = (lo / per, hi / per);
        let step = step_of(unit, a, b, max);
        let down = if round.0 { (a / step + 1e-9).floor() * step } else { a };
        let up = if round.1 { (b / step - 1e-9).ceil() * step } else { b };
        if unit == MS && down.abs().max(up.abs()) >= UNITS[MS].2 {
            // The end rounded out to a second: 0.2 s to 1 s, not 200 ms to 1000 ms.
            unit += 1;
            continue;
        }
        let long = down.abs().max(up.abs()) >= 1e6 || step < 1e-6;
        let ticks = axis::ticks_between(down, up, step).into_iter().map(|v| (v * per, label(v, step, unit, long))).filter(|t| t.0.is_finite()).collect();
        let end = |rounded: bool, v: f64, own: f64| if rounded && (v * per).is_finite() { v * per } else { own };
        return (end(round.0, down, lo), end(round.1, up, hi), ticks);
    }
}

/// Which round durations a log axis has ticks at: all that people count in, or of the main ones
/// (`1 ms`, `10 ms`, `100 ms`, `1 s`, `10 s`, `1 min`, `10 min`, `1 h`, `1 day`) every `n`-th,
/// counted from a second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rungs {
    All,
    Main(usize),
}

/// The round durations `which` names, in milliseconds, from under `lo` to over `hi` (both above
/// zero).
fn rungs(which: Rungs, lo: f64, hi: f64) -> Vec<f64> {
    let (steps, between, n): (&[f64], &[f64], usize) = match which {
        Rungs::All => {
            const BETWEEN: [f64; 16] = [
                SECOND,
                2.0 * SECOND,
                5.0 * SECOND,
                10.0 * SECOND,
                20.0 * SECOND,
                30.0 * SECOND,
                MINUTE,
                2.0 * MINUTE,
                5.0 * MINUTE,
                10.0 * MINUTE,
                20.0 * MINUTE,
                30.0 * MINUTE,
                HOUR,
                2.0 * HOUR,
                5.0 * HOUR,
                10.0 * HOUR,
            ];
            (&[1.0, 2.0, 5.0], &BETWEEN, 1)
        }
        Rungs::Main(n) => (&[1.0], &[SECOND, 10.0 * SECOND, MINUTE, 10.0 * MINUTE, HOUR], n.max(1)),
    };
    // Under a second and from a day on, powers of ten: `n` of them past either end.
    let pad = n as i32 + 1;
    let first = (lo.log10().floor() as i32).saturating_sub(pad).clamp(-323, 2);
    let last = ((hi / DAY).log10().ceil() as i32).saturating_add(pad).clamp(0, 300);
    let decade = |e: i32, unit: f64| steps.iter().map(move |m| m * axis::pow10(e) * unit);
    let mut all: Vec<f64> = (first..=2).flat_map(|e| decade(e, 1.0)).filter(|v| *v > 0.0).collect();
    let second = all.len();
    all.extend(between);
    all.extend((0..=last).flat_map(|e| decade(e, DAY)));
    all.into_iter().enumerate().filter(|(i, _)| i.abs_diff(second) % n == 0).map(|(_, v)| v).collect()
}

/// What the round duration `ms` milliseconds says on a log axis: `100 ms`, `30 s`, `1 day`.
fn rung_label(ms: f64) -> String {
    let unit = UNITS.iter().rposition(|u| ms >= u.0 * (1.0 - 1e-9)).unwrap_or(MS);
    let v = ms / UNITS[unit].0;
    label(v, v, unit, v >= 1e6)
}

/// The ends and ticks of a log axis of durations over `lo..hi` (both above zero), for at most
/// `max` ticks, where a value of one is `ms` milliseconds: at the round durations people count
/// in, all of them while they fit, else the main ones, else every second, third… of those. The
/// ends are rounded out to the next one, of the main ones also where some of those have no tick:
/// two or three of them can be from a minute to ten days, which would leave much of the axis
/// empty. Over too short a range for three ticks, the steps of a linear axis, placed by the log
/// scale.
pub(super) fn log_ticks(lo: f64, hi: f64, max: usize, ms: f64, round: (bool, bool)) -> Ticks {
    let (a, b) = (lo * ms, (hi * ms).min(f64::MAX));
    let within = |v: f64, a: f64, b: f64| v >= a * (1.0 - 1e-9) && v <= b * (1.0 + 1e-9);
    let fit = |r: &Rungs| rungs(*r, a, b).into_iter().filter(|&v| within(v, a, b)).count() <= max.max(2);
    let kind = std::iter::once(Rungs::All).chain((1..700).map(Rungs::Main)).find(fit).unwrap_or(Rungs::Main(700));
    let all = rungs(kind, a, b);
    let ends = if kind == Rungs::All { all.clone() } else { rungs(Rungs::Main(1), a, b) };
    let down = if round.0 { ends.iter().rev().find(|&&v| v <= a * (1.0 + 1e-9)).map_or(lo, |v| v / ms) } else { lo };
    let up = if round.1 { ends.iter().find(|&&v| v >= b * (1.0 - 1e-9)).map_or(hi, |v| v / ms) } else { hi };
    let shown: Vec<(f64, String)> = all.into_iter().filter(|&v| within(v, down * ms, up * ms)).map(|v| (v / ms, rung_label(v))).collect();
    if shown.len() >= 3 || kind != Rungs::All {
        return (down, up, shown);
    }
    let (_, _, mut linear) = ticks(down, up, max.max(2), ms, (false, false));
    linear.retain(|t| t.0 > 0.0);
    (down, up, linear)
}

/// The faint lines of a log axis of durations between its labelled ticks: at the round durations
/// it does not label, where ten times a duration is at least `room` pixels away.
pub(super) fn minor_log_lines(m: &Map, ticks: &[(f64, String)], ms: f64, room: f64) -> Vec<f64> {
    let (lo, hi) = (m.d0.min(m.d1), m.d0.max(m.d1));
    if !(lo > 0.0 && hi.is_finite() && hi > lo) || (m.p1 - m.p0).abs() / (hi.log10() - lo.log10()).max(f64::MIN_POSITIVE) < room {
        return Vec::new();
    }
    let labelled = |v: f64| ticks.iter().any(|t| (t.0 / v - 1.0).abs() < 1e-9);
    rungs(Rungs::All, lo * ms, (hi * ms).min(f64::MAX)).into_iter().map(|v| v / ms).filter(|&v| v > lo && v < hi && !labelled(v)).collect()
}

impl Chart {
    /// Says what the values measure: numbers, or durations in seconds or milliseconds, which
    /// every value the chart writes then reads as ([`duration`]): the legend's figures (but a
    /// count), the totals at the bars' ends, the tooltip, the pills, [`Chart::describe`], and
    /// the value axis, whose ticks fall on round numbers of a unit. The data stays as given.
    pub fn set_values(&mut self, values: Values) {
        if self.values != values {
            self.values = values;
            self.shown.forget();
            self.view.look += 1;
        }
    }

    /// How many milliseconds a value of one is; None where the values are numbers.
    fn value_ms(&self) -> Option<f64> {
        match self.values {
            Values::Number => None,
            Values::Seconds => Some(SECOND),
            Values::Millis => Some(1.0),
        }
    }

    /// As [`Chart::value_ms`], along the value axis: stacked to 100 %, it is in shares.
    pub(super) fn axis_ms(&self) -> Option<f64> {
        self.value_ms().filter(|_| self.stack() != Stack::Percent)
    }

    /// A value of the data as the chart says it: a number in full, its thousands apart, or a
    /// duration.
    pub(super) fn value_text(&self, v: f64) -> String {
        self.value_ms().map_or_else(|| axis::grouped(v), |ms| duration(v * ms))
    }

    /// A value worked out from the data (an average) as the chart says it: a number to four
    /// digits, or a duration.
    pub(super) fn rounded_text(&self, v: f64) -> String {
        self.value_ms().map_or_else(|| axis::rounded(v), |ms| duration(v * ms))
    }

    /// The difference `d` of two values as the chart says it, a fall with a real minus.
    pub(super) fn change_text(&self, d: f64) -> String {
        match self.value_ms() {
            None => axis::rounded(d).replacen('-', "\u{2212}", 1),
            Some(ms) => format!("{}{}", if d < 0.0 { "\u{2212}" } else { "" }, duration(d.abs() * ms)),
        }
    }

    /// The widest text a value commonly has, which the legend keeps room for, so the values at
    /// the crosshair fit where the figures stand.
    pub(super) fn common_value(&self) -> &'static str {
        if self.value_ms().is_some() { "00.0 min" } else { "00,000" }
    }
}

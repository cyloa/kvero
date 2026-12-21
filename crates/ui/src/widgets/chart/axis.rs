//! Where an axis has its ticks and what they say: steps of 1, 2 and 5 times a power of ten for
//! numbers, written with SI suffixes (`1.2k`, `3.4M`); on a log axis the powers of ten, with 2
//! and 5 between them while they fit; and whole seconds, minutes, hours, days, months or years
//! for times, in UTC or shifted to local time by the caller. Times are ticks of 100 ns since 0001-01-01T00:00:00Z
//! (.NET's and KQL's), and the calendar is worked out from them with
//! [`kvero_platform::time`]'s proleptic Gregorian one, without a date crate.

use kvero_platform::time;

/// Ticks (100 ns) in a millisecond, a second, a minute, an hour and a day.
pub const MILLISECOND: i64 = 10_000;
pub const SECOND: i64 = 1_000 * MILLISECOND;
pub const MINUTE: i64 = 60 * SECOND;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;

/// Days from 0001-01-01 to 1970-01-01, where the day arithmetic below counts from.
const UNIX_DAYS: i64 = 719_162;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The date of a day counted from 0001-01-01 (day 0): year, month (1–12) and day (1–31).
pub fn civil(days: i64) -> (i64, u32, u32) {
    let (y, m, d) = time::civil_from_days(i128::from(days - UNIX_DAYS));
    // The day of an `i64` of ticks is in a year that fits an `i64`.
    (y as i64, u32::from(m), u32::from(d))
}

/// The day counted from 0001-01-01 of a date: the inverse of [`civil`].
pub fn days_of(year: i64, month: u32, day: u32) -> i64 {
    // The years here come from an `i64` of ticks, whose days fit an `i64`.
    time::days_from_civil(year, month as u8, day as u8) as i64 + UNIX_DAYS
}

/// Seconds since 1970-01-01T00:00:00Z of a time in ticks, rounded down.
pub fn unix_secs(ticks: i64) -> i64 {
    ticks.div_euclid(SECOND) - UNIX_DAYS * 86_400
}

/// The ticks of a UTC time.
pub fn ticks_of(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
    days_of(year, month, day) * DAY + hour as i64 * HOUR + minute as i64 * MINUTE + second as i64 * SECOND
}

/// A time split into its calendar parts, in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// What is left under the second, in ticks (0..10,000,000).
    pub fraction: u32,
}

impl DateTime {
    pub fn of(ticks: i64) -> DateTime {
        let (days, rest) = (ticks.div_euclid(DAY), ticks.rem_euclid(DAY));
        let (year, month, day) = civil(days);
        DateTime {
            year,
            month,
            day,
            hour: (rest / HOUR) as u32,
            minute: (rest % HOUR / MINUTE) as u32,
            second: (rest % MINUTE / SECOND) as u32,
            fraction: (rest % SECOND) as u32,
        }
    }

    fn month_name(&self) -> &'static str {
        MONTHS[(self.month as usize).clamp(1, 12) - 1]
    }
}

/// A time in full, as a tooltip says it: `2026-12-03 14:05:30`, with the fraction of the second
/// when there is one (`…:30.25`).
pub fn full_time(ticks: i64) -> String {
    let t = DateTime::of(ticks);
    let mut s = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second);
    if t.fraction != 0 {
        let f = format!("{:07}", t.fraction);
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    s
}

/// The smallest of 1, 2 and 5 times a power of ten that cuts `range` into at most `max` steps.
///
/// A range so small that its steps would be smaller than the smallest normal float (values next
/// to zero, about 1e-308) is one step: a power of ten that small cannot be had (`powi` gives
/// zero), and a search from zero would never end.
pub fn nice_step(range: f64, max: usize) -> f64 {
    let max = max.max(1) as f64;
    if !range.is_finite() || range <= 0.0 {
        return 1.0;
    }
    let rough = range / max;
    if rough < f64::MIN_POSITIVE {
        return range;
    }
    // A whole power, so a step of ten is ten and not a hair over.
    let mut p = 10f64.powi(rough.log10().floor() as i32);
    // The power can come out a step low or high through rounding near an exact power.
    while p * 10.0 <= rough {
        p *= 10.0;
    }
    while p > rough {
        p /= 10.0;
    }
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * p).find(|&s| s.is_finite() && s >= rough * (1.0 - 1e-9)).unwrap_or(range)
}

/// Like [`nice_step`], for an interval `lo..=hi` whose span `hi - lo` might overflow `f64::MAX`.
pub fn nice_step_range(lo: f64, hi: f64, max: usize) -> f64 {
    let span = hi - lo;
    if span.is_finite() {
        return nice_step(span, max);
    }
    let half = hi / 2.0 - lo / 2.0;
    let s = nice_step(half, max);
    if (s * 2.0).is_finite() { s * 2.0 } else { s }
}

/// The multiples of `step` within `lo..=hi` (a little past either end counts, for rounding).
pub fn ticks_between(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    if !step.is_finite() || step <= 0.0 || !lo.is_finite() || !hi.is_finite() || hi < lo {
        return Vec::new();
    }
    let a = lo / step - 1e-9;
    let b = hi / step + 1e-9;
    if !a.is_finite() || !b.is_finite() || a.abs() >= 1e15 || b.abs() >= 1e15 {
        return Vec::new();
    }
    let first = a.ceil() as i64;
    let last = b.floor() as i64;
    (first..=last.min(first.saturating_add(10_000))).map(|k| k as f64 * step).filter(|v| v.is_finite()).collect()
}

/// How the ticks of a log axis step: through 1, 2 and 5 times each power of ten, or from one
/// power of ten to the one `n` decades on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogStep {
    OneTwoFive,
    Decades(i32),
}

/// `10^e`, exact as far as an `f64` holds it: a tenth is `1/10`, not `10^-1` rounded twice.
/// For subnormal exponents (`e < -308`), `10f64.powi(-e)` overflows, so fall back to `powi(e)`.
pub(super) fn pow10(e: i32) -> f64 {
    if e >= 0 {
        10f64.powi(e)
    } else if e >= -308 {
        1.0 / 10f64.powi(-e)
    } else {
        10f64.powi(e)
    }
}

/// The ticks of `step` within `lo..=hi` (both above zero; a hair past either end counts).
pub fn log_ticks(lo: f64, hi: f64, step: LogStep) -> Vec<f64> {
    if !(lo > 0.0 && hi >= lo && hi.is_finite()) {
        return Vec::new();
    }
    let within = |v: f64| v >= lo * (1.0 - 1e-9) && v <= hi * (1.0 + 1e-9);
    let (e0, e1) = ((lo.log10() - 1e-9).floor() as i32, (hi.log10() + 1e-9).ceil() as i32);
    let mut out = Vec::new();
    for e in e0..=e1.min(e0 + 700) {
        match step {
            LogStep::OneTwoFive => out.extend([1.0, 2.0, 5.0].map(|m| m * pow10(e)).into_iter().filter(|&v| within(v))),
            LogStep::Decades(n) if e.rem_euclid(n.max(1)) == 0 && within(pow10(e)) => out.push(pow10(e)),
            LogStep::Decades(_) => {}
        }
    }
    out
}

/// The densest step of a log axis over `lo..=hi` with at most `max` ticks: 1, 2 and 5 of each
/// decade while they fit, else every power of ten, every second, every third…
pub fn log_step(lo: f64, hi: f64, max: usize) -> LogStep {
    let max = max.max(2);
    if log_ticks(lo, hi, LogStep::OneTwoFive).len() <= max {
        return LogStep::OneTwoFive;
    }
    let mut n = 1;
    while n < 700 && log_ticks(lo, hi, LogStep::Decades(n)).len() > max {
        n += 1;
    }
    LogStep::Decades(n)
}

/// `lo..hi` rounded out to ticks of `step`: the greatest at or under `lo`, the least at or over
/// `hi`.
pub fn log_round_out(lo: f64, hi: f64, step: LogStep) -> (f64, f64) {
    if !(lo > 0.0 && hi >= lo && hi.is_finite()) {
        return (lo, hi);
    }
    let pad = match step {
        LogStep::OneTwoFive => 1,
        LogStep::Decades(n) => n.max(1),
    };
    let e0 = (lo.log10().floor() as i32).saturating_sub(pad).max(-323);
    let e1 = (hi.log10().ceil() as i32).saturating_add(pad).min(308);
    let mut ticks = Vec::new();
    for e in e0..=e1.min(e0 + 700) {
        match step {
            LogStep::OneTwoFive => {
                for m in [1.0, 2.0, 5.0] {
                    let v = m * pow10(e);
                    if v > 0.0 && v.is_finite() {
                        ticks.push(v);
                    }
                }
            }
            LogStep::Decades(n) if e.rem_euclid(n.max(1)) == 0 => {
                let v = pow10(e);
                if v > 0.0 && v.is_finite() {
                    ticks.push(v);
                }
            }
            LogStep::Decades(_) => {}
        }
    }
    let down = ticks.iter().rev().find(|&&v| v <= lo * (1.0 + 1e-9)).copied().unwrap_or(lo);
    let up = ticks.iter().find(|&&v| v >= hi * (1.0 - 1e-9)).copied().unwrap_or(hi);
    (down, up)
}

/// The ticks of a log axis over `lo..=hi` that steps as `step`, and their labels; over less
/// than a decade or so (`OneTwoFive`), where those are fewer than three, at most `max` steps
/// of 1, 2 and 5 as on a linear axis, placed by the log scale like the rest.
pub fn log_labels(lo: f64, hi: f64, step: LogStep, max: usize) -> Vec<(f64, String)> {
    let ticks = log_ticks(lo, hi, step);
    if ticks.len() >= 3 || step != LogStep::OneTwoFive || hi.partial_cmp(&lo) != Some(std::cmp::Ordering::Greater) {
        return ticks.into_iter().map(|v| (v, si(v))).collect();
    }
    let step = nice_step_range(lo, hi, max.max(2));
    ticks_between(lo, hi, step).into_iter().filter(|&v| v > 0.0).map(|v| (v, tick_label(v, step))).collect()
}

/// The SI prefixes past a thousand.
const SI: [&str; 7] = ["", "k", "M", "G", "T", "P", "E"];

/// The SI prefix of `v`'s size (a power of a thousand, up to 10¹⁸) and that power.
fn si_unit(v: f64) -> (usize, f64) {
    let mut k = 0;
    let mut unit = 1.0;
    while k + 1 < SI.len() && v.abs() >= unit * 1000.0 * (1.0 - 1e-12) {
        k += 1;
        unit *= 1000.0;
    }
    (k, unit)
}

/// `s` without the zeros at the end of its decimals, nor a point left alone.
fn trim_decimals(s: &mut String) {
    if s.contains('.') {
        let keep = s.trim_end_matches('0').trim_end_matches('.').len();
        s.truncate(keep);
    }
}

/// `s` as [`trim_decimals`] leaves it.
pub(super) fn trimmed(mut s: String) -> String {
    trim_decimals(&mut s);
    s
}

/// The digits after the point that write a multiple of `step` in full; None past twelve.
pub(super) fn decimals(step: f64) -> Option<usize> {
    (0..=12)
        .find(|&d| {
            let scaled = step * 10f64.powi(d);
            scaled >= 0.5 && (scaled - scaled.round()).abs() < 1e-6 * scaled.max(1.0)
        })
        .map(|d| d as usize)
}

/// `v` in three significant digits, with an SI suffix past a thousand: `1.23k`, `3.4M`, `999`,
/// `0.125`. Very small numbers in exponent form (`1.2e-7`). For legend totals and the like.
pub fn si(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == 0.0 {
        return "0".into();
    }
    if v.abs() < 1e-3 {
        let mut s = format!("{:.2e}", v);
        if let Some(e) = s.find('e') {
            let (mut m, exp) = (s[..e].to_string(), s[e..].to_string());
            trim_decimals(&mut m);
            s = m + &exp;
        }
        return s;
    }
    let (mut k, mut unit) = si_unit(v);
    // Decimals for three significant digits.
    let digits = |x: f64| (2 - x.log10().floor() as i32).max(0) as usize;
    let mut x = v.abs() / unit;
    // 999.6 rounds to 1000: that is the next prefix's 1.
    if format!("{:.*}", digits(x), x).starts_with("1000") && k + 1 < SI.len() {
        k += 1;
        unit *= 1000.0;
        x = v.abs() / unit;
    }
    let mut s = format!("{:.*}", digits(x), x);
    trim_decimals(&mut s);
    format!("{}{s}{}", if v < 0.0 { "-" } else { "" }, SI[k])
}

/// The label of the tick at `v` on an axis of ticks `step` apart: an SI suffix for its size, and
/// as many decimals as tell it from the ticks beside it (`0`, `500`, `1k`, `1.5k`).
pub fn tick_label(v: f64, step: f64) -> String {
    // A multiple of the step that comes out a hair off zero is zero.
    if v.abs() < step * 1e-9 {
        return "0".into();
    }
    if v.abs() < 1e-3 && step < 1e-3 && step > 0.0 && step.is_finite() {
        let digits = ((v.abs() / step).log10().ceil() as i32).clamp(0, 12) as usize;
        let raw = format!("{v:.digits$e}");
        if let Some((mantissa, exp)) = raw.split_once('e') {
            let mut m = mantissa.to_string();
            trim_decimals(&mut m);
            return format!("{m}e{exp}");
        }
        return raw;
    }
    let (k, unit) = si_unit(v);
    let rel = step / unit;
    let d = decimals(rel).unwrap_or_else(|| if rel > 0.0 && rel.is_finite() { (-rel.log10().floor() as i32).clamp(0, 12) as usize } else { 3 });
    let mut s = format!("{:.*}", d, v / unit);
    trim_decimals(&mut s);
    s + SI[k]
}

/// A value as a tooltip says it: a whole number in full (up to fifteen digits), others to six
/// significant digits, and in exponent form past those bounds. The value to the last digit is
/// in the cell, which Enter and F3 reach.
pub fn value_label(v: f64) -> String {
    if v.is_nan() {
        return "–".into();
    }
    let a = v.abs();
    if a < 1e15 && (v == v.trunc() || a >= 1e-6) {
        let decimals = if v == v.trunc() { 0 } else { (5 - a.log10().floor() as i32).clamp(0, 20) as usize };
        let mut s = format!("{v:.decimals$}");
        trim_decimals(&mut s);
        if s == "-0" { "0".into() } else { s }
    } else {
        format!("{v:e}")
    }
}

/// A value as the legend, the tooltip and the pills say it: [`value_label`]'s digits with the
/// thousands apart (`1,023`, `-12,345.6`), so a column of numbers in a monospace face reads
/// by its digits. Exponent forms are left as they are.
pub fn grouped(v: f64) -> String {
    let s = value_label(v);
    if s.contains(['e', 'E']) || !v.is_finite() { s } else { thousands(&s) }
}

/// A number written in digits (`-12345.6`) with its thousands apart (`-12,345.6`).
pub(super) fn thousands(s: &str) -> String {
    let (sign, rest) = s.strip_prefix('-').map_or(("", s), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    let mut out = String::with_capacity(s.len() + int.len() / 3);
    out.push_str(sign);
    for (k, ch) in int.chars().enumerate() {
        if k > 0 && (int.len() - k) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// A figure worked out from the data (an average, a span), as [`grouped`] says it but to four
/// significant digits and never past the whole number for a thousand and more: `837.5`,
/// `1,299`, `0.01234`. The data's own values keep their digits.
pub fn rounded(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return grouped(v);
    }
    let decimals = (3 - v.abs().log10().floor() as i32).clamp(0, 12);
    let p = 10f64.powi(decimals);
    let r = (v * p).round() / p;
    grouped(if r.is_finite() { r } else { v })
}

/// A share in percent with one decimal under ten and none above (`4.2%`, `37%`).
pub fn percent(share: f64) -> String {
    if !share.is_finite() {
        return "–".into();
    }
    let p = share * 100.0;
    if p.abs() < 10.0 { format!("{:.1}%", p) } else { format!("{:.0}%", p) }
}

/// A change in percent with its sign, a real minus (U+2212) for a fall: `+12 %`, `−18 %`,
/// `0 %`.
pub fn signed_percent(p: f64) -> String {
    let r = p.round();
    if r > 0.0 {
        format!("+{r:.0} %")
    } else if r < 0.0 {
        format!("\u{2212}{:.0} %", -r)
    } else {
        "0 %".into()
    }
}

/// The time of day of `ticks`: `18:00`, with the seconds when they are not whole minutes
/// (`18:00:30`) and the milliseconds when those are not whole seconds.
pub fn clock(ticks: i64) -> String {
    let d = DateTime::of(ticks);
    if d.fraction != 0 {
        format!("{:02}:{:02}:{:02}.{:03}", d.hour, d.minute, d.second, d.fraction / MILLISECOND as u32)
    } else if d.second != 0 {
        format!("{:02}:{:02}:{:02}", d.hour, d.minute, d.second)
    } else {
        format!("{:02}:{:02}", d.hour, d.minute)
    }
}

/// The day of `ticks` as people write it: `3 Dec`, with the year when `year` is asked for
/// (`3 Dec 2026`).
pub fn day(ticks: i64, year: bool) -> String {
    let d = DateTime::of(ticks);
    if year { format!("{} {} {}", d.day, d.month_name(), d.year) } else { format!("{} {}", d.day, d.month_name()) }
}

/// A time as a pill or a heading says it: `3 Dec 18:00`.
pub fn short_time(ticks: i64) -> String {
    format!("{} {}", day(ticks, false), clock(ticks))
}

/// Whether two times fall on the same day.
pub fn same_day(a: i64, b: i64) -> bool {
    a.div_euclid(DAY) == b.div_euclid(DAY)
}

/// A length of time in its two largest units: `3h`, `3h 05m`, `45m`, `12s`, `2d 3h`, `350ms`.
pub fn span_label(ticks: i64) -> String {
    let t = ticks.unsigned_abs() as i64;
    let parts = [(DAY, "d"), (HOUR, "h"), (MINUTE, "m"), (SECOND, "s"), (MILLISECOND, "ms")];
    let Some(k) = parts.iter().position(|&(u, _)| t >= u) else { return "0s".into() };
    let (u, name) = parts[k];
    let first = t / u;
    match parts.get(k + 1) {
        Some(&(v, next)) if k < 3 && (t % u) / v > 0 => format!("{first}{name} {:02}{next}", (t % u) / v),
        _ => format!("{first}{name}"),
    }
}

/// The unit an axis of times steps in, which decides what its labels say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TimeUnit {
    Millisecond,
    Second,
    Minute,
    Hour,
    Day,
    Month,
    Year,
}

/// A step between time ticks: `n` of `unit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeStep {
    pub unit: TimeUnit,
    pub n: i64,
}

impl TimeStep {
    /// About how long the step is, in ticks (a month as 30.44 days, a year as 365.25).
    pub fn ticks(&self) -> f64 {
        let unit = match self.unit {
            TimeUnit::Millisecond => MILLISECOND as f64,
            TimeUnit::Second => SECOND as f64,
            TimeUnit::Minute => MINUTE as f64,
            TimeUnit::Hour => HOUR as f64,
            TimeUnit::Day => DAY as f64,
            TimeUnit::Month => DAY as f64 * 30.436_875,
            TimeUnit::Year => DAY as f64 * 365.2425,
        };
        unit * self.n as f64
    }
}

/// The steps a time axis may take, shortest first: whole units, and of each unit the counts
/// that divide the next one evenly, so ticks fall on round times (every 15 minutes, every 6
/// hours, every 3 months). Years go on in 1-2-5 steps.
fn time_steps() -> impl Iterator<Item = TimeStep> {
    use TimeUnit::*;
    let fixed: [(TimeUnit, &[i64]); 6] = [
        (Millisecond, &[1, 2, 5, 10, 20, 50, 100, 200, 500]),
        (Second, &[1, 2, 5, 10, 15, 30]),
        (Minute, &[1, 2, 5, 10, 15, 30]),
        (Hour, &[1, 2, 3, 6, 12]),
        (Day, &[1, 2, 7, 14]),
        (Month, &[1, 2, 3, 6]),
    ];
    // `i64` 100 ns ticks span up to ~29,227 years from year 0, so cap year steps at 10,000.
    let years = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1_000, 2_000, 5_000, 10_000];
    fixed.into_iter().flat_map(|(unit, ns)| ns.iter().map(move |&n| TimeStep { unit, n })).chain(years.into_iter().map(|n| TimeStep { unit: Year, n }))
}

/// The shortest step over `lo..=hi` (ticks) whose ticks fit: `room(unit)` says how many ticks
/// of a unit fit along the axis, as its labels are wider or narrower.
pub fn time_step(lo: i64, hi: i64, mut room: impl FnMut(TimeUnit) -> f64) -> TimeStep {
    let span = (hi as f64 - lo as f64).max(1.0);
    let mut last = TimeStep { unit: TimeUnit::Year, n: 1 };
    for step in time_steps() {
        last = step;
        if span / step.ticks() + 1.0 <= room(step.unit).max(2.0) {
            return step;
        }
    }
    last
}

/// The ticks of `step` within `lo..=hi`: round times in UTC (a day's step counts days from
/// 0001-01-01, which was a Monday, so 7 days fall on Mondays; months and years count from year
/// 0, so 3 months start a quarter).
pub fn time_ticks(lo: i64, hi: i64, step: TimeStep) -> Vec<i64> {
    let mut out = Vec::new();
    if hi < lo {
        return out;
    }
    match step.unit {
        TimeUnit::Month | TimeUnit::Year => {
            let months = if step.unit == TimeUnit::Year { 12 * step.n } else { step.n };
            let d = DateTime::of(lo);
            let mut index = (d.year * 12 + d.month as i64 - 1).div_euclid(months) * months;
            while let Some(t) = days_of(index.div_euclid(12), index.rem_euclid(12) as u32 + 1, 1).checked_mul(DAY) {
                if t > hi || out.len() > 1000 {
                    break;
                }
                if t >= lo {
                    out.push(t);
                }
                let Some(next) = index.checked_add(months) else { break };
                index = next;
            }
        }
        _ => {
            let len = step.ticks() as i64;
            let mut t = lo.div_euclid(len) * len;
            if t < lo {
                let Some(next) = t.checked_add(len) else { return out };
                t = next;
            }
            while t <= hi && out.len() <= 1000 {
                out.push(t);
                let Some(next) = t.checked_add(len) else { break };
                t = next;
            }
        }
    }
    out
}

/// What the tick at `t` says on an axis of `step`: the time of day for steps under a day
/// (`14:05`, `14:05:30`, `14:05:30.250`), the date for days (`Dec 3`), the month for months
/// (`Dec`), the year for years. A tick where a larger unit starts says that instead, so the
/// axis shows where days and years change: midnight says the date, January the year.
pub fn time_label(t: i64, step: TimeStep) -> String {
    let d = DateTime::of(t);
    let midnight = d.hour == 0 && d.minute == 0 && d.second == 0 && d.fraction == 0;
    let new_year = midnight && d.month == 1 && d.day == 1;
    match step.unit {
        TimeUnit::Millisecond if !midnight => {
            if d.fraction == 0 {
                format!("{:02}:{:02}:{:02}", d.hour, d.minute, d.second)
            } else {
                format!("{:02}:{:02}:{:02}.{:03}", d.hour, d.minute, d.second, d.fraction / MILLISECOND as u32)
            }
        }
        TimeUnit::Second if !midnight => format!("{:02}:{:02}:{:02}", d.hour, d.minute, d.second),
        TimeUnit::Minute | TimeUnit::Hour if !midnight => format!("{:02}:{:02}", d.hour, d.minute),
        TimeUnit::Year => d.year.to_string(),
        _ if new_year => d.year.to_string(),
        TimeUnit::Month => d.month_name().to_string(),
        _ => format!("{} {}", d.month_name(), d.day),
    }
}

/// The widest label a unit's ticks have, to measure how many fit.
pub fn widest_time_label(unit: TimeUnit) -> &'static str {
    match unit {
        TimeUnit::Millisecond => "00:00:00.000",
        TimeUnit::Second => "00:00:00",
        TimeUnit::Minute | TimeUnit::Hour | TimeUnit::Day => "May 30",
        TimeUnit::Month | TimeUnit::Year => "0000",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks fall on 1, 2 and 5 times a power of ten, as few as fit.
    #[test]
    fn tick_steps_are_1_2_5() {
        assert_eq!(nice_step(100.0, 5), 20.0);
        assert_eq!(nice_step(100.0, 10), 10.0);
        assert_eq!(nice_step(7.0, 4), 2.0);
        assert_eq!(nice_step(1.0, 10), 0.1);
        assert_eq!(nice_step(0.034, 4), 0.01);
        assert_eq!(nice_step(3_500_000.0, 6), 1_000_000.0);
        assert_eq!(nice_step(1000.0, 1), 1000.0);
        for range in [0.0013, 0.7, 3.0, 47.0, 999.0, 12_345.0, 9.9e9] {
            for max in [2, 3, 5, 8, 13] {
                let s = nice_step(range, max);
                let m = s / 10f64.powf(s.log10().floor());
                assert!([1.0, 2.0, 5.0].iter().any(|k| (m - k).abs() < 1e-9), "{range} in {max}: {s}");
                assert!(range / s <= max as f64 + 1e-9, "{range} in {max}: {s} is too small");
                let before = if (m - 5.0).abs() < 1e-9 { s / 2.5 } else { s / 2.0 };
                assert!(range / before > max as f64 - 1e-9, "{range} in {max}: {s} is too large");
            }
        }
        assert_eq!(ticks_between(-0.25, 1.0, 0.5), vec![0.0, 0.5, 1.0]);
        let tenths = ticks_between(0.0, 1.0, 0.1);
        assert_eq!(tenths.len(), 11, "1.0 is reached despite rounding");
        assert_eq!(tenths.iter().map(|&v| tick_label(v, 0.1)).collect::<Vec<_>>()[..4], ["0", "0.1", "0.2", "0.3"]);
    }

    /// Numbers with SI suffixes: three significant digits on their own, as many decimals as the
    /// step needs on an axis.
    #[test]
    fn numbers_take_si_suffixes() {
        let si_of = |v: f64| si(v);
        assert_eq!(si_of(1234.0), "1.23k");
        assert_eq!(si_of(1200.0), "1.2k");
        assert_eq!(si_of(3_400_000.0), "3.4M");
        assert_eq!(si_of(999.0), "999");
        assert_eq!(si_of(999_600.0), "1M", "rounds up into the next prefix");
        assert_eq!(si_of(-2500.0), "-2.5k");
        assert_eq!(si_of(0.125), "0.125");
        assert_eq!(si_of(0.0), "0");
        assert_eq!(si_of(12.0), "12");
        assert_eq!(si_of(7.2e12), "7.2T");
        assert_eq!(si_of(1.2e-7), "1.2e-7");
        let labels = |step: f64, vs: &[f64]| vs.iter().map(|&v| tick_label(v, step)).collect::<Vec<_>>();
        assert_eq!(labels(500.0, &[0.0, 500.0, 1000.0, 1500.0, 2000.0]), ["0", "500", "1k", "1.5k", "2k"]);
        assert_eq!(labels(2e5, &[2e5, 1.2e6, -4e5]), ["200k", "1.2M", "-400k"]);
        assert_eq!(labels(0.25, &[0.25, 0.5, 1.75]), ["0.25", "0.5", "1.75"]);
        assert_eq!(labels(0.1, &[3.0 * 0.1]), ["0.3"]);
        assert_eq!(value_label(0.1 + 0.2), "0.3");
        assert_eq!(value_label(1234.5), "1234.5");
        assert_eq!(value_label(-42.0), "-42");
        assert_eq!(value_label(1e20), "1e20");
        assert_eq!(value_label(1511.46615276058), "1511.47");
        assert_eq!(value_label(0.000123456789), "0.000123457");
        assert_eq!(value_label(123_456_789.0), "123456789");
    }

    /// The calendar from ticks: the start of .NET's and KQL's time, the Unix epoch, leap days, and
    /// back.
    #[test]
    fn calendar_from_ticks() {
        assert_eq!(civil(0), (1, 1, 1));
        assert_eq!(days_of(1, 1, 1), 0);
        assert_eq!(ticks_of(1970, 1, 1, 0, 0, 0), 621_355_968_000_000_000);
        assert_eq!(ticks_of(2026, 12, 3, 14, 5, 30), 639_319_035_300_000_000);
        assert_eq!(civil(days_of(2000, 2, 29)), (2000, 2, 29));
        assert_eq!(days_of(2000, 3, 1) - days_of(2000, 2, 28), 2, "2000 is a leap year");
        assert_eq!(days_of(1900, 3, 1) - days_of(1900, 2, 28), 1, "1900 is not");
        assert_eq!(days_of(2024, 1, 1) - days_of(2023, 1, 1), 365);
        for day in (0..3_652_059).step_by(97) {
            let (y, m, d) = civil(day);
            assert_eq!(days_of(y, m, d), day, "{y}-{m}-{d}");
        }
        let t = ticks_of(2026, 12, 3, 14, 5, 30);
        assert_eq!(full_time(t), "2026-12-03 14:05:30");
        assert_eq!(full_time(t + 2_500_000), "2026-12-03 14:05:30.25");
        assert_eq!(DateTime::of(t - 1).second, 29);
        assert_eq!(full_time(ticks_of(9999, 12, 31, 23, 59, 59)), "9999-12-31 23:59:59");
    }

    /// Time ticks fall on whole units chosen from the range, and say what changes: the time of
    /// day, the date at midnight, the month, the year in January.
    #[test]
    fn time_ticks_fall_on_whole_units() {
        let at = |s: &str| {
            let p: Vec<u32> = s.split(['-', ' ', ':']).map(|v| v.parse().unwrap()).collect();
            ticks_of(p[0] as i64, p[1], p[2], p[3], p[4], p[5])
        };
        let labelled = |lo: &str, hi: &str, room: f64| {
            let (lo, hi) = (at(lo), at(hi));
            let step = time_step(lo, hi, |_| room);
            (step, time_ticks(lo, hi, step).into_iter().map(|t| time_label(t, step)).collect::<Vec<_>>())
        };
        let (step, ticks) = labelled("2026-12-03 14:00:10", "2026-12-03 14:00:40", 8.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Second, n: 5 });
        assert_eq!(ticks, ["14:00:10", "14:00:15", "14:00:20", "14:00:25", "14:00:30", "14:00:35", "14:00:40"]);
        let (step, ticks) = labelled("2026-12-03 13:58:30", "2026-12-03 14:09:00", 7.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Minute, n: 2 });
        assert_eq!(ticks, ["14:00", "14:02", "14:04", "14:06", "14:08"]);
        let (step, ticks) = labelled("2026-12-01 00:00:00", "2026-12-04 00:00:00", 8.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Hour, n: 12 });
        assert_eq!(ticks, ["Dec 1", "12:00", "Dec 2", "12:00", "Dec 3", "12:00", "Dec 4"]);
        let (step, ticks) = labelled("2026-11-20 00:00:00", "2026-12-10 00:00:00", 4.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Day, n: 7 });
        assert_eq!(ticks, ["Nov 23", "Nov 30", "Dec 7"], "weeks start on Mondays");
        let (step, ticks) = labelled("2026-01-15 00:00:00", "2027-02-15 00:00:00", 8.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Month, n: 2 });
        assert_eq!(ticks, ["Mar", "May", "Jul", "Sep", "Nov", "2027"]);
        let (step, ticks) = labelled("1987-06-01 00:00:00", "2026-06-01 00:00:00", 6.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Year, n: 10 });
        assert_eq!(ticks, ["1990", "2000", "2010", "2020"]);
        let lo = at("2026-12-03 14:00:00");
        let step = time_step(lo, lo + 900 * MILLISECOND, |_| 6.0);
        assert_eq!(step, TimeStep { unit: TimeUnit::Millisecond, n: 200 });
        assert_eq!(time_label(lo + 200 * MILLISECOND, step), "14:00:00.200");
        assert_eq!(time_label(lo + SECOND, step), "14:00:01");
    }

    /// Figures worked out from the data say four digits, with the thousands apart.
    #[test]
    fn worked_out_figures_are_rounded() {
        assert_eq!(rounded(837.514), "837.5");
        assert_eq!(rounded(1_298.6), "1,299");
        assert_eq!(rounded(1_234_567.89), "1,234,568");
        assert_eq!(rounded(0.012_345_6), "0.01235");
        assert_eq!(rounded(-42.0), "-42");
        assert_eq!(rounded(0.0), "0");
        assert_eq!(rounded(f64::NAN), "–");
    }
}

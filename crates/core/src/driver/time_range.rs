//! The time range of a query tab of an engine that takes one with every query (Azure Monitor
//! Logs, PLAN-APPINSIGHTS section 3).
//!
//! A [`TimeRange`] is the range as the user chose it: "set in query" (none is sent), the last so
//! much time, or two fixed times. That is what the tab, the session and the history keep, and
//! what a profile's `timespan` names for new tabs, written as its [`TimeRange::key`]. When Run is
//! pressed a relative range is turned into an [`AbsoluteRange`] ([`TimeRange::absolute`]), and
//! that is sent: the result keeps it, so everything that runs the query again (an export, a pin)
//! gets the rows the grid shows, and the history keeps it beside the range as chosen. Times are
//! UTC to the second, as the API takes them and as Kvero shows them.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kvero_platform::time::{civil_from_days, days_from_civil, days_in_month};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// A UTC instant to the second: seconds since 1970-01-01T00:00:00Z.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcTime(pub i64);

impl UtcTime {
    /// The first second of the year 0001, the earliest time a range can have: the API's ISO
    /// form writes the year in four digits, and there is no year 0.
    pub const MIN: UtcTime = UtcTime(-62_135_596_800);
    /// The last second of the year 9999, the latest time a range can have.
    pub const MAX: UtcTime = UtcTime(253_402_300_799);

    /// The second `t` falls in: a time before 1970 goes to the second before it too, so the
    /// fraction is always dropped toward the past.
    pub fn from_system(t: SystemTime) -> UtcTime {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => UtcTime(i64::try_from(d.as_secs()).unwrap_or(i64::MAX)),
            Err(e) => {
                let d = e.duration();
                let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
                let partial = i64::from(d.subsec_nanos() > 0);
                UtcTime(secs.saturating_neg().saturating_sub(partial))
            }
        }
    }

    /// ISO 8601 with a `Z`, as the API takes it: `2026-12-02T10:00:00Z`. Times from
    /// [`UtcTime::MIN`] to [`UtcTime::MAX`] read back through [`UtcTime::parse_iso`].
    pub fn iso(self) -> String {
        let (y, mo, d, h, mi, s) = self.parts();
        format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
    }

    /// Reads a time typed or kept: `2026-12-02T10:00:00Z`, with a fraction of a second (dropped)
    /// or an offset (`+00:00`, `+0100`, `-05`), a space for the `T`, without seconds
    /// (`2026-12-02 10:00`), or a date alone (its midnight). A time without a zone is UTC, as
    /// Kvero shows every time; ` UTC` after it says so. `None` for anything else, a day the
    /// month does not have among it, and a time outside the years 0001 to 9999 once its offset
    /// is applied.
    pub fn parse_iso(s: &str) -> Option<UtcTime> {
        let mut p = Cursor { b: s.trim().as_bytes(), at: 0 };
        let y = p.digits(4)?;
        p.byte(b'-')?;
        let mo = p.digits(2)?;
        p.byte(b'-')?;
        let d = p.digits(2)?;
        let (mo, d) = (u8::try_from(mo).ok()?, u8::try_from(d).ok()?);
        if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) {
            return None;
        }
        // Four digits of year: the days fit an `i64` many times over.
        let mut secs = days_from_civil(y, mo, d) as i64 * DAY as i64;
        if p.done() {
            return Some(UtcTime(secs)).filter(|t| *t >= UtcTime::MIN);
        }
        if !matches!(p.next(), Some(b'T' | b't' | b' ')) {
            return None;
        }
        let h = p.digits(2)?;
        p.byte(b':')?;
        let mi = p.digits(2)?;
        let mut sec = 0;
        if p.peek() == Some(b':') {
            p.at += 1;
            sec = p.digits(2)?;
            if p.peek() == Some(b'.') {
                p.at += 1;
                let from = p.at;
                while p.peek().is_some_and(|c| c.is_ascii_digit()) {
                    p.at += 1;
                }
                if p.at == from {
                    return None;
                }
            }
        }
        if h > 23 || mi > 59 || sec > 59 {
            return None;
        }
        secs += h * HOUR as i64 + mi * MINUTE as i64 + sec;
        let offset = p.zone()?;
        let t = UtcTime(secs - offset);
        (p.done() && (UtcTime::MIN..=UtcTime::MAX).contains(&t)).then_some(t)
    }

    /// Year, month, day, hour, minute and second.
    fn parts(self) -> (i64, i64, i64, i64, i64, i64) {
        let days = self.0.div_euclid(DAY as i64);
        let t = self.0.rem_euclid(DAY as i64);
        // A day of an `i64` of seconds is in a year that fits an `i64`.
        let (y, mo, d) = civil_from_days(i128::from(days));
        (y as i64, i64::from(mo), i64::from(d), t / HOUR as i64, t % HOUR as i64 / MINUTE as i64, t % MINUTE as i64)
    }
}

/// A range of two fixed UTC times, start before end: what a query is sent with, and what its
/// result and history entry keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AbsoluteRange {
    pub start: UtcTime,
    pub end: UtcTime,
}

impl AbsoluteRange {
    /// `2026-12-02T10:00:00Z/2026-12-03T10:00:00Z`: the form the API's `timespan` takes, and the
    /// one the history keeps.
    pub fn iso(&self) -> String {
        format!("{}/{}", self.start.iso(), self.end.iso())
    }

    /// Reads [`AbsoluteRange::iso`] back, each end in any form [`UtcTime::parse_iso`] reads.
    /// `None` when it is not two times, or the end comes before the start.
    pub fn parse(s: &str) -> Option<AbsoluteRange> {
        let (a, b) = s.trim().split_once('/')?;
        let (start, end) = (UtcTime::parse_iso(a)?, UtcTime::parse_iso(b)?);
        (start <= end).then_some(AbsoluteRange { start, end })
    }

    /// `2026-12-01 00:00 – 2026-12-02 00:00 UTC`, with seconds only when either end has them.
    pub fn label(&self) -> String {
        let seconds = self.start.0.rem_euclid(MINUTE as i64) != 0 || self.end.0.rem_euclid(MINUTE as i64) != 0;
        let show = |t: UtcTime| {
            let (y, mo, d, h, mi, s) = t.parts();
            if seconds { format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}") } else { format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}") }
        };
        format!("{} – {} UTC", show(self.start), show(self.end))
    }
}

/// The time range of a query, as the user chose it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimeRange {
    /// "Set in query": no range is sent, the query's own filters say which rows.
    Query,
    /// The last so much time before Run is pressed.
    Last(Duration),
    /// Two fixed times.
    Between(AbsoluteRange),
}

impl TimeRange {
    /// The ranges the tab's list offers, in its order. Any other duration can be typed.
    pub const PRESETS: [TimeRange; 9] = [
        TimeRange::Last(Duration::from_secs(30 * MINUTE)),
        TimeRange::Last(Duration::from_secs(HOUR)),
        TimeRange::Last(Duration::from_secs(4 * HOUR)),
        TimeRange::Last(Duration::from_secs(12 * HOUR)),
        TimeRange::Last(Duration::from_secs(DAY)),
        TimeRange::Last(Duration::from_secs(2 * DAY)),
        TimeRange::Last(Duration::from_secs(3 * DAY)),
        TimeRange::Last(Duration::from_secs(7 * DAY)),
        TimeRange::Last(Duration::from_secs(30 * DAY)),
    ];

    /// Reads a profile's `timespan` (or a kept range): `query` for "set in query", an ISO 8601
    /// duration for the last so much time (`P1D`, `PT30M`, `PT1H30M`, `P1W`, `P1DT12H`, in any
    /// case), or two times `start/end` ([`AbsoluteRange::parse`]). A duration is whole weeks,
    /// days, hours, minutes and seconds: one of no time, a negative one, a fraction, and months
    /// and years, whose length depends on when, are refused.
    pub fn parse(s: &str) -> Option<TimeRange> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("query") {
            return Some(TimeRange::Query);
        }
        if s.contains('/') {
            return AbsoluteRange::parse(s).map(TimeRange::Between);
        }
        parse_duration(s).map(TimeRange::Last)
    }

    /// The word a profile's `timespan` is written back with: `query`, the duration in days,
    /// hours, minutes and seconds (`P1D`, `PT30M`, `PT1H30M`, `P1DT12H`; a week as `P7D`), or
    /// the two times. [`TimeRange::parse`] reads it back as it was.
    pub fn key(&self) -> String {
        match self {
            TimeRange::Query => "query".to_string(),
            TimeRange::Last(d) => duration_key(d.as_secs()),
            TimeRange::Between(r) => r.iso(),
        }
    }

    /// What the editor's bar and the status line show: "set in query", "last 30 minutes", "last
    /// hour", "last 24 hours" for a day, "last 2 days", "last 90 minutes", or the two times.
    pub fn label(&self) -> String {
        match self {
            TimeRange::Query => "set in query".to_string(),
            TimeRange::Last(d) => last_label(d.as_secs()),
            TimeRange::Between(r) => r.label(),
        }
    }

    /// The fixed range a run at `now` is sent with: the last so much time up to `now`, to the
    /// second, or the fixed times as they are. `None` for "set in query", which sends none.
    /// Both ends stay within [`UtcTime::MIN`] and [`UtcTime::MAX`], which every range the API
    /// takes and the history reads back is in: a duration that reaches back before the year 1
    /// starts with it, as "everything up to now" is what it asks for.
    pub fn absolute(&self, now: SystemTime) -> Option<AbsoluteRange> {
        let inside = |t: UtcTime| t.clamp(UtcTime::MIN, UtcTime::MAX);
        match self {
            TimeRange::Query => None,
            TimeRange::Last(d) => {
                let end = inside(UtcTime::from_system(now));
                let start = inside(UtcTime(end.0.saturating_sub(i64::try_from(d.as_secs()).unwrap_or(i64::MAX))));
                Some(AbsoluteRange { start, end })
            }
            TimeRange::Between(r) => Some(AbsoluteRange { start: inside(r.start), end: inside(r.end) }),
        }
    }
}

/// The time range of one run: the range as the user chose it, and the fixed one the run was
/// sent with (`None` for "set in query"). A result keeps it, so that what runs its query again
/// for the same rows (a pin made from it, its full export) sends the same fixed range, while a
/// refresh, asked for fresh data, makes a new one from the range as chosen. The history keeps
/// both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RunRange {
    pub chosen: TimeRange,
    pub sent: Option<AbsoluteRange>,
}

impl RunRange {
    /// The range a run that starts at `now` with `chosen` is sent with.
    pub fn at(chosen: TimeRange, now: SystemTime) -> RunRange {
        RunRange { chosen, sent: chosen.absolute(now) }
    }

    /// The same range as chosen, made fixed afresh at `now`: what a refresh sends. A run that
    /// sent none (set in query, or a block that filters on its own time, [`RangeAsk::Tab`])
    /// sends none again: the query is the same, and so is what decided it.
    pub fn renewed(&self, now: SystemTime) -> RunRange {
        match self.sent {
            Some(_) => RunRange::at(self.chosen, now),
            None => *self,
        }
    }

    /// What a status line shows: the two times sent, or "set in query".
    pub fn label(&self) -> String {
        match &self.sent {
            Some(r) => r.label(),
            None => TimeRange::Query.label(),
        }
    }
}

/// Where the range of a run comes from, before it starts: the tab, whose range gives way to a
/// block's own filter on time, or the run itself. [`RangeAsk::for_block`] is the one place
/// where a run's block gets its range: the user's runs and Run all, the MCP client's, a pin's
/// refresh and the history all take what it gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RangeAsk {
    /// The tab's range as chosen. A block that filters on its own time
    /// ([`crate::kql::time_filter`]) is sent with none, as the portal's "Set in query": the
    /// server applies a range on top of the query's filters, so `where timestamp > ago(7d)`
    /// under "last 24 hours" would return one day, and nothing would say so.
    Tab(TimeRange),
    /// A range given for this one run, sent as it is whatever the block filters on: the
    /// chart's "Run again over the zoomed range", a run over a shifted range, the `timespan` an
    /// MCP client names.
    Given(TimeRange),
}

impl RangeAsk {
    /// The range as chosen: the tab's, or the one given.
    pub fn chosen(&self) -> TimeRange {
        match self {
            RangeAsk::Tab(r) | RangeAsk::Given(r) => *r,
        }
    }

    /// The range `block`, a query of a run that starts at `now`, is sent with: the range as
    /// chosen, made fixed at `now`; none for a block of the tab's range that filters on its own
    /// time, which keeps the tab's range as chosen (the history gives it back to the tab).
    pub fn for_block(&self, block: &str, now: SystemTime) -> RunRange {
        match *self {
            RangeAsk::Tab(chosen) if crate::kql::time_filter(block).is_some() => RunRange { chosen, sent: None },
            RangeAsk::Tab(chosen) | RangeAsk::Given(chosen) => RunRange::at(chosen, now),
        }
    }
}

/// One day, which new tabs take when the profile names no `timespan`.
impl Default for TimeRange {
    fn default() -> TimeRange {
        TimeRange::Last(Duration::from_secs(DAY))
    }
}

impl fmt::Display for TimeRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// An ISO 8601 duration of weeks, days, hours, minutes and seconds, each a whole number and in
/// that order, more than no time and at most the span from [`UtcTime::MIN`] to
/// [`UtcTime::MAX`]: a longer one reaches outside the years any range can have.
fn parse_duration(s: &str) -> Option<Duration> {
    let b = s.as_bytes();
    if !matches!(b.first(), Some(b'P' | b'p')) {
        return None;
    }
    // The units in the order ISO 8601 writes them; each at most once.
    const DATE: [(u8, u64); 2] = [(b'W', 7 * DAY), (b'D', DAY)];
    const TIME: [(u8, u64); 3] = [(b'H', HOUR), (b'M', MINUTE), (b'S', 1)];
    let mut units: &[(u8, u64)] = &DATE;
    let mut in_time = false;
    let mut total: u64 = 0;
    let mut any = false;
    let mut i = 1;
    while i < b.len() {
        if !in_time && matches!(b[i], b'T' | b't') {
            in_time = true;
            units = &TIME;
            i += 1;
            // `PT` must be followed by a time.
            if i == b.len() {
                return None;
            }
            continue;
        }
        let from = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == from || i == b.len() {
            return None;
        }
        let n: u64 = s[from..i].parse().ok()?;
        let unit = b[i].to_ascii_uppercase();
        let at = units.iter().position(|(u, _)| *u == unit)?;
        total = total.checked_add(n.checked_mul(units[at].1)?)?;
        units = &units[at + 1..];
        any = true;
        i += 1;
    }
    let longest = UtcTime::MAX.0.abs_diff(UtcTime::MIN.0);
    (any && total > 0 && total <= longest).then(|| Duration::from_secs(total))
}

/// The canonical ISO 8601 form of `secs`: days, then the time.
fn duration_key(secs: u64) -> String {
    let (days, h, m, s) = (secs / DAY, secs % DAY / HOUR, secs % HOUR / MINUTE, secs % MINUTE);
    let mut out = String::from("P");
    if days > 0 {
        out.push_str(&format!("{days}D"));
    }
    if h > 0 || m > 0 || s > 0 || days == 0 {
        out.push('T');
        if h > 0 {
            out.push_str(&format!("{h}H"));
        }
        if m > 0 {
            out.push_str(&format!("{m}M"));
        }
        if s > 0 || (days == 0 && h == 0 && m == 0) {
            out.push_str(&format!("{s}S"));
        }
    }
    out
}

/// "last …" in the largest unit that counts `secs` whole; a day is said as 24 hours, as the
/// portal's list says it.
fn last_label(secs: u64) -> String {
    let (n, unit) = match secs {
        HOUR => return "last hour".to_string(),
        DAY => return "last 24 hours".to_string(),
        MINUTE => return "last minute".to_string(),
        1 => return "last second".to_string(),
        s if s > 0 && s % DAY == 0 => (s / DAY, "days"),
        s if s > 0 && s % HOUR == 0 => (s / HOUR, "hours"),
        s if s > 0 && s % MINUTE == 0 => (s / MINUTE, "minutes"),
        s => (s, "seconds"),
    };
    format!("last {n} {unit}")
}

/// A position in the bytes of a time being read.
struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.at += 1;
        Some(c)
    }

    fn done(&self) -> bool {
        self.at == self.b.len()
    }

    fn byte(&mut self, want: u8) -> Option<()> {
        (self.next()? == want).then_some(())
    }

    /// Exactly `n` digits.
    fn digits(&mut self, n: usize) -> Option<i64> {
        let digits = self.b.get(self.at..self.at + n)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.at += n;
        Some(digits.iter().fold(0, |v, d| v * 10 + i64::from(d - b'0')))
    }

    /// The zone after a time, as its offset east of UTC in seconds: `Z`, `+01:00`, `+0100`,
    /// `-05`, ` UTC`, or nothing (UTC).
    fn zone(&mut self) -> Option<i64> {
        match self.peek() {
            None => Some(0),
            Some(b'Z' | b'z') => {
                self.at += 1;
                Some(0)
            }
            Some(sign @ (b'+' | b'-')) => {
                self.at += 1;
                let h = self.digits(2)?;
                let m = match self.peek() {
                    Some(b':') => {
                        self.at += 1;
                        self.digits(2)?
                    }
                    Some(c) if c.is_ascii_digit() => self.digits(2)?,
                    _ => 0,
                };
                if h > 23 || m > 59 {
                    return None;
                }
                let offset = h * HOUR as i64 + m * MINUTE as i64;
                Some(if sign == b'-' { -offset } else { offset })
            }
            Some(b' ') if std::str::from_utf8(&self.b[self.at..]).is_ok_and(|r| r.trim().eq_ignore_ascii_case("UTC")) => {
                self.at = self.b.len();
                Some(0)
            }
            Some(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last(secs: u64) -> TimeRange {
        TimeRange::Last(Duration::from_secs(secs))
    }

    fn at(s: &str) -> UtcTime {
        UtcTime::parse_iso(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn durations_parse_in_their_iso_forms() {
        let cases: &[(&str, u64)] = &[
            ("P1D", DAY),
            ("PT30M", 30 * MINUTE),
            ("P7D", 7 * DAY),
            ("PT1H30M", 90 * MINUTE),
            ("P1W", 7 * DAY),
            ("P1DT12H", 36 * HOUR),
            ("pt4h", 4 * HOUR),
            (" PT45S ", 45),
            ("P2W3DT1H2M3S", 17 * DAY + HOUR + 2 * MINUTE + 3),
            ("P0DT1H", HOUR),
        ];
        for (s, secs) in cases {
            assert_eq!(TimeRange::parse(s), Some(last(*secs)), "{s}");
        }
    }

    #[test]
    fn query_is_read_in_any_case() {
        for s in ["query", "Query", " QUERY "] {
            assert_eq!(TimeRange::parse(s), Some(TimeRange::Query), "{s}");
        }
    }

    /// No time, negative times, fractions, months and years, units out of order or twice, and
    /// anything that is no duration at all are refused, never a panic.
    #[test]
    fn what_is_no_duration_is_refused() {
        for s in [
            "", "P", "PT", "P0D", "PT0S", "-P1D", "P-1D", "P1.5D", "PT0.5H", "P1M", "P1Y", "P1Y2D", "PT1D", "P1H", "PT1M1H", "P1D1D", "PT1H1H", "P1DT", "1D",
            "P1", "PT1", "P1DX", "D1P", "P 1D", "P99999999999999999999D", "P999999999999999W", "querys", "now", "PT1H30", "P1T1H", "PTT1H", "Pä", "P1Dä",
        ] {
            assert_eq!(TimeRange::parse(s), None, "{s:?}");
        }
    }

    #[test]
    fn keys_read_back_as_they_were() {
        for r in TimeRange::PRESETS {
            assert_eq!(TimeRange::parse(&r.key()), Some(r), "{}", r.key());
        }
        for secs in [1, 59, 61, 3599, 3601, 90 * MINUTE, 36 * HOUR, DAY + 1, 400 * DAY + 3 * HOUR + 7] {
            let r = last(secs);
            assert_eq!(TimeRange::parse(&r.key()), Some(r), "{}", r.key());
        }
        let between = TimeRange::Between(AbsoluteRange { start: at("2026-12-01T00:00:00Z"), end: at("2026-12-02T00:00:30Z") });
        assert_eq!(TimeRange::parse(&between.key()), Some(between));
        assert_eq!(TimeRange::parse(&TimeRange::Query.key()), Some(TimeRange::Query));
    }

    #[test]
    fn keys_are_canonical() {
        let cases: &[(u64, &str)] = &[
            (DAY, "P1D"),
            (30 * MINUTE, "PT30M"),
            (90 * MINUTE, "PT1H30M"),
            (36 * HOUR, "P1DT12H"),
            (7 * DAY, "P7D"),
            (45, "PT45S"),
            (DAY + 1, "P1DT1S"),
            (0, "PT0S"),
        ];
        for (secs, key) in cases {
            assert_eq!(last(*secs).key(), *key);
        }
        assert_eq!(TimeRange::parse("P1W").map(|r| r.key()).as_deref(), Some("P7D"));
        assert_eq!(TimeRange::Query.key(), "query");
        assert_eq!(TimeRange::default().key(), "P1D");
    }

    #[test]
    fn labels_say_the_range() {
        let labels: Vec<String> = TimeRange::PRESETS.iter().map(TimeRange::label).collect();
        assert_eq!(
            labels,
            ["last 30 minutes", "last hour", "last 4 hours", "last 12 hours", "last 24 hours", "last 2 days", "last 3 days", "last 7 days", "last 30 days"]
        );
        assert_eq!(last(90 * MINUTE).label(), "last 90 minutes");
        assert_eq!(last(36 * HOUR).label(), "last 36 hours");
        assert_eq!(last(MINUTE).label(), "last minute");
        assert_eq!(last(61).label(), "last 61 seconds");
        assert_eq!(TimeRange::Query.label(), "set in query");
        assert_eq!(TimeRange::Query.to_string(), "set in query");
        let r = AbsoluteRange { start: at("2026-12-01T00:00:00Z"), end: at("2026-12-02T00:00:00Z") };
        assert_eq!(TimeRange::Between(r).label(), "2026-12-01 00:00 – 2026-12-02 00:00 UTC");
        let r = AbsoluteRange { start: at("2026-12-01T00:00:00Z"), end: at("2026-12-02T00:00:05Z") };
        assert_eq!(r.label(), "2026-12-01 00:00:00 – 2026-12-02 00:00:05 UTC");
    }

    #[test]
    fn a_relative_range_becomes_absolute_at_run_time() {
        let now = UNIX_EPOCH + Duration::from_secs(at("2026-12-03T10:00:00Z").0 as u64) + Duration::from_millis(750);
        let r = TimeRange::default().absolute(now).unwrap();
        assert_eq!(r.iso(), "2026-12-02T10:00:00Z/2026-12-03T10:00:00Z");
        assert_eq!(AbsoluteRange::parse(&r.iso()), Some(r));
        assert_eq!(last(30 * MINUTE).absolute(now).unwrap().iso(), "2026-12-03T09:30:00Z/2026-12-03T10:00:00Z");
        assert_eq!(TimeRange::Query.absolute(now), None);
        let fixed = AbsoluteRange { start: at("2025-01-01T00:00:00Z"), end: at("2025-01-02T00:00:00Z") };
        assert_eq!(TimeRange::Between(fixed).absolute(now), Some(fixed));
        // Across a year's end.
        let new_year = UNIX_EPOCH + Duration::from_secs(at("2027-01-01T01:00:00Z").0 as u64);
        assert_eq!(last(2 * DAY).absolute(new_year).unwrap().iso(), "2026-12-30T01:00:00Z/2027-01-01T01:00:00Z");
    }

    /// A run keeps the range as chosen beside the one it sent; a refresh makes a new fixed one
    /// from the chosen, a fixed range stays as it is, and "set in query" sends none.
    #[test]
    fn a_run_range_keeps_both_and_renews() {
        let now = UNIX_EPOCH + Duration::from_secs(at("2026-12-03T10:00:00Z").0 as u64);
        let ran = RunRange::at(TimeRange::default(), now);
        assert_eq!(ran.sent.unwrap().iso(), "2026-12-02T10:00:00Z/2026-12-03T10:00:00Z");
        assert_eq!(ran.label(), "2026-12-02 10:00 – 2026-12-03 10:00 UTC");
        let later = ran.renewed(now + Duration::from_secs(HOUR));
        assert_eq!((later.chosen, later.sent.unwrap().iso()), (TimeRange::default(), "2026-12-02T11:00:00Z/2026-12-03T11:00:00Z".to_string()));
        let query = RunRange::at(TimeRange::Query, now);
        assert_eq!((query.sent, query.label()), (None, "set in query".to_string()));
        let fixed = AbsoluteRange { start: at("2025-01-01T00:00:00Z"), end: at("2025-01-02T00:00:00Z") };
        assert_eq!(RunRange::at(TimeRange::Between(fixed), now).renewed(now + Duration::from_secs(DAY)).sent, Some(fixed));
    }

    #[test]
    fn system_times_go_to_their_second() {
        assert_eq!(UtcTime::from_system(UNIX_EPOCH), UtcTime(0));
        assert_eq!(UtcTime::from_system(UNIX_EPOCH + Duration::from_millis(1500)), UtcTime(1));
        assert_eq!(UtcTime::from_system(UNIX_EPOCH - Duration::from_millis(500)), UtcTime(-1));
        assert_eq!(UtcTime::from_system(UNIX_EPOCH - Duration::from_secs(2)), UtcTime(-2));
        assert_eq!(UtcTime(-1).iso(), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn times_read_back_their_iso_text() {
        for s in [
            "1970-01-01T00:00:00Z", "1969-12-31T23:59:59Z", "1900-02-28T12:00:00Z", "0001-01-01T00:00:00Z", "9999-12-31T23:59:59Z", "2024-02-29T08:15:00Z",
            "2000-02-29T00:00:00Z", "2100-03-01T00:00:00Z", "2026-12-31T23:59:59Z", "2027-01-01T00:00:00Z",
        ] {
            assert_eq!(at(s).iso(), s);
        }
        assert_eq!(at("2100-03-01T00:00:00Z").0 - at("2100-02-28T00:00:00Z").0, DAY as i64, "2100 is no leap year");
        assert_eq!(at("2000-03-01T00:00:00Z").0 - at("2000-02-28T00:00:00Z").0, 2 * DAY as i64, "2000 is one");
        assert_eq!(at("2026-12-03T10:00:00Z"), UtcTime(1_796_292_000));
    }

    #[test]
    fn times_are_read_in_the_forms_people_type() {
        let want = at("2026-12-02T10:00:00Z");
        for s in [
            "2026-12-02T10:00:00z", "2026-12-02T10:00:00.1234567Z", "2026-12-02T10:00:00+00:00", "2026-12-02T11:00:00+01:00", "2026-12-02T11:00:00+0100",
            "2026-12-02T05:00:00-05", "2026-12-02 10:00", "2026-12-02 10:00:00", "2026-12-02t10:00", "2026-12-02 10:00 UTC", " 2026-12-02T10:00:00Z ",
        ] {
            assert_eq!(UtcTime::parse_iso(s), Some(want), "{s}");
        }
        assert_eq!(UtcTime::parse_iso("2026-12-02"), Some(at("2026-12-02T00:00:00Z")));
        for s in [
            "", "2026", "2026-12", "2026-13-01", "2026-00-01", "2026-02-29", "2024-02-30", "2026-04-31", "2026-12-02T24:00:00Z", "2026-12-02T10:60:00Z",
            "2026-12-02T10:00:60Z", "2026-12-02T10Z", "2026-12-02T10:00:00.Z", "2026-12-02T10:00:00+24:00", "2026-12-02T10:00:00Zx", "26-12-02",
            "2026-12-02X10:00", "２026-12-02", "2026-12-02 10:00 CET",
        ] {
            assert_eq!(UtcTime::parse_iso(s), None, "{s:?}");
        }
    }

    #[test]
    fn absolute_ranges_parse_and_refuse() {
        let r = AbsoluteRange::parse("2026-12-31T22:00:00Z/2027-01-01T02:00:00Z").unwrap();
        assert_eq!(r.end.0 - r.start.0, 4 * HOUR as i64);
        assert_eq!(r.label(), "2026-12-31 22:00 – 2027-01-01 02:00 UTC");
        assert_eq!(
            TimeRange::parse("2026-12-01 00:00/2026-12-02 00:00"),
            Some(TimeRange::Between(AbsoluteRange { start: at("2026-12-01T00:00:00Z"), end: at("2026-12-02T00:00:00Z") }))
        );
        for s in ["2026-12-02T00:00:00Z/2026-12-01T00:00:00Z", "/", "2026-12-01/", "/2026-12-01", "2026-12-01/2026-12-02/2026-12-03", "P1D/P2D", "a/b"] {
            assert_eq!(AbsoluteRange::parse(s), None, "{s}");
            assert_eq!(TimeRange::parse(s), None, "{s}");
        }
    }

    /// Times and durations whose result falls outside the years 0001 to 9999 are refused: the
    /// API's ISO form has four digits for the year, and a range past them would be sent as a
    /// year like `-1914508` or not read back from the history.
    #[test]
    fn only_years_0001_to_9999() {
        for s in [
            "0000-01-01", "0000-12-31T23:59:59Z", "0001-01-01T00:00:00+01:00", "9999-12-31T23:59:59-00:01", "9999-12-31T23:00:00-14:00",
            "0000-01-01/0000-01-02",
        ] {
            assert_eq!(UtcTime::parse_iso(s.split('/').next().unwrap()).filter(|_| !s.contains('/')), None, "{s}");
            assert_eq!(TimeRange::parse(s), None, "{s}");
        }
        assert_eq!(at("0001-01-01T01:00:00+01:00"), UtcTime::MIN);
        assert_eq!(at("9999-12-31T23:59:59Z"), UtcTime::MAX);
        // The longest duration is the span of those years; anything longer is no range.
        let span = (UtcTime::MAX.0 - UtcTime::MIN.0) as u64;
        assert_eq!(TimeRange::parse(&format!("PT{span}S")), Some(last(span)));
        for s in ["P99999999W", &format!("PT{}S", span + 1), "PT9223372036854775807S", "P106751991167300D"] {
            assert_eq!(TimeRange::parse(s), None, "{s}");
        }
        // A duration reaching before the year 1 from now starts with it, and a range always
        // reads back.
        let now = UNIX_EPOCH + Duration::from_secs(at("2026-12-03T10:00:00Z").0 as u64);
        for secs in [span, 3000 * 365 * DAY, 15_250 * 7 * DAY] {
            let r = last(secs).absolute(now).unwrap();
            assert!(r.start >= UtcTime::MIN && r.end == at("2026-12-03T10:00:00Z"), "{secs}: {}", r.iso());
            assert_eq!(AbsoluteRange::parse(&r.iso()), Some(r), "{secs}");
            assert_eq!(TimeRange::parse(&last(secs).key()), Some(last(secs)));
        }
        assert_eq!(last(span).absolute(now).unwrap().start, UtcTime::MIN);
        // A clock past the year 9999, and a range made in code with times outside, stay inside.
        let far = UNIX_EPOCH + Duration::from_secs(400_000_000_000);
        let r = last(DAY).absolute(far).unwrap();
        assert_eq!((r.start.iso(), r.end), ("9999-12-30T23:59:59Z".to_string(), UtcTime::MAX));
        let made = AbsoluteRange { start: UtcTime(i64::MIN), end: UtcTime(i64::MAX) };
        assert_eq!(TimeRange::Between(made).absolute(now), Some(AbsoluteRange { start: UtcTime::MIN, end: UtcTime::MAX }));
    }

    /// The tab's range gives way to a block's own filter on time and keeps the range as chosen;
    /// a range given for the run is sent whatever the block filters on. A refresh renews what
    /// the run sent, and sends none again where it sent none.
    #[test]
    fn a_block_that_filters_on_time_sends_no_range_of_the_tabs() {
        let now = UNIX_EPOCH + Duration::from_secs(at("2026-12-03T10:00:00Z").0 as u64);
        let day = TimeRange::default();
        let filtered = "requests | where timestamp > ago(7d) | count";
        let plain = "requests | count";
        assert_eq!(RangeAsk::Tab(day).for_block(filtered, now), RunRange { chosen: day, sent: None });
        assert_eq!(RangeAsk::Tab(day).for_block(plain, now), RunRange::at(day, now));
        assert_eq!(RangeAsk::Given(day).for_block(filtered, now), RunRange::at(day, now));
        assert_eq!(RangeAsk::Tab(TimeRange::Query).for_block(plain, now), RunRange { chosen: TimeRange::Query, sent: None });
        assert_eq!((RangeAsk::Tab(day).chosen(), RangeAsk::Given(last(HOUR)).chosen()), (day, last(HOUR)));

        let later = now + Duration::from_secs(DAY);
        assert_eq!(RunRange::at(day, now).renewed(later), RunRange::at(day, later));
        let none = RangeAsk::Tab(day).for_block(filtered, now);
        assert_eq!(none.renewed(later), none);
        assert_eq!(none.label(), "set in query");
    }

    /// Random bytes of the characters these texts are made of never panic the parsers.
    #[test]
    fn odd_input_never_panics() {
        const PIECES: &[&str] = &[
            "P", "T", "D", "H", "M", "S", "W", "Y", "1", "99999999999999999999", "-", "+", ":", ".", "/", "Z", " ", "2026-12-02", "T10:00", "ä", "😀", "query",
        ];
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        for _ in 0..20_000 {
            let mut s = String::new();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            for k in 0..(x % 9) {
                s.push_str(PIECES[((x >> (k * 5)) % PIECES.len() as u64) as usize]);
            }
            if let Some(r) = TimeRange::parse(&s) {
                assert_eq!(TimeRange::parse(&r.key()), Some(r), "{s:?}");
                let _ = r.label();
                let sent = r.absolute(SystemTime::now());
                assert!(sent.is_none_or(|a| AbsoluteRange::parse(&a.iso()) == Some(a)), "{s:?}");
            }
            let _ = UtcTime::parse_iso(&s);
        }
    }
}

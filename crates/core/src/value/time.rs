//! Times with an offset (`TimestampTz`: KQL's `datetime`, SQL's `timestamptz` and
//! `datetimeoffset`) as the grid shows them. Only the grid: copy, export, the filter, the sort
//! and the cell viewer keep each value's text as it was sent.
//!
//! Two things are done for reading. Servers trim the fraction of a second (KQL sends
//! `2018-02-01T17:33:09.788Z` beside `2017-08-24T06:59:59Z`), so a column's values have uneven
//! lengths: the fraction is padded with zeros to one width per column, the most digits among its
//! values ([`fraction_digits`]), and the times line up. And a time can be shown in local time, at
//! the offset its own moment has (summer and winter each get theirs), with that offset written
//! after it (`2018-02-01T18:33:09.788+01:00`), so that each value still names its instant
//! ([`write_time`]).

use std::fmt::Write as _;
use std::ops::Range;

use kvero_platform::time::{civil_from_days, days_from_civil};

use crate::collate::{Civil, parse_civil};

/// The most digits of a fraction of a second any server sends: nanoseconds.
pub const MAX_FRACTION: usize = 9;

/// The digits of the fraction of a second written in `text`, a timestamp: 3 for
/// `2018-02-01T17:33:09.788Z`, 0 for `2017-08-24T06:59:59Z`, at most [`MAX_FRACTION`]. It is
/// asked of every loaded value of a column, so it reads the shape alone (a point right after the
/// seconds of `hh:mm:ss`), not the whole time; 0 for a text without one.
pub fn fraction_digits(text: &str) -> usize {
    let Some(point) = text.find('.') else { return 0 };
    let b = text.as_bytes();
    if point < 3 || b[point - 3] != b':' || !b[point - 2].is_ascii_digit() || !b[point - 1].is_ascii_digit() {
        return 0;
    }
    b[point + 1..].iter().take_while(|c| c.is_ascii_digit()).count().min(MAX_FRACTION)
}

/// Where the parts of a timestamp's text are that showing it rewrites, as byte offsets: the time
/// of day after the date and its `T` or space, the end of its seconds (none when it has none),
/// and the digits of its fraction (empty, at the seconds' end, without one).
struct Places {
    clock: usize,
    seconds_end: Option<usize>,
    fraction: Range<usize>,
}

/// The [`Places`] of `text`, a date with a time of day as [`parse_civil`] reads it: `YYYY-MM-DD`
/// (or more digits of year), `T` or a space, `hh:mm[:ss[.f…]]`. None for another shape.
fn places(text: &str) -> Option<Places> {
    let b = text.as_bytes();
    let mut at = b.iter().take_while(|c| c.is_ascii_whitespace()).count();
    let digits = |at: &mut usize, least: usize, most: usize| -> Option<()> {
        let n = b[*at..].iter().take_while(|c| c.is_ascii_digit()).count();
        *at += n;
        (least..=most).contains(&n).then_some(())
    };
    let byte = |at: &mut usize, want: &[u8]| -> Option<()> {
        let ok = b.get(*at).is_some_and(|c| want.contains(c));
        *at += 1;
        ok.then_some(())
    };
    digits(&mut at, 4, 18)?;
    byte(&mut at, b"-")?;
    digits(&mut at, 2, 2)?;
    byte(&mut at, b"-")?;
    digits(&mut at, 2, 2)?;
    byte(&mut at, b"Tt ")?;
    let clock = at;
    digits(&mut at, 1, 18)?;
    byte(&mut at, b":")?;
    digits(&mut at, 2, 2)?;
    if b.get(at) != Some(&b':') {
        return Some(Places { clock, seconds_end: None, fraction: at..at });
    }
    at += 1;
    digits(&mut at, 2, 2)?;
    let seconds_end = at;
    let fraction = match b.get(at) {
        Some(b'.') => {
            let n = b[at + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            at + 1..at + 1 + n
        }
        _ => at..at,
    };
    Some(Places { clock, seconds_end: Some(seconds_end), fraction })
}

/// How far a zone's clock is from UTC: seconds east of it at a UTC time (seconds since
/// 1970-01-01T00:00:00Z), None where it cannot say. `kvero_platform::time::offset_at` is the
/// system's.
pub type Zone<'a> = &'a dyn Fn(i64) -> Option<i64>;

/// Writes timestamp `text` (one with an offset, or none, which is UTC) into `out` as the grid
/// shows it: its fraction of a second padded with zeros to `digits` (never cut), and, with a
/// `zone`, the same instant on that zone's clock at the offset of its own moment, the offset
/// written after it (`+01:00`), the date and time separated as `text` separates them. Without
/// a zone the text is kept as sent but for the zeros. False, writing nothing, where the text is
/// best shown as sent: it is no date with a time of day, it needs no zeros (and no zone was
/// asked for), the zone cannot say its offset, or the local date is outside the years 1 to
/// 9999.
pub fn write_time(text: &str, digits: usize, zone: Option<Zone<'_>>, out: &mut String) -> bool {
    let Some(Civil::At { year, month, day, nanos, time: true, offset_secs }) = parse_civil(text) else { return false };
    let Some(p) = places(text) else { return false };
    let fraction = &text[p.fraction.clone()];
    let zeros = digits.min(MAX_FRACTION).saturating_sub(fraction.len());
    let Some(zone) = zone else {
        // The text as sent, the zeros after its fraction or a point and the zeros after its
        // seconds. A time without seconds is left as it is: `12:00.000` would read as minutes.
        let Some(seconds_end) = p.seconds_end.filter(|_| zeros > 0) else { return false };
        let at = if fraction.is_empty() { seconds_end } else { p.fraction.end };
        out.push_str(&text[..at]);
        if fraction.is_empty() {
            out.push('.');
        }
        out.extend(std::iter::repeat_n('0', zeros));
        out.push_str(&text[at..]);
        return true;
    };
    // The instant, in whole seconds: the fraction stays as written, as an offset is whole
    // seconds. 24:00:00 and a leap second roll over into the next day and minute.
    const DAY: i128 = 86_400;
    let utc = days_from_civil(year, month, day) * DAY + nanos.div_euclid(1_000_000_000) - i128::from(offset_secs.unwrap_or(0));
    let Ok(utc) = i64::try_from(utc) else { return false };
    let Some(offset) = zone(utc) else { return false };
    let Some(wall) = utc.checked_add(offset) else { return false };
    let (y, mo, d) = civil_from_days(i128::from(wall.div_euclid(DAY as i64)));
    if !(1..=9999).contains(&y) {
        return false;
    }
    let t = wall.rem_euclid(DAY as i64);
    let sep = char::from(text.as_bytes()[p.clock - 1]);
    let _ = write!(out, "{y:04}-{mo:02}-{d:02}{sep}{:02}:{:02}:{:02}", t / 3600, t % 3600 / 60, t % 60);
    if !fraction.is_empty() || zeros > 0 {
        out.push('.');
        out.push_str(fraction);
        out.extend(std::iter::repeat_n('0', zeros));
    }
    write_offset(offset, out);
    true
}

/// An offset east of UTC as ISO 8601 writes it: `+01:00`, `-05:30`, `+00:00`; with its seconds
/// where it has some (`+00:19:32`, Amsterdam before 1937).
fn write_offset(secs: i64, out: &mut String) {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.unsigned_abs();
    let _ = write!(out, "{sign}{:02}:{:02}", a / 3600, a % 3600 / 60);
    if !a.is_multiple_of(60) {
        let _ = write!(out, ":{:02}", a % 60);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` as shown with `digits` and `zone`, or None where it is shown as sent.
    fn shown(text: &str, digits: usize, zone: Option<Zone<'_>>) -> Option<String> {
        let mut out = String::new();
        write_time(text, digits, zone, &mut out).then_some(out)
    }

    #[test]
    fn the_fraction_is_counted_from_the_shape() {
        assert_eq!(fraction_digits("2018-02-01T17:33:09.788Z"), 3);
        assert_eq!(fraction_digits("2017-08-24T06:59:59Z"), 0);
        assert_eq!(fraction_digits("2026-12-03T09:14:02.4056978Z"), 7);
        assert_eq!(fraction_digits("2024-01-01 12:00:00.5+01"), 1);
        assert_eq!(fraction_digits("2024-01-01 12:00:00.1234567 +01:00"), 7);
        assert_eq!(fraction_digits("2024-01-01 12:00:00.123456789123+00"), MAX_FRACTION);
        assert_eq!(fraction_digits("1.25"), 0, "no seconds before the point");
        assert_eq!(fraction_digits("not a time"), 0);
        assert_eq!(fraction_digits(""), 0);
    }

    /// In UTC the text stays as sent, the fraction padded to the column's width: a point and
    /// zeros where it has none, nothing where it is as wide already, never cut.
    #[test]
    fn the_fraction_is_padded_to_the_columns_width() {
        assert_eq!(shown("2017-08-24T06:59:59Z", 3, None).as_deref(), Some("2017-08-24T06:59:59.000Z"));
        assert_eq!(shown("2026-01-02T03:04:05.12Z", 7, None).as_deref(), Some("2026-01-02T03:04:05.1200000Z"));
        assert_eq!(shown("2018-02-01T17:33:09.788Z", 3, None), None, "as wide already");
        assert_eq!(shown("2018-02-01T17:33:09.788Z", 1, None), None, "never cut");
        assert_eq!(shown("2017-08-24T06:59:59Z", 0, None), None);
        // SQL's forms: an offset after the time, with or without a space.
        assert_eq!(shown("2024-01-01 12:00:00+01", 2, None).as_deref(), Some("2024-01-01 12:00:00.00+01"));
        assert_eq!(shown("2024-01-01 12:00:00.5 +01:00", 3, None).as_deref(), Some("2024-01-01 12:00:00.500 +01:00"));
        assert_eq!(shown("0044-03-15 12:00:00+00 BC", 1, None).as_deref(), Some("0044-03-15 12:00:00.0+00 BC"));
        // No seconds to put the fraction after, a date alone, no time: as sent.
        assert_eq!(shown("2024-01-01 12:00+01", 3, None), None);
        assert_eq!(shown("2024-01-01", 3, None), None);
        assert_eq!(shown("infinity", 3, None), None);
        assert_eq!(shown("soon", 3, None), None);
    }

    /// In a zone every time is moved to the zone's clock and says its offset; the fraction is
    /// kept and padded as in UTC; the date follows across midnight and the year's end.
    #[test]
    fn local_time_moves_the_clock_and_says_the_offset() {
        let cet: Zone<'_> = &|_| Some(3600);
        assert_eq!(shown("2018-02-01T17:33:09.788Z", 3, Some(cet)).as_deref(), Some("2018-02-01T18:33:09.788+01:00"));
        assert_eq!(shown("2017-08-24T06:59:59Z", 3, Some(cet)).as_deref(), Some("2017-08-24T07:59:59.000+01:00"));
        assert_eq!(shown("2017-08-24T06:59:59Z", 0, Some(cet)).as_deref(), Some("2017-08-24T07:59:59+01:00"));
        assert_eq!(shown("2026-12-31T23:30:00.5Z", 1, Some(cet)).as_deref(), Some("2027-01-01T00:30:00.5+01:00"));
        // An offset written with the value moves it to its instant first.
        assert_eq!(shown("2024-03-10 08:00:00-05", 0, Some(cet)).as_deref(), Some("2024-03-10 14:00:00+01:00"));
        assert_eq!(shown("2024-01-01 12:00:00.1234567 +01:00", 7, Some(cet)).as_deref(), Some("2024-01-01 12:00:00.1234567+01:00"));
        // West of Greenwich, half hours, and UTC itself, which is written as an offset too.
        let west: Zone<'_> = &|_| Some(-3600);
        assert_eq!(shown("2026-01-01T00:30:00Z", 0, Some(west)).as_deref(), Some("2025-12-31T23:30:00-01:00"));
        let india: Zone<'_> = &|_| Some(5 * 3600 + 1800);
        assert_eq!(shown("2026-01-01 00:00:00+00", 0, Some(india)).as_deref(), Some("2026-01-01 05:30:00+05:30"));
        let utc: Zone<'_> = &|_| Some(0);
        assert_eq!(shown("2026-01-01T00:00:00Z", 0, Some(utc)).as_deref(), Some("2026-01-01T00:00:00+00:00"));
        let lmt: Zone<'_> = &|_| Some(1172);
        assert_eq!(shown("1930-01-01T00:00:00Z", 0, Some(lmt)).as_deref(), Some("1930-01-01T00:19:32+00:19:32"));
        // Without seconds the local time has them; 24:00 is the next day's midnight.
        assert_eq!(shown("2024-01-01 12:00+01", 0, Some(cet)).as_deref(), Some("2024-01-01 12:00:00+01:00"));
        assert_eq!(shown("2024-01-01 24:00:00+00", 0, Some(cet)).as_deref(), Some("2024-01-02 01:00:00+01:00"));
        // What cannot be shown so is shown as sent.
        let unknown: Zone<'_> = &|_| None;
        assert_eq!(shown("2026-01-01T00:00:00Z", 0, Some(unknown)), None, "the zone cannot say");
        assert_eq!(shown("0001-01-01T00:30:00Z", 0, Some(west)), None, "before the year 1");
        assert_eq!(shown("0044-03-15 12:00:00+00 BC", 0, Some(cet)), None);
        assert_eq!(shown("2024-01-01", 0, Some(cet)), None, "a date alone has no instant");
    }

    /// Each time is moved by the offset of its own moment: across a change of the clocks the
    /// times before keep winter time and those after get summer time.
    #[test]
    fn each_time_gets_the_offset_of_its_moment() {
        // Central Europe on 29 March 2026: 01:00 UTC is when summer time starts.
        let change = 1_774_746_000;
        let zone: Zone<'_> = &|at| Some(if at < change { 3600 } else { 7200 });
        assert_eq!(shown("2026-03-29T00:59:59.25Z", 2, Some(zone)).as_deref(), Some("2026-03-29T01:59:59.25+01:00"));
        assert_eq!(shown("2026-03-29T01:00:00Z", 2, Some(zone)).as_deref(), Some("2026-03-29T03:00:00.00+02:00"));
        // The zone is asked at the value's instant, not at its wall clock as written.
        assert_eq!(shown("2026-03-29T02:30:00+01:00", 0, Some(zone)).as_deref(), Some("2026-03-29T03:30:00+02:00"));
    }

    /// The same through the system's zone (`kvero_platform::time::offset_at`): the test runs
    /// itself again in a zone with daylight saving time, written as a rule so that no zone files
    /// are needed, since the zone is read once per process.
    #[cfg(unix)]
    #[test]
    fn the_systems_zone_changes_its_clocks_too() {
        if std::env::var_os("KVERO_TIME_CHILD").is_some() {
            let system: Zone<'_> = &kvero_platform::time::offset_at;
            assert_eq!(shown("2026-01-15T12:00:00Z", 0, Some(system)).as_deref(), Some("2026-01-15T13:00:00+01:00"));
            assert_eq!(shown("2026-03-29T00:59:59Z", 0, Some(system)).as_deref(), Some("2026-03-29T01:59:59+01:00"));
            assert_eq!(shown("2026-03-29T01:00:00.5Z", 1, Some(system)).as_deref(), Some("2026-03-29T03:00:00.5+02:00"));
            assert_eq!(shown("2026-10-25T00:59:59Z", 0, Some(system)).as_deref(), Some("2026-10-25T02:59:59+02:00"));
            assert_eq!(shown("2026-10-25T01:00:00Z", 0, Some(system)).as_deref(), Some("2026-10-25T02:00:00+01:00"));
            return;
        }
        let me = std::env::current_exe().unwrap();
        let out = std::process::Command::new(me)
            .args(["--exact", "value::time::tests::the_systems_zone_changes_its_clocks_too", "--test-threads=1"])
            .env("KVERO_TIME_CHILD", "1")
            .env("TZ", "CET-1CEST,M3.5.0,M10.5.0/3")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "the child ran no test");
    }
}

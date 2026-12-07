//! How Local compares values the way their servers do (PLAN section 9): the collations its
//! columns declare, and that the grid sorts temporal columns by.
//!
//! A pinned value stays the text the server sent. Each collation compares such texts as the
//! values they spell: decimals as numbers, dates and times as points in time, intervals as
//! lengths, text by the rules of the server's collation (what it ignores: case, accents,
//! trailing spaces). A text that is not such a value sorts after every one that is, byte-wise.
//! Every connection to Local registers [`Collate::all`].

use std::cmp::Ordering;

use kvero_platform::time::{days_from_civil, days_in_month};

use crate::driver::{Alphabet, ColumnKind, Forms, TextRules};
use crate::value::{self, Cell};

/// One of Local's collations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Collate {
    /// Exact decimals as text ([`crate::local::LOCAL_EXACT_TYPE`]), by their exact value, as the
    /// grid sorts a decimal column ([`value::compare`]): a text that is no number comes after
    /// every number, case-insensitively.
    Decimal,
    /// The date of a date or timestamp: `2024-02-29` equals `2024-02-29 13:00`, as a timestamp
    /// written for a date column means its day.
    Date,
    /// Wall-clock time: an offset written with it is ignored, as PostgreSQL does for a
    /// `timestamp` without a time zone.
    Timestamp,
    /// A point in time: values with different offsets compare by the instant they mean, and one
    /// without an offset is taken as UTC (SQL Server's rule for `datetimeoffset`).
    Instant,
    /// A time of day, or MySQL's `TIME` (a signed duration beyond 24 hours), with an optional
    /// offset: compared at UTC, and equal times at different offsets apart, eastern first, as
    /// PostgreSQL's `timetz`.
    Time,
    /// A PostgreSQL interval, by its length with a month as 30 days and a day as 24 hours, as
    /// PostgreSQL compares them (`1 mon` equals `30 days`), in every `IntervalStyle` it writes,
    /// with `-infinity` before every length and `infinity` after; and a KQL `timespan`, which
    /// comes in .NET's `c` form (`1.02:03:04.0040005`), among them by its length.
    Interval,
    /// Text by the rules of the server's collation.
    Text(TextRules),
}

impl Collate {
    /// Every collation a Local connection registers.
    pub fn all() -> Vec<Collate> {
        let mut all = vec![Collate::Decimal, Collate::Date, Collate::Timestamp, Collate::Instant, Collate::Time, Collate::Interval];
        let mut text = |rules: TextRules| {
            // Each rule once, as it applies: an alphabet only where case or accents are ignored.
            if plain(rules) == rules {
                all.push(Collate::Text(rules));
            }
        };
        for alphabet in [Alphabet::CodePoint, Alphabet::Unicode, Alphabet::Unicode400, Alphabet::Unicode520, Alphabet::Windows, Alphabet::General] {
            for bits in 1..8u8 {
                text(TextRules { case: bits & 1 != 0, accents: bits & 2 != 0, trailing_spaces: bits & 4 != 0, alphabet, ..TextRules::EXACT });
            }
            if alphabet == Alphabet::CodePoint {
                for trailing_spaces in [false, true] {
                    text(TextRules { case: true, trailing_spaces, ascii: true, ..TextRules::EXACT });
                }
            }
            for forms in [Forms::Lower, Forms::Compatible] {
                for bits in 0..4u8 {
                    text(TextRules { case: true, accents: bits & 1 != 0, trailing_spaces: bits & 2 != 0, forms, alphabet, ..TextRules::EXACT });
                }
            }
        }
        all
    }

    /// The collation for a column of `kind` with `rules`, if it needs one of these.
    pub fn of(kind: ColumnKind, rules: TextRules) -> Option<Collate> {
        match kind {
            ColumnKind::Date => Some(Collate::Date),
            ColumnKind::Timestamp => Some(Collate::Timestamp),
            ColumnKind::TimestampTz => Some(Collate::Instant),
            ColumnKind::Time => Some(Collate::Time),
            ColumnKind::Interval => Some(Collate::Interval),
            ColumnKind::Text if plain(rules) != TextRules::EXACT => Some(Collate::Text(plain(rules))),
            _ => None,
        }
    }

    /// The name SQL uses for it: `decimal` (also the `sqlite3` shell's), `date`, `timestamp`,
    /// `timestamptz`, `time`, `interval`, and for text what it ignores, as SQL Server and MySQL
    /// name it: `ci` (case), `ai` (accents), `pad` (trailing spaces), so `ci_ai_pad`; `ascii`
    /// after `ci` for SQLite's case rule (`ci_ascii` compares as `NOCASE`), `lower` for
    /// `citext`'s (`ς` is no `σ`), `forms` for the collations that take every form of a letter
    /// for the letter ([`Forms::Compatible`]: `ci_forms_ai`), and last the order of the letters
    /// where it is not their code points' ([`Alphabet`]): `uca` for Unicode's collation algorithm
    /// (`ci_forms_ai_uca`), `uca400` and `uca520` for its versions 4.0.0 and 5.2.0
    /// (`ci_forms_ai_pad_uca400` for `utf8mb4_unicode_ci`), `win` for SQL Server's
    /// (`ci_ai_pad_win`), `gen` for MySQL's `_general_ci` (`ci_ai_pad_gen`).
    pub fn name(self) -> String {
        match self {
            Collate::Decimal => "decimal".into(),
            Collate::Date => "date".into(),
            Collate::Timestamp => "timestamp".into(),
            Collate::Instant => "timestamptz".into(),
            Collate::Time => "time".into(),
            Collate::Interval => "interval".into(),
            Collate::Text(r) => {
                let r = plain(r);
                let parts: Vec<&str> = [
                    (r.case, "ci"),
                    (r.ascii, "ascii"),
                    (r.forms == Forms::Lower, "lower"),
                    (r.forms == Forms::Compatible, "forms"),
                    (r.accents, "ai"),
                    (r.trailing_spaces, "pad"),
                    (r.alphabet == Alphabet::Unicode, "uca"),
                    (r.alphabet == Alphabet::Unicode400, "uca400"),
                    (r.alphabet == Alphabet::Unicode520, "uca520"),
                    (r.alphabet == Alphabet::Windows, "win"),
                    (r.alphabet == Alphabet::General, "gen"),
                ]
                .into_iter()
                .filter(|(on, _)| *on)
                .map(|(_, n)| n)
                .collect();
                parts.join("_")
            }
        }
    }

    /// Compares two texts. The order is total, as SQLite needs: texts that are not values of
    /// the kind come after those that are, byte-wise.
    pub fn compare(self, a: &str, b: &str) -> Ordering {
        match self {
            Collate::Decimal => value::compare(ColumnKind::Decimal, Cell::Text(a), Cell::Text(b)),
            Collate::Date => by_key(a, b, |s| parse_point(s).map(|p| p.date_key())),
            Collate::Timestamp => by_key(a, b, |s| parse_point(s).map(|p| p.wall_key())),
            Collate::Instant => by_key(a, b, |s| parse_point(s).map(|p| p.instant_key())),
            Collate::Time => by_key(a, b, parse_time),
            Collate::Interval => by_key(a, b, parse_interval),
            Collate::Text(rules) => compare_text(rules, a, b),
        }
    }
}

/// Values by the key `key` gives them, texts without one after, byte-wise.
fn by_key<K: Ord>(a: &str, b: &str, key: impl Fn(&str) -> Option<K>) -> Ordering {
    match (key(a), key(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

// ---------------------------------------------------------------------------------------------
// Dates and times

const NANOS_PER_DAY: i128 = 86_400_000_000_000;

/// A date or timestamp as written: `2024-02-29`, `2024-02-29 13:45:01.1234567`, with `T` for
/// the space, an offset (`Z`, `+02`, `+02:00`, ` -0130`) and PostgreSQL's ` BC`; or `infinity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Point {
    NegInfinity,
    At { days: i128, nanos: i128, offset_secs: Option<i32> },
    Infinity,
}

/// Infinities around every point, or every interval: (rank, value).
type PointKey = (u8, i128);

impl Point {
    fn date_key(self) -> PointKey {
        match self {
            Point::NegInfinity => (0, 0),
            Point::At { days, .. } => (1, days),
            Point::Infinity => (2, 0),
        }
    }

    fn wall_key(self) -> PointKey {
        match self {
            Point::NegInfinity => (0, 0),
            Point::At { days, nanos, .. } => (1, days * NANOS_PER_DAY + nanos),
            Point::Infinity => (2, 0),
        }
    }

    fn instant_key(self) -> PointKey {
        match self {
            Point::At { days, nanos, offset_secs } => {
                let offset = offset_secs.unwrap_or(0) as i128 * 1_000_000_000;
                (1, days * NANOS_PER_DAY + nanos - offset)
            }
            other => other.wall_key(),
        }
    }
}

/// Reads the digits at the start of `s`: their value and the rest. None without a digit, or
/// with more than 18 (no date or time part has that many).
fn digits(s: &str) -> Option<(i64, usize, &str)> {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 || n > 18 {
        return None;
    }
    Some((s[..n].parse().ok()?, n, &s[n..]))
}

/// A fraction of a second (the digits after the point) in nanoseconds; digits beyond nine are
/// cut, as no server keeps them.
fn fraction(s: &str) -> (i64, &str) {
    let Some(rest) = s.strip_prefix('.') else { return (0, s) };
    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
    let mut nanos = 0i64;
    for (i, b) in rest.bytes().take(n).enumerate() {
        if i < 9 {
            nanos = nanos * 10 + i64::from(b - b'0');
        }
    }
    for _ in n..9 {
        nanos *= 10;
    }
    (nanos, &rest[n..])
}

/// `HH:MM[:SS[.fff]]`, hours up to `max_hours`: the nanoseconds and the rest. Each caller sets
/// its own bound: 24 for the time of a timestamp, MySQL's `TIME` range for a time, none for an
/// interval. The length is computed in `i128`, which holds the most hours [`digits`] reads (18
/// digits), so it is exact whatever the bound.
fn clock(s: &str, max_hours: i64) -> Option<(i128, &str)> {
    let (h, _, rest) = digits(s)?;
    let rest = rest.strip_prefix(':')?;
    let (m, 2, mut rest) = digits(rest)? else { return None };
    let mut sec = 0;
    if let Some(r) = rest.strip_prefix(':') {
        let (s, 2, r) = digits(r)? else { return None };
        sec = s;
        rest = r;
    }
    let (frac, rest) = fraction(rest);
    if h > max_hours || m > 59 || sec > 60 {
        return None;
    }
    let secs = (i128::from(h) * 60 + i128::from(m)) * 60 + i128::from(sec);
    Some((secs * 1_000_000_000 + i128::from(frac), rest))
}

/// An offset east of UTC in seconds: `Z`, `+02`, `+02:00`, `+0200`, `-01:30:00`, after optional
/// spaces. None when there is none; Some(None) when what follows is not one.
fn offset(s: &str) -> Option<Option<(i32, &str)>> {
    let t = s.trim_start();
    if let Some(rest) = t.strip_prefix(['Z', 'z']) {
        return Some(Some((0, rest)));
    }
    let sign = match t.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return None,
    };
    let body = &t[1..];
    let n = body.bytes().take_while(|b| b.is_ascii_digit() || *b == b':').count();
    let parts: Vec<&str> = body[..n].split(':').collect();
    let (h, m, sec) = match parts.as_slice() {
        [hm] if hm.len() == 4 => (&hm[..2], &hm[2..], "0"),
        [h] => (*h, "0", "0"),
        [h, m] => (*h, *m, "0"),
        [h, m, s] => (*h, *m, *s),
        _ => return Some(None),
    };
    let (Ok(h), Ok(m), Ok(sec)) = (h.parse::<i32>(), m.parse::<i32>(), sec.parse::<i32>()) else { return Some(None) };
    if h > 15 || m > 59 || sec > 59 {
        return Some(None);
    }
    Some(Some((sign * (h * 3600 + m * 60 + sec), &body[n..])))
}

/// A date or timestamp as written, in its parts: what the upload rewrites into the form its
/// target reads ([`crate::upload`]), and what [`parse_point`] places in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Civil {
    NegInfinity,
    At {
        /// The proleptic Gregorian year; 1 BC is 0, 2 BC is -1.
        year: i64,
        month: u8,
        day: u8,
        /// The time of day in nanoseconds, 0 for a date alone; up to 24:00:00 and a leap second,
        /// as PostgreSQL writes them.
        nanos: i128,
        /// A time of day was written.
        time: bool,
        /// The offset east of UTC in seconds, as written.
        offset_secs: Option<i32>,
    },
    Infinity,
}

/// Reads a date or timestamp as [`Point`] describes its forms, into its parts.
pub(crate) fn parse_civil(s: &str) -> Option<Civil> {
    let t = s.trim();
    match t.to_ascii_lowercase().as_str() {
        "infinity" | "+infinity" => return Some(Civil::Infinity),
        "-infinity" => return Some(Civil::NegInfinity),
        _ => {}
    }
    let (y, ylen, rest) = digits(t)?;
    let rest = rest.strip_prefix('-')?;
    let (mo, 2, rest) = digits(rest)? else { return None };
    let rest = rest.strip_prefix('-')?;
    let (d, 2, mut rest) = digits(rest)? else { return None };
    if ylen < 4 || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut nanos = 0;
    let mut time = false;
    let mut offset_secs = None;
    if let Some(r) = rest.strip_prefix([' ', 'T', 't']).filter(|r| r.starts_with(|c: char| c.is_ascii_digit())) {
        let (n, r) = clock(r, 24)?;
        nanos = n;
        time = true;
        rest = r;
        match offset(rest) {
            Some(Some((o, r))) => {
                offset_secs = Some(o);
                rest = r;
            }
            Some(None) => return None,
            None => {}
        }
    }
    let mut year = y;
    if let Some(r) = rest.trim_start().strip_suffix("BC").or_else(|| rest.trim_start().strip_suffix("bc")) {
        // 1 BC is year 0.
        year = 1 - y;
        rest = r;
    }
    if !rest.trim().is_empty() {
        return None;
    }
    Some(Civil::At { year, month: mo as u8, day: d as u8, nanos, time, offset_secs })
}

fn parse_point(s: &str) -> Option<Point> {
    Some(match parse_civil(s)? {
        Civil::NegInfinity => Point::NegInfinity,
        Civil::Infinity => Point::Infinity,
        // A day the month does not have is no date: 2024-02-31 is not 2024-03-02.
        Civil::At { year, month, day, .. } if day > days_in_month(year, month) => return None,
        Civil::At { year, month, day, nanos, offset_secs, .. } => Point::At { days: days_from_civil(year, month, day), nanos, offset_secs },
    })
}

/// A time of day or a MySQL `TIME` as written, in its parts: whether it is negative, its length
/// in nanoseconds, and its offset east of UTC in seconds if one is written. Hours are not bound
/// here: each target says how many it takes.
pub(crate) fn parse_clock(s: &str) -> Option<(bool, i128, Option<i32>)> {
    let t = s.trim();
    let (negative, body) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (nanos, rest) = clock(body, 999_999)?;
    let (offset_secs, rest) = match offset(rest) {
        Some(Some((o, r))) => (Some(o), r),
        Some(None) => return None,
        None => (None, rest),
    };
    rest.trim().is_empty().then_some((negative, nanos, offset_secs))
}

/// The point in time a date or timestamp text spells, in nanoseconds since
/// 1970-01-01T00:00:00Z: by its instant when `instant` (an offset written with it moves it, none
/// is UTC), else by its wall-clock time (an offset is ignored), as [`Collate::Instant`] and
/// [`Collate::Timestamp`] order them. None for the infinities and for a text that is no date. The
/// charts place times on their axis with it ([`crate::result::chart`]).
pub(crate) fn point_nanos(s: &str, instant: bool) -> Option<i128> {
    match parse_point(s)? {
        p @ Point::At { .. } => Some(if instant { p.instant_key().1 } else { p.wall_key().1 }),
        Point::NegInfinity | Point::Infinity => None,
    }
}

/// A time of day or a signed duration in hours (`-838:59:59` in MySQL), with an optional offset:
/// its instant at UTC, then its offset, eastern first.
fn parse_time(s: &str) -> Option<(i128, i32)> {
    let (negative, nanos, offset_secs) = parse_clock(s)?;
    let sign = if negative { -1i128 } else { 1 };
    let offset_secs = offset_secs.unwrap_or(0);
    Some((sign * nanos - offset_secs as i128 * 1_000_000_000, -offset_secs))
}

const NANOS_PER_SEC: i128 = 1_000_000_000;
const NANOS_PER_MONTH: i128 = 30 * NANOS_PER_DAY;
const NANOS_PER_YEAR: i128 = 12 * NANOS_PER_MONTH;

/// A PostgreSQL interval in any `IntervalStyle` the server writes, by its length: the
/// infinities around every length, which is in nanoseconds with a month as 30 days and a day as
/// 24 hours, as PostgreSQL compares intervals. The text tells the style apart:
///
/// - `infinity` and `-infinity` (PostgreSQL 17) are written so in every style;
/// - `postgres_verbose` starts with `@`: `@ 1 year 2 mons -3 days 4 hours 5 mins 6 secs ago`,
///   `@ 0`;
/// - `iso_8601` starts with `P`: `P1Y2M-3DT4H5M6S`, `PT-1.5S`, `PT0S`;
/// - `postgres` (the default) has words: `1 year 2 mons -3 days +04:05:06.5`;
/// - `sql_standard` has none: `1-2`, `-3 4:05:06`, `+1-2 -3 +4:05:06`, `0`. A time alone
///   (`-04:05:06`) is written alike in `postgres` and means the same.
///
/// A KQL `timespan` (.NET's `c` form, `-1.02:03:04.5`) is read as a time alone, with its days
/// ([`interval_clock`]).
///
/// Every interval PostgreSQL holds fits an `i128` many times over; a text that would not is no
/// interval, so the sums are checked rather than left to wrap.
fn parse_interval(s: &str) -> Option<PointKey> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("infinity") || t.eq_ignore_ascii_case("+infinity") {
        return Some((2, 0));
    }
    if t.eq_ignore_ascii_case("-infinity") {
        return Some((0, 0));
    }
    let length = if t.starts_with('@') {
        interval_words(t)
    } else if let Some(rest) = t.strip_prefix('P') {
        interval_iso(rest)
    } else if t.bytes().any(|b| b.is_ascii_alphabetic()) {
        interval_words(t)
    } else {
        interval_sql_standard(t)
    };
    length.map(|n| (1, n))
}

/// A count as PostgreSQL writes one, an optional sign, digits and a fraction of them, in units
/// of `unit` nanoseconds: exact to the nanosecond, never through a float. None for anything else
/// (`1e3`, `NaN`, `inf`) and for a count beyond an `i128`.
fn interval_count(s: &str, unit: i128) -> Option<i128> {
    let (negative, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (whole, rest) = match body.find('.') {
        Some(at) => (&body[..at], &body[at..]),
        None => (body, ""),
    };
    // At most 30 digits: more would overflow below anyway.
    if whole.is_empty() || whole.len() > 30 || !whole.bytes().all(|b| b.is_ascii_digit()) || rest.len() == 1 {
        return None;
    }
    let (fraction, after) = fraction(rest);
    if !after.is_empty() {
        return None;
    }
    let n = whole.parse::<i128>().ok()?.checked_mul(unit)?.checked_add(i128::from(fraction) * unit / NANOS_PER_SEC)?;
    Some(if negative { -n } else { n })
}

/// `H:MM:SS[.ffffff]` with an optional sign, any number of hours: PostgreSQL keeps an
/// interval's time apart from its days and writes it as hours, up to 2562047788 of them. Also
/// .NET's `c` form of a timespan, which KQL sends: `[-][d.]hh:mm:ss[.fffffff]`, whole days and a
/// point before a clock of fewer than 24 hours (`1.02:03:04`, `-1.00:00:00.5`). The day part is
/// read here and not in [`clock`], which also reads the time of a timestamp and of a time, where
/// a day has no place.
pub(crate) fn interval_clock(w: &str) -> Option<i128> {
    let (sign, body) = match w.strip_prefix('-') {
        Some(rest) => (-1i128, rest),
        None => (1, w.strip_prefix('+').unwrap_or(w)),
    };
    let (days, body, max_hours) = match body.find(['.', ':']) {
        Some(at) if body.as_bytes()[at] == b'.' => {
            let (days, n, rest) = digits(body)?;
            if n != at {
                return None;
            }
            (i128::from(days), &rest[1..], 23)
        }
        _ => (0, body, i64::MAX),
    };
    let (nanos, rest) = clock(body, max_hours)?;
    rest.is_empty().then_some(sign * (days * NANOS_PER_DAY + nanos))
}

/// The `postgres` and `postgres_verbose` styles: counts with their units, and a clock
/// (`1 year 2 mons -3 days +04:05:06.5`, `@ 1 day -1 sec ago`). `ago` turns the whole sign.
fn interval_words(t: &str) -> Option<i128> {
    let t = t.strip_prefix('@').unwrap_or(t).trim();
    let (t, ago) = match t.strip_suffix("ago") {
        Some(rest) => (rest.trim_end(), true),
        None => (t, false),
    };
    // `postgres_verbose` writes a zero length as `@ 0`.
    if t == "0" {
        return Some(0);
    }
    let mut words = t.split_whitespace();
    let mut total: i128 = 0;
    let mut any = false;
    while let Some(w) = words.next() {
        any = true;
        let nanos = if w.contains(':') {
            interval_clock(w)?
        } else {
            let unit = words.next()?.to_ascii_lowercase();
            let nanos_per = match unit.trim_end_matches('s') {
                "year" | "yr" => NANOS_PER_YEAR,
                "mon" | "month" => NANOS_PER_MONTH,
                "week" => 7 * NANOS_PER_DAY,
                "day" => NANOS_PER_DAY,
                "hour" | "hr" => 3_600 * NANOS_PER_SEC,
                "min" | "minute" => 60 * NANOS_PER_SEC,
                "sec" | "second" => NANOS_PER_SEC,
                "millisecond" | "msec" => 1_000_000,
                "microsecond" | "usec" => 1_000,
                _ => return None,
            };
            interval_count(w, nanos_per)?
        };
        total = total.checked_add(nanos)?;
    }
    if !any {
        return None;
    }
    if ago { total.checked_neg() } else { Some(total) }
}

/// The `sql_standard` style: `Y-M` for years and months, `D` for days, then `H:MM:SS.ffffff`
/// (`1-2`, `3 4:05:06`, `4:05:06`, `0`). A sign before the first part alone is the whole
/// value's (`-1-2` is minus one year and two months, `-3 4:05:06` minus three days and four
/// hours); with mixed signs PostgreSQL writes all three parts, each with its own
/// (`+1-2 -3 +4:05:06`). The parts come in that order, a day only before a time.
fn interval_sql_standard(t: &str) -> Option<i128> {
    let parts: Vec<&str> = t.split_whitespace().collect();
    let (first, rest) = parts.split_first()?;
    if parts == ["0"] {
        return Some(0);
    }
    let whole_negative = first.starts_with('-') && !rest.iter().any(|p| p.starts_with(['+', '-']));
    let mut total: i128 = 0;
    // What the next part may be: 0 a year-month, 1 a day, 2 a time; 3 nothing more.
    let mut next = 0;
    for (i, &part) in parts.iter().enumerate() {
        let p = if whole_negative && i == 0 { &part[1..] } else { part };
        // The dash between the years and the months, after the sign.
        let dash = p.bytes().skip(1).position(|b| b == b'-').map(|at| at + 1);
        let (nanos, kind) = if p.contains(':') {
            (interval_clock(p)?, 2)
        } else if let Some(dash) = dash {
            // `1-2`, `-1-2`, `+0-10`: the sign before the years is the months' too.
            let (years, months) = (&p[..dash], &p[dash + 1..]);
            if years.contains('.') || months.len() > 2 || !months.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let years = interval_count(years, NANOS_PER_YEAR)?;
            let months = interval_count(months, NANOS_PER_MONTH)?;
            (if p.starts_with('-') { years.checked_sub(months)? } else { years.checked_add(months)? }, 0)
        } else if parts.get(i + 1).is_some_and(|n| n.contains(':')) {
            (interval_count(p, NANOS_PER_DAY)?, 1)
        } else {
            return None;
        };
        if kind < next {
            return None;
        }
        next = kind + 1;
        total = total.checked_add(nanos)?;
    }
    if whole_negative { total.checked_neg() } else { Some(total) }
}

/// The `iso_8601` style after its `P`: counts with their designators, years, months, weeks and
/// days, then after `T` hours, minutes and seconds, each with its own sign (`1Y-2M3DT-4H5.5S`).
/// The designators come in that order; `P` or a `T` with nothing after it is no value.
fn interval_iso(t: &str) -> Option<i128> {
    const DATE: &[(u8, i128)] = &[(b'Y', NANOS_PER_YEAR), (b'M', NANOS_PER_MONTH), (b'W', 7 * NANOS_PER_DAY), (b'D', NANOS_PER_DAY)];
    const TIME: &[(u8, i128)] = &[(b'H', 3_600 * NANOS_PER_SEC), (b'M', 60 * NANOS_PER_SEC), (b'S', NANOS_PER_SEC)];
    let (date, time) = match t.split_once('T') {
        Some((_, "")) => return None,
        Some((date, time)) => (date, time),
        None if t.is_empty() => return None,
        None => (t, ""),
    };
    let mut total: i128 = 0;
    for (mut part, units) in [(date, DATE), (time, TIME)] {
        let mut next = 0;
        while !part.is_empty() {
            let at = part.find(|c: char| c.is_ascii_alphabetic())?;
            let i = next + units[next..].iter().position(|(d, _)| *d == part.as_bytes()[at])?;
            total = total.checked_add(interval_count(&part[..at], units[i].1)?)?;
            next = i + 1;
            part = &part[at + 1..];
        }
    }
    Some(total)
}

// ---------------------------------------------------------------------------------------------
// Text

/// `rules` as they apply: SQLite's ASCII-only case rule only with `case`, and without `accents`;
/// a letter's forms only where case is ignored, and not by SQLite's rule; an order of the letters
/// only where case or accents are ignored, and not by SQLite's rule or `citext`'s, which compare
/// code points.
fn plain(rules: TextRules) -> TextRules {
    let ascii = rules.ascii && rules.case;
    let forms = if rules.case && !ascii { rules.forms } else { Forms::Final };
    let accents = rules.accents && !ascii;
    let alphabet = if (rules.case || accents) && !ascii && forms != Forms::Lower { rules.alphabet } else { Alphabet::CodePoint };
    TextRules { ascii, accents, forms, alphabet, ..rules }
}

/// Latin letters of U+0100 to U+017F without their marks, `-` for those that have no base
/// letter (ligatures, `ĸ`, `ŉ`, `Ŋ`) and for `Ŧ` and `ŧ`, which MySQL and SQL Server both keep
/// apart from `t` and sort after it (the letters' order puts them there, [`alphabet`]). The
/// servers part on `ı` (SQL Server reads `i`) and `ſ` (MySQL reads `s`); Local reads both as
/// their letters.
const LATIN_EXTENDED_A: &str =
    "AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIi--JjKk-LlLlLlLlLlNnNnNn---OoOoOo--RrRrRrSsSsSsSsTtTt--UuUuUuUuUuUuWwYyYZzZzZzs";

/// A Latin letter of U+00C0 to U+017F without its accent: `ä` is `a`, and so are the letters
/// with a stroke that Unicode does not decompose (`ø` is `o`, `ł` is `l`, `đ` is `d`), as
/// accent-insensitive collations read them (checked on MySQL 8.4 and SQL Server 2022). Other
/// characters stay.
fn base_letter(c: char) -> char {
    match c {
        'À'..='Å' => 'A',
        'Ç' => 'C',
        'È'..='Ë' => 'E',
        'Ì'..='Ï' => 'I',
        'Ð' => 'D',
        'Ñ' => 'N',
        'Ò'..='Ö' | 'Ø' => 'O',
        'Ù'..='Ü' => 'U',
        'Ý' => 'Y',
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ð' => 'd',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        '\u{100}'..='\u{17f}' => match LATIN_EXTENDED_A.as_bytes()[c as usize - 0x100] {
            b'-' => c,
            b => char::from(b),
        },
        _ => c,
    }
}

/// Whether `c` is a combining mark that puts an accent on the letter before it: the blocks of
/// combining diacritical marks (U+0300 to U+036F, their extension and supplement, the marks for
/// symbols and the half marks). They carry Greek's tonos and dialytika, the Cyrillic breve and
/// diaeresis, and Vietnamese's stacked marks once a letter is decomposed. The marks of other
/// scripts (Indic vowel signs, Hebrew and Arabic points) are left alone: collations do not take
/// all of them for accents. MySQL's Unicode collations take Hebrew's and Arabic's for accents
/// ([`is_point`], with [`Forms::Compatible`]).
fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

/// Hands `c` to `push` without its accents: the Latin letters through [`base_letter`], any
/// other through its canonical decomposition (Unicode's NFD) less the marks of [`is_accent`], so
/// `ệ` is `e`, `ά` is `α` and `ё` is `е`, and `ǿ` is `o` as `ø` is. An accent on its own is
/// dropped. Hangul syllables, which decompose into their letters and have no accents, stay whole,
/// and so do Arabic's letters with hamza or madda ([`is_arabic_with_hamza`]).
///
/// `й` stays a letter of its own, as MySQL's `utf8mb4_0900_ai_ci` and every accent-insensitive
/// collation of SQL Server read it (checked on MySQL 8.4 and SQL Server 2022 for each letter of
/// U+00C0 to U+052F and U+1E00 to U+1FFF that decomposes). Where those servers part, Local goes
/// with MySQL and SQL Server's `_100_` collations, which agree on all the rest but `ї`, `ӛ` and
/// `ӹ` (SQL Server keeps them apart). SQL Server's older collations (`Latin1_General_CI_AI`,
/// `SQL_Latin1_General_CP1_CI_AI`) leave the accents on the Greek letters of U+1F00 to U+1FFF,
/// on Cyrillic letters other than `ё`, and on a few Latin ones of U+01F8 to U+0233; its
/// Vietnamese collations keep `â`, `ê`, `ô`, `ă`, `ơ` and `ư` apart, as the language does.
fn strip_accents(c: char, push: &mut impl FnMut(char)) {
    match c {
        '\u{c0}'..='\u{17f}' => push(base_letter(c)),
        c if is_accent(c) => {}
        // Letters of their own: `й`, Hangul syllables, Arabic's letters with hamza or madda
        // ([`is_arabic_with_hamza`]).
        'й' | 'Й' | '\u{ac00}'..='\u{d7a3}' | '\u{622}'..='\u{626}' | '\u{6c0}' | '\u{6c2}' | '\u{6d3}' => push(c),
        // The only letters that decompose into one [`base_letter`] reads as another: `ø` with an
        // accent, and the long `ſ` with one.
        'Ǿ' => push('O'),
        'ǿ' => push('o'),
        'ẛ' => push('s'),
        c => unicode_normalization::char::decompose_canonical(c, |d| {
            if !is_accent(d) {
                push(d);
            }
        }),
    }
}

/// Whether `c` is one of Arabic's letters with hamza or madda (`آ`, `أ`, `ؤ`, `إ`, `ئ`, `ۀ`, `ۂ`,
/// `ۓ`). They decompose into a letter and the mark, but every server sorts them as letters of
/// their own, each in its place in the alphabet ([`alphabet`]); as a letter and a mark they would
/// sort right after the letter.
fn is_arabic_with_hamza(c: char) -> bool {
    matches!(c, '\u{622}'..='\u{626}' | '\u{6c0}' | '\u{6c2}' | '\u{6d3}')
}

/// What a level of a text comparison does with accents.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Accents {
    /// Drops them ([`strip_accents`]), and reads `ß` as `ss`.
    Strip,
    /// Puts each after its letter as a mark of its own (Unicode's canonical decomposition), for
    /// the accent level to weigh the accents of each letter ([`levels::accents`]).
    Apart,
}

/// `s` as one level of a comparison sees it: with its accents as `accents` says, lower-cased
/// when `lower`, and then with the other forms of a letter that `forms` takes for it as that
/// letter.
fn folded(s: &str, accents: Accents, lower: bool, forms: Forms) -> String {
    let mut out = String::with_capacity(s.len());
    let mut put = |c: char| {
        if !lower {
            return out.push(c);
        }
        for l in c.to_lowercase() {
            match (l, forms) {
                ('ς', Forms::Final | Forms::Compatible) => out.push('σ'),
                (l, Forms::Compatible) if accents == Accents::Strip && is_point(l) => {}
                (l, Forms::Compatible) => out.push(hebrew_letter(l)),
                (l, _) => out.push(l),
            }
        }
    };
    let mut parts = Vec::new();
    for c in s.chars() {
        if lower && forms == Forms::Compatible && compatible(c, accents, &mut parts) {
            parts.iter().for_each(|&d| fold_char(d, accents, &mut put));
        } else {
            fold_char(c, accents, &mut put);
        }
    }
    out
}

/// Whether [`Forms::Compatible`] reads `c` as the letters of its compatibility decomposition,
/// which it puts in `parts`, at a level that treats accents as `accents` says: where that
/// decomposition is not its canonical one (a ligature, a fullwidth or final form, not a letter
/// with an accent, which [`strip_accents`] reads with its exceptions, `й` among them); not a form
/// that stands for a phrase or for a mark on its own (`ﷺ`, `ﹰ`); and where accents count, not
/// the long `ſ` and `ẛ` (MySQL's and MariaDB's `_as_ci` keep them apart from `s` and `ṡ`).
fn compatible(c: char, accents: Accents, parts: &mut Vec<char>) -> bool {
    if c.is_ascii() || (accents == Accents::Apart && matches!(c, 'ſ' | 'ẛ')) {
        return false;
    }
    parts.clear();
    unicode_normalization::char::decompose_compatible(c, |d| parts.push(d));
    let mut canonical = parts.iter().copied();
    let mut same = true;
    unicode_normalization::char::decompose_canonical(c, |d| same &= canonical.next() == Some(d));
    if (same && canonical.next().is_none()) || parts.contains(&' ') {
        return false;
    }
    // A presentation form of a letter with hamza or madda is that letter, which stays whole.
    let mut i = 1;
    while i < parts.len() {
        match unicode_normalization::char::compose(parts[i - 1], parts[i]).filter(|&l| is_arabic_with_hamza(l)) {
            Some(letter) => {
                parts[i - 1] = letter;
                parts.remove(i);
            }
            None => i += 1,
        }
    }
    true
}

/// The letter a Hebrew final letter is the form of (`ך` is `כ`), as Unicode's collation algorithm
/// reads them (MySQL's, MariaDB's and SQL Server's older collations alike); any other character
/// stays.
fn hebrew_letter(c: char) -> char {
    match c {
        'ך' => 'כ',
        'ם' => 'מ',
        'ן' => 'נ',
        'ף' => 'פ',
        'ץ' => 'צ',
        c => c,
    }
}

/// Whether `c` is one of Hebrew's points and cantillation marks or Arabic's vowel marks, which
/// Unicode's collation algorithm weighs as accents (MySQL's `_ai_ci` ignores them, `_as_ci` does
/// not), where SQL Server reads them as letters of their own. Arabic's madda and hamza above and
/// below are not among them: with them a letter is another letter (`آ` is no `ا`).
fn is_point(c: char) -> bool {
    matches!(c, '\u{591}'..='\u{5bd}' | '\u{5bf}' | '\u{5c1}' | '\u{5c2}' | '\u{5c4}' | '\u{5c5}' | '\u{5c7}' | '\u{64b}'..='\u{652}' | '\u{656}'..='\u{65f}' | '\u{670}')
}

/// Hands one character to `put` with its accents as `accents` says ([`folded`]).
fn fold_char(c: char, accents: Accents, put: &mut impl FnMut(char)) {
    match (c, accents) {
        (c, _) if c.is_ascii() => put(c),
        ('ß', Accents::Strip) => {
            put('s');
            put('s');
        }
        ('ẞ', Accents::Strip) => {
            put('S');
            put('S');
        }
        (c, Accents::Strip) => strip_accents(c, put),
        (c, Accents::Apart) => unicode_normalization::char::decompose_canonical(c, put),
    }
}

/// Text under `rules`, in levels as collations order it: the letters (without accents and
/// case, in the order of [`TextRules::alphabet`], a letter the alphabet takes for two as its
/// two), then their accents unless those are ignored ([`levels::accents`]), then their case
/// (lower before upper) unless that is ignored ([`levels::case`]). Each level compares a key of
/// each text, so the order is a total one. Texts that differ only in what the rules ignore are
/// equal. SQLite's `NOCASE` ([`TextRules::ascii`]) has no levels: the bytes, with ASCII letters
/// lower-cased.
fn compare_text(rules: TextRules, a: &str, b: &str) -> Ordering {
    let rules = plain(rules);
    let (a, b) = if rules.trailing_spaces { (a.trim_end_matches(' '), b.trim_end_matches(' ')) } else { (a, b) };
    if !rules.case && !rules.accents {
        return a.cmp(b);
    }
    let ascii_letters = || a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
    if rules.ascii {
        return ascii_letters();
    }
    // ASCII has no accents: its letters, then its case. UTF-8 orders bytes as code points.
    let forms = rules.forms;
    let letters = if a.is_ascii() && b.is_ascii() {
        ascii_letters()
    } else {
        alphabet::compare(rules.alphabet, &folded(a, Accents::Strip, true, forms), &folded(b, Accents::Strip, true, forms))
    };
    if letters != Ordering::Equal {
        return letters;
    }
    // ASCII text with the same letters has no accents to tell it apart.
    if !rules.accents && !(a.is_ascii() && b.is_ascii()) {
        let accents = |s: &str| levels::accents(&folded(s, Accents::Apart, true, forms), rules.alphabet, forms);
        let accents = accents(a).cmp(&accents(b));
        if accents != Ordering::Equal {
            return accents;
        }
    }
    if !rules.case {
        let accents = if rules.accents { Accents::Strip } else { Accents::Apart };
        let case = |s: &str| levels::case(&folded(s, accents, false, forms), rules.alphabet, forms);
        return case(a).cmp(&case(b));
    }
    Ordering::Equal
}

// Where the letters go that are not in a script's basic alphabet.
mod alphabet;

// What the accent and case levels of a text comparison compare.
mod levels;

// The collations that carry their type's definition in their name: enums, sets, addresses and
// arrays.
mod order;
pub use self::order::{Labels, Order, map_array_elements};

#[cfg(test)]
mod tests;

//! Each value written for its column's type on the target (PLAN-UPLOAD section 4), not by what
//! the cell happens to hold: a text column always gets a string, a number column a number, a
//! date or time the form its target reads, rewritten through [`crate::collate`]'s parsers. What
//! the type cannot hold is refused here, with its column, before anything is sent: PostgreSQL's
//! infinities and dates BC elsewhere, MySQL's zero dates, a time of day beyond 24 hours, NaN in
//! a decimal, a text longer than its column.
//!
//! A value is first checked into a [`Val`], then written as a SQL literal of the dialect
//! ([`literal`]), in the text form of PostgreSQL's `COPY` ([`copy_text`]), or as the text or
//! bytes SQL Server's bulk load sends ([`Loaded`]).

use std::borrow::Cow;
use std::fmt::Write as _;

use kvero_platform::time::{civil_from_days, days_from_civil, days_in_month};

use super::types::{Family, Unit};
use super::{Dialect, UploadColumn};
use crate::collate::{Civil, parse_civil, parse_clock};
use crate::config::valid_guid;
use crate::driver::{ColumnKind, Engine};
use crate::sql::{self, Backslash, write_string_literal};
use crate::value::{Cell, Decimal, Number, number, write_f64, write_plain};

/// A value checked for its column, before it is written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Val<'a> {
    Null,
    /// A number as every dialect reads it unquoted.
    Num(Cow<'a, str>),
    /// A float's or decimal's NaN or infinity, as PostgreSQL spells it; only it takes them.
    Special(&'static str),
    Bool(bool),
    Text(Cow<'a, str>),
    Bytes(Cow<'a, [u8]>),
}

const NANOS_PER_SEC: i128 = 1_000_000_000;
const NANOS_PER_DAY: i128 = 86_400 * NANOS_PER_SEC;

/// Any cell as text: what a text column gets whatever the cell holds.
fn cell_text(cell: Cell<'_>) -> Cow<'_, str> {
    match cell {
        Cell::Text(t) => Cow::Borrowed(t),
        Cell::Bool(b) => Cow::Borrowed(if b { "true" } else { "false" }),
        other => {
            let mut s = String::new();
            write_plain(other, &mut s);
            Cow::Owned(s)
        }
    }
}

/// A decimal's text in full, without an exponent: `1.5e3` is `1500`, `-.5E-2` is `-0.005`, in
/// its plain spelling ([`Decimal::canonical`]). `None` for an exponent that would write more
/// than a thousand digits, which no column holds.
pub(crate) fn plain_decimal(d: &Decimal<'_>) -> Option<String> {
    let c = d.canonical();
    let Some(at) = c.find(['e', 'E']) else { return Some(c.into_owned()) };
    let exp: i64 = c[at + 1..].parse().ok()?;
    if exp.abs() > 1_000 {
        return None;
    }
    let (negative, mantissa) = match c[..at].strip_prefix('-') {
        Some(m) => (true, m),
        None => (false, &c[..at]),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{int}{frac}");
    let point = int.len() as i64 + exp;
    let mut s = String::with_capacity(digits.len() + 4);
    if negative {
        s.push('-');
    }
    if point <= 0 {
        s.push_str("0.");
        s.extend(std::iter::repeat_n('0', (-point) as usize));
        s.push_str(&digits);
    } else if point as usize >= digits.len() {
        s.push_str(&digits);
        s.extend(std::iter::repeat_n('0', point as usize - digits.len()));
    } else {
        s.push_str(&digits[..point as usize]);
        s.push('.');
        s.push_str(&digits[point as usize..]);
    }
    Some(Decimal::parse_plain(&s).map_or(s.clone(), |d| d.canonical().into_owned()))
}

/// A float as plain decimal text, its shortest exact digits without an exponent.
fn float_plain(f: f64) -> String {
    let s = format!("{f}");
    Decimal::parse_plain(&s).map_or(s.clone(), |d| d.canonical().into_owned())
}

/// NaN or an infinity, for a column of `engine`: PostgreSQL's floats and numerics take them, and
/// SQLite's floats the infinities; no other.
fn special<'a>(engine: Engine, f: f64, decimal: bool) -> Result<Val<'a>, String> {
    let spelled = if f.is_nan() {
        "NaN"
    } else if f > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    };
    match engine {
        Engine::Postgres => Ok(Val::Special(spelled)),
        Engine::Sqlite if !decimal && !f.is_nan() => Ok(Val::Num(Cow::Borrowed(if f > 0.0 { "9e999" } else { "-9e999" }))),
        _ => Err(format!("is {spelled}, which a {} column of {} cannot hold", if decimal { "decimal" } else { "float" }, engine.label())),
    }
}

/// Checks a cell of a Local column of `kind` for a column of `family` on `engine`.
pub(crate) fn check<'a>(engine: Engine, family: &Family, kind: ColumnKind, cell: Cell<'a>) -> Result<Val<'a>, String> {
    if cell.is_null() {
        return Ok(Val::Null);
    }
    match family {
        Family::Text { max, unit } => text(engine, cell_text(cell), *max, *unit),
        Family::Json | Family::Other => text(engine, cell_text(cell), None, Unit::Chars),
        Family::Interval => interval(cell_text(cell)),
        Family::Integer => integer(kind, cell),
        Family::Float => float(engine, kind, cell),
        Family::Decimal(ps) => decimal(engine, kind, cell, *ps),
        Family::Bool => boolean(cell),
        Family::Date => date(engine, cell),
        Family::Timestamp { fraction, utc } => timestamp(engine, cell, *fraction, *utc, false),
        Family::TimestampTz { fraction } => timestamp(engine, cell, *fraction, false, true),
        Family::Time { fraction, duration } => time(engine, cell, *fraction, *duration),
        Family::Uuid => uuid(engine, cell),
        Family::Binary { max } => binary(cell, *max),
    }
}

fn text(engine: Engine, t: Cow<'_, str>, max: Option<u64>, unit: Unit) -> Result<Val<'_>, String> {
    if engine == Engine::Postgres && t.contains('\0') {
        return Err("holds the character NUL, which PostgreSQL's text cannot hold".into());
    }
    if let Some(max) = max {
        let len = match unit {
            Unit::Chars => t.chars().count() as u64,
            Unit::Utf16 => t.encode_utf16().count() as u64,
            Unit::Bytes => t.len() as u64,
        };
        if len > max {
            return Err(format!("is {len} {} long, more than the column's {max}", unit.name(len)));
        }
    }
    Ok(Val::Text(t))
}

/// An interval as PostgreSQL reads it. A .NET timespan, as KQL sends one (`1.02:03:04.5`), is
/// not PostgreSQL's: it goes in as its seconds. Any other text is left to the server.
fn interval(t: Cow<'_, str>) -> Result<Val<'_>, String> {
    if t.contains('.')
        && t.contains(':')
        && let Some(nanos) = crate::collate::interval_clock(t.trim())
    {
        let (secs, frac) = (nanos / NANOS_PER_SEC, (nanos % NANOS_PER_SEC).abs());
        let mut s = secs.to_string();
        if nanos < 0 && secs == 0 {
            s.insert(0, '-');
        }
        if frac > 0 {
            let f = format!("{frac:09}");
            s.push('.');
            s.push_str(f.trim_end_matches('0'));
        }
        s.push_str(" seconds");
        return Ok(Val::Text(Cow::Owned(s)));
    }
    Ok(Val::Text(t))
}

fn integer(kind: ColumnKind, cell: Cell<'_>) -> Result<Val<'_>, String> {
    let whole = |d: &Decimal<'_>| -> Result<Val<'static>, String> {
        let plain = plain_decimal(d).ok_or("is not a whole number")?;
        if plain.contains('.') {
            return Err("is not a whole number".into());
        }
        Ok(Val::Num(Cow::Owned(plain)))
    };
    match cell {
        Cell::Int(i) => Ok(Val::Num(Cow::Owned(i.to_string()))),
        Cell::Bool(b) => Ok(Val::Num(Cow::Borrowed(if b { "1" } else { "0" }))),
        Cell::Float(f) if f.is_finite() && f.fract() == 0.0 => Ok(Val::Num(Cow::Owned(float_plain(f)))),
        Cell::Float(_) => Err("is not a whole number".into()),
        Cell::Text(t) => match number(ColumnKind::Decimal, Cell::Text(t)) {
            Some(Number::Decimal(d)) => whole(&d),
            Some(_) => Err("is not a whole number".into()),
            None if kind.is_numeric() => Err("is not a number".into()),
            None => Err("is text, not a number".into()),
        },
        Cell::Bytes(_) => Err("is bytes, not a number".into()),
        Cell::Null => Ok(Val::Null),
    }
}

fn float(engine: Engine, kind: ColumnKind, cell: Cell<'_>) -> Result<Val<'_>, String> {
    match cell {
        Cell::Int(i) => Ok(Val::Num(Cow::Owned(i.to_string()))),
        Cell::Bool(b) => Ok(Val::Num(Cow::Borrowed(if b { "1" } else { "0" }))),
        Cell::Float(f) if f.is_finite() => {
            let mut s = String::new();
            write_f64(f, &mut s);
            Ok(Val::Num(Cow::Owned(s)))
        }
        Cell::Float(f) => special(engine, f, false),
        Cell::Text(t) => match number(ColumnKind::Float, Cell::Text(t)) {
            Some(Number::Decimal(d)) => Ok(Val::Num(Cow::Owned(d.canonical().into_owned()))),
            Some(Number::Float(f)) => special(engine, f, false),
            _ if kind.is_numeric() => Err("is not a number".into()),
            _ => Err("is text, not a number".into()),
        },
        Cell::Bytes(_) => Err("is bytes, not a number".into()),
        Cell::Null => Ok(Val::Null),
    }
}

fn decimal(engine: Engine, kind: ColumnKind, cell: Cell<'_>, ps: Option<(u32, u32)>) -> Result<Val<'_>, String> {
    let plain = match cell {
        Cell::Int(i) => i.to_string(),
        Cell::Bool(b) => (if b { "1" } else { "0" }).to_string(),
        Cell::Float(f) if f.is_finite() => float_plain(f),
        Cell::Float(f) => return special(engine, f, true),
        Cell::Text(t) => match number(ColumnKind::Decimal, Cell::Text(t)) {
            Some(Number::Decimal(d)) => plain_decimal(&d).ok_or("has more digits than any decimal holds")?,
            Some(Number::Float(f)) => return special(engine, f, true),
            _ if kind.is_numeric() => return Err("is not a number".into()),
            _ => return Err("is text, not a number".into()),
        },
        Cell::Bytes(_) => return Err("is bytes, not a number".into()),
        Cell::Null => return Ok(Val::Null),
    };
    let mut plain = plain;
    if let Some((p, s)) = ps {
        // More digits after the point are rounded to the column's, as the servers round them
        // (and as the dialog says); the rounding may carry into one more digit before it.
        if super::measure::digit_counts(&plain).1 > s {
            plain = round_plain(&plain, s);
        }
        let (int, _) = super::measure::digit_counts(&plain);
        if int > p.saturating_sub(s) {
            return Err(format!("has {int} digits before the point, more than decimal({p},{s}) holds"));
        }
    }
    Ok(Val::Num(Cow::Owned(plain)))
}

/// `plain`, a decimal's text without an exponent, rounded to `scale` digits after the point, half
/// away from zero, as SQL Server, PostgreSQL and MySQL round a value into `decimal(p, scale)`.
pub(crate) fn round_plain(plain: &str, scale: u32) -> String {
    let (negative, body) = match plain.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, plain.strip_prefix('+').unwrap_or(plain)),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let scale = scale as usize;
    if frac.len() <= scale {
        return plain.to_string();
    }
    let mut digits: Vec<u8> = int.bytes().chain(frac[..scale].bytes()).collect();
    if frac.as_bytes()[scale] >= b'5' {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let point = digits.len() - scale;
    let mut out = String::with_capacity(digits.len() + 2);
    if negative && digits.iter().any(|&d| d != b'0') {
        out.push('-');
    }
    let int: String = digits[..point].iter().map(|&d| d as char).collect();
    out.push_str(if int.is_empty() { "0" } else { &int });
    if scale > 0 {
        out.push('.');
        out.extend(digits[point..].iter().map(|&d| d as char));
    }
    out
}

fn boolean(cell: Cell<'_>) -> Result<Val<'_>, String> {
    let b = match cell {
        Cell::Bool(b) => b,
        Cell::Int(0) => false,
        Cell::Int(1) => true,
        Cell::Float(f) if f == 0.0 || f == 1.0 => f == 1.0,
        Cell::Text(t) => match t.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "1" | "y" | "yes" | "on" => true,
            "f" | "false" | "0" | "n" | "no" | "off" => false,
            _ => return Err("is not a boolean (0 or 1, true or false)".into()),
        },
        _ => return Err("is not a boolean (0 or 1, true or false)".into()),
    };
    Ok(Val::Bool(b))
}

/// A date or timestamp in its parts, checked for a column on `engine`: PostgreSQL holds the
/// infinities, dates BC, years beyond 9999 and 24:00; the others none of them. A day the month
/// does not have is no date.
struct Stamp {
    year: i64,
    month: u8,
    day: u8,
    nanos: i128,
    offset: Option<i32>,
}

fn stamp(engine: Engine, cell: Cell<'_>, what: &str) -> Result<Result<Stamp, &'static str>, String> {
    let Cell::Text(t) = cell else { return Err(format!("is not a {what}")) };
    match parse_civil(t) {
        Some(Civil::At { year, month, day, nanos, offset_secs, .. }) => {
            if day > days_in_month(year, month) {
                return Err(format!("is not a {what}: the month has no day {day}"));
            }
            if engine != Engine::Postgres {
                if year < 1 {
                    return Err(format!("is a {what} BC, which only PostgreSQL holds"));
                }
                if year > 9_999 {
                    return Err(format!("is after the year 9999, which {} does not hold", engine.label()));
                }
                if nanos >= NANOS_PER_DAY {
                    return Err("is at 24:00, which only PostgreSQL holds".into());
                }
            }
            Ok(Ok(Stamp { year, month, day, nanos, offset: offset_secs }))
        }
        Some(inf) if engine == Engine::Postgres => Ok(Err(if inf == Civil::Infinity { "infinity" } else { "-infinity" })),
        Some(_) => Err("is infinity, which only PostgreSQL holds".into()),
        None if t.trim_start().starts_with("0000-00-00") => Err("is MySQL's zero date, which is no date".into()),
        None => Err(format!("is not a {what}")),
    }
}

/// `YYYY-MM-DD`, with ` BC` for PostgreSQL's years before 1 (1 BC is year 0).
fn write_date(out: &mut String, year: i64, month: u8, day: u8) {
    let shown = if year < 1 { 1 - year } else { year };
    let _ = write!(out, "{shown:04}-{month:02}-{day:02}");
}

/// `HH:MM:SS` and a fraction of as many digits as it has, at most `fraction`; `None` when the
/// fraction has more digits than that.
fn write_clock(out: &mut String, nanos: i128, fraction: Option<u8>) -> Result<(), String> {
    let secs = nanos / NANOS_PER_SEC;
    let frac = nanos % NANOS_PER_SEC;
    let _ = write!(out, "{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if frac > 0 {
        let f = format!("{frac:09}");
        let f = f.trim_end_matches('0');
        if let Some(most) = fraction
            && f.len() > usize::from(most)
        {
            return Err(if most == 0 {
                "has fractions of a second, which the column does not keep".to_string()
            } else {
                format!("has more digits of a second than the {most} the column keeps")
            });
        }
        out.push('.');
        out.push_str(f);
    }
    Ok(())
}

fn write_offset(out: &mut String, secs: i32) {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.unsigned_abs();
    let _ = write!(out, "{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
    if !a.is_multiple_of(60) {
        let _ = write!(out, ":{:02}", a % 60);
    }
}

/// The date in `days` and the time in `nanos` after a move by `shift` nanoseconds.
fn shifted(s: &Stamp, shift: i128) -> (i64, u8, u8, i128) {
    let total = days_from_civil(s.year, s.month, s.day) * NANOS_PER_DAY + s.nanos + shift;
    let (y, m, d) = civil_from_days(total.div_euclid(NANOS_PER_DAY));
    (y as i64, m, d, total.rem_euclid(NANOS_PER_DAY))
}

fn date(engine: Engine, cell: Cell<'_>) -> Result<Val<'_>, String> {
    match stamp(engine, cell, "date")? {
        Err(inf) => Ok(Val::Text(Cow::Borrowed(inf))),
        Ok(s) => {
            if s.nanos != 0 {
                return Err("has a time of day, which a date column does not keep".into());
            }
            let mut out = String::with_capacity(13);
            write_date(&mut out, s.year, s.month, s.day);
            if s.year < 1 {
                out.push_str(" BC");
            }
            Ok(Val::Text(Cow::Owned(out)))
        }
    }
}

/// A timestamp for its column: without a zone (`zone` false) its wall-clock time, an offset
/// dropped as the servers drop it, or with `utc` moved to UTC first; with a zone, its offset as
/// written, UTC when none is (SQL Server's rule), and moved to UTC where the offset has seconds,
/// which SQL Server does not write.
fn timestamp(engine: Engine, cell: Cell<'_>, fraction: Option<u8>, utc: bool, zone: bool) -> Result<Val<'_>, String> {
    let s = match stamp(engine, cell, "timestamp")? {
        Err(inf) => return Ok(Val::Text(Cow::Borrowed(inf))),
        Ok(s) => s,
    };
    let offset = s.offset.unwrap_or(0);
    let (moved, offset) = if (utc || (zone && offset % 60 != 0)) && offset != 0 { (true, 0) } else { (false, offset) };
    let (year, month, day, nanos) = if moved { shifted(&s, -i128::from(s.offset.unwrap_or(0)) * NANOS_PER_SEC) } else { (s.year, s.month, s.day, s.nanos) };
    if engine != Engine::Postgres && !(1..=9_999).contains(&year) {
        return Err("is outside the years 1 to 9999 once moved to UTC".into());
    }
    let mut out = String::with_capacity(36);
    write_date(&mut out, year, month, day);
    out.push(if engine == Engine::Mssql { 'T' } else { ' ' });
    write_clock(&mut out, nanos, fraction)?;
    if zone {
        write_offset(&mut out, offset);
    }
    if year < 1 {
        out.push_str(" BC");
    }
    Ok(Val::Text(Cow::Owned(out)))
}

fn time(engine: Engine, cell: Cell<'_>, fraction: Option<u8>, duration: bool) -> Result<Val<'_>, String> {
    let Cell::Text(t) = cell else { return Err("is not a time".into()) };
    let Some((negative, nanos, offset)) = parse_clock(t) else { return Err("is not a time".into()) };
    if duration {
        if nanos > (838 * 3_600 + 59 * 60 + 59) * NANOS_PER_SEC + (NANOS_PER_SEC - 1) {
            return Err("is beyond the ±838:59:59 of MySQL's TIME".into());
        }
    } else {
        let most = if engine == Engine::Postgres { NANOS_PER_DAY } else { NANOS_PER_DAY - 1 };
        if (negative && nanos > 0) || nanos > most {
            return Err("is not a time of day (it is below zero or 24 hours and more): only MySQL's TIME holds it".into());
        }
    }
    let mut out = String::with_capacity(24);
    if negative && nanos > 0 {
        out.push('-');
    }
    write_clock(&mut out, nanos, fraction)?;
    // PostgreSQL's `timetz` keeps the offset, its `time` ignores it; the others take none.
    if engine == Engine::Postgres
        && let Some(o) = offset
    {
        write_offset(&mut out, o);
    }
    Ok(Val::Text(Cow::Owned(out)))
}

/// A uuid from its text, or from 16 bytes read as the target server reads them when it
/// converts bytes to its type, as the user's own cast there would: SQL Server's
/// `uniqueidentifier` keeps its first three groups byte-reversed (`CAST(0x00112233… AS
/// uniqueidentifier)` is `33221100-…`, as .NET's `Guid` has them), the others take the bytes in
/// the order written (RFC 9562, PostgreSQL's `uuid_send`).
fn uuid(engine: Engine, cell: Cell<'_>) -> Result<Val<'_>, String> {
    match cell {
        Cell::Text(t) if valid_guid(t.trim()) => Ok(Val::Text(Cow::Borrowed(t.trim()))),
        Cell::Bytes(b) if b.len() == 16 => {
            let mut b = b.to_vec();
            if engine == Engine::Mssql {
                b[..4].reverse();
                b[4..6].reverse();
                b[6..8].reverse();
            }
            let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
            Ok(Val::Text(Cow::Owned(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))))
        }
        _ => Err("is not a uuid".into()),
    }
}

fn binary(cell: Cell<'_>, max: Option<u64>) -> Result<Val<'_>, String> {
    let bytes: Cow<'_, [u8]> = match cell {
        Cell::Bytes(b) => Cow::Borrowed(b),
        Cell::Text(t) => Cow::Borrowed(t.as_bytes()),
        _ => return Err("is not bytes".into()),
    };
    if let Some(max) = max
        && bytes.len() as u64 > max
    {
        return Err(format!("is {} bytes long, more than the column's {max}", bytes.len()));
    }
    Ok(Val::Bytes(bytes))
}

fn hex(b: &[u8], out: &mut String) {
    for x in b {
        let _ = write!(out, "{x:02X}");
    }
}

/// A checked value as a SQL literal of `d`.
pub(crate) fn literal(d: &Dialect, v: &Val<'_>, out: &mut String) {
    let dialect = d.dialect;
    match v {
        Val::Null => out.push_str("NULL"),
        Val::Num(s) => out.push_str(s),
        Val::Special(s) => {
            let _ = write!(out, "'{s}'");
        }
        Val::Bool(b) if dialect == sql::Dialect::Postgres => out.push_str(if *b { "true" } else { "false" }),
        Val::Bool(b) => out.push(if *b { '1' } else { '0' }),
        Val::Text(t) => write_string_literal(dialect, d.backslash, t, out),
        Val::Bytes(b) => match dialect {
            sql::Dialect::Mssql => {
                out.push_str("0x");
                hex(b, out);
            }
            // An escape string, as a text with a backslash ([`write_string_literal`]).
            sql::Dialect::Postgres => {
                out.push_str("E'\\\\x");
                hex(b, out);
                out.push_str("'::bytea");
            }
            sql::Dialect::Mysql | sql::Dialect::Sqlite => {
                out.push_str("X'");
                hex(b, out);
                out.push('\'');
            }
        },
    }
}

/// A checked value in the text form of PostgreSQL's `COPY`: `\N` for NULL, and backslash,
/// tab, line feed and carriage return escaped; bytes in `bytea`'s hex form, its backslash
/// escaped.
pub(crate) fn copy_text(v: &Val<'_>, out: &mut String) {
    match v {
        Val::Null => out.push_str("\\N"),
        Val::Num(s) => out.push_str(s),
        Val::Special(s) => out.push_str(s),
        Val::Bool(b) => out.push(if *b { 't' } else { 'f' }),
        Val::Text(t) => {
            for c in t.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\t' => out.push_str("\\t"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    c => out.push(c),
                }
            }
        }
        Val::Bytes(b) => {
            out.push_str("\\\\x");
            hex(b, out);
        }
    }
}

/// Why a value of a row cannot go into its column: the column, and what is wrong with the value
/// (never the value itself, which stays on the screen it came from).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub column: String,
    pub why: String,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.column, self.why)
    }
}

/// A value as SQL Server's bulk load sends it into the upload's staging table (PLAN-UPLOAD U5):
/// bytes for a binary column, text for every other, which the server then converts for its
/// column as it converts the string literal of an `INSERT`. `None` is NULL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loaded {
    Text(Option<String>),
    Bytes(Option<Vec<u8>>),
}

impl Loaded {
    fn of(v: Val<'_>, binary: bool) -> Loaded {
        match v {
            Val::Null if binary => Loaded::Bytes(None),
            Val::Null => Loaded::Text(None),
            Val::Num(s) => Loaded::Text(Some(s.into_owned())),
            Val::Special(s) => Loaded::Text(Some(s.to_string())),
            Val::Bool(b) => Loaded::Text(Some(if b { "1" } else { "0" }.to_string())),
            Val::Text(t) => Loaded::Text(Some(t.into_owned())),
            Val::Bytes(b) => Loaded::Bytes(Some(b.into_owned())),
        }
    }
}

/// One row written for the target: its text (an `INSERT`'s `(…)`, or a `COPY` line without its
/// line feed) or, for a bulk load, its values; and its key values as the error that names it
/// shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowText {
    pub text: String,
    pub values: Vec<Loaded>,
    pub keys: String,
}

/// How an upload's rows go into its table on the target ([`Dialect::fill`]), and so what
/// [`Rows`] writes them as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// `INSERT` statements, each row a tuple of literals.
    Insert,
    /// PostgreSQL's `COPY … FROM STDIN` (PLAN-UPLOAD section 3), each row a line of its text
    /// format.
    Copy,
    /// SQL Server's bulk load into a staging table (PLAN-UPLOAD U5), each value apart
    /// ([`Loaded`]).
    Load,
}

/// Writes the rows of an upload, each value for its column ([`check`]), in the form of the way
/// they go in ([`Fill`]).
#[derive(Clone, Debug)]
pub struct Rows {
    dialect: Dialect,
    columns: Vec<(String, usize, ColumnKind, Family, bool)>,
}

impl Rows {
    /// The writer of `columns` for `dialect`, for the way its rows go in ([`Dialect::fill`]).
    pub fn new(dialect: Dialect, columns: &[UploadColumn]) -> Rows {
        let columns = columns.iter().map(|c| (c.name.clone(), c.source, c.kind, c.family(dialect.engine()), c.key)).collect();
        Rows { dialect, columns }
    }

    /// The way the rows go in, which is what they are written for.
    pub fn fill(&self) -> Fill {
        self.dialect.fill()
    }

    /// The dialect the rows are written for.
    pub fn dialect(&self) -> &Dialect {
        &self.dialect
    }

    /// The row whose source cells `cell` gives by their place in the copy, written into `out`
    /// (which is cleared first); the first value its column cannot hold refuses it. A key that is
    /// NULL is refused too: the key columns are `NOT NULL`.
    pub fn write<'a>(&self, cell: impl Fn(usize) -> Cell<'a>, out: &mut RowText) -> Result<(), Refused> {
        out.text.clear();
        out.values.clear();
        out.keys.clear();
        let fill = self.fill();
        if fill == Fill::Insert {
            out.text.push('(');
        }
        for (i, (name, source, kind, family, key)) in self.columns.iter().enumerate() {
            let c = cell(*source);
            if i > 0 {
                match fill {
                    Fill::Insert => out.text.push(','),
                    Fill::Copy => out.text.push('\t'),
                    Fill::Load => {}
                }
            }
            let refuse = |why: String| Refused { column: name.clone(), why };
            if *key && c.is_null() {
                return Err(refuse("is NULL, and a key column takes no NULL".into()));
            }
            let v = check(self.dialect.engine(), family, *kind, c).map_err(refuse)?;
            if *key {
                if !out.keys.is_empty() {
                    out.keys.push_str(", ");
                }
                let _ = write!(out.keys, "{name} = ");
                literal(&Dialect { backslash: Backslash::Literal, ..self.dialect }, &v, &mut out.keys);
            }
            match fill {
                Fill::Insert => literal(&self.dialect, &v, &mut out.text),
                Fill::Copy => copy_text(&v, &mut out.text),
                Fill::Load => out.values.push(Loaded::of(v, matches!(family, Family::Binary { .. }))),
            }
        }
        if fill == Fill::Insert {
            out.text.push(')');
        }
        Ok(())
    }
}

//! What a cell holds and what it means (PLAN section 6): the decoded [`Cell`], its text as the
//! grid, copy and export write it ([`write_plain`], [`write_display`]), and numbers.
//!
//! Whether a cell is a number is decided once, by [`number`]: the sort, the grid, the JSON and
//! SQL row formats and Local's storage all ask it first. A number sent as text, as servers send
//! exact decimals, is read by [`Decimal`], the one grammar of number text in core, which the CSV
//! formula guard uses as well. JSON and the SQL list keep a number's text as sent where it is a
//! number in their grammar, which keeps a fraction's trailing zeros (`12.50`), and write its
//! plain spelling ([`Decimal::canonical`]) where it is not (`+5` is `5`); a float, also NaN and
//! an infinity sent as text, is written as a float. CSV and TSV write every text as sent.
//!
//! [`compare`] is the order of values that sorting builds on: numbers by their exact value, then
//! text, then bytes. The collations that compare dates and times as what they mean
//! ([`crate::collate`]) sit on top of it, and sorting on top of both
//! ([`crate::result::view::compare_cells`]).
//!
//! The grid shows times with an offset with one fraction width per column, and in local time if
//! asked ([`write_time`]).

mod decimal;
mod text;
mod time;

use std::cmp::Ordering;

pub use self::decimal::Decimal;
pub use self::text::{write_display, write_f64, write_plain};
pub use self::time::{MAX_FRACTION, Zone, fraction_digits, write_time};
use crate::driver::ColumnKind;

/// One decoded cell, borrowing from its chunk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cell<'a> {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    /// Text, and also every value that must stay exact as sent: decimals, dates, uuids.
    Text(&'a str),
    Bytes(&'a [u8]),
}

impl Cell<'_> {
    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }
}

/// A number in one of the forms a cell holds it. They compare by their exact value across forms
/// ([`Ord`]), with NaN after every number, so the order is total, as sorting needs.
#[derive(Clone, Copy, Debug)]
pub enum Number<'a> {
    Int(i64),
    /// Also NaN and the infinities.
    Float(f64),
    /// A decimal sent as text, read exactly.
    Decimal(Decimal<'a>),
}

/// The number a cell of a `kind` column holds, or None when it holds none: the one decision of
/// what is a number, which the sort, the grid and the row formats all follow.
///
/// Integers and floats are numbers in any column. Text is a number only in a number column
/// ([`ColumnKind::is_numeric`]), where servers send what they hold exactly (decimals, money,
/// integers beyond `i64`): a decimal with or without an exponent, read exactly
/// ([`Decimal::parse`]), or NaN or an infinity, read as a float. A boolean is not a number, and
/// neither is a number's text in a text column.
pub fn number(kind: ColumnKind, cell: Cell<'_>) -> Option<Number<'_>> {
    match cell {
        Cell::Int(i) => Some(Number::Int(i)),
        Cell::Float(f) => Some(Number::Float(f)),
        Cell::Text(t) if kind.is_numeric() => match Decimal::parse(t) {
            Some(d) => Some(Number::Decimal(d)),
            // What a float reads beyond a decimal's grammar is NaN and the infinities (`NaN`,
            // `-Infinity`, `inf`), as PostgreSQL sends them for numeric and float columns.
            None => t.trim().parse::<f64>().ok().map(Number::Float),
        },
        _ => None,
    }
}

/// Compares two cells of a `kind` column by value: numbers ([`number`], booleans as 0 and 1) by
/// their exact value, NaN after every number; then text, case-insensitively with a byte-wise
/// tie-break; then bytes; NULL last. Values of different types (SQLite) therefore sort as
/// numbers < text < bytes. The order is total, as sorting needs: every number is compared
/// exactly, never through a float that rounds it.
pub fn compare(kind: ColumnKind, a: Cell<'_>, b: Cell<'_>) -> Ordering {
    match (Key::of(kind, a), Key::of(kind, b)) {
        (Key::Number(x), Key::Number(y)) => x.cmp(&y),
        (Key::Text(x), Key::Text(y)) => compare_text(x, y),
        (Key::Bytes(x), Key::Bytes(y)) => x.cmp(y),
        (x, y) => x.rank().cmp(&y.rank()),
    }
}

/// What a cell sorts as.
enum Key<'a> {
    Number(Number<'a>),
    Text(&'a str),
    Bytes(&'a [u8]),
    Null,
}

impl<'a> Key<'a> {
    fn of(kind: ColumnKind, cell: Cell<'a>) -> Key<'a> {
        match (number(kind, cell), cell) {
            (Some(n), _) => Key::Number(n),
            // A boolean sorts with numbers, where SQLite keeps it: false is 0, true is 1.
            (None, Cell::Bool(b)) => Key::Number(Number::Int(i64::from(b))),
            (None, Cell::Text(t)) => Key::Text(t),
            (None, Cell::Bytes(b)) => Key::Bytes(b),
            (None, _) => Key::Null,
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Key::Number(_) => 0,
            Key::Text(_) => 1,
            Key::Bytes(_) => 2,
            Key::Null => 3,
        }
    }
}

/// Case-insensitive, then byte-wise, so the order is total and stable.
fn compare_text(a: &str, b: &str) -> Ordering {
    let folded = if a.is_ascii() && b.is_ascii() {
        a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.chars().flat_map(char::to_lowercase).cmp(b.chars().flat_map(char::to_lowercase))
    };
    folded.then_with(|| a.cmp(b))
}

impl Ord for Number<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        use Number as N;
        let mut buf = [0u8; 20];
        match (*self, *other) {
            (N::Int(x), N::Int(y)) => x.cmp(&y),
            (N::Float(x), N::Float(y)) => total(x, y),
            (N::Decimal(x), N::Decimal(y)) => x.cmp(&y),
            (N::Int(x), N::Float(y)) => int_vs_float(x, y),
            (N::Float(x), N::Int(y)) => int_vs_float(y, x).reverse(),
            (N::Int(x), N::Decimal(y)) => Decimal::of_int(x, &mut buf).cmp(&y),
            (N::Decimal(x), N::Int(y)) => x.cmp(&Decimal::of_int(y, &mut buf)),
            (N::Float(x), N::Decimal(y)) => float_vs_decimal(x, y),
            (N::Decimal(x), N::Float(y)) => float_vs_decimal(y, x).reverse(),
        }
    }
}

impl PartialOrd for Number<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Equal by value: `Int(1)`, `Float(1.0)` and the text `1.0` are one number, and NaN equals NaN.
impl PartialEq for Number<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Number<'_> {}

/// An integer against a float, exactly: the integer as a float would round beyond 2^53.
fn int_vs_float(i: i64, f: f64) -> Ordering {
    // 2^63 is exact as a float; every float from there on is beyond any i64.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if f.is_nan() || f >= LIMIT {
        return Ordering::Less;
    }
    if f < -LIMIT {
        return Ordering::Greater;
    }
    let whole = f.trunc();
    // `whole` is an integer in i64's range, so the cast is exact, and so is `f - whole`.
    i.cmp(&(whole as i64)).then_with(|| 0.0f64.partial_cmp(&(f - whole)).unwrap_or(Ordering::Equal))
}

/// A float against a decimal written as text, exactly. The float nearest to the decimal decides
/// when it differs from `f` (rounding never moves a value past a float); when it is `f` itself,
/// the float's exact digits are compared.
fn float_vs_decimal(f: f64, d: Decimal<'_>) -> Ordering {
    if f.is_nan() {
        return Ordering::Greater;
    }
    if f.is_infinite() {
        return if f > 0.0 { Ordering::Greater } else { Ordering::Less };
    }
    if let Ok(near) = d.text().parse::<f64>()
        && near != f
    {
        return total(f, near);
    }
    // Every finite float's decimal expansion ends within 1074 fraction digits.
    let exact = format!("{f:.1074}");
    match Decimal::parse_plain(&exact) {
        Some(e) => e.cmp(&d),
        None => Ordering::Equal,
    }
}

/// Orders floats with NaN after every number.
fn total(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one decision of what is a number: integers and floats anywhere, text only in a number
    /// column, and there a decimal in any spelling, NaN or an infinity.
    #[test]
    fn what_is_a_number() {
        use ColumnKind as K;
        let is = |kind, cell| number(kind, cell).is_some();
        for kind in [K::Integer, K::Float, K::Decimal, K::Text, K::Other, K::Bool] {
            assert!(is(kind, Cell::Int(1)) && is(kind, Cell::Float(f64::NAN)), "{kind:?}");
            assert!(!is(kind, Cell::Null) && !is(kind, Cell::Bool(true)) && !is(kind, Cell::Bytes(b"1")), "{kind:?}");
        }
        for t in ["12.50", "-3", "+5", " 7 ", ".5", "5.", "007", "1.0e-05", "1E+3", "NaN", "-Infinity", "inf", "18446744073709551615"] {
            for kind in [K::Integer, K::Float, K::Decimal] {
                assert!(is(kind, Cell::Text(t)), "{t:?} in {kind:?}");
            }
            for kind in [K::Text, K::Other, K::Uuid, K::Json, K::Date] {
                assert!(!is(kind, Cell::Text(t)), "{t:?} in {kind:?}");
            }
        }
        for t in ["$5.00", "1,5", "", "abc", "1 e5", "1e", "0x10"] {
            assert!(!is(K::Decimal, Cell::Text(t)), "{t:?}");
        }
        assert!(matches!(number(K::Decimal, Cell::Text(" 1.0e-05 ")), Some(Number::Decimal(d)) if d.text() == "1.0e-05"));
        assert!(matches!(number(K::Float, Cell::Text("-Infinity")), Some(Number::Float(f)) if f == f64::NEG_INFINITY));
    }

    /// Numbers compare exactly across their forms.
    #[test]
    fn numbers_compare_across_forms() {
        use Ordering::*;
        let n = |c: Cell<'static>| number(ColumnKind::Decimal, c).unwrap();
        let big = 1i64 << 53;
        assert_eq!(n(Cell::Int(big + 1)).cmp(&n(Cell::Float(big as f64))), Greater);
        assert_eq!(n(Cell::Text("9007199254740993")).cmp(&n(Cell::Float(big as f64))), Greater);
        assert_eq!(n(Cell::Text("0.1")).cmp(&n(Cell::Float(0.1))), Less);
        assert_eq!(n(Cell::Int(-3)).cmp(&n(Cell::Text("-3.000"))), Equal);
        assert_eq!(n(Cell::Text("NaN")).cmp(&n(Cell::Float(f64::INFINITY))), Greater);
        assert_eq!(n(Cell::Text("NaN")), n(Cell::Float(f64::NAN)));
    }
}

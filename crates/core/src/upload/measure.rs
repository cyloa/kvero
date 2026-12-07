//! What the upload measures of its source copy, in one Local query (PLAN-UPLOAD section 4): the
//! rows, and per column the storage classes SQLite holds, the longest value, the most digits
//! before and after the point, and the bytes it takes, from which the size of the upload is
//! told and a type is chosen for a column that has none.

use crate::driver::Engine;
use crate::value::{Cell, Decimal};

/// The SQL functions Local's sessions have for the measure: the digits before and after the
/// point of a number, read as [`digits`] reads it. SQLite's own text of a float has an exponent
/// (`1.0e-05`), which would count wrong.
pub const INT_DIGITS_FUNCTION: &str = "kvero_int_digits";
pub const FRAC_DIGITS_FUNCTION: &str = "kvero_frac_digits";

/// What one column of the source holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColumnMeasure {
    /// Values of each of SQLite's storage classes.
    pub integers: u64,
    pub reals: u64,
    pub texts: u64,
    pub blobs: u64,
    pub nulls: u64,
    /// The longest value in UTF-8 bytes (a blob's bytes), which is never less than its UTF-16
    /// units or its characters; and in characters.
    pub max_bytes: u64,
    pub max_chars: u64,
    /// The most digits of a number before the point, and after it.
    pub int_digits: u32,
    pub frac_digits: u32,
    /// The bytes of all its values as text.
    pub bytes: u64,
}

impl ColumnMeasure {
    /// Whether it holds no value but NULL.
    pub fn all_null(&self) -> bool {
        self.integers + self.reals + self.texts + self.blobs == 0
    }
}

/// What the source holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Measure {
    pub rows: u64,
    pub columns: Vec<ColumnMeasure>,
}

/// The values [`measure_sql`] reads per column.
const PER_COLUMN: usize = 10;

impl Measure {
    /// About the bytes the rows take as literals: their text, and a few bytes of quotes and
    /// commas around each value.
    pub fn bytes(&self) -> u64 {
        let cells = self.rows * self.columns.len() as u64;
        self.columns.iter().map(|c| c.bytes).sum::<u64>() + cells * 3
    }

    /// The measure of the one row [`measure_sql`] returns, `cell(i)` its `i`th value.
    pub fn read<'a>(columns: usize, cell: impl Fn(usize) -> Cell<'a>) -> Measure {
        let n = |i: usize| match cell(i) {
            Cell::Int(v) => v.max(0) as u64,
            Cell::Float(v) => v.max(0.0) as u64,
            Cell::Text(t) => t.trim().parse().unwrap_or(0),
            _ => 0,
        };
        let columns = (0..columns)
            .map(|c| {
                let at = 1 + c * PER_COLUMN;
                ColumnMeasure {
                    integers: n(at),
                    reals: n(at + 1),
                    texts: n(at + 2),
                    blobs: n(at + 3),
                    nulls: n(at + 4),
                    max_bytes: n(at + 5),
                    max_chars: n(at + 6),
                    int_digits: n(at + 7) as u32,
                    frac_digits: n(at + 8) as u32,
                    bytes: n(at + 9),
                }
            })
            .collect();
        Measure { rows: n(0), columns }
    }
}

/// The query that measures the columns `names` of Local table `table`: one row, the row count and
/// then [`PER_COLUMN`] values per column, which [`Measure::read`] reads.
pub fn measure_sql(table: &str, names: &[String]) -> String {
    let q = |s: &str| Engine::Sqlite.quote(s);
    let mut parts = vec!["count(*)".to_string()];
    for name in names {
        let c = q(name);
        parts.push(format!(
            "sum(typeof({c}) = 'integer'), sum(typeof({c}) = 'real'), sum(typeof({c}) = 'text'), sum(typeof({c}) = 'blob'), sum({c} IS NULL), \
             max(length(CAST({c} AS BLOB))), max(length({c})), max({INT_DIGITS_FUNCTION}({c})), max({FRAC_DIGITS_FUNCTION}({c})), \
             sum(length(CAST({c} AS BLOB)))"
        ));
    }
    format!("SELECT {} FROM {}", parts.join(", "), q(table))
}

/// The digits of a number before and after its point, written out in full: an integer's digits,
/// a float's in its shortest exact form without an exponent, a decimal text's with its exponent
/// applied. Leading zeros before the point and trailing zeros after it do not count (`0.50` is
/// 0 and 1). `None` for anything that is no number.
pub fn digits(cell: Cell<'_>) -> Option<(u32, u32)> {
    let plain = match cell {
        Cell::Int(i) => i.unsigned_abs().to_string(),
        Cell::Float(f) if f.is_finite() => format!("{f}"),
        Cell::Text(t) => super::write::plain_decimal(&Decimal::parse(t)?)?,
        _ => return None,
    };
    Some(digit_counts(&plain))
}

/// The digits before and after the point of a plain decimal's text (no exponent), without a
/// sign, leading zeros or trailing fraction zeros.
pub(crate) fn digit_counts(plain: &str) -> (u32, u32) {
    let s = plain.trim_start_matches(['-', '+']);
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    (int.trim_start_matches('0').len() as u32, frac.trim_end_matches('0').len() as u32)
}

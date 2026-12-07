//! How Local stores a pinned result (PLAN section 9): the SQLite column type of each source
//! column, and how each cell goes into a Local table, so that keys from different servers join
//! and numbers compare exactly.
//!
//! Numbers stay SQLite's numbers where those hold them exactly. A number column that meets a
//! value they cannot hold is rewritten into [`LOCAL_EXACT_TYPE`], exact text that compares and
//! sorts as numbers; [`local_exact_value`] is how its values are stored then. The engine's Local
//! writer carries this out; what is stored is decided here, where it is plain data and tested
//! without a database.

use std::borrow::Cow;

use crate::driver::{Column, ColumnKind};
use crate::value::{Cell, Decimal, Number, number};

/// The SQLite column type a pinned result uses for a source column (PLAN section 9).
///
/// Decimals are NUMERIC: SQLite's numbers, compared and summed as numbers. NUMERIC affinity
/// would round a decimal text of more than 15 significant digits into a REAL, but no text
/// reaches the column: [`local_value`] makes numbers only of values they hold exactly, and the
/// Local writer turns a column into [`LOCAL_EXACT_TYPE`] before the first value that is not one.
fn local_column_type(kind: ColumnKind) -> &'static str {
    match kind {
        ColumnKind::Integer | ColumnKind::Bool => "INTEGER",
        ColumnKind::Float => "REAL",
        ColumnKind::Decimal => "NUMERIC",
        ColumnKind::Binary => "BLOB",
        _ => "TEXT",
    }
}

/// The SQLite column type of a pinned column, by its kind and also by the server's type name and
/// text rules. A column the server gives no type at all, such as a SQLite expression
/// (`SELECT 2 UNION SELECT 10`, `count(*)`), gets none either: its cells keep the types they came
/// with, where TEXT affinity would make its numbers text that compare and sort as text. Such a
/// column of a SQLite table declared with a collation and no type (`v COLLATE NOCASE`) keeps
/// its rule as a collation alone (`COLLATE ci_ascii`), which applies to its text and leaves its
/// numbers numbers. Dates,
/// times and intervals stay the text the server sent, with a collation that compares them as
/// what they mean ([`crate::collate::Collate`]), and so does text whose server ignores case,
/// accents or trailing spaces. The type names say what a column is (`TIMESTAMPTZ TEXT`), keep
/// TEXT affinity (an interval is a `DURATION`: a name with `INT` in it would be an integer), and
/// read back as their kind ([`ColumnKind::from_type_name`]). Enums, sets, addresses and arrays
/// ([`Column::order`]) are text too, declared `ENUM TEXT`, `BITSET TEXT`, `INET TEXT` and `ARRAY
/// TEXT` with a collation whose name holds the order ([`crate::collate::Order`]).
pub fn local_column_type_of(column: &Column) -> Cow<'static, str> {
    use crate::collate::Collate;
    // An enum, address or array: text whose collation holds how the server orders it.
    if let Some((word, order)) = column.order.as_ref().and_then(|o| Some((o.type_word()?, o))) {
        return Cow::Owned(format!("{word} TEXT COLLATE {}", order.name()));
    }
    let name = match column.kind {
        ColumnKind::Other if column.type_name.trim().is_empty() => {
            return match Collate::of(ColumnKind::Text, column.text) {
                Some(c) => Cow::Owned(format!("COLLATE {}", c.name())),
                None => Cow::Borrowed(""),
            };
        }
        ColumnKind::Date => "DATE TEXT",
        ColumnKind::Time => "TIME TEXT",
        ColumnKind::Timestamp => "TIMESTAMP TEXT",
        ColumnKind::TimestampTz => "TIMESTAMPTZ TEXT",
        ColumnKind::Interval => "DURATION TEXT",
        k => local_column_type(k),
    };
    match Collate::of(column.kind, column.text) {
        Some(c) => Cow::Owned(format!("{name} COLLATE {}", c.name())),
        None => Cow::Borrowed(name),
    }
}

/// The declared type of a pinned number column that SQLite's numbers cannot hold exactly: one
/// with a decimal of more than 15 significant digits, an integer above `i64::MAX` (MySQL's
/// `BIGINT UNSIGNED` and `BIT(64)`), or a decimal NaN or infinity. Numbers and text in
/// one column would sort apart (every number before every text) and never compare equal, and as
/// numbers such values would be rounded, so that distinct keys collide in a join. So the whole
/// column is [`local_exact_text`], with TEXT affinity and the collation
/// [`crate::collate::Collate::Decimal`]: compared with a number written in the SQL, or with another such
/// column, it compares exactly; with a number column, as SQLite's numbers (its text converted).
pub const LOCAL_EXACT_TYPE: &str = "DECIMAL TEXT COLLATE decimal";

/// Whether a pinned column may need [`LOCAL_EXACT_TYPE`]: an integer or decimal column, which
/// [`local_value`] stores as numbers where they are exact and as text where they are not.
pub fn local_may_need_exact(column: &Column) -> bool {
    matches!(column.kind, ColumnKind::Integer | ColumnKind::Decimal)
}

/// A number's text as a [`LOCAL_EXACT_TYPE`] column stores it: a plain decimal without a plus
/// sign, leading zeros or trailing fraction zeros (`+012.50` is `12.5`, `-0.0` is `0`), so that
/// equal numbers are equal texts also where the column's collation is not used. Anything else
/// (`NaN`, `Infinity`, `$5.00`) stays as it is.
pub fn local_exact_text(s: &str) -> Cow<'_, str> {
    Decimal::parse_plain(s).map_or(Cow::Borrowed(s), |d| d.canonical())
}

/// The SQL function the Local writer registers to rewrite a column into [`LOCAL_EXACT_TYPE`]:
/// it gives each value as [`local_exact_value`] stores it.
pub const LOCAL_EXACT_FUNCTION: &str = "kvero_exact_decimal";

/// A value of a [`LOCAL_EXACT_TYPE`] column as it is stored: the text of a number, in
/// [`local_exact_text`] form.
pub fn local_exact_value(v: LocalValue<'_>) -> LocalValue<'_> {
    match v {
        LocalValue::Integer(i) => LocalValue::Text(Cow::Owned(i.to_string())),
        // Only doubles that hold their decimal exactly are made, so their shortest digits are
        // that decimal.
        LocalValue::Real(f) => LocalValue::Text(Cow::Owned(local_exact_text(&f.to_string()).into_owned())),
        LocalValue::Text(Cow::Borrowed(s)) => LocalValue::Text(local_exact_text(s)),
        LocalValue::Text(Cow::Owned(s)) => LocalValue::Text(Cow::Owned(local_exact_text(&s).into_owned())),
        other => other,
    }
}

/// A value as it goes into a Local SQLite table.
#[derive(Clone, Debug, PartialEq)]
pub enum LocalValue<'a> {
    Null,
    Integer(i64),
    Real(f64),
    Text(Cow<'a, str>),
    Blob(&'a [u8]),
}

/// How a cell of a `kind` column is stored in a Local table (PLAN section 9). Text in a number
/// column is a number where [`number`] reads one, the one decision the sort, the grid and the
/// row formats follow too: in a float column the float it is, in an integer or decimal column
/// SQLite's number only where that holds it exactly ([`exact_value`]). NaN, which SQLite would
/// store as NULL, stays text, and so do a decimal's infinities, which make their column exact
/// text ([`LOCAL_EXACT_TYPE`]). Uuids are lower-cased so MSSQL and PostgreSQL keys match.
/// `trim_trailing_spaces` is the pin option for padded `char` keys.
pub fn local_value(kind: ColumnKind, cell: Cell<'_>, trim_trailing_spaces: bool) -> LocalValue<'_> {
    match cell {
        Cell::Null => LocalValue::Null,
        Cell::Int(i) => LocalValue::Integer(i),
        // SQLite stores a NaN it is given as NULL. As text it stays NaN, and sorts after every
        // number, as PostgreSQL sorts it.
        Cell::Float(f) if f.is_nan() => LocalValue::Text(Cow::Borrowed("NaN")),
        Cell::Float(f) => LocalValue::Real(f),
        Cell::Bool(b) => LocalValue::Integer(b as i64),
        Cell::Bytes(b) => LocalValue::Blob(b),
        Cell::Text(s) => {
            let s = if trim_trailing_spaces { s.trim_end_matches(' ') } else { s };
            let sent = || LocalValue::Text(Cow::Borrowed(s));
            match (number(kind, Cell::Text(s)), kind) {
                // Every decimal text is a float's text too, read to the nearest double.
                (Some(Number::Decimal(d)), ColumnKind::Float) => d.text().parse().map_or_else(|_| sent(), LocalValue::Real),
                (Some(Number::Decimal(d)), _) => exact_value(&d).unwrap_or_else(sent),
                (Some(Number::Float(f)), ColumnKind::Float) if !f.is_nan() => LocalValue::Real(f),
                // NaN, and a decimal's NaN or infinity.
                (Some(_), _) => sent(),
                (None, ColumnKind::Bool) => match s.trim() {
                    "t" | "true" | "TRUE" | "1" | "y" | "yes" => LocalValue::Integer(1),
                    "f" | "false" | "FALSE" | "0" | "n" | "no" => LocalValue::Integer(0),
                    _ => sent(),
                },
                (None, ColumnKind::Uuid) if s.bytes().any(|b| b.is_ascii_uppercase()) => LocalValue::Text(Cow::Owned(s.to_ascii_lowercase())),
                (None, _) => sent(),
            }
        }
    }
}

/// A decimal as SQLite's number when that loses nothing: an integer SQLite's 64-bit integers
/// hold, or a value a double holds (15 significant digits, within the range of normal doubles).
/// None for any other, which is stored as the text it was sent as.
fn exact_value(d: &Decimal<'_>) -> Option<LocalValue<'static>> {
    // A whole number is exact as an integer however many digits it has (B66: as text, Local's
    // `1234567890123456` no longer equalled the integer).
    if let Some(n) = d.to_i64() {
        return Some(LocalValue::Integer(n));
    }
    // The zeros that end a whole number are its scale, not digits a double must hold.
    if d.significant_digits() > 15 {
        return None;
    }
    // The value is not zero here, so a double that is zero or subnormal has lost it (`1e-400`
    // written out parses as 0.0) and an infinite one has overflowed.
    d.text().parse::<f64>().ok().filter(|f| f.is_normal()).map(LocalValue::Real)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Engine;

    #[test]
    fn local_mapping_follows_section_9() {
        use ColumnKind::*;
        assert_eq!(local_column_type(Integer), "INTEGER");
        assert_eq!(local_column_type(Bool), "INTEGER");
        assert_eq!(local_column_type(Float), "REAL");
        assert_eq!(local_column_type(Decimal), "NUMERIC");
        assert_eq!(local_column_type(TimestampTz), "TEXT");
        assert_eq!(local_column_type(Uuid), "TEXT");
        assert_eq!(local_column_type(Binary), "BLOB");
        assert_eq!(local_column_type(Json), "TEXT");
        // Unsigned 64-bit keys are integers too; one beyond i64 makes its column exact text.
        assert_eq!(local_column_type_of(&Column::new("k", "bigint unsigned", Integer)), "INTEGER");
        assert_eq!(local_column_type_of(&Column::new("k", "decimal(20,0) unsigned", Decimal)), "NUMERIC");
        assert_eq!(local_column_type_of(&Column::new("k", "bit(64)", Integer)), "INTEGER");
        // SQL Server's bit is a boolean.
        assert_eq!(local_column_type_of(&Column::new("k", "bit", Bool)), "INTEGER");
        // A SQLite expression without a declared type keeps its cells' own types; a named type
        // that is not known stays text.
        assert_eq!(local_column_type_of(&Column::new("v", "", Other)), "");
        // One declared with a collation and no type keeps the collation, and no affinity.
        let nocase = crate::driver::TextRules { case: true, ascii: true, ..crate::driver::TextRules::EXACT };
        assert_eq!(local_column_type_of(&Column::new("v", "", Other).with_text(nocase)), "COLLATE ci_ascii");
        assert_eq!(local_column_type_of(&Column::new("v", "xml", Other)), "TEXT");

        let cases: &[(ColumnKind, Cell, LocalValue)] = &[
            (Uuid, Cell::Text("6F9619FF-8B86-D011-B42D-00C04FC964FF"), LocalValue::Text("6f9619ff-8b86-d011-b42d-00c04fc964ff".into())),
            (Decimal, Cell::Text("12.50"), LocalValue::Real(12.5)),
            (Decimal, Cell::Text("-42.000"), LocalValue::Integer(-42)),
            (Decimal, Cell::Text("1234567890.12345"), LocalValue::Real(1234567890.12345)),
            (Decimal, Cell::Text("1234567890.123456"), LocalValue::Text("1234567890.123456".into())),
            (Decimal, Cell::Text("0.000000000000000001"), LocalValue::Real(1e-18)),
            (Decimal, Cell::Text("$5.00"), LocalValue::Text("$5.00".into())),
            (Integer, Cell::Text("17"), LocalValue::Integer(17)),
            (Integer, Cell::Text("18446744073709551615"), LocalValue::Text("18446744073709551615".into())),
            // Text is a number where `number` reads one, in every number column alike (Q27):
            // an integer column's text as a decimal's, an exponent too.
            (Integer, Cell::Text("+17"), LocalValue::Integer(17)),
            (Integer, Cell::Text("17.0"), LocalValue::Integer(17)),
            (Integer, Cell::Text("1e3"), LocalValue::Integer(1000)),
            (Integer, Cell::Text("12.5"), LocalValue::Real(12.5)),
            (Decimal, Cell::Text("1.0e-05"), LocalValue::Real(1e-5)),
            (Decimal, Cell::Text("-1.5E+3"), LocalValue::Integer(-1500)),
            (Decimal, Cell::Text("1e400"), LocalValue::Text("1e400".into())),
            (Decimal, Cell::Text("-Infinity"), LocalValue::Text("-Infinity".into())),
            (Float, Cell::Text("0.30000000000000004"), LocalValue::Real(0.30000000000000004)),
            (Float, Cell::Text("+5"), LocalValue::Real(5.0)),
            (Bool, Cell::Text("t"), LocalValue::Integer(1)),
            (Bool, Cell::Bool(false), LocalValue::Integer(0)),
            (Text, Cell::Null, LocalValue::Null),
            (Binary, Cell::Bytes(&[1, 2]), LocalValue::Blob(&[1, 2])),
        ];
        for (kind, cell, want) in cases {
            assert_eq!(&local_value(*kind, *cell, false), want, "{kind:?} {cell:?}");
        }
        assert_eq!(local_value(Text, Cell::Text("ab  "), true), LocalValue::Text("ab".into()));
        // Too small for a normal double: one digit, but 0.0 or a rounded subnormal as a number.
        for tiny in [format!("0.{}1", "0".repeat(399)), format!("-0.{}1", "0".repeat(399)), format!("0.{}123", "0".repeat(310))] {
            assert_eq!(local_value(Decimal, Cell::Text(&tiny), false), LocalValue::Text(tiny.as_str().into()), "{tiny}");
        }
        assert_eq!(local_value(Decimal, Cell::Text(&format!("0.{}1", "0".repeat(299))), false), LocalValue::Real(1e-300));
        assert_eq!(local_value(Float, Cell::Float(f64::NAN), false), LocalValue::Text("NaN".into()));
        assert_eq!(local_value(Float, Cell::Text("NaN"), false), LocalValue::Text("NaN".into()));
        assert_eq!(local_value(Float, Cell::Text("-Infinity"), false), LocalValue::Real(f64::NEG_INFINITY));
        assert_eq!(local_value(Float, Cell::Float(f64::INFINITY), false), LocalValue::Real(f64::INFINITY));
    }

    /// Decimals of every length and scale, both signs, with leading and trailing zeros, from a
    /// fixed seed: the same each run.
    fn decimals() -> Vec<String> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut out: Vec<String> = ["0", "-0", "0.0", "+1", "1", "-1", "10.50", "0.5", "-0.5", "007", "1.000"].map(String::from).to_vec();
        for digits in 1..=40 {
            for _ in 0..14 {
                let mut d: String = (0..digits).map(|_| char::from(b'0' + next(10) as u8)).collect();
                if next(3) == 0 {
                    d.replace_range(0..1, "9");
                }
                let point = next(digits + 1) as usize;
                let mut s = String::new();
                match next(4) {
                    0 => s.push('-'),
                    1 if next(4) == 0 => s.push('+'),
                    _ => {}
                }
                if next(5) == 0 {
                    s.push_str("00");
                }
                s.push_str(&d[..point]);
                if point < d.len() {
                    s.push('.');
                    s.push_str(&d[point..]);
                }
                if next(5) == 0 && point < d.len() {
                    s.push_str("000");
                }
                out.push(s);
            }
        }
        // Around what a double holds: 15 and 16 significant digits, the ends of its normal range.
        for z in [290, 300, 307, 308, 320] {
            out.push(format!("0.{}12345", "0".repeat(z)));
            out.push(format!("12345{}", "0".repeat(z)));
        }
        out.extend(
            [
                "123456789012345", "1234567890123456", "0.123456789012345", "0.1234567890123456", "9223372036854775807", "9223372036854775808",
                "-9223372036854775808", "-9223372036854775809",
            ]
            .map(String::from),
        );
        out
    }

    /// The rule a pin keeps for exact numbers: what [`local_value`] stores is the number the
    /// server sent, never one rounded to fit (B62 turned tiny decimals into zero), and stored
    /// numbers compare as their source texts compare. A text it keeps reads back, in its
    /// [`local_exact_text`] form, as the same number and in the same order.
    #[test]
    fn local_values_are_exact_and_keep_their_order() {
        use crate::result::view::compare_cells;
        use std::cmp::Ordering;
        let values = decimals();
        let stored: Vec<LocalValue<'_>> = values.iter().map(|s| local_value(ColumnKind::Decimal, Cell::Text(s), false)).collect();
        for (s, v) in values.iter().zip(&stored) {
            let canonical = local_exact_text(s);
            match v {
                LocalValue::Integer(i) => assert_eq!(i.to_string(), canonical, "{s}"),
                LocalValue::Real(f) => assert_eq!(local_exact_text(&format!("{f}")), canonical, "{s} stored as {f:e}"),
                LocalValue::Text(t) => {
                    assert_eq!(t, s, "text is kept as sent");
                    // Kept as text only when no number holds it: not an integer SQLite holds,
                    // and more than 15 significant digits or beyond the range of normal doubles.
                    assert!(canonical.parse::<i64>().is_err(), "{s} could have been an integer");
                    let digits: String = canonical.chars().filter(char::is_ascii_digit).collect();
                    let significant = digits.trim_start_matches('0').trim_end_matches('0').len();
                    let magnitude: f64 = s.parse().unwrap();
                    assert!(significant > 15 || !magnitude.is_normal(), "{s} could have been a number");
                }
                other => panic!("{s} stored as {other:?}"),
            }
            let back = local_exact_text(&canonical);
            assert_eq!(back, canonical, "the exact form of {s} is its own exact form");
            assert_eq!(compare_cells(ColumnKind::Decimal, Cell::Text(s), Cell::Text(&canonical)), Ordering::Equal, "{s}");
        }
        let as_cell = |v: &LocalValue<'_>| match v {
            LocalValue::Integer(i) => Some(Cell::Int(*i)),
            LocalValue::Real(f) => Some(Cell::Float(*f)),
            _ => None,
        };
        for (a, va) in values.iter().zip(&stored) {
            for (b, vb) in values.iter().zip(&stored) {
                let want = compare_cells(ColumnKind::Decimal, Cell::Text(a), Cell::Text(b));
                if let (Some(x), Some(y)) = (as_cell(va), as_cell(vb)) {
                    assert_eq!(compare_cells(ColumnKind::Decimal, x, y), want, "{a} against {b}, stored as {va:?} and {vb:?}");
                }
                let (ea, eb) = (local_exact_text(a), local_exact_text(b));
                assert_eq!(compare_cells(ColumnKind::Decimal, Cell::Text(&ea), Cell::Text(&eb)), want, "{a} against {b} as exact text");
                assert_eq!(ea == eb, want == Ordering::Equal, "{a} against {b}: equal numbers, equal texts");
            }
        }
    }

    #[test]
    fn exact_texts_are_plain_and_columns_that_may_need_them() {
        for (s, want) in [
            ("12.50", "12.5"),
            ("+012.50", "12.5"),
            ("-0.0", "0"),
            ("-000", "0"),
            (".5", "0.5"),
            ("-.5", "-0.5"),
            ("5.", "5"),
            (" 7 ", "7"),
            ("12345678901234567890.1234567890", "12345678901234567890.123456789"),
            ("NaN", "NaN"),
            ("-Infinity", "-Infinity"),
            ("$5.00", "$5.00"),
            ("1e5", "1e5"),
        ] {
            assert_eq!(local_exact_text(s), want, "{s}");
        }
        use ColumnKind::*;
        assert!(local_may_need_exact(&Column::new("d", "numeric", Decimal)));
        assert!(local_may_need_exact(&Column::new("k", "bigint unsigned", Integer)));
        // A float keeps NaN as text, which sorts after every number, as in PostgreSQL.
        assert!(!local_may_need_exact(&Column::new("f", "double", Float)));
        // A SQLite expression keeps its cells' types as SQLite gave them.
        assert!(!local_may_need_exact(&Column::new("v", "", Other)));
        assert_eq!(ColumnKind::from_type_name(Engine::Sqlite, "DECIMAL TEXT"), Decimal);
    }

    /// Enums, sets, addresses and arrays are text with a collation that holds their order, and
    /// read back as text.
    #[test]
    fn ordered_types_are_text_with_their_order() {
        use crate::collate::{Collate, Order};
        use crate::driver::TextRules;
        let ci = TextRules { case: true, ..TextRules::EXACT };
        let cases = [
            (
                Column::new("m", "mood", ColumnKind::Text).with_order(Some(Order::enumeration(vec!["a".into()], TextRules::EXACT))),
                "ENUM TEXT COLLATE enum_x_61",
            ),
            // The order wins over the text rules, which it holds itself.
            (Column::new("s", "set", ColumnKind::Text).with_text(ci).with_order(Some(Order::set(vec!["a".into()], ci))), "BITSET TEXT COLLATE set_ci_61"),
            (Column::new("a", "inet", ColumnKind::Other).with_order(Some(Order::Network)), "INET TEXT COLLATE inet"),
            (Column::new("l", "_int4", ColumnKind::Other).with_order(Some(Order::array(Order::Collate(Collate::Decimal)))), "ARRAY TEXT COLLATE array_decimal"),
            (Column::new("g", "uniqueidentifier", ColumnKind::Uuid).with_order(Some(Order::Guid)), "GUID TEXT COLLATE guid"),
            (Column::new("x", "box", ColumnKind::Other).with_order(Some(Order::Box)), "BOX TEXT COLLATE box"),
            (
                Column::new("r", "int4range", ColumnKind::Other).with_order(Some(Order::range(Order::Collate(Collate::Decimal)))),
                "RANGE TEXT COLLATE range_decimal",
            ),
            (Column::new("p", "pair", ColumnKind::Other).with_order(Some(Order::record(vec![Order::Bytes]))), "RECORD TEXT COLLATE record_6_binary"),
            (Column::new("j", "jsonb", ColumnKind::Json).with_order(Some(Order::Jsonb)), "JSONB TEXT COLLATE jsonb"),
            // An element's order alone is no column's.
            (Column::new("d", "date", ColumnKind::Date).with_order(Some(Order::Collate(Collate::Date))), "DATE TEXT COLLATE date"),
        ];
        for (column, want) in cases {
            let declared = local_column_type_of(&column);
            assert_eq!(declared, want);
            let type_name = declared.split(" COLLATE ").next().unwrap();
            assert!(!ColumnKind::from_type_name(Engine::Sqlite, type_name).is_numeric(), "{type_name}");
        }
    }
}

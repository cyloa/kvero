//! MySQL's columns and values: the type names as DDL writes them, what a collation ignores, and
//! how each value of either protocol goes into a chunk.

use kvero_core::driver::{Alphabet, Forms, TextRules};
use kvero_core::result::ChunkBuilder;
use mysql_async::Value;
use mysql_async::consts::{ColumnFlags, ColumnType};

use super::float::float_text;

/// The longest a character takes in the column's character set, to turn byte lengths into
/// characters for the type name.
fn mbmaxlen(charset: u16) -> u32 {
    match charset {
        63 | 8 | 5 | 47 | 48 | 49 | 94 | 11 | 65 => 1,
        33 | 83 | 76 | 192..=215 | 223 => 3,
        1 | 28 | 87 | 24 | 86 | 19 | 84 | 13 | 88 | 95 | 96 => 2,
        _ => 4,
    }
}

/// How a column's text is stored in a chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Conv {
    Int,
    Bits,
    Bytes,
    Text,
}

/// The type's name as MySQL writes it in DDL, and how its values are stored.
pub(super) fn describe(c: &mysql_async::Column) -> (String, Conv) {
    use ColumnType as T;
    let flags = c.flags();
    let unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG);
    let binary = c.character_set() == 63;
    let len = c.column_length();
    let u = if unsigned { " unsigned" } else { "" };
    let chars = len / mbmaxlen(c.character_set());
    match c.column_type() {
        T::MYSQL_TYPE_TINY => (format!("tinyint{u}"), Conv::Int),
        T::MYSQL_TYPE_SHORT => (format!("smallint{u}"), Conv::Int),
        T::MYSQL_TYPE_INT24 => (format!("mediumint{u}"), Conv::Int),
        T::MYSQL_TYPE_LONG => (format!("int{u}"), Conv::Int),
        T::MYSQL_TYPE_LONGLONG => (format!("bigint{u}"), Conv::Int),
        T::MYSQL_TYPE_YEAR => ("year".into(), Conv::Int),
        T::MYSQL_TYPE_FLOAT => ("float".into(), Conv::Text),
        T::MYSQL_TYPE_DOUBLE => ("double".into(), Conv::Text),
        T::MYSQL_TYPE_DECIMAL | T::MYSQL_TYPE_NEWDECIMAL => {
            let scale = u32::from(c.decimals());
            let precision = len.saturating_sub(u32::from(scale > 0) + u32::from(!unsigned));
            (format!("decimal({precision},{scale}){u}"), Conv::Text)
        }
        T::MYSQL_TYPE_DATE | T::MYSQL_TYPE_NEWDATE => ("date".into(), Conv::Text),
        T::MYSQL_TYPE_TIME | T::MYSQL_TYPE_TIME2 => (with_fsp("time", c.decimals()), Conv::Text),
        T::MYSQL_TYPE_DATETIME | T::MYSQL_TYPE_DATETIME2 => (with_fsp("datetime", c.decimals()), Conv::Text),
        T::MYSQL_TYPE_TIMESTAMP | T::MYSQL_TYPE_TIMESTAMP2 => (with_fsp("timestamp", c.decimals()), Conv::Text),
        T::MYSQL_TYPE_BIT => (format!("bit({len})"), Conv::Bits),
        T::MYSQL_TYPE_JSON => ("json".into(), Conv::Text),
        T::MYSQL_TYPE_GEOMETRY => ("geometry".into(), Conv::Bytes),
        T::MYSQL_TYPE_VECTOR => ("vector".into(), Conv::Bytes),
        T::MYSQL_TYPE_NULL => ("null".into(), Conv::Text),
        T::MYSQL_TYPE_ENUM => ("enum".into(), Conv::Text),
        T::MYSQL_TYPE_SET => ("set".into(), Conv::Text),
        T::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => ("enum".into(), Conv::Text),
        T::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => ("set".into(), Conv::Text),
        T::MYSQL_TYPE_STRING if binary => (format!("binary({len})"), Conv::Bytes),
        T::MYSQL_TYPE_STRING => (format!("char({chars})"), Conv::Text),
        T::MYSQL_TYPE_VARCHAR | T::MYSQL_TYPE_VAR_STRING if binary => (format!("varbinary({len})"), Conv::Bytes),
        T::MYSQL_TYPE_VARCHAR | T::MYSQL_TYPE_VAR_STRING => (format!("varchar({chars})"), Conv::Text),
        T::MYSQL_TYPE_TINY_BLOB | T::MYSQL_TYPE_MEDIUM_BLOB | T::MYSQL_TYPE_LONG_BLOB | T::MYSQL_TYPE_BLOB => {
            let size = if binary { len } else { chars };
            let prefix = match size {
                0..=255 => "tiny",
                256..=65_535 => "",
                65_536..=16_777_215 => "medium",
                _ => "long",
            };
            if binary { (format!("{prefix}blob"), Conv::Bytes) } else { (format!("{prefix}text"), Conv::Text) }
        }
        other => (format!("{other:?}").trim_start_matches("MYSQL_TYPE_").to_lowercase(), Conv::Text),
    }
}

pub(super) fn with_fsp(base: &str, decimals: u8) -> String {
    if decimals > 0 && decimals <= 6 { format!("{base}({decimals})") } else { base.to_string() }
}

/// How a MySQL or MariaDB collation compares text, from its name and pad attribute: `_ci` ignores
/// case, `_ai` accents (and a `_ci` name that does not say `_as` does too, MySQL's rule), `_bin`
/// neither; `PAD SPACE` (MariaDB: every collation whose name has no `nopad`) ignores trailing
/// spaces. The collations of Unicode's algorithm (every Unicode character set's but `_general_`
/// and `_bin`) take every form of a letter for the letter where they ignore case, the others
/// only Greek's final `ς` ([`Forms`]). The algorithm's collations also put the letters in its
/// order, by the version their name says: `0900` (MySQL 8) and `uca1400` (MariaDB) as
/// [`Alphabet::Unicode`], `520` as [`Alphabet::Unicode520`], and the rest (`utf8mb4_unicode_ci`
/// and the language collations built on it, `utf8mb4_german2_ci`) as [`Alphabet::Unicode400`],
/// the version they have. A Unicode character set's `_general_` collations weigh a letter by its
/// capital's code point ([`Alphabet::General`]).
pub(super) fn collation_rules(name: &str, pad: Option<&str>) -> TextRules {
    let n = name.to_ascii_lowercase();
    let parts: Vec<&str> = n.split('_').collect();
    let has = |p: &str| parts.contains(&p);
    let case = has("ci");
    let accents = if has("ai") {
        true
    } else if has("as") {
        false
    } else {
        case
    };
    let trailing_spaces = match pad {
        Some(p) => p.eq_ignore_ascii_case("PAD SPACE"),
        None => !has("nopad"),
    };
    let unicode = ["utf8", "utf8mb3", "utf8mb4", "ucs2", "utf16", "utf16le", "utf32"].contains(&parts[0]);
    let algorithm = unicode && !has("general") && !has("bin");
    let forms = if algorithm { Forms::Compatible } else { Forms::Final };
    let alphabet = match (algorithm, unicode && has("general")) {
        (true, _) if has("0900") || n.contains("uca1400") => Alphabet::Unicode,
        (true, _) if has("520") => Alphabet::Unicode520,
        (true, _) => Alphabet::Unicode400,
        (false, true) => Alphabet::General,
        (false, false) => Alphabet::CodePoint,
    };
    TextRules { case, accents, trailing_spaces, forms, alphabet, ..TextRules::EXACT }
}

pub(super) fn push_value(b: &mut ChunkBuilder, conv: Conv, v: Option<&Value>) {
    let bytes = match v {
        None | Some(Value::NULL) => return b.push_null(),
        Some(Value::Bytes(bytes)) => bytes.as_slice(),
        Some(other) => {
            // The text protocol only sends bytes; anything else is shown as MySQL would quote it.
            return b.push_text(&other.as_sql(true));
        }
    };
    match conv {
        Conv::Bytes => b.push_bytes(bytes),
        Conv::Bits => {
            if bytes.len() <= 8 {
                let v = bytes.iter().fold(0u64, |acc, &x| (acc << 8) | u64::from(x));
                // `bit(64)` holds more than an i64: shown as its unsigned number, as a
                // `bigint unsigned` is.
                match i64::try_from(v) {
                    Ok(i) => b.push_i64(i),
                    Err(_) => b.push_text(&v.to_string()),
                }
            } else {
                b.push_bytes(bytes)
            }
        }
        Conv::Int | Conv::Text => match std::str::from_utf8(bytes) {
            Ok(s) => match (conv, s.parse::<i64>()) {
                (Conv::Int, Ok(i)) => b.push_i64(i),
                _ => b.push_text(s),
            },
            Err(_) => b.push_bytes(bytes),
        },
    }
}

/// A value of the binary protocol, written as the text protocol sends it: dates and times in
/// the column's precision, floats as [`float_text`] writes them. `column` is the result column's
/// type and decimals; `mariadb` says whether the server is MariaDB.
pub(super) fn push_binary(b: &mut ChunkBuilder, conv: Conv, column: (ColumnType, u8), v: Option<&Value>, mariadb: bool) {
    use ColumnType as T;
    let (ty, decimals) = column;
    let frac = |us: u32| {
        let d = usize::from(decimals.min(6));
        if d == 0 { String::new() } else { format!(".{:06}", us)[..d + 1].to_string() }
    };
    match v {
        Some(Value::Int(i)) => match conv {
            Conv::Int => b.push_i64(*i),
            _ => b.push_text(&i.to_string()),
        },
        Some(Value::UInt(u)) => match (conv, i64::try_from(*u)) {
            (Conv::Int, Ok(i)) => b.push_i64(i),
            _ => b.push_text(&u.to_string()),
        },
        Some(Value::Float(f)) => b.push_text(&float_text(f64::from(*f), true, decimals, mariadb)),
        // A FLOAT column can also come as a double.
        Some(Value::Double(f)) => b.push_text(&float_text(*f, ty == T::MYSQL_TYPE_FLOAT, decimals, mariadb)),
        Some(Value::Date(y, mo, d, h, mi, sec, us)) => {
            let text = if matches!(ty, T::MYSQL_TYPE_DATE | T::MYSQL_TYPE_NEWDATE) {
                format!("{y:04}-{mo:02}-{d:02}")
            } else {
                format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{sec:02}{}", frac(*us))
            };
            b.push_text(&text);
        }
        Some(Value::Time(neg, days, h, mi, sec, us)) => {
            let hours = u64::from(*days) * 24 + u64::from(*h);
            b.push_text(&format!("{}{hours:02}:{mi:02}:{sec:02}{}", if *neg { "-" } else { "" }, frac(*us)));
        }
        other => push_value(b, conv, other),
    }
}

/// A value of a helper query's row as text, lossily: names after `SET NAMES latin1` need not be
/// UTF-8.
pub(super) fn text_of(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::Bytes(b)) => Some(String::from_utf8_lossy(b).into_owned()),
        Some(Value::NULL) | None => None,
        Some(other) => Some(other.as_sql(true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A collation of Unicode's algorithm gets the letters' order of the version its name says.
    #[test]
    fn the_algorithms_version_by_the_collations_name() {
        for (name, alphabet) in [
            ("utf8mb4_0900_ai_ci", Alphabet::Unicode),
            ("utf8mb4_de_pb_0900_as_cs", Alphabet::Unicode),
            ("utf8mb4_uca1400_ai_ci", Alphabet::Unicode),
            ("utf8mb4_uca1400_swedish_nopad_ai_ci", Alphabet::Unicode),
            ("utf8mb4_unicode_520_ci", Alphabet::Unicode520),
            ("utf8mb4_unicode_520_nopad_ci", Alphabet::Unicode520),
            ("utf8mb4_unicode_ci", Alphabet::Unicode400),
            ("utf8_unicode_ci", Alphabet::Unicode400),
            ("utf8mb4_german2_ci", Alphabet::Unicode400),
            ("utf8mb4_general_ci", Alphabet::General),
            ("utf8mb4_bin", Alphabet::CodePoint),
            ("latin1_swedish_ci", Alphabet::CodePoint),
        ] {
            assert_eq!(collation_rules(name, None).alphabet, alphabet, "{name}");
        }
        assert!(collation_rules("utf8mb4_unicode_ci", Some("PAD SPACE")).trailing_spaces);
    }

    /// B53: doubles and floats of the binary protocol are written as the text protocol writes
    /// them. The expected texts are what MySQL 8.4 and MariaDB 11 sent over the text protocol for
    /// the same values.
    #[test]
    fn binary_floats_read_as_text_would() {
        use ColumnType as T;
        let text = |ty: ColumnType, decimals: u8, v: Value, mariadb: bool| {
            let mut b = ChunkBuilder::new(1);
            push_binary(&mut b, Conv::Text, (ty, decimals), Some(&v), mariadb);
            b.end_row();
            let c = b.take().unwrap();
            let kvero_core::value::Cell::Text(t) = c.cell(0, 0) else { panic!("{v:?} is not text") };
            t.to_string()
        };
        let doubles: &[(f64, &str)] = &[
            (1e300, "1e300"),
            (1e-7, "0.0000001"),
            (-1e-7, "-0.0000001"),
            (0.1, "0.1"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1e14, "100000000000000"),
            (1e15, "1e15"),
            (1e16, "1e16"),
            (1e21, "1e21"),
            (1e22, "1e22"),
            (9999999999999998.0, "9.999999999999998e15"),
            (1234567890123456.7, "1234567890123456.8"),
            (123456789012345.67, "123456789012345.67"),
            (123456789012345678.0, "1.2345678901234568e17"),
            (-1.2345678901234567e16, "-1.2345678901234568e16"),
            (1.2345678901234567e-5, "0.000012345678901234568"),
            (1.2345678901234567e-15, "0.0000000000000012345678901234568"),
            (1e-14, "0.00000000000001"),
            (1e-15, "0.000000000000001"),
            (1.5e-15, "0.0000000000000015"),
            (1.5e-16, "1.5e-16"),
            (2e-300, "2e-300"),
            (f64::MAX, "1.7976931348623157e308"),
            (5e-324, "5e-324"),
            (1.0 / 3.0, "0.3333333333333333"),
            (0.0, "0"),
            (-2.5, "-2.5"),
            (100.0, "100"),
            (1234567.125, "1234567.125"),
        ];
        for (v, want) in doubles {
            assert_eq!(text(T::MYSQL_TYPE_DOUBLE, 31, Value::Double(*v), false), *want, "double {v:e}");
            assert_eq!(text(T::MYSQL_TYPE_DOUBLE, 31, Value::Double(*v), true), *want, "double {v:e} on MariaDB");
        }
        assert_eq!(text(T::MYSQL_TYPE_DOUBLE, 31, Value::Double(-0.0), false), "-0");
        assert_eq!(text(T::MYSQL_TYPE_DOUBLE, 31, Value::Double(-0.0), true), "0");

        // FLOAT keeps 6 significant digits, ties to even.
        let floats: &[(f32, &str)] = &[
            (1e30, "1e30"),
            (1e-7, "0.0000001"),
            (0.1, "0.1"),
            (1e15, "1e15"),
            (1.234_567_8, "1.23457"),
            (-1.234_567_8e-7, "-0.000000123457"),
            (123_456_789.0, "123457000"),
            (3.40282e38, "3.40282e38"),
            (1.175_494_4e-38, "1.17549e-38"),
            (16_777_217.0, "16777200"),
            (1_234_567.0, "1234570"),
            (0.000_123_456, "0.000123456"),
            (std::f32::consts::PI, "3.14159"),
            (12345.67, "12345.7"),
            (1e-45, "1.4013e-45"),
            (0.000_012_345_67, "0.0000123457"),
            (1_234_565.0, "1234560"),
            (1_234_575.0, "1234580"),
            (999_999.5, "1000000"),
            (1234.565, "1234.56"),
            (4.35, "4.35"),
            (-2.5, "-2.5"),
        ];
        for (v, want) in floats {
            assert_eq!(text(T::MYSQL_TYPE_FLOAT, 31, Value::Float(*v), false), *want, "float {v:e}");
        }
        assert_eq!(text(T::MYSQL_TYPE_FLOAT, 31, Value::Double(f64::from(1.234_567_8f32)), false), "1.23457");

        // Fixed decimals (`double(10,2)`, `float(7,3)`): exactly that many, ties to even.
        let fixed: &[(ColumnType, u8, f64, &str)] = &[
            (T::MYSQL_TYPE_DOUBLE, 2, 1.5, "1.50"),
            (T::MYSQL_TYPE_DOUBLE, 2, 2.675, "2.67"),
            (T::MYSQL_TYPE_DOUBLE, 2, -1.5, "-1.50"),
            (T::MYSQL_TYPE_DOUBLE, 2, 12345678.9, "12345678.90"),
            (T::MYSQL_TYPE_DOUBLE, 2, 0.125, "0.12"),
            (T::MYSQL_TYPE_DOUBLE, 2, 1e7, "10000000.00"),
            (T::MYSQL_TYPE_DOUBLE, 0, 2.0, "2"),
            (T::MYSQL_TYPE_FLOAT, 3, f64::from(2.25f32), "2.250"),
            (T::MYSQL_TYPE_FLOAT, 3, f64::from(0.0625f32), "0.062"),
            (T::MYSQL_TYPE_FLOAT, 3, f64::from(1234.568f32), "1234.568"),
        ];
        for (ty, decimals, v, want) in fixed {
            assert_eq!(text(*ty, *decimals, Value::Double(*v), false), *want, "{v} with {decimals} decimals");
        }
        assert_eq!(text(T::MYSQL_TYPE_FLOAT, 3, Value::Float(4.35), false), "4.350");
    }

    #[test]
    fn bit_64_with_the_high_bit_is_not_negative() {
        let mut b = ChunkBuilder::new(2);
        push_value(&mut b, Conv::Bits, Some(&Value::Bytes(vec![0xff; 8])));
        push_value(&mut b, Conv::Bits, Some(&Value::Bytes(vec![0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff])));
        b.end_row();
        let c = b.take().unwrap();
        assert_eq!(c.cell(0, 0), kvero_core::value::Cell::Text("18446744073709551615"));
        assert_eq!(c.cell(0, 1), kvero_core::value::Cell::Int(i64::MAX));
    }
}

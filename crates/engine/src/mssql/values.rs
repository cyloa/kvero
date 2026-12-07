//! SQL Server's columns and values: the type names as DDL writes them, what a collation ignores,
//! and each value decoded into the cell encoding, dates and numbers as their exact text.

use kvero_core::driver::{Alphabet, TextRules};
use kvero_core::result::ChunkBuilder;
use kvero_platform::time::civil_from_days;
use tiberius::{ColumnData, FixedLenType, MetaDataColumn, TypeInfo, VarLenType};

/// The type's name as SQL Server writes it in DDL, from the result metadata.
pub(super) fn type_name(c: &MetaDataColumn<'_>) -> String {
    match &c.base.ty {
        TypeInfo::FixedLen(t) => match t {
            FixedLenType::Null => "null",
            FixedLenType::Int1 => "tinyint",
            FixedLenType::Bit => "bit",
            FixedLenType::Int2 => "smallint",
            FixedLenType::Int4 => "int",
            FixedLenType::Int8 => "bigint",
            FixedLenType::Datetime4 => "smalldatetime",
            FixedLenType::Datetime => "datetime",
            FixedLenType::Float4 => "real",
            FixedLenType::Float8 => "float",
            FixedLenType::Money => "money",
            FixedLenType::Money4 => "smallmoney",
        }
        .to_string(),
        TypeInfo::VarLenSized(ctx) => {
            let len = ctx.len();
            let sized = |name: &str, chars: usize| {
                if len == 0xffff { format!("{name}(max)") } else { format!("{name}({chars})") }
            };
            match ctx.r#type() {
                VarLenType::Intn => match len {
                    1 => "tinyint",
                    2 => "smallint",
                    8 => "bigint",
                    _ => "int",
                }
                .to_string(),
                VarLenType::Bitn => "bit".to_string(),
                VarLenType::Floatn => if len == 4 { "real" } else { "float" }.to_string(),
                VarLenType::Money => if len == 4 { "smallmoney" } else { "money" }.to_string(),
                VarLenType::Datetimen => if len == 4 { "smalldatetime" } else { "datetime" }.to_string(),
                VarLenType::Guid => "uniqueidentifier".to_string(),
                VarLenType::Daten => "date".to_string(),
                VarLenType::Timen => format!("time({len})"),
                VarLenType::Datetime2 => format!("datetime2({len})"),
                VarLenType::DatetimeOffsetn => format!("datetimeoffset({len})"),
                VarLenType::BigVarChar => sized("varchar", len),
                VarLenType::BigChar => sized("char", len),
                VarLenType::NVarchar => sized("nvarchar", len / 2),
                VarLenType::NChar => sized("nchar", len / 2),
                VarLenType::BigVarBin => sized("varbinary", len),
                VarLenType::BigBinary => sized("binary", len),
                VarLenType::Text => "text".to_string(),
                VarLenType::NText => "ntext".to_string(),
                VarLenType::Image => "image".to_string(),
                VarLenType::Xml => "xml".to_string(),
                VarLenType::SSVariant => "sql_variant".to_string(),
                VarLenType::Udt => "udt".to_string(),
                other => format!("{other:?}").to_lowercase(),
            }
        }
        TypeInfo::VarLenSizedPrecision { ty, precision, scale, .. } => {
            let name = if matches!(ty, VarLenType::Numericn) { "numeric" } else { "decimal" };
            format!("{name}({precision},{scale})")
        }
        TypeInfo::Xml { .. } => "xml".to_string(),
        TypeInfo::Udt(u) => u.type_name.clone(),
    }
}

/// How SQL Server compares a text column, from its collation in the result metadata. Every
/// collation ignores trailing spaces in comparisons. A Windows collation says in its flags what
/// it ignores; a SQL collation (`SQL_Latin1_General_CP1_CI_AS`, the default) only by its sort id,
/// which these are read from (`sys.fn_helpcollations()`: `CI_AI` and `CI_AS` ids; every other is
/// case- and accent-sensitive or binary). The letters go in the order of its `_100_` collations
/// ([`Alphabet::Windows`]), also for the older ones, which ignore the letters their tables lack.
pub(super) fn text_rules_of(c: &MetaDataColumn<'_>) -> TextRules {
    let TypeInfo::VarLenSized(ctx) = &c.base.ty else { return TextRules::EXACT };
    let Some(collation) = ctx.collation() else { return TextRules::EXACT };
    let (case, accents) = match collation.sort_id() {
        0 => {
            let info = collation.info();
            let binary = info & (0b11 << 24) != 0;
            (!binary && info & (1 << 20) != 0, !binary && info & (1 << 21) != 0)
        }
        34 | 44 | 54 | 57 | 124 => (true, true),
        32
        | 33
        | 42
        | 43
        | 49
        | 52
        | 53
        | 56
        | 58
        | 60
        | 61
        | 82
        | 84
        | 86
        | 88
        | 90
        | 92
        | 94
        | 96
        | 106
        | 108
        | 114
        | 130
        | 138
        | 146
        | 154
        | 156
        | 158
        | 160
        | 183..=186 => (true, false),
        _ => (false, false),
    };
    TextRules { case, accents, trailing_spaces: true, alphabet: Alphabet::Windows, ..TextRules::EXACT }
}

/// Days from 0001-01-01 (TDS `date`) to 1970-01-01.
const DAYS_0001_TO_1970: i64 = 719_162;
/// Days from 1900-01-01 (TDS `datetime`) to 1970-01-01.
const DAYS_1900_TO_1970: i64 = 25_567;

fn push_date(out: &mut String, unix_days: i64) {
    let (y, m, d) = civil_from_days(i128::from(unix_days));
    out.push_str(&format!("{y:04}-{m:02}-{d:02}"));
}

/// `HH:MM:SS` and, for a scale above 0, that many digits of the fraction.
fn push_time(out: &mut String, increments: u64, scale: u8) {
    let unit = 10u64.pow(u32::from(scale));
    let secs = increments / unit;
    out.push_str(&format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60));
    if scale > 0 {
        out.push_str(&format!(".{:0width$}", increments % unit, width = scale as usize));
    }
}

/// A decimal's exact text from its unscaled value.
fn numeric_text(value: i128, scale: u8) -> String {
    let digits = value.unsigned_abs().to_string();
    let scale = scale as usize;
    let mut s = String::with_capacity(digits.len() + 3);
    if value < 0 {
        s.push('-');
    }
    if scale == 0 {
        s.push_str(&digits);
    } else if digits.len() > scale {
        s.push_str(&digits[..digits.len() - scale]);
        s.push('.');
        s.push_str(&digits[digits.len() - scale..]);
    } else {
        s.push_str("0.");
        s.extend(std::iter::repeat_n('0', scale - digits.len()));
        s.push_str(&digits);
    }
    s
}

/// A value as text, the way SQL Server Management Studio shows it; `None` for NULL and for
/// values that go into a cell as numbers or bytes (see [`push_cell`]).
fn exact_text(d: &ColumnData<'_>) -> Option<String> {
    let mut s = String::new();
    match d {
        ColumnData::Numeric(Some(n)) => return Some(numeric_text(n.value(), n.scale())),
        ColumnData::Guid(Some(g)) => return Some(g.hyphenated().to_string().to_uppercase()),
        ColumnData::DateTime(Some(dt)) => {
            push_date(&mut s, i64::from(dt.days()) - DAYS_1900_TO_1970);
            s.push(' ');
            // 1/300 s ticks; milliseconds rounded as SQL Server shows them (.000, .003, .007).
            let ticks = u64::from(dt.seconds_fragments());
            let ms = (ticks % 300 * 10 + 1) / 3;
            push_time(&mut s, ticks / 300 * 1000 + ms, 3);
        }
        ColumnData::SmallDateTime(Some(dt)) => {
            push_date(&mut s, i64::from(dt.days()) - DAYS_1900_TO_1970);
            s.push(' ');
            push_time(&mut s, u64::from(dt.seconds_fragments()) * 60, 0);
        }
        ColumnData::Date(Some(d)) => push_date(&mut s, i64::from(d.days()) - DAYS_0001_TO_1970),
        ColumnData::Time(Some(t)) => push_time(&mut s, t.increments(), t.scale()),
        ColumnData::DateTime2(Some(dt)) => {
            push_date(&mut s, i64::from(dt.date().days()) - DAYS_0001_TO_1970);
            s.push(' ');
            push_time(&mut s, dt.time().increments(), dt.time().scale());
        }
        ColumnData::DateTimeOffset(Some(dto)) => {
            // Sent as UTC plus the offset; shown in the offset's own time, as written.
            let dt = dto.datetime2();
            let scale = dt.time().scale();
            let unit = 10i64.pow(u32::from(scale));
            let day = 86_400 * unit;
            let offset = i64::from(dto.offset());
            let total = (i64::from(dt.date().days()) - DAYS_0001_TO_1970) * day + dt.time().increments() as i64 + offset * 60 * unit;
            push_date(&mut s, total.div_euclid(day));
            s.push(' ');
            push_time(&mut s, total.rem_euclid(day) as u64, scale);
            let sign = if offset < 0 { '-' } else { '+' };
            s.push_str(&format!(" {sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60));
        }
        ColumnData::Xml(Some(x)) => return Some(x.to_string()),
        ColumnData::String(Some(t)) => return Some(t.to_string()),
        _ => return None,
    }
    Some(s)
}

/// A float(24) as the nearest double of its shortest text, so `0.1` stays `0.1`.
fn f32_value(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

pub(super) fn push_cell(b: &mut ChunkBuilder, d: &ColumnData<'_>) {
    match d {
        ColumnData::U8(Some(v)) => b.push_i64(i64::from(*v)),
        ColumnData::I16(Some(v)) => b.push_i64(i64::from(*v)),
        ColumnData::I32(Some(v)) => b.push_i64(i64::from(*v)),
        ColumnData::I64(Some(v)) => b.push_i64(*v),
        ColumnData::F32(Some(v)) => b.push_f64(f32_value(*v)),
        ColumnData::F64(Some(v)) => b.push_f64(*v),
        ColumnData::Bit(Some(v)) => b.push_bool(*v),
        ColumnData::Binary(Some(v)) => b.push_bytes(v),
        other => match exact_text(other) {
            Some(t) => b.push_text(&t),
            None => b.push_null(),
        },
    }
}

/// A value as plain text, for the schema queries.
pub(super) fn plain_text(d: &ColumnData<'_>) -> Option<String> {
    match d {
        ColumnData::U8(Some(v)) => Some(v.to_string()),
        ColumnData::I16(Some(v)) => Some(v.to_string()),
        ColumnData::I32(Some(v)) => Some(v.to_string()),
        ColumnData::I64(Some(v)) => Some(v.to_string()),
        ColumnData::Bit(Some(v)) => Some(if *v { "1" } else { "0" }.to_string()),
        other => exact_text(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_numbers_render_exactly() {
        assert_eq!(civil_from_days(i128::from(-DAYS_0001_TO_1970)), (1, 1, 1));
        assert_eq!(civil_from_days(i128::from(-DAYS_1900_TO_1970)), (1900, 1, 1));
        assert_eq!(numeric_text(1234567890, 2), "12345678.90");
        assert_eq!(numeric_text(-5, 3), "-0.005");
        assert_eq!(numeric_text(42, 0), "42");
        assert_eq!(numeric_text(0, 2), "0.00");
        let mut s = String::new();
        push_time(&mut s, 495_001_234_567, 7);
        assert_eq!(s, "13:45:00.1234567");
        let dt = ColumnData::DateTime(Some(tiberius::time::DateTime::new(45_349, 13 * 3600 * 300 + 45 * 60 * 300 + 300 + 37)));
        assert_eq!(exact_text(&dt).as_deref(), Some("2024-02-29 13:45:01.123"));
        let dt = ColumnData::DateTime(Some(tiberius::time::DateTime::new(0, 299)));
        assert_eq!(exact_text(&dt).as_deref(), Some("1900-01-01 00:00:00.997"));
        assert_eq!(f32_value(0.1), 0.1);
    }
}

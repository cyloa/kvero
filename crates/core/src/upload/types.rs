//! What each column of the temporary table is declared as (PLAN-UPLOAD section 4): the target
//! column's own type for a column matched with one, else one chosen from the Local column and
//! what it holds ([`choose`]); and what that type is to the value writer ([`Family`]).

use super::UploadColumn;
use super::measure::ColumnMeasure;
use crate::driver::{ColumnKind, Engine};

/// How the values of a column are written, by the kind of type it is declared as on the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// A whole number.
    Integer,
    /// SQL Server's `bit`, PostgreSQL's `boolean`.
    Bool,
    Float,
    /// `decimal(precision, scale)`; `None` for PostgreSQL's `numeric` and SQLite's `NUMERIC`,
    /// which take any number.
    Decimal(Option<(u32, u32)>),
    Date,
    /// A timestamp without a time zone, keeping `fraction` digits of a second (`None`: as many
    /// as written). With `utc`, a value with an offset is moved to UTC first: MySQL's `datetime`
    /// holding a timestamp with a time zone.
    Timestamp {
        fraction: Option<u8>,
        utc: bool,
    },
    /// A timestamp with an offset.
    TimestampTz {
        fraction: Option<u8>,
    },
    /// A time of day; with `duration`, MySQL's `TIME`, a signed length of up to 838 hours.
    Time {
        fraction: Option<u8>,
        duration: bool,
    },
    /// PostgreSQL's `interval`.
    Interval,
    Uuid,
    /// Bytes, at most `max` of them.
    Binary {
        max: Option<u64>,
    },
    /// Text of at most `max` of `unit`.
    Text {
        max: Option<u64>,
        unit: Unit,
    },
    Json,
    /// A type Kvero does not know (an enum, `xml`, `geometry`): a string, which the server
    /// converts as it inserts.
    Other,
}

/// What a text column's length counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Chars,
    /// SQL Server's `nchar` and `nvarchar`.
    Utf16,
    /// MySQL's `TEXT` types.
    Bytes,
}

impl Unit {
    pub fn name(self, n: u64) -> &'static str {
        match (self, n == 1) {
            (Unit::Chars, true) => "character",
            (Unit::Chars, false) => "characters",
            (Unit::Utf16, true) => "UTF-16 unit",
            (Unit::Utf16, false) => "UTF-16 units",
            (Unit::Bytes, true) => "byte",
            (Unit::Bytes, false) => "bytes",
        }
    }
}

/// A type name in lower case, its parameters apart: `NVARCHAR(MAX)` is `nvarchar` and `["max"]`,
/// `timestamp(3) with time zone` is `timestamp with time zone` and `["3"]`.
fn split_type(type_sql: &str) -> (String, Vec<String>) {
    let lower = type_sql.trim().to_ascii_lowercase();
    let (name, params) = match (lower.find('('), lower.rfind(')')) {
        (Some(open), Some(close)) if close > open => {
            let params = lower[open + 1..close].split(',').map(|p| p.trim().to_string()).collect();
            (format!("{} {}", &lower[..open], &lower[close + 1..]), params)
        }
        _ => (lower.clone(), Vec::new()),
    };
    let words: Vec<&str> = name.split_whitespace().filter(|w| !matches!(*w, "unsigned" | "signed" | "zerofill")).collect();
    (words.join(" "), params)
}

fn param(params: &[String], i: usize) -> Option<u64> {
    params.get(i).and_then(|p| p.parse().ok())
}

/// The family of a type as the target writes it, for a column whose Local values are of `source`
/// kind: the target table's own types (`format_type`, `COLUMN_TYPE`, SQL Server's catalog) and
/// the ones [`choose`] writes.
pub fn family_of(engine: Engine, type_sql: &str, source: ColumnKind) -> Family {
    let (name, params) = split_type(type_sql);
    let n = |i| param(&params, i);
    let fraction = |default: u8| Some(n(0).map_or(default, |f| f.min(9) as u8));
    let text = |unit| Family::Text { max: n(0), unit };
    let decimal = |p: u32, s: u32| Family::Decimal(Some((n(0).map_or(p, |v| v as u32), n(1).map_or(s, |v| v as u32))));
    match engine {
        Engine::Mssql => match name.as_str() {
            "bigint" | "int" | "smallint" | "tinyint" => Family::Integer,
            "bit" => Family::Bool,
            "float" | "real" => Family::Float,
            "decimal" | "numeric" | "dec" => decimal(18, 0),
            "money" => Family::Decimal(Some((19, 4))),
            "smallmoney" => Family::Decimal(Some((10, 4))),
            "date" => Family::Date,
            "datetime" => Family::Timestamp { fraction: Some(3), utc: false },
            "smalldatetime" => Family::Timestamp { fraction: Some(0), utc: false },
            "datetime2" => Family::Timestamp { fraction: fraction(7), utc: false },
            "datetimeoffset" => Family::TimestampTz { fraction: fraction(7) },
            "time" => Family::Time { fraction: fraction(7), duration: false },
            "uniqueidentifier" => Family::Uuid,
            "binary" | "varbinary" => Family::Binary { max: n(0).or(if params.is_empty() { Some(1) } else { None }) },
            "image" => Family::Binary { max: None },
            "rowversion" | "timestamp" => Family::Binary { max: Some(8) },
            "char" | "varchar" => Family::Text { max: n(0).or(if params.is_empty() { Some(1) } else { None }), unit: Unit::Chars },
            "nchar" | "nvarchar" => Family::Text { max: n(0).or(if params.is_empty() { Some(1) } else { None }), unit: Unit::Utf16 },
            "sysname" => Family::Text { max: Some(128), unit: Unit::Utf16 },
            "text" => Family::Text { max: None, unit: Unit::Chars },
            "ntext" => Family::Text { max: None, unit: Unit::Utf16 },
            _ => Family::Other,
        },
        Engine::Postgres => match name.as_str() {
            "smallint" | "integer" | "int" | "bigint" | "int2" | "int4" | "int8" => Family::Integer,
            "boolean" | "bool" => Family::Bool,
            "real" | "double precision" | "float4" | "float8" | "float" => Family::Float,
            "numeric" | "decimal" => match (n(0), n(1)) {
                (Some(p), s) => Family::Decimal(Some((p as u32, s.unwrap_or(0) as u32))),
                _ => Family::Decimal(None),
            },
            "date" => Family::Date,
            "timestamp" | "timestamp without time zone" => Family::Timestamp { fraction: fraction(6), utc: false },
            "timestamptz" | "timestamp with time zone" => Family::TimestampTz { fraction: fraction(6) },
            "time" | "time without time zone" | "timetz" | "time with time zone" => Family::Time { fraction: fraction(6), duration: false },
            "interval" => Family::Interval,
            "uuid" => Family::Uuid,
            "bytea" => Family::Binary { max: None },
            "character varying" | "varchar" | "character" | "char" | "bpchar" => {
                // `character` without a length is one character; `varchar` without one any.
                let fixed = matches!(name.as_str(), "character" | "char");
                Family::Text { max: n(0).or(if fixed { Some(1) } else { None }), unit: Unit::Chars }
            }
            "text" | "citext" | "name" => Family::Text { max: None, unit: Unit::Chars },
            "json" | "jsonb" => Family::Json,
            _ => Family::Other,
        },
        Engine::Mysql => match name.as_str() {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "year" | "bit" | "bool" | "boolean" | "serial" => Family::Integer,
            "float" | "double" | "double precision" | "real" => Family::Float,
            "decimal" | "numeric" | "dec" | "fixed" => decimal(10, 0),
            "date" => Family::Date,
            // MySQL keeps no offset: a timestamp with a time zone goes in as UTC (section 4).
            "datetime" | "timestamp" => Family::Timestamp { fraction: fraction(0), utc: source == ColumnKind::TimestampTz },
            "time" => Family::Time { fraction: fraction(0), duration: true },
            "char" | "varchar" => text(Unit::Chars),
            "tinytext" => Family::Text { max: Some(255), unit: Unit::Bytes },
            "text" => Family::Text { max: Some(65_535), unit: Unit::Bytes },
            "mediumtext" => Family::Text { max: Some(16_777_215), unit: Unit::Bytes },
            "longtext" => Family::Text { max: None, unit: Unit::Bytes },
            "binary" | "varbinary" => Family::Binary { max: n(0) },
            "tinyblob" => Family::Binary { max: Some(255) },
            "blob" => Family::Binary { max: Some(65_535) },
            "mediumblob" => Family::Binary { max: Some(16_777_215) },
            "longblob" => Family::Binary { max: None },
            "json" => Family::Json,
            _ => Family::Other,
        },
        // SQLite's type names are hints: the values go in as their kind writes them.
        Engine::Sqlite => match ColumnKind::from_type_name(Engine::Sqlite, type_sql) {
            ColumnKind::Integer | ColumnKind::Bool => Family::Integer,
            ColumnKind::Float => Family::Float,
            ColumnKind::Decimal => Family::Decimal(None),
            ColumnKind::Date => Family::Date,
            ColumnKind::Timestamp => Family::Timestamp { fraction: None, utc: false },
            ColumnKind::TimestampTz => Family::TimestampTz { fraction: None },
            ColumnKind::Time => Family::Time { fraction: None, duration: false },
            ColumnKind::Uuid => Family::Uuid,
            ColumnKind::Binary => Family::Binary { max: None },
            ColumnKind::Json => Family::Json,
            ColumnKind::Text | ColumnKind::Interval | ColumnKind::Other => Family::Text { max: None, unit: Unit::Chars },
        },
        Engine::AzureLogs => Family::Other,
    }
}

/// A type chosen for a column, and what the user is told of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub type_sql: String,
    pub note: Option<String>,
}

/// What a Local column of `kind` holds, by its declared type first; a column without one (a
/// computed value) by its values: only integers is an integer, only numbers a float, anything
/// with text is text, only blobs is binary.
fn held(kind: ColumnKind, m: &ColumnMeasure) -> ColumnKind {
    if kind != ColumnKind::Other {
        return kind;
    }
    let numbers = m.integers + m.reals;
    if m.all_null() || m.texts > 0 || (m.blobs > 0 && numbers > 0) {
        ColumnKind::Text
    } else if m.blobs > 0 {
        ColumnKind::Binary
    } else if m.reals > 0 {
        ColumnKind::Float
    } else {
        ColumnKind::Integer
    }
}

/// A type on `engine` for a Local column of `kind` that holds what `m` measured (the table of
/// PLAN-UPLOAD section 4).
pub fn choose(engine: Engine, kind: ColumnKind, m: &ColumnMeasure) -> Chosen {
    let plain = |t: &str| Chosen { type_sql: t.to_string(), note: None };
    let kind = held(kind, m);
    // The longest text, at least 1 so a column of empty texts still has a type.
    let n = m.max_bytes.max(1);
    let text = |n: u64| match engine {
        Engine::Mssql if n > 4_000 => plain("nvarchar(max)"),
        Engine::Mssql => Chosen { type_sql: format!("nvarchar({n})"), note: None },
        Engine::Mysql if n > 16_383 => plain("longtext"),
        Engine::Mysql => Chosen { type_sql: format!("varchar({n})"), note: None },
        Engine::Postgres => plain("text"),
        _ => plain("TEXT"),
    };
    match (engine, kind) {
        (Engine::Sqlite, ColumnKind::Integer | ColumnKind::Bool) => plain("INTEGER"),
        (Engine::Sqlite, ColumnKind::Float) => plain("REAL"),
        (Engine::Sqlite, ColumnKind::Decimal) => plain("NUMERIC"),
        (Engine::Sqlite, ColumnKind::Binary) => plain("BLOB"),
        (Engine::Sqlite, _) => plain("TEXT"),
        (_, ColumnKind::Integer) => plain("bigint"),
        (Engine::Mssql, ColumnKind::Float) => plain("float"),
        (Engine::Postgres, ColumnKind::Float) => plain("double precision"),
        (_, ColumnKind::Float) => plain("double"),
        (Engine::Postgres, ColumnKind::Decimal) => plain("numeric"),
        (_, ColumnKind::Decimal) => {
            let (int, frac) = (m.int_digits, m.frac_digits);
            let (most, most_scale) = if engine == Engine::Mssql { (38, 38) } else { (65, 30) };
            let p = (int + frac).max(1);
            if p > most || frac > most_scale {
                let mut t = text(n);
                t.note = Some(format!("{} digits do not fit {}'s decimal: uploaded as text", int + frac, engine.label()));
                t
            } else {
                Chosen { type_sql: format!("decimal({p},{frac})"), note: None }
            }
        }
        (Engine::Mssql, ColumnKind::Bool) => plain("bit"),
        (Engine::Postgres, ColumnKind::Bool) => plain("boolean"),
        (_, ColumnKind::Bool) => plain("tinyint(1)"),
        (_, ColumnKind::Date) => plain("date"),
        (Engine::Mssql, ColumnKind::Timestamp) => plain("datetime2(7)"),
        (Engine::Postgres, ColumnKind::Timestamp) => plain("timestamp"),
        (_, ColumnKind::Timestamp) => plain("datetime(6)"),
        (Engine::Mssql, ColumnKind::TimestampTz) => plain("datetimeoffset(7)"),
        (Engine::Postgres, ColumnKind::TimestampTz) => plain("timestamptz"),
        (_, ColumnKind::TimestampTz) => Chosen { type_sql: "datetime(6)".into(), note: Some("MySQL keeps no offset: the values go in as UTC".into()) },
        (Engine::Mssql, ColumnKind::Time) => plain("time(7)"),
        (Engine::Postgres, ColumnKind::Time) => plain("time"),
        (_, ColumnKind::Time) => plain("time(6)"),
        (Engine::Postgres, ColumnKind::Interval) => plain("interval"),
        (Engine::Mssql, ColumnKind::Uuid) => plain("uniqueidentifier"),
        (Engine::Postgres, ColumnKind::Uuid) => plain("uuid"),
        (_, ColumnKind::Uuid) => plain("char(36)"),
        (Engine::Mssql, ColumnKind::Binary) => plain("varbinary(max)"),
        (Engine::Postgres, ColumnKind::Binary) => plain("bytea"),
        (_, ColumnKind::Binary) => plain("longblob"),
        _ => text(n),
    }
}

/// Whether what `m` measured fits `type_sql` on `engine`, for the dialog to say before anything
/// is sent: `Some((what, true))` for values that cannot fit (a text longer than the column, a
/// number with more digits before the point), `Some((what, false))` for values the server
/// changes as it takes them (more digits after the point, which it rounds). A text column's
/// length is compared in its own unit where the measure tells it for certain: characters for
/// `varchar`, which `nvarchar`'s UTF-16 units are never fewer than, and UTF-8 bytes for MySQL's
/// `TEXT` types. What the measure cannot tell is left to the upload's own check.
pub fn fit_problem(engine: Engine, type_sql: &str, kind: ColumnKind, m: &ColumnMeasure) -> Option<(String, bool)> {
    let count = |n: u64, one: &str, many: &str| format!("{} {}", thousands(n), if n == 1 { one } else { many });
    let too_long = |n: u64, one: &str, many: &str| Some((format!("its longest value has {}, more than {type_sql} holds", count(n, one, many)), true));
    match family_of(engine, type_sql, kind) {
        Family::Text { max: Some(n), unit: Unit::Chars | Unit::Utf16 } if m.max_chars > n => too_long(m.max_chars, "character", "characters"),
        Family::Text { max: Some(n), unit: Unit::Bytes } if m.max_bytes > n => too_long(m.max_bytes, "byte", "bytes"),
        Family::Binary { max: Some(n) } if m.max_bytes > n => too_long(m.max_bytes, "byte", "bytes"),
        Family::Decimal(Some((p, scale))) if m.int_digits > p.saturating_sub(scale) => {
            Some((format!("a value has {} before the point, more than {type_sql} holds", count(u64::from(m.int_digits), "digit", "digits")), true))
        }
        Family::Decimal(Some((_, scale))) if m.frac_digits > scale => {
            Some((format!("values with more than {} after the point are rounded", count(u64::from(scale), "digit", "digits")), false))
        }
        _ => None,
    }
}

/// `n` with a comma between each three digits, as the dialog shows counts.
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The bytes a value of `type_sql` takes at most in a row or a key on `engine`; `None` for a
/// type kept outside the row (`max`, `TEXT`, `BLOB`), which no key may hold whole. MySQL's text
/// counts four bytes a character, as `utf8mb4` takes.
fn declared_bytes(engine: Engine, type_sql: &str) -> Option<u64> {
    let (name, params) = split_type(type_sql);
    let n = param(&params, 0);
    let unbounded = params.first().is_some_and(|p| p == "max");
    if unbounded {
        return None;
    }
    let mysql = engine == Engine::Mysql;
    Some(match name.as_str() {
        "bigint" | "float" | "double" | "double precision" | "datetime" | "money" | "datetime2" | "timestamp" => 8,
        "int" | "integer" | "real" | "smallmoney" => 4,
        "smallint" => 2,
        "tinyint" | "bit" | "bool" | "boolean" => 1,
        "date" => 3,
        "time" => 6,
        "datetimeoffset" => 10,
        "uniqueidentifier" | "uuid" => 16,
        "decimal" | "numeric" => n.map_or(9, |p| p / 2 + 1),
        "char" | "varchar" | "character" | "character varying" if mysql => n.unwrap_or(1) * 4,
        "char" | "varchar" | "binary" | "varbinary" | "character" | "character varying" => n.unwrap_or(1),
        "nchar" | "nvarchar" => n.unwrap_or(1) * 2,
        _ => return None,
    })
}

/// Whether the key columns of `columns` fit the longest key `engine` indexes: SQL Server 900
/// bytes for a clustered key, MySQL 3,072, by their declared sizes. One that does not gets no
/// primary key: the join is slower, and duplicates are not checked.
pub fn key_fits(engine: Engine, columns: &[UploadColumn]) -> bool {
    let limit = match engine {
        Engine::Mssql => 900,
        Engine::Mysql => 3_072,
        _ => return true,
    };
    let mut total = 0;
    for c in columns.iter().filter(|c| c.key) {
        match declared_bytes(engine, &c.type_sql) {
            Some(b) => total += b,
            None => return false,
        }
    }
    total <= limit
}

/// MySQL's limit of 65,535 bytes for a row's columns together (error 1118): while the
/// `varchar` columns add up beyond it, the longest one that is not a key becomes `longtext`,
/// which is kept outside the row. The names of the columns changed.
pub fn fit_mysql_row(columns: &mut [UploadColumn]) -> Vec<String> {
    const LIMIT: u64 = 65_535;
    // A value kept outside the row leaves a pointer of up to 12 bytes; a varchar its length too.
    let row_bytes = |c: &UploadColumn| match declared_bytes(Engine::Mysql, &c.type_sql) {
        Some(b) if is_varchar(&c.type_sql) => b + if b > 255 { 2 } else { 1 },
        Some(b) => b,
        None => 12,
    };
    let mut changed = Vec::new();
    loop {
        let total: u64 = columns.iter().map(row_bytes).sum::<u64>() + (columns.len() as u64).div_ceil(8);
        if total <= LIMIT {
            return changed;
        }
        let longest = columns.iter_mut().filter(|c| !c.key && is_varchar(&c.type_sql)).max_by_key(|c| declared_bytes(Engine::Mysql, &c.type_sql));
        let Some(c) = longest else { return changed };
        c.type_sql = "longtext".into();
        changed.push(c.name.clone());
    }
}

fn is_varchar(type_sql: &str) -> bool {
    matches!(split_type(type_sql).0.as_str(), "varchar" | "char" | "character varying" | "character")
}

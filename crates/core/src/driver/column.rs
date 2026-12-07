//! What a result column is: its name, its server type and what that type holds
//! ([`ColumnKind`]), and how its values compare.

use std::sync::Arc;

use super::{Engine, Language, TextRules};

/// What a column holds, as far as display, sorting, export and the Local type mapping care.
/// Drivers derive it from the server's type name with [`ColumnKind::from_type_name`] or from
/// their own type metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColumnKind {
    Integer,
    Float,
    /// Exact numbers (decimal, numeric, money), carried as the text the server sent.
    Decimal,
    Bool,
    Text,
    Date,
    Time,
    /// A timestamp without a time zone.
    Timestamp,
    /// A timestamp with a time zone or offset.
    TimestampTz,
    Interval,
    Uuid,
    Binary,
    Json,
    /// Anything else: arrays, XML, geometry, enums the driver cannot see into. Shown as text.
    Other,
}

impl ColumnKind {
    /// Numbers are right-aligned in the grid and compared numerically.
    pub fn is_numeric(self) -> bool {
        matches!(self, ColumnKind::Integer | ColumnKind::Float | ColumnKind::Decimal)
    }

    /// Classifies a server type name such as `varchar(255)`, `timestamp(3) with time zone`,
    /// `int unsigned` or `uniqueidentifier`. Unknown names are [`ColumnKind::Other`], except in
    /// SQLite, where the declared-type affinity rules apply. KQL's types have names of their own
    /// ([`kql_kind`]).
    pub fn from_type_name(engine: Engine, type_name: &str) -> ColumnKind {
        let norm = normalize_type_name(type_name);
        let t = norm.as_str();
        if engine.language() == Language::Kql {
            return kql_kind(t);
        }
        if t.ends_with("[]") || (engine == Engine::Postgres && t.starts_with('_')) {
            return ColumnKind::Other;
        }
        let kind = match t {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "int2" | "int4" | "int8" | "smallserial" | "serial" | "bigserial"
            | "serial2" | "serial4" | "serial8" | "year" | "oid" => ColumnKind::Integer,
            "bit" if engine == Engine::Mssql => ColumnKind::Bool,
            // A PostgreSQL bit string is text of 0 and 1, not a number as in MySQL.
            "bit" if engine == Engine::Postgres => ColumnKind::Other,
            "bit" => ColumnKind::Integer,
            "bool" | "boolean" => ColumnKind::Bool,
            "float" | "float4" | "float8" | "real" | "double" | "double precision" => ColumnKind::Float,
            "decimal" | "numeric" | "dec" | "fixed" | "money" | "smallmoney" | "number" => ColumnKind::Decimal,
            // Pinned columns that keep their values as text (see
            // [`crate::local::local_column_type_of`]).
            "decimal text" if engine == Engine::Sqlite => ColumnKind::Decimal,
            "date text" if engine == Engine::Sqlite => ColumnKind::Date,
            // A pinned SQL Server `uniqueidentifier`.
            "guid text" if engine == Engine::Sqlite => ColumnKind::Uuid,
            "time text" if engine == Engine::Sqlite => ColumnKind::Time,
            "timestamp text" if engine == Engine::Sqlite => ColumnKind::Timestamp,
            "timestamptz text" if engine == Engine::Sqlite => ColumnKind::TimestampTz,
            "duration text" if engine == Engine::Sqlite => ColumnKind::Interval,
            "date" => ColumnKind::Date,
            "time" | "timetz" | "time with time zone" | "time without time zone" => ColumnKind::Time,
            "timestamp" if engine == Engine::Mssql => ColumnKind::Binary,
            "timestamp" | "timestamp without time zone" | "datetime" | "datetime2" | "smalldatetime" => ColumnKind::Timestamp,
            "timestamptz" | "timestamp with time zone" | "datetimeoffset" => ColumnKind::TimestampTz,
            "interval" => ColumnKind::Interval,
            "uuid" | "uniqueidentifier" => ColumnKind::Uuid,
            "bytea" | "binary" | "varbinary" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "image" | "rowversion" => ColumnKind::Binary,
            "json" | "jsonb" => ColumnKind::Json,
            "char"
            | "varchar"
            | "character"
            | "character varying"
            | "nchar"
            | "nvarchar"
            | "national char"
            | "national character"
            | "national character varying"
            | "text"
            | "ntext"
            | "tinytext"
            | "mediumtext"
            | "longtext"
            | "citext"
            | "name"
            | "bpchar"
            | "string"
            | "clob"
            | "enum"
            | "set"
            | "sysname" => ColumnKind::Text,
            _ => ColumnKind::Other,
        };
        if kind == ColumnKind::Other && engine == Engine::Sqlite {
            return sqlite_affinity(t);
        }
        if kind == ColumnKind::Other && t.starts_with("interval") {
            return ColumnKind::Interval;
        }
        kind
    }
}

/// The kind of a KQL scalar type (PLAN-APPINSIGHTS section 5), by its name or one of its
/// aliases, lower case. A `datetime` is a UTC instant and comes as one, a `timespan` in .NET's
/// `[-][d.]hh:mm:ss[.fffffff]`, a `dynamic` as JSON text.
fn kql_kind(t: &str) -> ColumnKind {
    match t {
        "bool" | "boolean" => ColumnKind::Bool,
        "int" | "long" => ColumnKind::Integer,
        "real" | "double" => ColumnKind::Float,
        "decimal" => ColumnKind::Decimal,
        "string" => ColumnKind::Text,
        "guid" | "uuid" | "uniqueid" => ColumnKind::Uuid,
        "datetime" | "date" => ColumnKind::TimestampTz,
        "timespan" | "time" => ColumnKind::Interval,
        "dynamic" => ColumnKind::Json,
        _ => ColumnKind::Other,
    }
}

/// Lower case, parameters such as `(255)` removed, `unsigned`/`zerofill` dropped, spaces collapsed.
fn normalize_type_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0u32;
    for c in name.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ => out.extend(c.to_lowercase()),
        }
    }
    let words: Vec<&str> = out.split_whitespace().filter(|w| !matches!(*w, "unsigned" | "signed" | "zerofill")).collect();
    words.join(" ")
}

/// SQLite's rules for a declared type it does not name exactly (section 3.1 of its type docs).
fn sqlite_affinity(t: &str) -> ColumnKind {
    if t.is_empty() {
        ColumnKind::Other
    } else if t.contains("int") {
        ColumnKind::Integer
    } else if t.contains("char") || t.contains("clob") || t.contains("text") {
        ColumnKind::Text
    } else if t.contains("blob") {
        ColumnKind::Binary
    } else if t.contains("real") || t.contains("floa") || t.contains("doub") {
        ColumnKind::Float
    } else if t.contains("bool") {
        ColumnKind::Bool
    } else if t.contains("date") || t.contains("time") {
        ColumnKind::Timestamp
    } else {
        ColumnKind::Decimal
    }
}

/// One column of a result set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// The type as the server names it, shown in the column header tooltip.
    pub type_name: String,
    pub kind: ColumnKind,
    /// How the server compares the column's text, so that a pin compares it alike.
    pub text: TextRules,
    /// For a type whose order its text does not tell (an enum, an address, an array), how the
    /// server orders its values, so that a pin compares them alike ([`crate::collate::Order`]).
    pub order: Option<crate::collate::Order>,
    /// Where the schema defines what the result's metadata does not say of the column (an
    /// enum's values, a MySQL table column's collation, a SQL Server alias type's name): the
    /// engine asks there once the result has begun, and the column takes the answer
    /// ([`FromSchema`]). None for every other column.
    pub schema_source: Option<SchemaSource>,
}

/// What defines, in the schema, what a result column's metadata leaves out
/// ([`Column::schema_source`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SchemaSource {
    /// A PostgreSQL type by its oid, one the driver does not know by its id: an enum, a domain
    /// or an array over one, or a type created after the session started.
    PostgresType(u32),
    /// A MySQL table column, which `information_schema.COLUMNS` defines: its schema, table and
    /// column as the result metadata names them (`org_table`, `org_name`). Its collation is
    /// its own, where the result reports the connection's; an `ENUM` or `SET` (`enumerated`)
    /// also lists its values there.
    MysqlColumn { schema: String, table: String, column: String, enumerated: bool },
    /// A SQL Server column of an alias type (`CREATE TYPE dbo.Phone FROM varchar(20)`), whose
    /// id (`user_type`) the result carries without the database it belongs to. The server
    /// describes `statement`, the batch's one `SELECT`, in `database`, where the tab ran it,
    /// and names the type's database too.
    MssqlAlias { database: String, statement: Arc<str>, user_type: u32 },
}

impl SchemaSource {
    /// Whether the result grid has a use for the answer: an order to sort by or a type name to
    /// show. A MySQL text column's collation serves a pin alone, and the grid does not ask.
    pub fn serves_grid(&self) -> bool {
        !matches!(self, SchemaSource::MysqlColumn { enumerated: false, .. })
    }

    /// Whether a pin has a use for the answer: an order or text rules to compare by. A type's
    /// name is only shown, and a pin does not ask for it.
    pub fn serves_pin(&self) -> bool {
        !matches!(self, SchemaSource::MssqlAlias { .. })
    }
}

/// What the schema says of a result column that the result does not ([`SchemaSource`]); None
/// keeps what the column has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FromSchema {
    /// How its values are ordered ([`Column::order`]).
    pub order: Option<crate::collate::Order>,
    /// How its text compares ([`Column::text`]).
    pub text: Option<TextRules>,
    /// Its type's name, to show ([`Column::type_name`]).
    pub type_name: Option<String>,
}

impl Column {
    pub fn new(name: impl Into<String>, type_name: impl Into<String>, kind: ColumnKind) -> Column {
        Column { name: name.into(), type_name: type_name.into(), kind, text: TextRules::EXACT, order: None, schema_source: None }
    }

    pub fn with_order(mut self, order: Option<crate::collate::Order>) -> Column {
        self.order = order;
        self
    }

    pub fn with_schema_source(mut self, source: Option<SchemaSource>) -> Column {
        self.schema_source = source;
        self
    }

    pub fn with_text(mut self, text: TextRules) -> Column {
        self.text = text;
        self
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_classify() {
        use ColumnKind::*;
        let cases: &[(Engine, &str, ColumnKind)] = &[
            (Engine::Postgres, "int4", Integer),
            (Engine::Postgres, "character varying(20)", Text),
            (Engine::Postgres, "timestamp(3) with time zone", TimestampTz),
            (Engine::Postgres, "timestamp without time zone", Timestamp),
            (Engine::Postgres, "numeric(10,2)", Decimal),
            (Engine::Postgres, "uuid", Uuid),
            (Engine::Postgres, "jsonb", Json),
            (Engine::Postgres, "_int4", Other),
            (Engine::Postgres, "integer[]", Other),
            (Engine::Postgres, "interval day to second", Interval),
            (Engine::Mssql, "bit", Bool),
            (Engine::Mssql, "uniqueidentifier", Uuid),
            (Engine::Mssql, "timestamp", Binary),
            (Engine::Mssql, "datetimeoffset(7)", TimestampTz),
            (Engine::Mssql, "NVARCHAR(MAX)", Text),
            (Engine::Mssql, "money", Decimal),
            (Engine::Mysql, "int(11) unsigned", Integer),
            (Engine::Mysql, "bit(1)", Integer),
            (Engine::Mysql, "double", Float),
            (Engine::Mysql, "longblob", Binary),
            (Engine::Mysql, "geometry", Other),
            (Engine::Sqlite, "VARCHAR(10)", Text),
            (Engine::Sqlite, "BIGINT", Integer),
            (Engine::Sqlite, "UNSIGNED BIG INT", Integer),
            // SQLite's rules look for "INT" first, so this really is an integer column there.
            (Engine::Sqlite, "FLOATING POINT", Integer),
            (Engine::Sqlite, "DOUBLE VALUE", Float),
            (Engine::Sqlite, "", Other),
            (Engine::Sqlite, "WHATEVER", Decimal),
            (Engine::AzureLogs, "bool", Bool),
            (Engine::AzureLogs, "int", Integer),
            (Engine::AzureLogs, "long", Integer),
            (Engine::AzureLogs, "real", Float),
            (Engine::AzureLogs, "decimal", Decimal),
            (Engine::AzureLogs, "string", Text),
            (Engine::AzureLogs, "guid", Uuid),
            (Engine::AzureLogs, "datetime", TimestampTz),
            (Engine::AzureLogs, "timespan", Interval),
            (Engine::AzureLogs, "dynamic", Json),
            (Engine::AzureLogs, "varchar", Other),
            (Engine::AzureLogs, "timestamp", Other),
        ];
        for (d, name, want) in cases {
            assert_eq!(ColumnKind::from_type_name(*d, name), *want, "{d:?} {name}");
        }
    }

    /// A PostgreSQL bit string is text of 0 and 1, with or without its length, also as the
    /// schema's `format_type` names it (B29); in MySQL a `bit` is a number, in SQL Server a flag.
    #[test]
    fn postgres_bit_strings_are_not_numbers() {
        for name in ["bit", "bit(8)", "bit varying(4)", "varbit"] {
            assert_eq!(ColumnKind::from_type_name(Engine::Postgres, name), ColumnKind::Other, "{name}");
        }
        assert_eq!(ColumnKind::from_type_name(Engine::Mysql, "bit(8)"), ColumnKind::Integer);
        assert_eq!(ColumnKind::from_type_name(Engine::Mssql, "bit"), ColumnKind::Bool);
    }
}

//! Rows from Local into a temporary table of a server's session (PLAN-UPLOAD): what the engine's
//! upload and the VALUES copy need that is plain data, tested without a server.
//!
//! - [`measure`]: the one Local query that measures the source copy (rows, storage classes,
//!   lengths, digits), which the dialog shows and the type choice reads.
//! - [`types`]: what a column is declared as on the target, chosen from the Local column and
//!   its measure, or read from the target table's column it is matched with, and how its values
//!   are written ([`Family`]).
//! - [`write`]: each value written for its column's type, as a literal or in `COPY`'s text form,
//!   with what the type cannot hold refused before anything is sent.
//! - [`table`]: the statements around the rows: `CREATE`, the `INSERT` batches, the key after the
//!   rows, the duplicates, `ANALYZE`, `DROP`, and the catalog questions the upload asks the
//!   session (the name, the target table's columns, the session's settings).
//! - [`values`]: the VALUES table for the clipboard (PLAN-UPLOAD section 8).
//! - [`statement`]: the block of statements written into the target's editor (U4).

pub mod measure;
pub mod statement;
pub mod table;
pub mod types;
pub mod values;
pub mod write;

use crate::driver::{ColumnKind, Engine};
use crate::sql::{self, Backslash};

pub use measure::{ColumnMeasure, FRAC_DIGITS_FUNCTION, INT_DIGITS_FUNCTION, Measure, digits};
pub use types::{Chosen, Family, Unit, choose, family_of, fit_mysql_row, fit_problem, key_fits};
pub use write::{Fill, Loaded, Refused, RowText, Rows};

/// How a server reads the literals the upload and the VALUES copy write: its SQL dialect and the
/// settings that change a literal's meaning or a statement's form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Dialect {
    pub dialect: sql::Dialect,
    /// How a MySQL session reads a backslash in a string.
    pub backslash: Backslash,
    /// MySQL 8.0.19 and later (not MariaDB): `VALUES ROW(…)` makes a table.
    pub row_values: bool,
    /// MySQL, known not to be MariaDB: its `JSON` is a type of its own, which compares a string
    /// as a JSON string rather than as a document (MariaDB's is text).
    pub json_type: bool,
}

impl Dialect {
    /// The dialect of `dialect` with nothing known of the session.
    pub fn of(dialect: sql::Dialect) -> Dialect {
        Dialect { dialect, backslash: Backslash::Unknown, row_values: false, json_type: false }
    }

    /// The dialect of a session of `dialect` whose server says it is `version`: for MySQL,
    /// whether it has `VALUES ROW(…)` (8.0.19 and later; never MariaDB), and whether it is MySQL
    /// and not MariaDB.
    pub fn for_server(dialect: sql::Dialect, version: Option<&str>) -> Dialect {
        let mysql = dialect == sql::Dialect::Mysql;
        Dialect {
            row_values: mysql && version.is_some_and(has_row_values),
            json_type: mysql && version.is_some_and(|v| !v.to_ascii_lowercase().contains("mariadb")),
            ..Dialect::of(dialect)
        }
    }

    /// The engine of this dialect.
    pub fn engine(&self) -> Engine {
        self.dialect.engine()
    }

    /// How an upload's rows go into its table: PostgreSQL's `COPY` (PLAN-UPLOAD section 3),
    /// SQL Server's bulk load (PLAN-UPLOAD U5), `INSERT`s elsewhere.
    pub fn fill(&self) -> Fill {
        match self.dialect {
            sql::Dialect::Postgres => Fill::Copy,
            sql::Dialect::Mssql => Fill::Load,
            sql::Dialect::Mysql | sql::Dialect::Sqlite => Fill::Insert,
        }
    }

    /// Whether a warning of an upload's `INSERT` means it failed: MySQL, outside a strict
    /// `sql_mode`, changes a value its column cannot take to one it can and only warns, so the
    /// rows are in, changed. The others refuse such a value, or (SQLite) keep it as it came.
    pub fn warnings_fail(&self) -> bool {
        self.dialect == sql::Dialect::Mysql
    }
}

/// Whether a MySQL server of `version` makes a table of `VALUES ROW(…)`: MySQL 8.0.19 and later,
/// not MariaDB, which writes its name into the version.
fn has_row_values(version: &str) -> bool {
    if version.to_ascii_lowercase().contains("mariadb") {
        return false;
    }
    let mut parts = version.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse::<u32>().unwrap_or(0));
    let v = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    v >= (8, 0, 19)
}

/// One column of the temporary table: its name there, where its values come from, what it is
/// declared as, and whether it is part of the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadColumn {
    /// The name in the temporary table.
    pub name: String,
    /// The source column's place in the Local copy.
    pub source: usize,
    /// What the source column holds in Local, which reads its cells ([`crate::value::number`]).
    pub kind: ColumnKind,
    /// The type it is declared as on the target, as the target writes it (`nvarchar(40)`,
    /// `numeric(10,2)`, `public.mood`).
    pub type_sql: String,
    /// The target column's collation, as the server names it, for a column matched with one;
    /// `None` for the default (SQL Server's text columns then take `DATABASE_DEFAULT`).
    pub collation: Option<String>,
    /// It identifies a target row: `NOT NULL`, and part of the key added after the rows.
    pub key: bool,
}

impl UploadColumn {
    /// How its values are written on `engine`, by its declared type ([`family_of`]).
    pub fn family(&self, engine: Engine) -> Family {
        family_of(engine, &self.type_sql, self.kind)
    }
}

/// The most rows and bytes of one `INSERT` batch: SQL Server takes at most 1,000 rows in a
/// `VALUES` list (error 10738), and a batch of about a megabyte keeps each round trip short
/// without making it many. MySQL's batches also stay under the session's `max_allowed_packet`.
pub const BATCH_ROWS: usize = 1_000;
pub const BATCH_BYTES: usize = 1 << 20;

/// The most columns an upload takes: the measure query reads eleven values per column, and
/// SQLite's results stop at 2,000 columns.
pub const MAX_COLUMNS: usize = 180;

/// Above this many rows or bytes the dialog asks once more: a server's temporary space is shared
/// with everyone on it.
pub const LARGE_ROWS: u64 = 1_000_000;
pub const LARGE_BYTES: u64 = 100 << 20;

/// The prefix of the source copies in Local's scratch file, which the schema tree leaves out as
/// it leaves out the pins' staging tables.
pub const COPY_PREFIX: &str = "_kvero_upload_tmp_";

/// Why `name` will not do as a temporary table's name on `engine`, or `None`: it must be a plain
/// identifier the user's statements can write without quotes, as they will name it in their own
/// SQL; in PostgreSQL in lower case, which an unquoted name folds to.
pub fn name_problem(engine: Engine, name: &str) -> Option<&'static str> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return Some("a name is needed") };
    if !(first.is_ascii_alphabetic() || first == '_') || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some("letters, digits and _ only, not starting with a digit");
    }
    if name.len() > 60 {
        return Some("at most 60 characters");
    }
    if name.to_ascii_lowercase().starts_with("_kvero") {
        return Some("this name is reserved");
    }
    if engine == Engine::Postgres && name.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some("lower case: PostgreSQL folds an unquoted name to it");
    }
    if engine.quote_ident(name) != name {
        return Some("a reserved word; choose another name");
    }
    None
}

/// The name as the user's statements write it on `engine`: SQL Server's temporary tables start
/// with `#`.
pub fn shown_name(engine: Engine, name: &str) -> String {
    if engine == Engine::Mssql { format!("#{name}") } else { name.to_string() }
}

/// The one statement of a Local query that an upload copies, without the `;` after it, or why
/// the query will not do: it must be one statement, and a plain read
/// ([`crate::sql::is_plain_read`]), as the copy runs it inside `INSERT INTO … `.
pub fn source_statement(sql: &str) -> Result<&str, &'static str> {
    let script = crate::sql::Script::new(crate::sql::Dialect::Sqlite, sql);
    let mut statements = script.statements();
    let (Some(first), None) = (statements.next(), statements.next()) else {
        return Err("The upload takes one Local query; run the others apart");
    };
    if script.unterminated() || !first.reads() {
        return Err("The Local query must only read (SELECT, WITH or VALUES)");
    }
    let range = first.range();
    Ok(&sql[range])
}

/// The name of the copy of upload `n` in the scratch file.
pub fn copy_name(n: u64) -> String {
    format!("{COPY_PREFIX}{n}")
}

/// The copy's column names, `c0`, `c1`, …: its own, so a query whose columns share a name, or
/// have none, makes a copy all the same. They have no declared type, so the copy keeps every
/// value as the query returned it.
pub fn copy_columns(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("c{i}")).collect()
}

/// The statements that make the copy of query `sql` (its one statement, [`source_statement`])
/// with `columns` columns: an empty table, then its rows in the query's order, which their
/// `rowid`s keep.
pub fn make_copy_sql(copy: &str, columns: usize, sql: &str) -> [String; 2] {
    let names: Vec<String> = copy_columns(columns).iter().map(|c| Engine::Sqlite.quote(c)).collect();
    let table = Engine::Sqlite.quote(copy);
    [format!("CREATE TABLE {table} ({})", names.join(", ")), format!("INSERT INTO {table} {sql}")]
}

/// The copy's rows in order, from row `from` (1 for the first) on, at most `limit` of them.
pub fn read_copy_sql(copy: &str, from: u64, limit: Option<u64>) -> String {
    let limit = limit.map_or(String::new(), |n| format!(" LIMIT {n}"));
    format!("SELECT * FROM {} WHERE rowid >= {from} ORDER BY rowid{limit}", Engine::Sqlite.quote(copy))
}

/// Drops the copy.
pub fn drop_copy_sql(copy: &str) -> String {
    format!("DROP TABLE IF EXISTS {}", Engine::Sqlite.quote(copy))
}

/// What can be uploaded to a connection of `engine`, or why not. A query API over HTTPS only
/// reads ([`Reach::Https`](crate::config::Reach::Https)).
pub fn target_problem(engine: Engine, read_only: bool) -> Option<String> {
    if let crate::config::Reach::Https { .. } = engine.reach() {
        return Some(format!("{} has no tables to upload into", engine.label()));
    }
    if read_only {
        return Some(
            "This connection is read-only (read_only = true in its profile), and a read-only session makes no tables. \
             Copy the rows as a VALUES table instead, which works there."
                .into(),
        );
    }
    None
}

#[cfg(test)]
mod tests;

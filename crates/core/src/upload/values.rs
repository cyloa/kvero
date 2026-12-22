//! A selection of rows as a derived table for the clipboard (PLAN-UPLOAD section 8), pasted into
//! the `FROM` or `JOIN` of a statement on the target: one statement over a set of rows that keeps
//! nothing on the server, so it works on a read-only connection, for an account that may make no
//! temporary table, and behind a pooler.
//!
//! | Target | Form |
//! | --- | --- |
//! | SQL Server, PostgreSQL | `(VALUES (17, 9.90), (18, 12.50)) AS u (id, price)`; PostgreSQL's first row cast to the columns' types |
//! | MySQL 8.0.19 and later | `(VALUES ROW(17, 9.90), ROW(18, 12.50)) AS u (id, price)` |
//! | MariaDB, older MySQL | `(SELECT 17 AS id, 9.90 AS price UNION ALL SELECT 18, 12.50) AS u` |
//! | SQLite | `(SELECT column1 AS id, column2 AS price FROM (VALUES (17, 9.90), (18, 12.50))) AS u` |
//!
//! The values are written per column by the upload's writer ([`super::write`]), not per cell: a
//! column that holds `123` and `'abc'` would break SQL Server's `VALUES`, whose column takes the
//! type of the highest precedence. A MySQL time is cast in every row: a derived table's column of
//! strings compares with a `TIME` column as strings, where `'01:02:03'` is not `'01:02:03.000000'`
//! (its dates and datetimes compare as such). So is MySQL's JSON (not MariaDB's, which is text):
//! a string compares with a `JSON` column as a JSON string, never equal to a document.
//!
//! Where the MySQL session's reading of a backslash is not known, a string with one is written in
//! hex ([`crate::sql::hex_string`]), whose collation is the binary one; the rows of a column
//! would then mix two collations, which MySQL refuses to compare with anything. The caller says
//! which columns have a backslash anywhere ([`ValuesTable::write_in_hex`]), and every string of
//! those is written so.

use std::fmt::Write as _;

use super::Dialect;
use super::types::{Family, Unit};
use super::write::{Refused, Val, check, literal};
use crate::driver::{Column, ColumnKind, Engine};
use crate::sql::hex_string;
use crate::value::Cell;

/// The most rows and bytes a VALUES copy takes: the server compiles every literal, and an
/// upload is the way for more.
pub const VALUES_MAX_ROWS: u64 = 5_000;
pub const VALUES_MAX_BYTES: usize = 1 << 20;

/// The alias of the derived table.
const ALIAS: &str = "u";

/// The family a column of `kind` is written as in a VALUES copy for `engine`; `None` for a column
/// whose type the result does not say (a SQLite expression), which its first value decides.
fn family(engine: Engine, kind: ColumnKind) -> Option<Family> {
    let text = Family::Text { max: None, unit: Unit::Chars };
    Some(match kind {
        ColumnKind::Integer => Family::Integer,
        ColumnKind::Float => Family::Float,
        ColumnKind::Decimal => Family::Decimal(None),
        ColumnKind::Bool => Family::Bool,
        ColumnKind::Date => Family::Date,
        // SQL Server reads at most seven digits of a second.
        ColumnKind::Timestamp => Family::Timestamp { fraction: (engine == Engine::Mssql).then_some(7), utc: false },
        ColumnKind::TimestampTz if engine == Engine::Mysql => Family::Timestamp { fraction: None, utc: true },
        ColumnKind::TimestampTz => Family::TimestampTz { fraction: (engine == Engine::Mssql).then_some(7) },
        ColumnKind::Time => Family::Time { fraction: (engine == Engine::Mssql).then_some(7), duration: engine == Engine::Mysql },
        ColumnKind::Interval if engine == Engine::Postgres => Family::Interval,
        ColumnKind::Uuid => Family::Uuid,
        ColumnKind::Binary => Family::Binary { max: None },
        ColumnKind::Json => Family::Json,
        ColumnKind::Other => return None,
        ColumnKind::Text | ColumnKind::Interval => text,
    })
}

/// A column of a SQLite expression by its first value: numbers stay numbers, bytes bytes,
/// anything else text.
fn family_of_cell(cell: Cell<'_>) -> Family {
    match cell {
        Cell::Int(_) | Cell::Bool(_) => Family::Integer,
        Cell::Float(_) => Family::Float,
        Cell::Bytes(_) => Family::Binary { max: None },
        _ => Family::Text { max: None, unit: Unit::Chars },
    }
}

/// PostgreSQL's type for the cast in the first row: a VALUES column of strings alone is `text`,
/// and `date = text` has no operator. The column's own type where the result names it as a cast
/// takes it back (`mood`, `_int4`, `bpchar(4)`, `numeric(10,2)`): an enum, an array or `inet`
/// compares with nothing else, and `bpchar` ignores trailing spaces where `text` does not.
///
/// The server sends the name and the user runs the copy, on another server as a rule. So only a
/// whole type name is taken over, never text that could end the cast and go on with SQL of its
/// own; any other name (one in quotes or with its schema, `numeric(5,-1)`) takes the cast of its
/// family.
fn pg_type(c: &Column) -> Option<String> {
    is_type_name(&c.type_name).then(|| c.type_name.clone())
}

/// Whether `t` is a plain name with at most a length, or a precision and a scale, after it:
/// `_int4`, `timestamp(3)`, `numeric(10,2)`.
fn is_type_name(t: &str) -> bool {
    let (name, modifier) = match t.split_once('(') {
        Some((name, rest)) => (name, Some(rest)),
        None => (t, None),
    };
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let numbers = |list: &str| match list.split_once(',') {
        Some((precision, scale)) => number(precision) && number(scale.trim_start_matches(' ')),
        None => number(list),
    };
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && modifier.is_none_or(|m| m.strip_suffix(')').is_some_and(numbers))
}

/// [`pg_type`] for a column whose type the result does not name, by the family it is written as.
fn pg_cast(f: &Family) -> &'static str {
    match f {
        Family::Integer => "bigint",
        Family::Float => "double precision",
        Family::Decimal(_) => "numeric",
        Family::Bool => "boolean",
        Family::Date => "date",
        Family::Timestamp { .. } => "timestamp",
        Family::TimestampTz { .. } => "timestamptz",
        Family::Time { .. } => "time",
        Family::Interval => "interval",
        Family::Uuid => "uuid",
        Family::Binary { .. } => "bytea",
        Family::Json => "jsonb",
        Family::Text { .. } | Family::Other => "text",
    }
}

/// Writes the rows of one result set as a VALUES table, row by row: [`ValuesTable::start`], a
/// [`ValuesTable::row`] for each, [`ValuesTable::end`].
#[derive(Debug)]
pub struct ValuesTable {
    dialect: Dialect,
    names: Vec<String>,
    kinds: Vec<ColumnKind>,
    families: Vec<Option<Family>>,
    /// PostgreSQL's casts of the first row, where the column's own type is known.
    casts: Vec<Option<String>>,
    /// MySQL's columns whose strings are all written in hex.
    hex: Vec<bool>,
    rows: u64,
}

impl ValuesTable {
    /// The table of a result set with `columns`, written into `out` from its opening on.
    pub fn start(dialect: Dialect, columns: &[Column], out: &mut String) -> ValuesTable {
        let engine = dialect.engine();
        let t = ValuesTable {
            dialect,
            names: columns.iter().map(|c| c.name.clone()).collect(),
            kinds: columns.iter().map(|c| c.kind).collect(),
            families: columns.iter().map(|c| family(engine, c.kind)).collect(),
            casts: columns.iter().map(|c| if engine == Engine::Postgres { pg_type(c) } else { None }).collect(),
            hex: vec![false; columns.len()],
            rows: 0,
        };
        if t.unions() {
            out.push('(');
        } else if engine == Engine::Sqlite {
            // SQLite names a VALUES table's columns `column1`, `column2`, …: a SELECT gives
            // them their names.
            let list: Vec<String> = t.names.iter().enumerate().map(|(i, n)| format!("column{} AS {}", i + 1, Engine::Sqlite.quote_ident(n))).collect();
            let _ = write!(out, "(SELECT {} FROM (VALUES", list.join(", "));
        } else {
            out.push_str("(VALUES");
        }
        t
    }

    /// MariaDB and MySQL before 8.0.19 make no table of `VALUES`: a `UNION ALL` of `SELECT`s.
    fn unions(&self) -> bool {
        self.dialect.engine() == Engine::Mysql && !self.dialect.row_values
    }

    /// Whether a MySQL column's strings are to be written in hex because one of them has a
    /// backslash: only where the session's reading of one is not known.
    pub fn needs_hex(&self, cell: Cell<'_>) -> bool {
        self.dialect.engine() == Engine::Mysql && self.dialect.backslash == super::Backslash::Unknown && matches!(cell, Cell::Text(t) if t.contains('\\'))
    }

    /// Writes every string of the columns marked in `columns` in hex (see the module's notes),
    /// before the first row.
    pub fn write_in_hex(&mut self, columns: &[bool]) {
        for (h, on) in self.hex.iter_mut().zip(columns) {
            *h = *on;
        }
    }

    /// The rows written.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// One row; a value its column cannot hold refuses it, and nothing of it is written.
    pub fn row<'a>(&mut self, cells: impl Iterator<Item = Cell<'a>>, out: &mut String) -> Result<(), Refused> {
        let engine = self.dialect.engine();
        let first = self.rows == 0;
        let mut row = String::new();
        let mut sep = "";
        for (i, cell) in cells.enumerate().take(self.names.len()) {
            if self.families[i].is_none() && !cell.is_null() {
                self.families[i] = Some(family_of_cell(cell));
            }
            // A column whose type neither the result nor a value has said yet: a NULL in the
            // first row, which PostgreSQL is not told a type of, takes the type of the rows
            // after it (`NULL::text` and then a number would be two types it cannot match).
            let unknown = self.families[i].is_none();
            let f = self.families[i].unwrap_or(Family::Text { max: None, unit: Unit::Chars });
            let v = check(engine, &f, self.kinds[i], cell).map_err(|why| Refused { column: self.names[i].clone(), why })?;
            row.push_str(sep);
            sep = ", ";
            let cast = match f {
                _ if engine != Engine::Mysql || matches!(v, Val::Null) => None,
                Family::Time { .. } => Some("TIME(6)"),
                Family::Json if self.dialect.json_type => Some("JSON"),
                _ => None,
            };
            if cast.is_some() {
                row.push_str("CAST(");
            }
            match &v {
                Val::Text(t) if self.hex[i] => hex_string(t, &mut row),
                v => literal(&self.dialect, v, &mut row),
            }
            if let Some(t) = cast {
                let _ = write!(row, " AS {t})");
            }
            if first && engine == Engine::Postgres {
                match &self.casts[i] {
                    Some(t) => {
                        let _ = write!(row, "::{t}");
                    }
                    None if !matches!(v, Val::Bytes(_)) && !unknown => {
                        let _ = write!(row, "::{}", pg_cast(&f));
                    }
                    None => {}
                }
            }
            if first && self.unions() {
                let _ = write!(row, " AS {}", engine.quote_ident(&self.names[i]));
            }
        }
        let lead = if first { "\n  " } else { ",\n  " };
        match (engine, self.unions()) {
            (Engine::Mysql, true) if first => {
                let _ = write!(out, "\n  SELECT {row}");
            }
            (Engine::Mysql, true) => {
                let _ = write!(out, "\n  UNION ALL SELECT {row}");
            }
            (Engine::Mysql, false) => {
                let _ = write!(out, "{lead}ROW({row})");
            }
            _ => {
                let _ = write!(out, "{lead}({row})");
            }
        }
        self.rows += 1;
        Ok(())
    }

    /// What closes the table: its alias, and the names of its columns.
    pub fn end(&self, out: &mut String) {
        let engine = self.dialect.engine();
        let names: Vec<String> = self.names.iter().map(|n| engine.quote_ident(n).into_owned()).collect();
        if self.unions() {
            let _ = write!(out, "\n) AS {ALIAS}");
        } else if engine == Engine::Sqlite {
            let _ = write!(out, "\n)) AS {ALIAS}");
        } else {
            let _ = write!(out, "\n) AS {ALIAS} ({})", names.join(", "));
        }
    }
}

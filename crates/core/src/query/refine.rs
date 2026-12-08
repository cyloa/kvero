//! A value of a result written into the query that made it: the grid's "Add | where …",
//! "Add WHERE …" and "Add | extend …" (PLAN.md section 5, "Results grid"). The app writes what
//! [`refine`] gives into the editor in the place of the statement and runs it.
//!
//! KQL takes it as one more operator at the end of the block's query ([`kql::append_operator`]):
//! `| where status == 'open'` on the result's own columns, whatever the query did before. Inside
//! an Azure Monitor dynamic value (`customDimensions`, `customMeasurements`) the value is reached
//! by its path and converted to its JSON type first (`tostring(customDimensions.Region) ==
//! 'west'`, `todouble(customMeasurements.duration) == 12.5`), and `extend` makes it a column of
//! its own. App Insights keeps an object inside customDimensions as a string of JSON, which the
//! path reads as what it holds: `todouble(parse_json(tostring(customDimensions.cart)).items)`.
//! SQL takes it as a condition in the SELECT's WHERE or HAVING ([`sql::add_filter`]), a value
//! inside JSON read with the server's JSON functions (`sql_json`: `json_extract(…, '$.items')`).
//!
//! A value is written as the "Copy as list" formats write it (`export`'s `sql_value`,
//! `kql_value`), so what is compared is the value as the server sent it. NULL and KQL's empty
//! string are asked about with their own words (`IS NULL`, `isempty(…)`), as `=` never matches
//! them. A single-precision float is sent as the shortest text that reads back as it, which as
//! the double a literal is would be another number: PostgreSQL's `real` is compared with the
//! literal cast to it, and MySQL's FLOAT, sent rounded to 6 digits, is refused (SQL Server makes
//! the literal a `real` itself).

use std::fmt;

use crate::driver::{Column, ColumnKind, Engine};
use crate::export::{kql_value, sql_value};
use crate::value::{Cell, write_f64};
use crate::{kql, sql};

/// What is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Only the rows with the value: `==`, `=`, `IS NULL`.
    Only,
    /// The rows without it: `!=`, `<>`, `IS NOT NULL`.
    Without,
    /// A value inside a dynamic as a column of its own (KQL's `extend`).
    Extend,
}

/// A step into a JSON value: a member by its name, an element by its place, or into the JSON a
/// string holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Key(String),
    Index(usize),
    /// The string here is JSON, read as what it holds: App Insights keeps an object inside
    /// customDimensions so (`"cart": "{\"items\": 2}"`).
    Parse,
}

/// The value written: a cell of the result, or the value at a path inside the JSON a cell holds
/// (that JSON whole, as [`value_at`] reads it: a SQL server reads the strings of JSON on the
/// way too, and SQL Server cannot read a long one).
#[derive(Clone, Copy, Debug)]
pub enum Value<'a> {
    Cell(Cell<'a>),
    Inner(&'a [Step], &'a serde_json::Value),
}

/// The query with the value written into it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refined {
    /// The statement (a KQL block) with it, to go in the place of the one the result came from.
    pub sql: String,
    /// What was written, as the menu shows it: `| where a == 1`, `WHERE a = 1`, `AND a = 1`.
    pub written: String,
}

/// Why a value cannot be written into the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The KQL block has no single query to append to.
    Kql(kql::Refusal),
    /// The SQL statement has no place for a condition that is certain.
    Sql(sql::FilterRefusal),
    /// A whole JSON object or array, which no `==` compares.
    Whole,
    /// A value of a SQL server's JSON column, which compares as JSON, not as its text.
    JsonValue,
    /// A dynamic whose text does not read as JSON.
    NotJson,
    /// A MySQL FLOAT, which the server sends rounded to 6 digits: no literal finds it.
    Rounded,
    /// A string of JSON on the way on PostgreSQL before 16, which has no `IS JSON` to pass over
    /// the rows whose text is no JSON: a cast of one would stop the query.
    OldPostgres,
    /// A string over 4,000 characters on the way on SQL Server, whose `JSON_VALUE` gives NULL
    /// for one: nothing would match.
    LongForSqlServer,
    /// A member whose name has a `"` on SQLite, whose JSON paths cannot name it.
    QuoteInPath,
    /// `extend` of something other than a value inside a dynamic.
    NotInside,
    /// A value too long to write into a query.
    TooLong,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Kql(kql::Refusal::Empty) => f.write_str("its block holds no query, only let or set statements and comments"),
            Refusal::Kql(kql::Refusal::Batch) => f.write_str("its block holds more than one query"),
            Refusal::Kql(kql::Refusal::ForkOrFacet) => f.write_str("its query has fork or facet, whose results a filter would not all reach"),
            Refusal::Kql(r) => write!(f, "{r}"),
            Refusal::Sql(r) => write!(f, "{r}"),
            Refusal::Whole => f.write_str("a whole object or array is compared by none of its values: use one inside it"),
            Refusal::JsonValue => f.write_str("a JSON column's value compares as JSON, not as the text it shows"),
            Refusal::NotJson => f.write_str("its value does not read as JSON"),
            Refusal::Rounded => f.write_str("a FLOAT's value shows rounded to 6 digits, which = would not find"),
            Refusal::OldPostgres => {
                f.write_str("PostgreSQL before 16 cannot pass over rows whose text is no JSON, and reading one as JSON would stop the query")
            }
            Refusal::LongForSqlServer => f.write_str("SQL Server's JSON_VALUE reads no string over 4,000 characters, so nothing would match"),
            Refusal::QuoteInPath => f.write_str("SQLite's JSON paths cannot name a member with \" in its name"),
            Refusal::NotInside => f.write_str("only a value inside a dynamic becomes a column of its own"),
            Refusal::TooLong => f.write_str("the value is too long to write into a query"),
        }
    }
}

/// Longer values are not written into a query: nobody filters by a page of text.
const MAX_LITERAL: usize = 4096;

/// `sql`, the statement (a KQL block) that result came from, with `value` of its column `col`
/// written into it as `how` says; the result's columns are `columns`, and `server` the version
/// the server gave, if any (PostgreSQL's decides how a string of JSON is read).
pub fn refine(engine: Engine, server: Option<&str>, sql: &str, columns: &[Column], col: usize, value: Value<'_>, how: How) -> Result<Refined, Refusal> {
    let Some(column) = columns.get(col) else { return Err(Refusal::Sql(sql::FilterRefusal::NotFound(String::new()))) };
    match engine.sql_dialect() {
        Some(dialect) => {
            if how == How::Extend {
                return Err(Refusal::NotInside);
            }
            let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            let cell = match value {
                Value::Cell(cell) => cell,
                Value::Inner(path, root) => {
                    let v = sql_json::check(dialect, server, column, root, path)?;
                    let json = column.kind == ColumnKind::Json;
                    let condition = |expr: &str| sql_json::condition(dialect, expr, json, path, &v, how == How::Only);
                    let f = sql::add_filter(dialect, sql, &names, col, condition).map_err(Refusal::Sql)?;
                    return Ok(Refined { sql: f.sql, written: f.written });
                }
            };
            if column.kind == ColumnKind::Json && !cell.is_null() {
                let whole = matches!(cell, Cell::Text(t) if t.trim_start().starts_with(['{', '[']));
                return Err(if whole { Refusal::Whole } else { Refusal::JsonValue });
            }
            let single =
                |engine_is: Engine, ty: &str| engine == engine_is && column.type_name.split([' ', '(']).next().is_some_and(|t| t.eq_ignore_ascii_case(ty));
            if single(Engine::Mysql, "float") && !cell.is_null() {
                return Err(Refusal::Rounded);
            }
            let literal = sql_value(dialect, column.kind, cell).map(|l| if single(Engine::Postgres, "float4") { format!("CAST({l} AS real)") } else { l });
            if literal.as_ref().is_some_and(|l| l.len() > MAX_LITERAL) {
                return Err(Refusal::TooLong);
            }
            let condition = |expr: &str| match (literal, how) {
                (None, How::Only) => format!("{expr} IS NULL"),
                (None, _) => format!("{expr} IS NOT NULL"),
                (Some(l), How::Only) => format!("{expr} = {l}"),
                (Some(l), _) => format!("{expr} <> {l}"),
            };
            let f = sql::add_filter(dialect, sql, &names, col, condition).map_err(Refusal::Sql)?;
            Ok(Refined { sql: f.sql, written: f.written })
        }
        None => {
            let operator = kql_operator(columns, column, value, how)?;
            let sql = kql::append_operator(sql, &operator).map_err(Refusal::Kql)?;
            Ok(Refined { sql, written: format!("| {operator}") })
        }
    }
}

/// The KQL operator that writes `value` of `column` as `how` says.
fn kql_operator(columns: &[Column], column: &Column, value: Value<'_>, how: How) -> Result<String, Refusal> {
    let name = Engine::AzureLogs.quote_ident(&column.name);
    let only = how == How::Only;
    match value {
        Value::Cell(_) if how == How::Extend => Err(Refusal::NotInside),
        Value::Cell(cell) => {
            let condition = match cell {
                // A string is never null in KQL: an empty one is what is asked about.
                Cell::Null | Cell::Text("") if column.kind == ColumnKind::Text => format!("{}({name})", if only { "isempty" } else { "isnotempty" }),
                Cell::Null => format!("{}({name})", if only { "isnull" } else { "isnotnull" }),
                // A dynamic that holds one value is compared as that value.
                Cell::Text(t) if column.kind == ColumnKind::Json => match serde_json::from_str::<serde_json::Value>(t) {
                    Ok(v) => inner_condition(&name, &v, how)?,
                    Err(_) => return Err(Refusal::NotJson),
                },
                _ => {
                    let literal = kql_value(column.kind, cell).ok_or(Refusal::Whole)?;
                    if literal.len() > MAX_LITERAL {
                        return Err(Refusal::TooLong);
                    }
                    format!("{name} {} {literal}", if only { "==" } else { "!=" })
                }
            };
            Ok(format!("where {condition}"))
        }
        Value::Inner(path, root) => {
            let v = value_at(root, path).ok_or(Refusal::NotJson)?;
            let at = path_of(&name, path);
            match how {
                How::Extend => {
                    let new = extended_name(columns, column, path);
                    Ok(format!("extend {} = {}", Engine::AzureLogs.quote_ident(&new), typed(&at, &v)))
                }
                _ => Ok(format!("where {}", inner_condition(&at, &v, how)?)),
            }
        }
    }
}

/// The condition on the value `v` that the expression `at` reaches inside a dynamic: converted
/// to the value's JSON type first, as a dynamic compares with nothing else.
fn inner_condition(at: &str, v: &serde_json::Value, how: How) -> Result<String, Refusal> {
    let only = how == How::Only;
    let op = if only { "==" } else { "!=" };
    Ok(match v {
        serde_json::Value::Null => format!("{}({at})", if only { "isnull" } else { "isnotnull" }),
        serde_json::Value::Bool(b) => format!("tobool({at}) {op} {b}"),
        serde_json::Value::Number(n) => {
            let (convert, text) = kql_number(n).ok_or(Refusal::Whole)?;
            format!("{convert}({at}) {op} {text}")
        }
        serde_json::Value::String(s) => {
            let literal = kql_value(ColumnKind::Text, Cell::Text(s)).ok_or(Refusal::Whole)?;
            if literal.len() > MAX_LITERAL {
                return Err(Refusal::TooLong);
            }
            format!("tostring({at}) {op} {literal}")
        }
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => return Err(Refusal::Whole),
    })
}

/// A JSON number in KQL: the conversion a dynamic holding it is compared through, and the
/// number's text. A double, as a measurement that shows `3` may be 3.4 in another row and
/// `tolong` would cut that to 3; a whole number past 2^53, which a double cannot hold exactly
/// (and which has no fraction as a double either), a long.
fn kql_number(n: &serde_json::Number) -> Option<(&'static str, String)> {
    const EXACT: u64 = 1 << 53;
    match (n.as_i64(), n.as_f64()) {
        (Some(i), _) if i.unsigned_abs() > EXACT => Some(("tolong", i.to_string())),
        (Some(i), _) => Some(("todouble", i.to_string())),
        (None, Some(f)) => {
            let mut text = String::new();
            write_f64(f, &mut text);
            Some(("todouble", text))
        }
        (None, None) => None,
    }
}

/// The expression `at` as a column of the value's JSON type, for `extend`: a whole object or
/// array, and a null, stay dynamic.
fn typed(at: &str, v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(_) => format!("tostring({at})"),
        serde_json::Value::Bool(_) => format!("tobool({at})"),
        serde_json::Value::Number(n) => match kql_number(n) {
            Some((convert, _)) => format!("{convert}({at})"),
            None => at.to_string(),
        },
        _ => at.to_string(),
    }
}

/// The expression that reaches a value inside the column `column`, as `engine` writes it: KQL's
/// `customDimensions.Region`, `customMeasurements['duration ms']`, `items[0]`, a SQL server's
/// JSON functions (`json_extract(doc, '$.region')`). What "Copy the path" copies.
pub fn path_text(engine: Engine, column: &Column, path: &[Step]) -> String {
    let name = engine.quote_ident(&column.name);
    match engine.sql_dialect() {
        Some(dialect) => sql_json::path_text(dialect, &name, column.kind == ColumnKind::Json, path),
        None => path_of(&name, path),
    }
}

/// The value at `path` inside `root`, the strings of JSON on the way read as what they hold;
/// None where the path leads nowhere.
pub fn value_at(root: &serde_json::Value, path: &[Step]) -> Option<serde_json::Value> {
    walk(root, path, &mut |_, _| Ok(())).ok()
}

/// The object or array a string of JSON holds; None for any other value, a string of a scalar
/// (`"5"` stays a string) or of no JSON.
pub fn held(v: &serde_json::Value) -> Option<serde_json::Value> {
    let s = v.as_str()?;
    if !s.trim_start().starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(s).ok().filter(|v| v.is_object() || v.is_array())
}

/// [`value_at`], each string of JSON on the way shown to `parsed` first with the place of its
/// [`Step::Parse`] in `path`: an error of it stops the walk. A path that leads nowhere is
/// [`Refusal::NotJson`].
fn walk(root: &serde_json::Value, path: &[Step], parsed: &mut dyn FnMut(usize, &str) -> Result<(), Refusal>) -> Result<serde_json::Value, Refusal> {
    fn go(v: &serde_json::Value, path: &[Step], from: usize, parsed: &mut dyn FnMut(usize, &str) -> Result<(), Refusal>) -> Result<serde_json::Value, Refusal> {
        let mut v = v;
        for (n, step) in path.iter().enumerate() {
            v = match step {
                Step::Key(k) => v.get(k).ok_or(Refusal::NotJson)?,
                Step::Index(i) => v.get(i).ok_or(Refusal::NotJson)?,
                Step::Parse => {
                    parsed(from + n, v.as_str().ok_or(Refusal::NotJson)?)?;
                    let inner = held(v).ok_or(Refusal::NotJson)?;
                    return go(&inner, &path[n + 1..], from + n + 1, parsed);
                }
            };
        }
        Ok(v.clone())
    }
    go(root, path, 0, parsed)
}

/// The expression that reaches `path` inside the dynamic column `name`: `.Region` for a member
/// whose name is a plain word, `['my key']` for any other, `[0]` for an element, and a string of
/// JSON parsed (`parse_json` reads a dynamic as it is, so the string is taken out first).
fn path_of(name: &str, path: &[Step]) -> String {
    let mut out = name.to_string();
    for step in path {
        match step {
            Step::Key(k) if plain(k) => {
                out.push('.');
                out.push_str(k);
            }
            Step::Key(k) => {
                out.push('[');
                out.push_str(&kql_value(ColumnKind::Text, Cell::Text(k)).unwrap_or_default());
                out.push(']');
            }
            Step::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
            Step::Parse => out = format!("parse_json(tostring({out}))"),
        }
    }
    out
}

/// Whether `k` reads as a member's name after a `.`: a word of letters, digits and `_`, not
/// starting with a digit, and none of KQL's words.
fn plain(k: &str) -> bool {
    let mut chars = k.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_') && !kql::is_keyword(k)
}

/// The name of the column `extend` makes of the value at `path` inside `column`: the member's
/// name as a word, an element's place after it (`items_0`), or the dynamic's name before an
/// element of its own (`tags_0`); the dynamic's name before it too where the result has a
/// column of that name already, then a number after it until none has.
fn extended_name(columns: &[Column], column: &Column, path: &[Step]) -> String {
    let mut parts = Vec::new();
    let mut keyed = false;
    for step in path.iter().rev() {
        match step {
            Step::Index(i) => parts.push(i.to_string()),
            Step::Parse => {}
            Step::Key(k) => {
                parts.push(k.clone());
                keyed = true;
                break;
            }
        }
    }
    if !keyed {
        parts.push(column.name.clone());
    }
    parts.reverse();
    let base = parts.join("_");
    let word = |s: &str| {
        let mut w: String = s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        if w.is_empty() || w.starts_with(|c: char| c.is_ascii_digit()) {
            w.insert(0, '_');
        }
        w
    };
    let taken = |n: &str| columns.iter().any(|c| c.name == n);
    let mut name = word(&base);
    if taken(&name) && keyed {
        name = word(&format!("{}_{base}", column.name));
    }
    let stem = name.clone();
    let mut n = 2;
    while taken(&name) {
        name = format!("{stem}{n}");
        n += 1;
    }
    name
}

mod sql_json;

#[cfg(test)]
mod tests;

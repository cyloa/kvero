//! A value inside JSON on a SQL server: the condition on it, read with the server's own JSON
//! functions. The column holds JSON (PostgreSQL's json and jsonb, MySQL's JSON) or text of it
//! (SQL Server's nvarchar, MariaDB's JSON, SQLite's TEXT), whose path then starts with a
//! [`Step::Parse`]; a string of JSON inside it is read the same way, as App Insights keeps one.
//!
//! The path is cut at its strings of JSON, each part read in the JSON the one before gave as
//! text: PostgreSQL with `->` and `->>`, the others with a JSON path (`$.cart.items`) in
//! `JSON_EXTRACT` (unquoted for the next part), `JSON_VALUE` or `json_extract`.
//!
//! Every row is read so, not only the one the value came from, and the condition must not stop
//! the query on another: text is read as JSON only where it is JSON (`IS JSON`, `JSON_VALID`,
//! `ISJSON`, `json_valid`), the others' reads NULL; and a value is compared as its JSON type
//! without a cast that a row of other text would fail (PostgreSQL compares as jsonb, SQL
//! Server with TRY_CAST).

use std::fmt::Write as _;

use super::{MAX_LITERAL, Refusal, Step, walk};
use crate::driver::{Column, ColumnKind};
use crate::export::sql_value;
use crate::sql::Dialect;
use crate::value::{Cell, write_f64};

/// SQL Server's `JSON_VALUE` gives NULL for a string longer than this, in characters.
const JSON_VALUE_CHARS: usize = 4000;

/// The value at `path` inside `root`, the JSON of a cell of `column`, if a condition on it can
/// be written for a server of `dialect` that says it is `server`: a whole object or array is
/// compared by none of its values, a string too long to write into a query is not written, and
/// each server's limits (see [`Refusal`]) are kept.
pub(super) fn check(dialect: Dialect, server: Option<&str>, column: &Column, root: &serde_json::Value, path: &[Step]) -> Result<serde_json::Value, Refusal> {
    if dialect == Dialect::Sqlite && path.iter().any(|s| matches!(s, Step::Key(k) if k.contains('"'))) {
        return Err(Refusal::QuoteInPath);
    }
    if dialect == Dialect::Postgres && path.contains(&Step::Parse) && !has_is_json(server) {
        return Err(Refusal::OldPostgres);
    }
    let json = column.kind == ColumnKind::Json;
    let long = |s: &str| dialect == Dialect::Mssql && s.chars().count() > JSON_VALUE_CHARS;
    // SQL Server reads each string of JSON with JSON_VALUE, all but a text column's own.
    let v = walk(root, path, &mut |at, s| if (at > 0 || json) && long(s) { Err(Refusal::LongForSqlServer) } else { Ok(()) })?;
    match &v {
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => Err(Refusal::Whole),
        serde_json::Value::String(s) if s.len() > MAX_LITERAL => Err(Refusal::TooLong),
        serde_json::Value::String(s) if long(s) => Err(Refusal::LongForSqlServer),
        _ => Ok(v),
    }
}

/// Whether a PostgreSQL server that says it is `server` has the `IS JSON` predicate: 16 and
/// later.
fn has_is_json(server: Option<&str>) -> bool {
    let major = server.and_then(|v| v.trim_start().split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok());
    major.is_some_and(|m| m >= 16)
}

/// The condition that the value at `path` inside `expr` (the column as the statement computes
/// it, of JSON if `json`, else of text) is `v`, or with `only` false that it is not; `v` came
/// from [`check`].
pub(super) fn condition(dialect: Dialect, expr: &str, json: bool, path: &[Step], v: &serde_json::Value, only: bool) -> String {
    let op = if only { "=" } else { "<>" };
    let last = if dialect == Dialect::Postgres && matches!(v, serde_json::Value::Number(_) | serde_json::Value::Bool(_)) { Last::Json } else { Last::Text };
    let at = reach(dialect, expr, json, path, last, true);
    let number = |n: &serde_json::Number| match (n.as_i64(), n.as_f64()) {
        (Some(i), _) => i.to_string(),
        (None, f) => {
            let mut text = String::new();
            write_f64(f.unwrap_or_default(), &mut text);
            text
        }
    };
    match (dialect, v) {
        // MySQL reads a JSON null as JSON, not as NULL.
        (Dialect::Mysql, serde_json::Value::Null) => format!("JSON_TYPE({at}) {op} 'NULL'"),
        (_, serde_json::Value::Null) => format!("{at} IS {}NULL", if only { "" } else { "NOT " }),
        (Dialect::Mysql, v) => {
            let literal = match v {
                serde_json::Value::Number(n) => number(n),
                serde_json::Value::Bool(b) => format!("'{b}'"),
                serde_json::Value::String(s) => text(dialect, s),
                _ => String::new(),
            };
            format!("JSON_UNQUOTE({at}) {op} {literal}")
        }
        // As JSON: a number equals one written otherwise (2.0), a string of other text no
        // number, and nothing fails to convert.
        (Dialect::Postgres, serde_json::Value::Number(n)) => format!("({at})::jsonb {op} {}::jsonb", text(dialect, &number(n))),
        (Dialect::Postgres, serde_json::Value::Bool(b)) => format!("({at})::jsonb {op} '{b}'::jsonb"),
        (Dialect::Mssql, serde_json::Value::Number(n)) => {
            let ty = if n.as_i64().is_some() { "bigint" } else { "float" };
            format!("TRY_CAST({at} AS {ty}) {op} {}", number(n))
        }
        (Dialect::Mssql, serde_json::Value::Bool(b)) => format!("{at} {op} '{b}'"),
        // SQLite's json_extract gives a JSON true as 1.
        (Dialect::Sqlite, serde_json::Value::Bool(b)) => format!("{at} {op} {}", u8::from(*b)),
        (_, serde_json::Value::Number(n)) => format!("{at} {op} {}", number(n)),
        (_, serde_json::Value::String(s)) => format!("{at} {op} {}", text(dialect, s)),
        (_, _) => String::new(),
    }
}

/// The expression that reads the value at `path` inside the column `name` (of JSON if `json`):
/// what "Copy the path" copies on a SQL server, written as the condition writes it, without
/// the checks that pass over rows of other text.
pub(super) fn path_text(dialect: Dialect, name: &str, json: bool, path: &[Step]) -> String {
    reach(dialect, name, json, path, Last::Text, false)
}

/// What the read of a value comes to: JSON, or text (a string's own, what SQL Server's
/// `JSON_VALUE` and SQLite's `json_extract` give).
enum At {
    Json(String),
    Text(String),
}

/// What PostgreSQL's read of the value ends in: its text (`->>`), or its JSON (`->`), which a
/// number and a boolean are compared as.
#[derive(Clone, Copy, PartialEq)]
enum Last {
    Text,
    Json,
}

/// The expression that reads the value at `path` inside `expr`, of JSON if `json`: as text on
/// SQL Server and SQLite (its own value on SQLite), as JSON on MySQL (which [`condition`]
/// unquotes or asks the type of), on PostgreSQL as `last` says. With `checked`, text is read
/// as JSON only where it is JSON ([`parse`]).
fn reach(dialect: Dialect, expr: &str, json: bool, path: &[Step], last: Last, checked: bool) -> String {
    let parts: Vec<&[Step]> = path.split(|s| *s == Step::Parse).collect();
    let mut at = match (json, dialect) {
        // SQLite keeps JSON as text, whatever the column's type says.
        (true, Dialect::Sqlite) => At::Json(parse(dialect, expr, checked)),
        (true, _) => At::Json(operand(dialect, expr)),
        (false, _) => At::Text(expr.to_string()),
    };
    for (n, part) in parts.iter().enumerate() {
        // A string of JSON: its text, read as JSON.
        if n > 0 {
            let t = match at {
                At::Text(t) => t,
                At::Json(j) => unquote(dialect, &j),
            };
            at = At::Json(parse(dialect, &t, checked));
        }
        if part.is_empty() {
            continue;
        }
        let j = match at {
            At::Json(j) => j,
            At::Text(t) => parse(dialect, &t, checked),
        };
        at = read(dialect, &j, part, if n + 1 == parts.len() { last } else { Last::Text });
    }
    match at {
        At::Json(s) | At::Text(s) => s,
    }
}

/// The value at `part` (no [`Step::Parse`] in it) inside the JSON `j`.
fn read(dialect: Dialect, j: &str, part: &[Step], last: Last) -> At {
    match dialect {
        Dialect::Postgres => {
            let mut s = j.to_string();
            for (k, step) in part.iter().enumerate() {
                let op = if k + 1 == part.len() && last == Last::Text { "->>" } else { "->" };
                let key = match step {
                    Step::Key(key) => text(dialect, key),
                    Step::Index(i) => i.to_string(),
                    Step::Parse => continue,
                };
                let _ = write!(s, " {op} {key}");
            }
            if last == Last::Text { At::Text(s) } else { At::Json(s) }
        }
        Dialect::Mysql => At::Json(format!("JSON_EXTRACT({j}, {})", text(dialect, &json_path(part)))),
        Dialect::Mssql => At::Text(format!("JSON_VALUE({j}, {})", text(dialect, &json_path(part)))),
        Dialect::Sqlite => At::Text(format!("json_extract({j}, {})", text(dialect, &json_path(part)))),
    }
}

/// The text of the JSON string `j`.
fn unquote(dialect: Dialect, j: &str) -> String {
    match dialect {
        Dialect::Postgres => format!("{j} #>> '{{}}'"),
        Dialect::Mysql => format!("JSON_UNQUOTE({j})"),
        Dialect::Mssql => format!("JSON_VALUE({j}, '$')"),
        Dialect::Sqlite => format!("json_extract({j}, '$')"),
    }
}

/// The text `t` read as JSON; with `checked` only where it is JSON, else NULL, as a row of other
/// text would stop the query (PostgreSQL's cast and MySQL's, SQL Server's and SQLite's
/// functions all fail on it).
fn parse(dialect: Dialect, t: &str, checked: bool) -> String {
    match (dialect, checked) {
        (Dialect::Postgres, false) => format!("({t})::jsonb"),
        (Dialect::Postgres, true) => format!("(CASE WHEN ({t}) IS JSON THEN ({t})::jsonb END)"),
        (_, false) => t.to_string(),
        (Dialect::Mysql, true) => format!("CASE WHEN JSON_VALID({t}) THEN {t} END"),
        (Dialect::Mssql, true) => format!("CASE WHEN ISJSON({t}) = 1 THEN {t} END"),
        (Dialect::Sqlite, true) => format!("CASE WHEN json_valid({t}) THEN {t} END"),
    }
}

/// `expr` as the left of PostgreSQL's `->`: a name as it is, anything else in parentheses.
fn operand(dialect: Dialect, expr: &str) -> String {
    let bare = expr.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '"' | '$'));
    if dialect != Dialect::Postgres || bare { expr.to_string() } else { format!("({expr})") }
}

/// A part of a path as a JSON path of MySQL, SQL Server and SQLite: `$.cart.items`, a member
/// whose name is no plain word in quotes (`$."duration ms"`), an element by its place (`$[0]`).
fn json_path(part: &[Step]) -> String {
    let mut out = String::from("$");
    for step in part {
        match step {
            Step::Key(k) if plain(k) => {
                out.push('.');
                out.push_str(k);
            }
            Step::Key(k) => {
                out.push_str(".\"");
                for c in k.chars() {
                    if c == '"' || c == '\\' {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('"');
            }
            Step::Index(i) => {
                let _ = write!(out, "[{i}]");
            }
            Step::Parse => {}
        }
    }
    out
}

/// Whether a member's name stands in a JSON path as it is: letters, digits and `_`, not
/// starting with a digit.
fn plain(k: &str) -> bool {
    let mut chars = k.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `s` as a string literal of `dialect`.
fn text(dialect: Dialect, s: &str) -> String {
    sql_value(dialect, ColumnKind::Text, Cell::Text(s)).unwrap_or_default()
}

//! The block of statements written at the end of the target's editor after an upload (U4): a
//! transaction's start, a `SELECT` that shows each target row whose values change with its
//! values now and after, and the `UPDATE`, for the user to edit and run in parts. Kvero never
//! runs it, and it does not commit.

use std::fmt::Write as _;

use super::table::table_ref;
use crate::driver::Engine;

/// What the block is written from.
#[derive(Clone, Debug)]
pub struct Block<'a> {
    pub engine: Engine,
    /// The server compares with `IS DISTINCT FROM`: PostgreSQL, SQLite, SQL Server 2022 and
    /// later ([`has_distinct_from`]). MySQL has `<=>`; older SQL Server gets it written out.
    pub distinct_from: bool,
    /// The temporary table's name, as the upload made it.
    pub temp: &'a str,
    /// The target table, as the user typed it.
    pub target: &'a str,
    /// The key columns: the temporary table's and the target's.
    pub keys: &'a [(String, String)],
    /// The columns to set: the temporary table's and the target's.
    pub sets: &'a [(String, String)],
}

/// Whether a server of `engine` with `version` compares with `IS DISTINCT FROM`: SQL Server from
/// 2022 (version 16) on, PostgreSQL and SQLite always, MySQL never.
pub fn has_distinct_from(engine: Engine, version: Option<&str>) -> bool {
    match engine {
        Engine::Postgres | Engine::Sqlite => true,
        Engine::Mssql => version.and_then(|v| v.split('.').next()?.trim().parse::<u32>().ok()).is_some_and(|major| major >= 16),
        _ => false,
    }
}

/// The block for `b`; it ends with a line break.
pub fn statement_block(b: &Block<'_>) -> String {
    let e = b.engine;
    let id = |s: &str| e.quote_ident(s).into_owned();
    let temp = table_ref(e, b.temp);
    let on: Vec<String> = b.keys.iter().map(|(u, t)| format!("t.{} = u.{}", id(t), id(u))).collect();
    // The `WHERE` of PostgreSQL's and SQLite's `UPDATE` puts each key on a line of its own; the
    // conditions are joined so, not split again, as a quoted name may hold ` AND `.
    let on_lines = on.join("\n  AND ");
    let on = on.join(" AND ");
    let differs = |u: &str, t: &str| {
        let (t, u) = (format!("t.{}", id(t)), format!("u.{}", id(u)));
        match e {
            Engine::Mysql => format!("NOT ({t} <=> {u})"),
            _ if b.distinct_from => format!("{t} IS DISTINCT FROM {u}"),
            _ => format!("({t} <> {u} OR ({t} IS NULL AND {u} IS NOT NULL) OR ({t} IS NOT NULL AND {u} IS NULL))"),
        }
    };
    let mut s = String::new();
    let keys: Vec<&str> = b.keys.iter().map(|(_, t)| t.as_str()).collect();
    let _ = writeln!(s, "-- The rows uploaded into {temp}, matched with {} by {}.", b.target, keys.join(", "));
    s.push_str(match e {
        Engine::Mssql => "BEGIN TRANSACTION;\n\n",
        Engine::Mysql => "START TRANSACTION;\n\n",
        _ => "BEGIN;\n\n",
    });
    let mut select: Vec<String> = b.keys.iter().map(|(_, t)| format!("t.{}", id(t))).collect();
    for (u, t) in b.sets {
        select.push(format!("t.{} AS {}", id(t), id(&format!("{t}_now"))));
        select.push(format!("u.{} AS {}", id(u), id(&format!("{t}_new"))));
    }
    let from = format!("FROM {} AS t\nJOIN {temp} AS u ON {on}", b.target);
    if b.sets.is_empty() {
        let _ = writeln!(s, "-- The target rows the upload has a row for:\nSELECT {}\n{from};\n", select.join(", "));
        s.push_str("-- No column is matched to set: match one in the upload dialog to have the UPDATE written.\n");
        return s;
    }
    let changes: Vec<String> = b.sets.iter().map(|(u, t)| differs(u, t)).collect();
    let _ =
        writeln!(s, "-- The rows that change, with their values now and after:\nSELECT {}\n{from}\nWHERE {};\n", select.join(", "), changes.join("\n   OR "));
    let set_plain: Vec<String> = b.sets.iter().map(|(u, t)| format!("{} = u.{}", id(t), id(u))).collect();
    match e {
        Engine::Mssql => {
            let _ = writeln!(s, "UPDATE t SET {}\n{from};", set_plain.join(", "));
        }
        Engine::Mysql => {
            let set: Vec<String> = b.sets.iter().map(|(u, t)| format!("t.{} = u.{}", id(t), id(u))).collect();
            let _ = writeln!(s, "UPDATE {} AS t\nJOIN {temp} AS u ON {on}\nSET {};", b.target, set.join(", "));
        }
        _ => {
            let _ = writeln!(s, "UPDATE {} AS t SET {}\nFROM {temp} AS u\nWHERE {on_lines};", b.target, set_plain.join(", "));
        }
    }
    s.push_str("\n-- Check the rows it affected, then COMMIT; or ROLLBACK;\n");
    s
}

//! The statements of an upload on its target (PLAN-UPLOAD sections 3 to 7): the temporary table
//! made and filled, its key added after the rows, its duplicates found, and the catalog questions
//! asked on the target's session: whether the name would hide anything, the target table's
//! columns, the session's settings, and which of its temporary tables are still there.
//!
//! Every name in these statements is quoted for its dialect, every string written by
//! [`string_literal`], so names and table names as typed cannot change the statement.

use super::UploadColumn;
use super::shown_name;
use crate::driver::Engine;
use crate::sql::{Dialect, TokenKind, ident_text, string_literal, tokenize};
use crate::value::Cell;

/// The temporary table `name` as the statements write it: SQL Server's starts with `#`, which a
/// plain name needs no brackets for.
pub fn table_ref(engine: Engine, name: &str) -> String {
    let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    match engine {
        Engine::Mssql if plain => shown_name(engine, name),
        _ => engine.quote_ident(&shown_name(engine, name)).into_owned(),
    }
}

fn q(engine: Engine, name: &str) -> String {
    engine.quote(name)
}

/// `CREATE` of the temporary table: each column as declared, with its collation, key columns
/// `NOT NULL`; no key yet, which comes after the rows ([`key_sql`]).
pub fn create_sql(engine: Engine, name: &str, columns: &[UploadColumn]) -> String {
    let defs: Vec<String> = columns
        .iter()
        .map(|c| {
            let mut d = format!("{} {}", q(engine, &c.name), c.type_sql);
            match (&c.collation, engine) {
                (Some(coll), _) => {
                    d.push_str(" COLLATE ");
                    d.push_str(coll);
                }
                // `#` tables live in `tempdb`, whose collation may not be the database's.
                (None, Engine::Mssql) if matches!(c.family(engine), super::Family::Text { .. }) => d.push_str(" COLLATE DATABASE_DEFAULT"),
                _ => {}
            }
            if c.key {
                d.push_str(" NOT NULL");
            } else if engine == Engine::Mysql && c.type_sql.trim().to_ascii_lowercase().starts_with("timestamp") {
                // Without it, MySQL 5.7 and MariaDB before 10.10 (`explicit_defaults_for_timestamp`
                // off) make the column NOT NULL and store the current time for a NULL.
                d.push_str(" NULL");
            }
            d
        })
        .collect();
    let head = match engine {
        Engine::Mssql => "CREATE TABLE",
        Engine::Mysql => "CREATE TEMPORARY TABLE",
        _ => "CREATE TEMP TABLE",
    };
    format!("{head} {} ({})", table_ref(engine, name), defs.join(", "))
}

/// The start of an `INSERT` batch, before its tuples.
pub fn insert_head(engine: Engine, name: &str, columns: &[UploadColumn]) -> String {
    let names: Vec<String> = columns.iter().map(|c| q(engine, &c.name)).collect();
    format!("INSERT INTO {} ({}) VALUES ", table_ref(engine, name), names.join(", "))
}

/// PostgreSQL's `COPY` of the rows, in its text format.
pub fn copy_sql(name: &str, columns: &[UploadColumn]) -> String {
    let names: Vec<String> = columns.iter().map(|c| q(Engine::Postgres, &c.name)).collect();
    format!("COPY {} ({}) FROM STDIN", table_ref(Engine::Postgres, name), names.join(", "))
}

fn key_names(engine: Engine, columns: &[UploadColumn]) -> Vec<String> {
    columns.iter().filter(|c| c.key).map(|c| q(engine, &c.name)).collect()
}

/// The key, added once the rows are in, so the server finds duplicates under its own rules: a
/// primary key without a name (a constraint's name must be unique in all of SQL Server's
/// `tempdb`); a unique index on SQLite, which adds no primary key to a table. `None` without key
/// columns.
pub fn key_sql(engine: Engine, name: &str, columns: &[UploadColumn]) -> Option<String> {
    let keys = key_names(engine, columns);
    if keys.is_empty() {
        return None;
    }
    let table = table_ref(engine, name);
    Some(match engine {
        Engine::Sqlite => format!("CREATE UNIQUE INDEX temp.{} ON {table} ({})", q(engine, &format!("_kvero_key_{name}")), keys.join(", ")),
        _ => format!("ALTER TABLE {table} ADD PRIMARY KEY ({})", keys.join(", ")),
    })
}

/// The most duplicate keys the error names.
pub const DUPLICATES_SHOWN: usize = 10;

/// The keys the rows hold more than once, with how often: what the error names when the key could
/// not be added. `None` without key columns, and for an engine without SQL, which takes no
/// uploads.
pub fn duplicates_sql(engine: Engine, name: &str, columns: &[UploadColumn]) -> Option<String> {
    let keys = key_names(engine, columns);
    if keys.is_empty() {
        return None;
    }
    let k = keys.join(", ");
    let from = format!("{} GROUP BY {k} HAVING count(*) > 1 ORDER BY count(*) DESC", table_ref(engine, name));
    Some(engine.sql_dialect()?.select_first(DUPLICATES_SHOWN, &format!("{k}, count(*)"), &from, " "))
}

/// PostgreSQL's `ANALYZE` of the table: autovacuum never analyzes a temporary table, and the
/// user's join would be planned blind.
pub fn analyze_sql(engine: Engine, name: &str) -> Option<String> {
    (engine == Engine::Postgres).then(|| format!("ANALYZE {}", table_ref(engine, name)))
}

/// The staging table of SQL Server's bulk load (PLAN-UPLOAD U5), in the session's `tempdb` like
/// the upload's own table: the rows go into it as they are written ([`super::Loaded`]), then into
/// the upload's table with one `INSERT … SELECT` ([`load_insert_sql`]), where the server converts
/// each value as it converts an `INSERT`'s literal, and where the row it refuses can be found.
pub const LOAD_TABLE: &str = "#kvero_upload_rows";

/// Makes [`LOAD_TABLE`], dropping one an earlier upload left: the row's number `n`, then one
/// column per upload column, `varbinary(max)` for a binary one and `nvarchar(max)` for every
/// other, with the column's collation as a string literal of the database would have it.
pub fn load_create_sql(columns: &[UploadColumn]) -> String {
    let mut sql = format!("{}; CREATE TABLE {LOAD_TABLE} (n bigint NOT NULL", load_drop_sql());
    for (i, c) in columns.iter().enumerate() {
        if matches!(c.family(Engine::Mssql), super::Family::Binary { .. }) {
            sql.push_str(&format!(", v{i} varbinary(max) NULL"));
        } else {
            sql.push_str(&format!(", v{i} nvarchar(max) COLLATE {} NULL", c.collation.as_deref().unwrap_or("DATABASE_DEFAULT")));
        }
    }
    sql.push(')');
    sql
}

/// The staged rows into the upload's table `name`: all of them, or those numbered `first` to
/// `last`.
pub fn load_insert_sql(name: &str, columns: &[UploadColumn], range: Option<(u64, u64)>) -> String {
    let names: Vec<String> = columns.iter().map(|c| q(Engine::Mssql, &c.name)).collect();
    let values: Vec<String> = (0..columns.len()).map(|i| format!("v{i}")).collect();
    let mut sql = format!("INSERT INTO {} ({}) SELECT {} FROM {LOAD_TABLE}", table_ref(Engine::Mssql, name), names.join(", "), values.join(", "));
    if let Some((first, last)) = range {
        sql.push_str(&format!(" WHERE n BETWEEN {first} AND {last}"));
    }
    sql
}

/// Drops [`LOAD_TABLE`].
pub fn load_drop_sql() -> String {
    mssql_drop(LOAD_TABLE)
}

/// SQL Server's drop of `#` table `table` if it is there, in the form SQL Server 2012 and 2014
/// take too (`DROP TABLE IF EXISTS` came with 2016).
fn mssql_drop(table: &str) -> String {
    format!("IF OBJECT_ID({}) IS NOT NULL DROP TABLE {table}", string_literal(Dialect::Mssql, &format!("tempdb..{table}")))
}

/// The temporary table `name` as a statement writes it wherever the session is: MySQL's lives in
/// the database it was made in, `database`, which a `USE` since has left.
fn temp_ref(engine: Engine, name: &str, database: Option<&str>) -> String {
    match (engine, database) {
        (Engine::Mysql, Some(db)) => format!("{}.{}", q(engine, db), table_ref(engine, name)),
        _ => table_ref(engine, name),
    }
}

/// Drops the temporary table, and nothing else of that name: PostgreSQL's `pg_temp` and SQLite's
/// `temp` schema named, MySQL's `TEMPORARY` in `database`, the one it was made in (the current
/// one when `None`), SQL Server's `#`.
pub fn drop_sql(engine: Engine, name: &str, database: Option<&str>) -> String {
    match engine {
        Engine::Postgres => format!("DROP TABLE IF EXISTS pg_temp.{}", q(engine, name)),
        Engine::Mysql => format!("DROP TEMPORARY TABLE IF EXISTS {}", temp_ref(engine, name, database)),
        Engine::Sqlite => format!("DROP TABLE IF EXISTS temp.{}", q(engine, name)),
        _ => mssql_drop(&table_ref(engine, name)),
    }
}

/// The question whether `name` would hide or meet anything the user's statements could mean, on
/// the tab's session; [`name_taken`] reads its one row. PostgreSQL looks in `pg_temp` before every
/// schema on the path; MySQL's temporary table hides a table or view of the current database;
/// SQLite's `temp` schema hides `main`'s and the attached ones'; SQL Server's `#` names meet only
/// the session's own.
pub fn name_check_sql(engine: Engine, name: &str) -> String {
    match engine {
        Engine::Mssql => format!("SELECT OBJECT_ID({})", string_literal(Dialect::Mssql, &format!("tempdb..#{name}"))),
        Engine::Postgres => format!("SELECT pg_catalog.to_regclass({})::pg_catalog.text", string_literal(Dialect::Postgres, name)),
        Engine::Mysql => format!(
            "SELECT DATABASE(), (SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = {})",
            string_literal(Dialect::Mysql, name)
        ),
        _ => format!("SELECT count(*) FROM pragma_table_list WHERE name = {} COLLATE NOCASE", string_literal(Dialect::Sqlite, name)),
    }
}

/// What [`name_check_sql`]'s row says: nothing in the way, or why the upload is refused.
pub fn name_taken(engine: Engine, name: &str, row: &[Cell<'_>]) -> Result<(), String> {
    let first = row.first().copied().unwrap_or(Cell::Null);
    let count = |c: Cell<'_>| match c {
        Cell::Int(n) => n,
        Cell::Text(t) => t.parse().unwrap_or(0),
        _ => 0,
    };
    let shown = shown_name(engine, name);
    match engine {
        Engine::Mysql if first.is_null() => Err("Choose a database first (USE …): MySQL makes a temporary table in the current database".into()),
        Engine::Mysql if count(row.get(1).copied().unwrap_or(Cell::Null)) > 0 => {
            Err(format!("The database has a table or view {name}, which a temporary table of that name would hide; choose another name"))
        }
        Engine::Mysql => Ok(()),
        Engine::Sqlite if count(first) > 0 => Err(format!("{name} names a table or view already, which a temporary table would hide; choose another name")),
        Engine::Sqlite => Ok(()),
        Engine::Postgres => match first {
            Cell::Text(found) => Err(format!("{name} already means {found} on this session; choose another name")),
            _ => Ok(()),
        },
        _ if !first.is_null() => Err(format!("This session has a table {shown} already; choose another name, or drop it first")),
        _ => Ok(()),
    }
}

/// The question for the session's settings that change what the upload writes: MySQL's current
/// database, its `sql_mode` (`NO_BACKSLASH_ESCAPES`) and `max_allowed_packet`.
pub fn settings_sql(engine: Engine) -> Option<&'static str> {
    (engine == Engine::Mysql).then_some("SELECT DATABASE(), @@SESSION.sql_mode, @@SESSION.max_allowed_packet")
}

/// What MySQL's settings row says: whether a backslash is an escape, and the most bytes a
/// statement may have.
pub fn read_settings(row: &[Cell<'_>]) -> (bool, Option<u64>) {
    let mode = match row.get(1) {
        Some(Cell::Text(t)) => t.to_ascii_uppercase(),
        _ => String::new(),
    };
    let packet = match row.get(2) {
        Some(Cell::Int(n)) => Some(*n as u64),
        Some(Cell::Text(t)) => t.parse().ok(),
        _ => None,
    };
    (!mode.split(',').any(|m| m.trim() == "NO_BACKSLASH_ESCAPES"), packet)
}

/// The parts of a table's name as typed: `dbo.Orders` is `dbo` and `Orders`, `[my db].[t]` is
/// `my db` and `t`, each unquoted. `None` for anything else, and for an engine without SQL.
pub fn name_parts(engine: Engine, typed: &str) -> Option<Vec<String>> {
    let toks: Vec<_> = tokenize(engine.sql_dialect()?, typed).into_iter().filter(|t| t.kind != TokenKind::Whitespace).collect();
    let mut parts = Vec::new();
    let mut want_name = true;
    for t in &toks {
        match t.kind {
            TokenKind::Word | TokenKind::QuotedIdent if want_name => {
                parts.push(ident_text(typed, t));
                want_name = false;
            }
            TokenKind::Dot if !want_name => want_name = true,
            _ => return None,
        }
    }
    (!parts.is_empty() && !want_name && parts.len() <= 3).then_some(parts)
}

/// The question for the columns of target table `typed` (as typed, maybe with its schema or
/// database), on the tab's session: per column its name, its type as the server writes it, and
/// its collation, in their order. SQL Server's alias types are read as their base types and its
/// `rowversion` as `binary(8)`, which can be written; PostgreSQL's `format_type`; MySQL's
/// `COLUMN_TYPE`; SQLite's declared types.
///
/// SQL Server and PostgreSQL get the name as typed, once it is known to be only a name: their own
/// parser reads it as the user's statements will (PostgreSQL folds an unquoted `Orders` to
/// `orders`). MySQL and SQLite are asked by its parts.
pub fn target_columns_sql(engine: Engine, typed: &str) -> Result<String, String> {
    let parts = name_parts(engine, typed).ok_or_else(|| format!("{typed} is not a table name"))?;
    let typed = typed.trim();
    Ok(match engine {
        Engine::Mssql => {
            let db = if parts.len() == 3 { format!("{}.", q(engine, &parts[0])) } else { String::new() };
            format!(
                "SELECT c.name, CASE \
                 WHEN b.base IN ('varchar', 'char', 'varbinary', 'binary') THEN b.base + '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length AS varchar(10)) END + ')' \
                 WHEN b.base IN ('nvarchar', 'nchar') THEN b.base + '(' + CASE WHEN c.max_length = -1 THEN 'max' ELSE CAST(c.max_length / 2 AS varchar(10)) END + ')' \
                 WHEN b.base IN ('decimal', 'numeric') THEN b.base + '(' + CAST(c.precision AS varchar(10)) + ',' + CAST(c.scale AS varchar(10)) + ')' \
                 WHEN b.base IN ('datetime2', 'datetimeoffset', 'time') THEN b.base + '(' + CAST(c.scale AS varchar(10)) + ')' \
                 WHEN b.base = 'timestamp' THEN 'binary(8)' ELSE b.base END, c.collation_name \
                 FROM {db}sys.columns AS c JOIN {db}sys.types AS t ON t.user_type_id = c.user_type_id \
                 CROSS APPLY (SELECT CASE WHEN t.is_assembly_type = 1 THEN t.name ELSE TYPE_NAME(c.system_type_id) END AS base) AS b \
                 WHERE c.object_id = OBJECT_ID({}) ORDER BY c.column_id",
                string_literal(Dialect::Mssql, typed)
            )
        }
        Engine::Postgres => {
            format!(
                "SELECT a.attname::pg_catalog.text, pg_catalog.format_type(a.atttypid, a.atttypmod), \
                 CASE WHEN a.attcollation <> 0 AND a.attcollation <> t.typcollation \
                 THEN pg_catalog.quote_ident(n.nspname) || '.' || pg_catalog.quote_ident(co.collname) END \
                 FROM pg_catalog.pg_attribute AS a JOIN pg_catalog.pg_type AS t ON t.oid = a.atttypid \
                 LEFT JOIN pg_catalog.pg_collation AS co ON co.oid = a.attcollation \
                 LEFT JOIN pg_catalog.pg_namespace AS n ON n.oid = co.collnamespace \
                 WHERE a.attrelid = pg_catalog.to_regclass({}) AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                string_literal(Dialect::Postgres, typed)
            )
        }
        Engine::Mysql => {
            let (schema, table) = match parts.as_slice() {
                [t] => ("DATABASE()".to_string(), t),
                [s, t] => (string_literal(Dialect::Mysql, s), t),
                _ => return Err(format!("{typed} is not a table name: MySQL names a table by its database and its name")),
            };
            format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE, COLLATION_NAME FROM information_schema.COLUMNS \
                 WHERE TABLE_SCHEMA = {schema} AND TABLE_NAME = {} ORDER BY ORDINAL_POSITION",
                string_literal(Dialect::Mysql, table)
            )
        }
        _ => match parts.as_slice() {
            [t] => format!("SELECT name, type, NULL FROM pragma_table_info({})", string_literal(Dialect::Sqlite, t)),
            [s, t] => format!("SELECT name, type, NULL FROM pragma_table_info({}, {})", string_literal(Dialect::Sqlite, t), string_literal(Dialect::Sqlite, s)),
            _ => return Err(format!("{typed} is not a table name")),
        },
    })
}

/// How the session is asked which of its temporary tables are still there: one query that lists
/// those still there, or (MySQL, which lists no temporary table anywhere) a probe per name that
/// fails once the table is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StillThere {
    Query(String),
    Probes(Vec<(String, String)>),
}

/// See [`StillThere`]; `names` are the tables' names as the upload made them.
pub fn still_there(engine: Engine, tables: &[(String, Option<String>)]) -> Option<StillThere> {
    if tables.is_empty() {
        return None;
    }
    let names: Vec<String> = tables.iter().map(|(n, _)| n.clone()).collect();
    let names = &names[..];
    let list = |dialect: Dialect| names.iter().map(|n| string_literal(dialect, n)).collect::<Vec<_>>().join(", ");
    Some(match engine {
        Engine::Mssql => {
            let rows: Vec<String> = names.iter().map(|n| format!("({})", string_literal(Dialect::Mssql, n))).collect();
            StillThere::Query(format!("SELECT n FROM (VALUES {}) AS v (n) WHERE OBJECT_ID(N'tempdb..#' + n) IS NOT NULL", rows.join(", ")))
        }
        Engine::Postgres => StillThere::Query(format!(
            "SELECT c.relname::pg_catalog.text FROM pg_catalog.pg_class AS c WHERE c.relnamespace = pg_catalog.pg_my_temp_schema() AND c.relname IN ({})",
            list(Dialect::Postgres)
        )),
        Engine::Mysql => {
            StillThere::Probes(tables.iter().map(|(n, db)| (n.clone(), format!("SELECT 1 FROM {} WHERE 1 = 0", temp_ref(engine, n, db.as_deref())))).collect())
        }
        _ => StillThere::Query(format!("SELECT name FROM sqlite_temp_master WHERE type = 'table' AND name IN ({})", list(Dialect::Sqlite))),
    })
}

/// The statement that commits what a statement of the upload opened, in a session that opens
/// transactions by itself (MySQL's `autocommit = 0`, SQL Server's `IMPLICIT_TRANSACTIONS`).
pub fn commit_sql(engine: Engine) -> &'static str {
    match engine {
        Engine::Mssql => "IF @@TRANCOUNT > 0 COMMIT TRANSACTION",
        _ => "COMMIT",
    }
}

/// The statement that rolls back what a statement of the upload opened and then failed in, in
/// such a session ([`commit_sql`]). SQL Server may have rolled it back already with the error.
pub fn rollback_sql(engine: Engine) -> &'static str {
    match engine {
        Engine::Mssql => "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
        _ => "ROLLBACK",
    }
}

//! The SQLite driver's catalog: the schemas, tables, columns, keys, indexes and triggers of a
//! session's files, read on the session's thread from the pragmas and `sqlite_master`.

use kvero_core::driver::{ColumnKind, DbError, Engine, Stage};
use kvero_core::schema::{
    ColumnExtra, ColumnInfo, ForeignKey, IndexInfo, IndexPart, KeyKind, RoutineInfo, SchemaPath, TableExtra, TableInfo, TableKind, TriggerInfo,
};
use kvero_core::sql::{Dialect, TokenKind, tokenize};
use rusqlite::Connection;

use super::{SqliteSession, opt_text, text};
use crate::catalog::{Catalog, fold};

/// A place is a schema: `main`, `temp` or an attached file's name. Each part is read on the
/// session's thread, from the pragmas and `sqlite_master`.
impl Catalog for SqliteSession {
    type Place = String;

    fn place(&self, path: &SchemaPath) -> String {
        path.schema.as_deref().or(Engine::Sqlite.default_schema()).unwrap_or_default().to_string()
    }

    async fn databases(&mut self) -> Result<Vec<String>, DbError> {
        self.on_thread(databases).await
    }

    /// The files of the connection, which SQL names as schemas.
    async fn schemas(&mut self, _: Option<&str>) -> Result<Vec<String>, DbError> {
        self.on_thread(databases).await
    }

    async fn tables(&mut self, schema: &String) -> Result<Vec<TableInfo>, DbError> {
        let (s, hidden) = (schema.clone(), self.hidden);
        self.on_thread(move |c| tables(c, &s, hidden)).await
    }

    async fn columns(&mut self, schema: &String, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        let (s, t) = (schema.clone(), table.to_string());
        let columns = self.on_thread(move |c| columns(c, &s, &t)).await?;
        if columns.is_empty() {
            return Err(DbError::new(Stage::Schema, format!("no table {schema}.{table}")));
        }
        Ok(columns)
    }

    /// SQLite has no stored procedures or functions: the application registers its own.
    async fn routines(&mut self, _: &String) -> Result<Vec<RoutineInfo>, DbError> {
        Ok(Vec::new())
    }

    async fn foreign_keys(&mut self, schema: &String, table: &str) -> Result<Vec<ForeignKey>, DbError> {
        let (s, t) = (schema.clone(), table.to_string());
        self.on_thread(move |c| foreign_keys(c, &s, &t)).await
    }

    async fn indexes(&mut self, schema: &String, table: &str, with_texts: bool) -> Result<Vec<IndexInfo>, DbError> {
        let (s, t) = (schema.clone(), table.to_string());
        self.on_thread(move |c| indexes(c, &s, &t, with_texts)).await
    }

    async fn triggers(&mut self, schema: &String, table: &str) -> Result<Vec<TriggerInfo>, DbError> {
        let (s, t) = (schema.clone(), table.to_string());
        self.on_thread(move |c| triggers(c, &s, &t)).await
    }

    async fn extra(&mut self, schema: &String, table: &str) -> Result<TableExtra, DbError> {
        let (s, t) = (schema.clone(), table.to_string());
        self.on_thread(move |c| extra(c, &s, &t)).await
    }
}

/// The rows of `PRAGMA schema.name(of)`, each made by `row`.
fn pragma<T>(conn: &Connection, schema: &str, name: &str, of: &str, row: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>) -> rusqlite::Result<Vec<T>> {
    let q = |n: &str| Engine::Sqlite.quote(n);
    let mut st = conn.prepare(&format!("PRAGMA {}.{name}({})", q(schema), q(of)))?;
    st.query_map([], row)?.collect()
}

/// A table's indexes as `index_list` has them: the name, whether it is unique, how it came
/// about (`pk` for the primary key's own), and whether it is partial.
fn index_list(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<(String, bool, String, bool)>> {
    pragma(conn, schema, "index_list", table, |r| Ok((text(r, 1)?, r.get::<_, i64>(2)? != 0, text(r, 3)?, r.get::<_, i64>(4)? != 0)))
}

/// A column of a foreign key, as `foreign_key_list` has it.
struct KeyColumn {
    /// The key's number in the table.
    key: i64,
    target_table: String,
    column: String,
    /// `None` where the key names no target columns: it refers to the target's primary key.
    target_column: Option<String>,
}

/// A table's foreign keys, a row per column.
fn foreign_key_list(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<KeyColumn>> {
    pragma(conn, schema, "foreign_key_list", table, |r| {
        Ok(KeyColumn { key: r.get(0)?, target_table: text(r, 2)?, column: text(r, 3)?, target_column: opt_text(r, 4)? })
    })
}

/// The files of the connection: `main`, `temp` and the attached ones.
fn databases(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut st = conn.prepare("PRAGMA database_list")?;
    st.query_map([], |r| text(r, 1))?.collect()
}

/// The tables and views of `schema`, but SQLite's own and those whose names start as one of
/// `hidden` ([`super::Options::hidden`]). Each start is a bound pattern, its `%`, `_` and `\`
/// escaped, so that it matches only as written.
fn tables(conn: &Connection, schema: &str, hidden: &[&str]) -> rusqlite::Result<Vec<TableInfo>> {
    let patterns: Vec<String> = hidden
        .iter()
        .map(|p| {
            let mut like: String = p.chars().flat_map(|c| if matches!(c, '\\' | '_' | '%') { vec!['\\', c] } else { vec![c] }).collect();
            like.push('%');
            like
        })
        .collect();
    let sql = format!(
        "SELECT name, type FROM {}.sqlite_master WHERE type IN ('table', 'view') \
         AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'{} ORDER BY name",
        Engine::Sqlite.quote(schema),
        " AND name NOT LIKE ? ESCAPE '\\'".repeat(patterns.len())
    );
    let mut st = conn.prepare(&sql)?;
    st.query_map(rusqlite::params_from_iter(&patterns), |r| {
        let kind = if text(r, 1)? == "view" { TableKind::View } else { TableKind::Table };
        Ok(TableInfo::new(text(r, 0)?, kind))
    })?
    .collect()
}

/// A table's columns, none for a table that is not there.
fn columns(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<ColumnInfo>> {
    let foreign: Vec<String> = foreign_key_list(conn, schema, table)?.into_iter().map(|k| k.column).collect();
    let indexes = index_list(conn, schema, table)?;
    // Whether a primary key can hold NULL depends on the table. In a rowid table it can, unless
    // it is the rowid itself (`INTEGER PRIMARY KEY`, the one kind of key without an index of its
    // own) or the column says NOT NULL. WITHOUT ROWID and STRICT tables refuse NULL in it.
    let own_index = indexes.iter().any(|(_, _, origin, _)| origin == "pk");
    let (without_rowid, strict) = conn
        .query_row(&format!("PRAGMA {}.table_list({})", Engine::Sqlite.quote(schema), Engine::Sqlite.quote(table)), [], |r| {
            Ok((r.get::<_, i64>(4)? != 0, r.get::<_, i64>(5)? != 0))
        })
        .unwrap_or((false, false));
    let key_not_null = without_rowid || strict || !own_index;
    // A UNIQUE constraint or a `CREATE UNIQUE INDEX` (B68) makes its columns unique keys, as the
    // other databases' unique indexes do. A partial index holds only for some rows, so it does
    // not; an expression in one has no column (its name is NULL).
    let mut unique = Vec::new();
    for (name, is_unique, origin, partial) in indexes {
        if is_unique && origin != "pk" && !partial {
            unique.extend(pragma(conn, schema, "index_info", &name, |r| opt_text(r, 2))?.into_iter().flatten());
        }
    }
    let rows =
        pragma(conn, schema, "table_xinfo", table, |r| Ok((text(r, 1)?, text(r, 2)?, r.get::<_, i64>(3)? != 0, r.get::<_, i64>(5)? > 0, r.get::<_, i64>(6)?)))?;
    Ok(rows
        .into_iter()
        .filter(|(.., hidden)| *hidden != 1)
        .map(|(name, type_name, notnull, pk, _)| {
            let key = if pk {
                KeyKind::Primary
            } else if foreign.contains(&name) {
                KeyKind::Foreign
            } else if unique.contains(&name) {
                KeyKind::Unique
            } else {
                KeyKind::None
            };
            let kind = ColumnKind::from_type_name(Engine::Sqlite, &type_name);
            ColumnInfo { name, type_name, kind, nullable: !notnull && !(pk && key_not_null), key, description: None }
        })
        .collect())
}

fn foreign_keys(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<ForeignKey>> {
    let mut keys = fold(
        foreign_key_list(conn, schema, table)?,
        |k| k.key,
        |k| ForeignKey {
            name: format!("fk{}", k.key),
            columns: Vec::new(),
            target: SchemaPath::new(None, Some(schema)),
            target_table: k.target_table.clone(),
            target_columns: Vec::new(),
        },
        |fk, k| {
            fk.columns.push(k.column);
            fk.target_columns.extend(k.target_column);
        },
    );
    // A key written `REFERENCES parent` has no target columns in the pragma: it refers to the
    // parent's primary key, whose columns pair with the key's in their order within the primary
    // key, not within the table. A parent that is not there or has none leaves the list empty.
    for fk in keys.iter_mut().filter(|fk| fk.target_columns.is_empty()) {
        let Ok(rows) = pragma(conn, schema, "table_info", &fk.target_table, |r| Ok((r.get::<_, i64>(5)?, text(r, 1)?))) else { continue };
        let mut key: Vec<(i64, String)> = rows.into_iter().filter(|(pk, _)| *pk > 0).collect();
        key.sort_by_key(|(pk, _)| *pk);
        if key.len() == fk.columns.len() {
            fk.target_columns = key.into_iter().map(|(_, name)| name).collect();
        }
    }
    Ok(keys)
}

/// A table's indexes, and with `with_texts` the conditions of partial ones (from their
/// `CREATE INDEX`).
fn indexes(conn: &Connection, schema: &str, table: &str, with_texts: bool) -> rusqlite::Result<Vec<IndexInfo>> {
    let mut out = Vec::new();
    for (name, unique, origin, partial) in index_list(conn, schema, table)? {
        let parts = pragma(conn, schema, "index_xinfo", &name, |r| Ok((r.get::<_, i64>(1)?, opt_text(r, 2)?, r.get::<_, i64>(5)?)))?
            .into_iter()
            .filter_map(|(cid, column, key)| match (cid, key) {
                (_, 0) => None,
                (-2, _) => Some(IndexPart::Expression(None)),
                (-1, _) => Some(IndexPart::Column("rowid".to_string())),
                _ => Some(IndexPart::Column(column.unwrap_or_default())),
            })
            .collect();
        let predicate = if with_texts && partial {
            let sql = format!("SELECT sql FROM {}.sqlite_master WHERE type = 'index' AND name = ?1", Engine::Sqlite.quote(schema));
            let create: Option<String> = conn.query_row(&sql, [&name], |r| opt_text(r, 0)).ok().flatten();
            create.and_then(|q| where_clause(&q))
        } else {
            None
        };
        out.push(IndexInfo { name, parts, unique, primary: origin == "pk", partial, clustered: false, predicate });
    }
    Ok(out)
}

fn triggers(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<Vec<TriggerInfo>> {
    let sql = format!("SELECT name, sql FROM {}.sqlite_master WHERE type = 'trigger' AND tbl_name = ?1 ORDER BY name", Engine::Sqlite.quote(schema));
    let mut st = conn.prepare(&sql)?;
    st.query_map([table], |r| Ok(TriggerInfo { name: text(r, 0)?, fires: opt_text(r, 1)?.map(|q| trigger_fires(&q)).unwrap_or_default() }))?.collect()
}

/// The code around a table: a view's body and the columns' defaults.
fn extra(conn: &Connection, schema: &str, table: &str) -> rusqlite::Result<TableExtra> {
    let sql = format!("SELECT sql FROM {}.sqlite_master WHERE type = 'view' AND name = ?1", Engine::Sqlite.quote(schema));
    let definition = conn.query_row(&sql, [table], |r| opt_text(r, 0)).ok().flatten();
    let columns = pragma(conn, schema, "table_xinfo", table, |r| Ok((text(r, 1)?, opt_text(r, 4)?)))?
        .into_iter()
        .filter(|(_, default)| default.is_some())
        .map(|(name, default)| ColumnExtra { name, default, ..ColumnExtra::default() })
        .collect();
    Ok(TableExtra { definition, columns, ..TableExtra::default() })
}

/// When a trigger fires, from its `CREATE TRIGGER`: the words before `ON`, as `before insert`
/// or `instead of update`. SQLite keeps no other record of it. The words are matched whole, so
/// a name that holds one (`after_insert`, `"before x"`) is not taken for it; a trigger written
/// without BEFORE or AFTER names its event only.
fn trigger_fires(create: &str) -> String {
    let lower = create.to_ascii_lowercase();
    let words: Vec<&str> = lower.split_whitespace().take_while(|w| *w != "on" && *w != "begin").collect();
    let has = |w: &str| words.contains(&w);
    let timing = if has("instead") {
        "instead of "
    } else if has("before") {
        "before "
    } else if has("after") {
        "after "
    } else {
        ""
    };
    let event = ["insert", "update", "delete"].into_iter().find(|e| has(e)).unwrap_or("");
    format!("{timing}{event}").trim().to_string()
}

/// The condition of a partial index from its `CREATE INDEX … WHERE …`: what follows the last
/// `WHERE` outside strings and comments.
fn where_clause(create: &str) -> Option<String> {
    let toks = tokenize(Dialect::Sqlite, create);
    let at = toks.iter().rposition(|t| t.kind == TokenKind::Word && t.text(create).eq_ignore_ascii_case("WHERE"))?;
    Some(create[toks[at].end..].trim().to_string()).filter(|w| !w.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_index_conditions() {
        assert_eq!(where_clause("CREATE INDEX i ON t(a) WHERE a > 0 AND b = 'where'").as_deref(), Some("a > 0 AND b = 'where'"));
        assert_eq!(where_clause("CREATE INDEX i ON t(a)"), None);
    }

    #[test]
    fn trigger_timing_from_its_create() {
        assert_eq!(trigger_fires("CREATE TRIGGER t1 AFTER INSERT ON orders BEGIN UPDATE x SET a = 1; END"), "after insert");
        assert_eq!(trigger_fires("create temp trigger if not exists \"before x\" instead of update of a on v begin select 1; end"), "instead of update");
        assert_eq!(trigger_fires("CREATE TRIGGER after_insert DELETE ON orders BEGIN SELECT 1; END"), "delete");
    }

    /// The list leaves out SQLite's own tables and those that start as a hidden start does, as
    /// written: a `_`, `%`, `\` or quote in a start matches only itself.
    #[test]
    fn tables_leave_out_the_hidden_starts() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE _kvero_pin_tmp_1 (a); CREATE TABLE xkvero_pin_tmp_2 (a); CREATE TABLE \"it's_1\" (a); CREATE TABLE \"its_1\" (a);
             CREATE TABLE \"50%_off\" (a); CREATE TABLE \"50x_off\" (a); CREATE TABLE \"a\\b\" (a); CREATE TABLE \"ab\" (a);
             CREATE VIEW sqlitex AS SELECT 1; CREATE TABLE plain (a);",
        )
        .unwrap();
        let names = |hidden: &[&str]| tables(&conn, "main", hidden).unwrap().into_iter().map(|t| t.name).collect::<Vec<_>>();
        assert_eq!(names(&[]), ["50%_off", "50x_off", "_kvero_pin_tmp_1", "a\\b", "ab", "it's_1", "its_1", "plain", "sqlitex", "xkvero_pin_tmp_2"]);
        assert_eq!(names(&["_kvero_pin_tmp_", "it's", "50%", "a\\"]), ["50x_off", "ab", "its_1", "plain", "sqlitex", "xkvero_pin_tmp_2"]);
    }

    /// A key written `REFERENCES parent` maps to the parent's primary key in its key order, not
    /// its table order; a key with its target columns written out keeps them.
    #[test]
    fn foreign_keys_to_a_primary_key_name_its_columns() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE parent (a INT, b INT, PRIMARY KEY (b, a));
             CREATE TABLE other (id INTEGER PRIMARY KEY, code TEXT UNIQUE);
             CREATE TABLE child (x INT, y INT, o INT REFERENCES other, c TEXT REFERENCES other (code),
                                 FOREIGN KEY (x, y) REFERENCES parent);",
        )
        .unwrap();
        let mut keys: Vec<(Vec<String>, String, Vec<String>)> =
            foreign_keys(&conn, "main", "child").unwrap().into_iter().map(|f| (f.columns, f.target_table, f.target_columns)).collect();
        keys.sort();
        let s = |v: &[&str]| v.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        assert_eq!(
            keys,
            [
                (s(&["c"]), "other".to_string(), s(&["code"])),
                (s(&["o"]), "other".to_string(), s(&["id"])),
                (s(&["x", "y"]), "parent".to_string(), s(&["b", "a"])),
            ]
        );
    }

    /// A column is a unique key through a UNIQUE constraint or a unique index made on its own
    /// (B68), not through a partial one, and an expression in an index makes no column one.
    #[test]
    fn unique_indexes_make_unique_keys() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, email TEXT, tag TEXT UNIQUE, region TEXT, code TEXT, note TEXT);
             CREATE UNIQUE INDEX accounts_email ON accounts (email);
             CREATE UNIQUE INDEX accounts_region ON accounts (region) WHERE region IS NOT NULL;
             CREATE UNIQUE INDEX accounts_code ON accounts (lower(code), id);
             CREATE INDEX accounts_note ON accounts (note);",
        )
        .unwrap();
        let columns = columns(&conn, "main", "accounts").unwrap();
        let keys: Vec<(&str, KeyKind)> = columns.iter().map(|c| (c.name.as_str(), c.key)).collect();
        assert_eq!(
            keys,
            [
                ("id", KeyKind::Primary),
                ("email", KeyKind::Unique),
                ("tag", KeyKind::Unique),
                ("region", KeyKind::None),
                ("code", KeyKind::None),
                ("note", KeyKind::None),
            ]
        );
    }
}

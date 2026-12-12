//! The schema tree of a MySQL or MariaDB session, from `information_schema`.

use kvero_core::driver::{ColumnKind, DbError, Engine};
use kvero_core::schema::{
    ColumnExtra, ColumnInfo, ForeignKey, IndexInfo, IndexPart, KeyKind, RoutineInfo, RoutineKind, SchemaPath, TableExtra, TableInfo, TableKind, TriggerInfo,
};
use mysql_async::Value;

use super::MysqlSession;
use crate::catalog::{Catalog, cell, fold, opt_cell};

/// The values that name a table: its database and its name.
fn table_key(db: &str, table: &str) -> Vec<Value> {
    vec![Value::from(db), Value::from(table)]
}

/// MySQL's databases are its schemas: the tree has databases and their tables, and
/// [`Catalog::schemas`] lists the databases too. A place is a database: the path's, else the
/// session's current one.
impl Catalog for MysqlSession {
    type Place = String;

    fn place(&self, path: &SchemaPath) -> String {
        path.database.clone().or_else(|| path.schema.clone()).or_else(|| self.database.clone()).unwrap_or_default()
    }

    async fn databases(&mut self) -> Result<Vec<String>, DbError> {
        let rows = self.query_text("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1", Vec::new()).await?;
        Ok(rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect())
    }

    async fn schemas(&mut self, _: Option<&str>) -> Result<Vec<String>, DbError> {
        self.databases().await
    }

    async fn tables(&mut self, db: &String) -> Result<Vec<TableInfo>, DbError> {
        // TABLE_ROWS is the storage engine's estimate (exact for MyISAM), NULL for views.
        let rows = self
            .query_text(
                "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY 1",
                vec![Value::from(db.as_str())],
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let name = opt_cell(&r, 0)?;
                let kind = match opt_cell(&r, 1).as_deref() {
                    Some("BASE TABLE") => TableKind::Table,
                    Some("VIEW" | "SYSTEM VIEW") => TableKind::View,
                    _ => TableKind::Other,
                };
                let estimated_rows = opt_cell(&r, 2).and_then(|n| n.parse().ok()).filter(|_| kind == TableKind::Table);
                Some(TableInfo { estimated_rows, ..TableInfo::new(name, kind) })
            })
            .collect())
    }

    async fn columns(&mut self, db: &String, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        let rows = self
            .query_text(
                "SELECT c.COLUMN_NAME, c.COLUMN_TYPE, c.IS_NULLABLE, \
                   CASE WHEN c.COLUMN_KEY = 'PRI' THEN 'p' \
                     WHEN EXISTS (SELECT 1 FROM information_schema.KEY_COLUMN_USAGE k \
                       WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME \
                       AND k.COLUMN_NAME = c.COLUMN_NAME AND k.REFERENCED_TABLE_NAME IS NOT NULL) THEN 'f' \
                     WHEN c.COLUMN_KEY = 'UNI' THEN 'u' ELSE '' END \
                 FROM information_schema.COLUMNS c WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ? \
                 ORDER BY c.ORDINAL_POSITION",
                table_key(db, table),
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let type_name = cell(&r, 1);
                let kind = ColumnKind::from_type_name(Engine::Mysql, &type_name);
                Some(ColumnInfo {
                    name: opt_cell(&r, 0)?,
                    kind,
                    type_name,
                    nullable: cell(&r, 2) == "YES",
                    key: KeyKind::from_code(&cell(&r, 3)),
                    description: None,
                })
            })
            .collect())
    }

    async fn routines(&mut self, db: &String) -> Result<Vec<RoutineInfo>, DbError> {
        let rows = self
            .query_text(
                "SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ? ORDER BY 1",
                vec![Value::from(db.as_str())],
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let kind = if opt_cell(&r, 1).as_deref() == Some("PROCEDURE") { RoutineKind::Procedure } else { RoutineKind::Function };
                Some(RoutineInfo { name: opt_cell(&r, 0)?, kind, arguments: None })
            })
            .collect())
    }

    async fn foreign_keys(&mut self, db: &String, table: &str) -> Result<Vec<ForeignKey>, DbError> {
        let rows = self
            .query_text(
                "SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME \
                 FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
                 AND REFERENCED_TABLE_NAME IS NOT NULL ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
                table_key(db, table),
            )
            .await?;
        Ok(fold(
            rows,
            |r| cell(r, 0),
            |r| ForeignKey {
                name: cell(r, 0),
                columns: Vec::new(),
                target: SchemaPath::new(Some(&cell(r, 2)), None),
                target_table: cell(r, 3),
                target_columns: Vec::new(),
            },
            |fk, r| {
                fk.columns.push(cell(&r, 1));
                fk.target_columns.push(cell(&r, 4));
            },
        ))
    }

    /// An expression's text is in the catalog's `EXPRESSION` column, which MariaDB and older MySQL
    /// lack: it is read only when the texts are asked for, and left out where it is not there.
    async fn indexes(&mut self, db: &String, table: &str, with_texts: bool) -> Result<Vec<IndexInfo>, DbError> {
        const WITH_EXPRESSIONS: &str = "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, EXPRESSION FROM information_schema.STATISTICS \
                                        WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX";
        const PLAIN: &str = "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME, NULL FROM information_schema.STATISTICS \
                             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX";
        let with_expressions = if with_texts { self.query_text(WITH_EXPRESSIONS, table_key(db, table)).await.ok() } else { None };
        let rows = match with_expressions {
            Some(rows) => rows,
            None => self.query_text(PLAIN, table_key(db, table)).await?,
        };
        Ok(fold(
            rows,
            |r| cell(r, 0),
            |r| {
                let name = cell(r, 0);
                IndexInfo {
                    primary: name == "PRIMARY",
                    unique: opt_cell(r, 1).as_deref() == Some("0"),
                    name,
                    parts: Vec::new(),
                    partial: false,
                    // InnoDB stores rows in primary key order, but whether a table is InnoDB is
                    // not asked here.
                    clustered: false,
                    predicate: None,
                }
            },
            |ix, r| {
                let part = match opt_cell(&r, 2) {
                    Some(c) => IndexPart::Column(c),
                    None => IndexPart::Expression(opt_cell(&r, 3)),
                };
                ix.parts.push(part);
            },
        ))
    }

    async fn triggers(&mut self, db: &String, table: &str) -> Result<Vec<TriggerInfo>, DbError> {
        // One event per trigger in MySQL and MariaDB.
        let rows = self
            .query_text(
                "SELECT TRIGGER_NAME, ACTION_TIMING, EVENT_MANIPULATION FROM information_schema.TRIGGERS \
                 WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ? ORDER BY 1",
                table_key(db, table),
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| Some(TriggerInfo { name: opt_cell(&r, 0)?, fires: format!("{} {}", cell(&r, 1), cell(&r, 2)).trim().to_lowercase() }))
            .collect())
    }

    /// MariaDB and older MySQL have no check constraints in the catalog: there are none then.
    async fn extra(&mut self, db: &String, table: &str) -> Result<TableExtra, DbError> {
        let mut out = TableExtra::default();
        let rows =
            self.query_text("SELECT TABLE_COMMENT FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?", table_key(db, table)).await?;
        out.comment = rows.into_iter().next().and_then(|r| r.into_iter().next().flatten()).filter(|c| !c.is_empty());
        let rows =
            self.query_text("SELECT VIEW_DEFINITION FROM information_schema.VIEWS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?", table_key(db, table)).await?;
        out.definition = rows.into_iter().next().and_then(|r| r.into_iter().next().flatten());
        let checks = self
            .query_text(
                "SELECT cc.CHECK_CLAUSE FROM information_schema.TABLE_CONSTRAINTS tc \
                 JOIN information_schema.CHECK_CONSTRAINTS cc \
                   ON cc.CONSTRAINT_SCHEMA = tc.CONSTRAINT_SCHEMA AND cc.CONSTRAINT_NAME = tc.CONSTRAINT_NAME \
                 WHERE tc.TABLE_SCHEMA = ? AND tc.TABLE_NAME = ? AND tc.CONSTRAINT_TYPE = 'CHECK' ORDER BY tc.CONSTRAINT_NAME",
                table_key(db, table),
            )
            .await;
        out.checks = checks.unwrap_or_default().into_iter().filter_map(|r| r.into_iter().next().flatten()).collect();
        let rows = self
            .query_text(
                "SELECT COLUMN_NAME, COLUMN_DEFAULT, COLUMN_COMMENT, COLUMN_TYPE, GENERATION_EXPRESSION \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                table_key(db, table),
            )
            .await?;
        for r in rows {
            let get = |i: usize| opt_cell(&r, i).filter(|v| !v.is_empty());
            let x = ColumnExtra {
                name: get(0).unwrap_or_default(),
                default: get(1).or_else(|| get(4)),
                comment: get(2),
                enum_values: enum_values(&get(3).unwrap_or_default()),
            };
            if x.default.is_some() || x.comment.is_some() || !x.enum_values.is_empty() {
                out.columns.push(x);
            }
        }
        Ok(out)
    }
}

/// The values of an `enum(…)` or `set(…)` column type, as MySQL writes them (`'a','it''s'`).
pub(super) fn enum_values(column_type: &str) -> Vec<String> {
    let lower = column_type.to_ascii_lowercase();
    if !(lower.starts_with("enum(") || lower.starts_with("set(")) {
        return Vec::new();
    }
    let Some(open) = column_type.find('(') else { return Vec::new() };
    let inner = column_type[open + 1..].trim_end().strip_suffix(')').unwrap_or(&column_type[open + 1..]);
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            continue;
        }
        let mut v = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\'' if chars.peek() == Some(&'\'') => {
                    chars.next();
                    v.push('\'');
                }
                '\'' => break,
                '\\' => {
                    if let Some(n) = chars.next() {
                        v.push(n);
                    }
                }
                c => v.push(c),
            }
        }
        out.push(v);
    }
    out
}

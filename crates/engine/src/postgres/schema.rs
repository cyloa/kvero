//! The schema tree of a PostgreSQL session, from `pg_catalog`.

use kvero_core::driver::{DbError, Engine, Stage};
use kvero_core::schema::{
    ColumnExtra, ColumnInfo, ForeignKey, IndexInfo, IndexPart, KeyKind, RoutineInfo, RoutineKind, SchemaPath, TableExtra, TableInfo, TableKind, TriggerInfo,
};
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;

use super::PgSession;
use crate::catalog::Catalog;

/// A text column of a schema row, empty for NULL. `Row::get` would panic on a NULL or on a type
/// other than the one asked for, and a panic ends the application.
fn text(r: &Row, i: usize) -> String {
    r.try_get::<_, Option<String>>(i).ok().flatten().unwrap_or_default()
}

fn opt_text(r: &Row, i: usize) -> Option<String> {
    r.try_get::<_, Option<String>>(i).ok().flatten()
}

/// A `text[]` column, its NULL elements kept as `None`.
fn texts(r: &Row, i: usize) -> Vec<Option<String>> {
    r.try_get::<_, Option<Vec<Option<String>>>>(i).ok().flatten().unwrap_or_default()
}

/// A `text[]` column without its NULL elements.
fn names(r: &Row, i: usize) -> Vec<String> {
    texts(r, i).into_iter().flatten().collect()
}

fn flag(r: &Row, i: usize) -> bool {
    r.try_get::<_, Option<bool>>(i).ok().flatten().unwrap_or(false)
}

impl PgSession {
    /// The rows of a catalog query, its error one of the schema's.
    async fn catalog(&mut self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<Row>, DbError> {
        self.client.query(sql, params).await.map_err(|e| self.error(&e, None, Stage::Schema))
    }
}

/// A place is a schema of the session's database, the only one it reads.
impl Catalog for PgSession {
    type Place = String;

    fn place(&self, path: &SchemaPath) -> String {
        path.schema.as_deref().or(Engine::Postgres.default_schema()).unwrap_or_default().to_string()
    }

    async fn databases(&mut self) -> Result<Vec<String>, DbError> {
        let rows = self.catalog("SELECT datname::text FROM pg_catalog.pg_database WHERE datallowconn AND NOT datistemplate ORDER BY 1", &[]).await?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    async fn schemas(&mut self, _: Option<&str>) -> Result<Vec<String>, DbError> {
        let rows = self
            .catalog(
                "SELECT nspname::text FROM pg_catalog.pg_namespace \
                 WHERE nspname NOT LIKE 'pg\\_toast%' AND nspname NOT LIKE 'pg\\_temp\\_%' ORDER BY 1",
                &[],
            )
            .await?;
        Ok(rows.iter().map(|r| text(r, 0)).collect())
    }

    async fn tables(&mut self, schema: &String) -> Result<Vec<TableInfo>, DbError> {
        // `reltuples` is the planner's estimate; -1 (or 0 before PostgreSQL 14) until the table
        // was first analyzed.
        let rows = self
            .catalog(
                "SELECT c.relname::text, c.relkind::text, \
                 CASE WHEN c.relkind IN ('r', 'm') AND c.reltuples >= 0 THEN c.reltuples::bigint END \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r', 'p', 'v', 'm', 'f') ORDER BY 1",
                &[schema],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let kind = match text(r, 1).as_str() {
                    "r" | "p" => TableKind::Table,
                    "v" => TableKind::View,
                    "m" => TableKind::MaterializedView,
                    _ => TableKind::Other,
                };
                let estimated_rows = r.try_get::<_, Option<i64>>(2).ok().flatten().and_then(|n| u64::try_from(n).ok());
                TableInfo { estimated_rows, ..TableInfo::new(text(r, 0), kind) }
            })
            .collect())
    }

    /// Each column's type as `format_type` writes it, and its kind from its type id, as a
    /// result's column of that type has it.
    async fn columns(&mut self, schema: &String, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        let rows = self
            .catalog(
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                 coalesce((SELECT CASE WHEN bool_or(k.contype = 'p') THEN 'p' \
                   WHEN bool_or(k.contype = 'f') THEN 'f' WHEN bool_or(k.contype = 'u') THEN 'u' END \
                   FROM pg_catalog.pg_constraint k WHERE k.conrelid = c.oid AND a.attnum = ANY (k.conkey)), \
                   CASE WHEN EXISTS (SELECT 1 FROM pg_catalog.pg_index i, unnest(i.indkey::int2[]) WITH ORDINALITY k(n, o) \
                     WHERE i.indrelid = c.oid AND i.indisunique AND i.indpred IS NULL AND k.o <= i.indnkeyatts AND k.n = a.attnum) \
                   THEN 'u' END, ''), \
                 a.atttypid, a.atttypmod \
                 FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                &[schema, &table],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let oid = r.try_get::<_, Option<u32>>(4).ok().flatten().unwrap_or(0);
                let typmod = r.try_get::<_, Option<i32>>(5).ok().flatten().unwrap_or(-1);
                let nullable = r.try_get::<_, Option<bool>>(2).ok().flatten().unwrap_or(true);
                let (_, kind) = self.type_of(oid, typmod);
                ColumnInfo { name: text(r, 0), type_name: text(r, 1), kind, nullable, key: KeyKind::from_code(&text(r, 3)), description: None }
            })
            .collect())
    }

    async fn routines(&mut self, schema: &String) -> Result<Vec<RoutineInfo>, DbError> {
        // Not the functions an extension brought along (pgcrypto's in `public`): they are the
        // extension's, not the schema's own.
        let rows = self
            .catalog(
                "SELECT p.proname::text, p.prokind::text, pg_catalog.pg_get_function_identity_arguments(p.oid) \
                 FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = $1 AND p.prokind IN ('f', 'p') \
                 AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
                   WHERE d.classid = 'pg_catalog.pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
                 ORDER BY 1, 3",
                &[schema],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| RoutineInfo {
                name: text(r, 0),
                kind: if text(r, 1) == "p" { RoutineKind::Procedure } else { RoutineKind::Function },
                arguments: Some(text(r, 2)),
            })
            .collect())
    }

    async fn foreign_keys(&mut self, schema: &String, table: &str) -> Result<Vec<ForeignKey>, DbError> {
        let rows = self
            .catalog(
                "SELECT k.conname::text, \
                   ARRAY(SELECT a.attname::text FROM unnest(k.conkey) WITH ORDINALITY u(n, o) \
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n ORDER BY u.o), \
                   tn.nspname::text, tc.relname::text, \
                   ARRAY(SELECT a.attname::text FROM unnest(k.confkey) WITH ORDINALITY u(n, o) \
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n ORDER BY u.o) \
                 FROM pg_catalog.pg_constraint k JOIN pg_catalog.pg_class c ON c.oid = k.conrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 JOIN pg_catalog.pg_class tc ON tc.oid = k.confrelid JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace \
                 WHERE k.contype = 'f' AND n.nspname = $1 AND c.relname = $2 ORDER BY 1",
                &[schema, &table],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| ForeignKey {
                name: text(r, 0),
                columns: names(r, 1),
                target: SchemaPath::new(None, Some(&text(r, 2))),
                target_table: text(r, 3),
                target_columns: names(r, 4),
            })
            .collect())
    }

    async fn indexes(&mut self, schema: &String, table: &str, with_texts: bool) -> Result<Vec<IndexInfo>, DbError> {
        let rows = self
            .catalog(
                "SELECT ic.relname::text, i.indisunique, i.indisprimary, i.indpred IS NOT NULL, \
                   ARRAY(SELECT CASE WHEN k.n = 0 THEN NULL ELSE (SELECT a.attname::text FROM pg_catalog.pg_attribute a \
                       WHERE a.attrelid = i.indrelid AND a.attnum = k.n) END \
                     FROM unnest(i.indkey::int2[]) WITH ORDINALITY k(n, o) WHERE k.o <= i.indnkeyatts ORDER BY k.o), \
                   CASE WHEN $3 THEN pg_catalog.pg_get_expr(i.indpred, i.indrelid, true) END, \
                   CASE WHEN $3 THEN ARRAY(SELECT pg_catalog.pg_get_indexdef(i.indexrelid, k.o::int, true) \
                     FROM generate_series(1, i.indnkeyatts) k(o) ORDER BY k.o) END, \
                   i.indisclustered \
                 FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
                 JOIN pg_catalog.pg_class c ON c.oid = i.indrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 ORDER BY 1",
                &[schema, &table, &with_texts],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|r| {
                let defs = texts(r, 6);
                let parts = texts(r, 4)
                    .into_iter()
                    .enumerate()
                    .map(|(k, col)| match col {
                        Some(c) => IndexPart::Column(c),
                        None => IndexPart::Expression(defs.get(k).cloned().flatten()),
                    })
                    .collect();
                IndexInfo {
                    name: text(r, 0),
                    parts,
                    unique: flag(r, 1),
                    primary: flag(r, 2),
                    partial: flag(r, 3),
                    clustered: flag(r, 7),
                    predicate: opt_text(r, 5),
                }
            })
            .collect())
    }

    async fn triggers(&mut self, schema: &String, table: &str) -> Result<Vec<TriggerInfo>, DbError> {
        // Not the triggers PostgreSQL makes for itself (foreign keys are kept by them).
        let rows = self
            .catalog(
                "SELECT t.tgname::text, t.tgtype::int4 FROM pg_catalog.pg_trigger t \
                 JOIN pg_catalog.pg_class c ON c.oid = t.tgrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND NOT t.tgisinternal ORDER BY 1",
                &[schema, &table],
            )
            .await?;
        Ok(rows.iter().map(|r| TriggerInfo { name: text(r, 0), fires: fires(r.try_get::<_, Option<i32>>(1).ok().flatten().unwrap_or(0)) }).collect())
    }

    /// A table's comment, checks and (for a view) body, and its columns' defaults, comments and
    /// enum values.
    async fn extra(&mut self, schema: &String, table: &str) -> Result<TableExtra, DbError> {
        let mut out = TableExtra::default();
        let rows = self
            .catalog(
                "SELECT pg_catalog.obj_description(c.oid, 'pg_class'), \
                   CASE WHEN c.relkind IN ('v', 'm') THEN pg_catalog.pg_get_viewdef(c.oid, true) END, \
                   ARRAY(SELECT pg_catalog.pg_get_constraintdef(k.oid, true) FROM pg_catalog.pg_constraint k \
                     WHERE k.conrelid = c.oid AND k.contype = 'c' ORDER BY k.conname) \
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2",
                &[schema, &table],
            )
            .await?;
        if let Some(r) = rows.first() {
            out.comment = opt_text(r, 0);
            out.definition = opt_text(r, 1);
            out.checks = names(r, 2);
        }
        let cols = self
            .catalog(
                "SELECT a.attname::text, pg_catalog.pg_get_expr(d.adbin, d.adrelid, true), \
                   pg_catalog.col_description(a.attrelid, a.attnum), \
                   ARRAY(SELECT e.enumlabel::text FROM pg_catalog.pg_enum e WHERE e.enumtypid = a.atttypid ORDER BY e.enumsortorder) \
                 FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
                 JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[schema, &table],
            )
            .await?;
        for r in &cols {
            let x = ColumnExtra { name: text(r, 0), default: opt_text(r, 1), comment: opt_text(r, 2), enum_values: names(r, 3) };
            if x.default.is_some() || x.comment.is_some() || !x.enum_values.is_empty() {
                out.columns.push(x);
            }
        }
        Ok(out)
    }
}

/// When a trigger fires, from `pg_trigger.tgtype`: bit 1 (2) before, bit 6 (64) instead of,
/// else after; then the events, bits 2 to 5 (insert, delete, update, truncate), named in the
/// order `CREATE TRIGGER` lists them.
fn fires(tgtype: i32) -> String {
    let timing = if tgtype & 64 != 0 {
        "instead of"
    } else if tgtype & 2 != 0 {
        "before"
    } else {
        "after"
    };
    let events: Vec<&str> =
        [(4, "insert"), (16, "update"), (8, "delete"), (32, "truncate")].into_iter().filter(|(bit, _)| tgtype & bit != 0).map(|(_, name)| name).collect();
    format!("{timing} {}", events.join(", "))
}

#[cfg(test)]
mod tests {
    use super::fires;

    #[test]
    fn trigger_timing_and_events() {
        // ROW | BEFORE | INSERT | UPDATE
        assert_eq!(fires(1 | 2 | 4 | 16), "before insert, update");
        assert_eq!(fires(8), "after delete");
        assert_eq!(fires(1 | 64 | 4), "instead of insert");
        assert_eq!(fires(32), "after truncate");
    }
}

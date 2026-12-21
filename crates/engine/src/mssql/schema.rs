//! The schema tree of a SQL Server session, from the catalog views (`sys.*`) of the database
//! asked for, and the query that asks whether the login can write.

use std::sync::LazyLock;

use kvero_core::driver::{ColumnKind, DbError, Engine, ErrorCode};
use kvero_core::query_store::Status;
use kvero_core::schema::{
    ColumnExtra, ColumnInfo, ForeignKey, IndexInfo, IndexPart, KeyKind, RoutineInfo, RoutineKind, SchemaPath, TableExtra, TableInfo, TableKind, TriggerInfo,
};
use kvero_core::sql::{Dialect, string_literal};

use super::MssqlSession;
use crate::catalog::{Catalog, cell, fold, opt_cell};
use crate::driver::Driver;

/// `SERVERPROPERTY('EngineEdition')` of Azure SQL Database (Managed Instance is 8, a whole
/// server like any other).
const AZURE_SQL_DATABASE: i32 = 5;

/// Where a path's objects are: the database part of a three-part name, quoted, and the schema.
pub(crate) struct Place {
    db: String,
    schema: String,
}

impl Place {
    /// The catalog views' rows of `table` in this place, for a `FROM` or a subquery.
    fn object(&self, table: &str) -> String {
        let db = &self.db;
        format!(
            "{db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id WHERE s.name = {} AND o.name = {}",
            string_literal(Dialect::Mssql, &self.schema),
            string_literal(Dialect::Mssql, table)
        )
    }
}

/// A place is a schema of a database: the path's, else the session's current one and `dbo`.
impl Catalog for MssqlSession {
    type Place = Place;

    fn place(&self, path: &SchemaPath) -> Place {
        let schema = path.schema.as_deref().or(Engine::Mssql.default_schema()).unwrap_or_default();
        Place { db: self.catalog(path.database.as_deref()), schema: schema.to_string() }
    }

    async fn databases(&mut self) -> Result<Vec<String>, DbError> {
        // Azure SQL Database refuses a name in another database (40515) and a `USE` (40508):
        // another database is another connection. Its own list would still show every database
        // to an account with a login in `master`.
        if self.edition == Some(AZURE_SQL_DATABASE) {
            return Ok(self.database.iter().cloned().collect());
        }
        let rows = self.query_text("SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 ORDER BY name").await?;
        Ok(rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect())
    }

    async fn schemas(&mut self, database: Option<&str>) -> Result<Vec<String>, DbError> {
        let db = self.catalog(database);
        let rows = self
            .query_text(&format!(
                "SELECT s.name FROM {db}.sys.schemas s WHERE s.name NOT IN ('db_owner', 'db_accessadmin', \
                 'db_securityadmin', 'db_ddladmin', 'db_backupoperator', 'db_datareader', 'db_datawriter', \
                 'db_denydatareader', 'db_denydatawriter') ORDER BY s.name"
            ))
            .await?;
        Ok(rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect())
    }

    async fn tables(&mut self, at: &Place) -> Result<Vec<TableInfo>, DbError> {
        let db = &at.db;
        // The rows the storage keeps count of, in the heap or clustered index.
        let rows = self
            .query_text(&format!(
                "SELECT o.name, RTRIM(o.type), CASE WHEN o.type = 'U' THEN (SELECT SUM(p.rows) FROM {db}.sys.partitions p \
                   WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) END \
                 FROM {db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
                 WHERE s.name = {} AND o.type IN ('U', 'V', 'SN', 'IF', 'TF') ORDER BY o.name",
                string_literal(Dialect::Mssql, &at.schema)
            ))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let kind = match opt_cell(&r, 1).as_deref() {
                    Some("U") => TableKind::Table,
                    Some("V") => TableKind::View,
                    Some("IF" | "TF") => TableKind::Function,
                    _ => TableKind::Other,
                };
                Some(TableInfo { estimated_rows: opt_cell(&r, 2).and_then(|n| n.parse().ok()), ..TableInfo::new(opt_cell(&r, 0)?, kind) })
            })
            .collect())
    }

    async fn columns(&mut self, at: &Place, table: &str) -> Result<Vec<ColumnInfo>, DbError> {
        let db = &at.db;
        let rows = self
            .query_text(&format!(
                "SELECT c.name, t.name, c.max_length, c.precision, c.scale, c.is_nullable, \
                   CASE WHEN EXISTS (SELECT 1 FROM {db}.sys.index_columns ic JOIN {db}.sys.indexes i \
                     ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                     WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id AND i.is_primary_key = 1) THEN 'p' \
                   WHEN EXISTS (SELECT 1 FROM {db}.sys.foreign_key_columns f \
                     WHERE f.parent_object_id = c.object_id AND f.parent_column_id = c.column_id) THEN 'f' \
                   WHEN EXISTS (SELECT 1 FROM {db}.sys.index_columns ic JOIN {db}.sys.indexes i \
                     ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                     WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id AND i.is_unique = 1 \
                       AND i.has_filter = 0 AND ic.is_included_column = 0) THEN 'u' \
                   ELSE '' END, \
                   CASE WHEN t.is_user_defined = 1 AND t.is_assembly_type = 0 AND t.is_table_type = 0 \
                     THEN TYPE_NAME(t.system_type_id) ELSE '' END \
                 FROM {db}.sys.columns c JOIN {db}.sys.types t ON t.user_type_id = c.user_type_id \
                 JOIN {db}.sys.objects o ON o.object_id = c.object_id JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
                 WHERE s.name = {} AND o.name = {} ORDER BY c.column_id",
                string_literal(Dialect::Mssql, &at.schema),
                string_literal(Dialect::Mssql, table)
            ))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let num = |i: usize| cell(&r, i).parse::<i64>().unwrap_or(0);
                // An alias type (`CREATE TYPE dbo.Phone FROM varchar(20)`) is named with its base
                // type, as SSMS shows it, and sorts and exports as the base type.
                let (named, alias_of) = (cell(&r, 1), cell(&r, 7));
                let base = declared_type(if alias_of.is_empty() { &named } else { &alias_of }, num(2), num(3), num(4));
                let kind = ColumnKind::from_type_name(Engine::Mssql, &base);
                let type_name = if alias_of.is_empty() { base } else { format!("{named} ({base})") };
                Some(ColumnInfo {
                    name: opt_cell(&r, 0)?,
                    kind,
                    type_name,
                    nullable: cell(&r, 5) == "1",
                    key: KeyKind::from_code(&cell(&r, 6)),
                    description: None,
                })
            })
            .collect())
    }

    async fn routines(&mut self, at: &Place) -> Result<Vec<RoutineInfo>, DbError> {
        let db = &at.db;
        // Procedures (T-SQL and CLR) and the functions a `FROM` does not take: scalar ones and
        // CLR table functions. The table-valued T-SQL functions come with the tables.
        let rows = self
            .query_text(&format!(
                "SELECT o.name, RTRIM(o.type) FROM {db}.sys.objects o JOIN {db}.sys.schemas s ON s.schema_id = o.schema_id \
                 WHERE s.name = {} AND o.type IN ('P', 'PC', 'FN', 'FS', 'FT') AND o.is_ms_shipped = 0 ORDER BY o.name",
                string_literal(Dialect::Mssql, &at.schema)
            ))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let kind = match opt_cell(&r, 1).as_deref() {
                    Some("P" | "PC") => RoutineKind::Procedure,
                    _ => RoutineKind::Function,
                };
                Some(RoutineInfo { name: opt_cell(&r, 0)?, kind, arguments: None })
            })
            .collect())
    }

    async fn foreign_keys(&mut self, at: &Place, table: &str) -> Result<Vec<ForeignKey>, DbError> {
        let (db, this) = (&at.db, at.object(table));
        let rows = self
            .query_text(&format!(
                "SELECT f.name, pc.name, ts.name, t.name, rc.name FROM {db}.sys.foreign_keys f \
                 JOIN {db}.sys.foreign_key_columns fc ON fc.constraint_object_id = f.object_id \
                 JOIN {db}.sys.columns pc ON pc.object_id = fc.parent_object_id AND pc.column_id = fc.parent_column_id \
                 JOIN {db}.sys.objects t ON t.object_id = fc.referenced_object_id JOIN {db}.sys.schemas ts ON ts.schema_id = t.schema_id \
                 JOIN {db}.sys.columns rc ON rc.object_id = fc.referenced_object_id AND rc.column_id = fc.referenced_column_id \
                 WHERE f.parent_object_id = (SELECT o.object_id FROM {this}) ORDER BY f.name, fc.constraint_column_id"
            ))
            .await?;
        Ok(fold(
            rows,
            |r| cell(r, 0),
            |r| ForeignKey {
                name: cell(r, 0),
                columns: Vec::new(),
                target: SchemaPath::new(None, Some(&cell(r, 2))),
                target_table: cell(r, 3),
                target_columns: Vec::new(),
            },
            |fk, r| {
                fk.columns.push(cell(&r, 1));
                fk.target_columns.push(cell(&r, 4));
            },
        ))
    }

    async fn indexes(&mut self, at: &Place, table: &str, with_texts: bool) -> Result<Vec<IndexInfo>, DbError> {
        let (db, this) = (&at.db, at.object(table));
        let filter = if with_texts { "i.filter_definition" } else { "NULL" };
        let rows = self
            .query_text(&format!(
                "SELECT i.name, i.is_unique, i.is_primary_key, i.has_filter, c.name, {filter}, i.type FROM {db}.sys.indexes i \
                 JOIN {db}.sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
                 JOIN {db}.sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
                 WHERE i.object_id = (SELECT o.object_id FROM {this}) AND i.type > 0 AND ic.is_included_column = 0 \
                 ORDER BY i.name, ic.key_ordinal, ic.index_column_id"
            ))
            .await?;
        Ok(fold(
            rows,
            |r| cell(r, 0),
            |r| IndexInfo {
                name: cell(r, 0),
                parts: Vec::new(),
                unique: cell(r, 1) == "1",
                primary: cell(r, 2) == "1",
                partial: cell(r, 3) == "1",
                clustered: cell(r, 6) == "1",
                predicate: opt_cell(r, 5),
            },
            |ix, r| ix.parts.push(IndexPart::Column(cell(&r, 4))),
        ))
    }

    async fn triggers(&mut self, at: &Place, table: &str) -> Result<Vec<TriggerInfo>, DbError> {
        let (db, this) = (&at.db, at.object(table));
        // The events as one text, with FOR XML PATH, which SQL Server 2016 has too (STRING_AGG
        // came in 2017).
        let rows = self
            .query_text(&format!(
                "SELECT t.name, CASE WHEN t.is_instead_of_trigger = 1 THEN 'instead of' ELSE 'after' END, \
                   STUFF((SELECT ', ' + LOWER(e.type_desc) FROM {db}.sys.trigger_events e \
                     WHERE e.object_id = t.object_id ORDER BY e.type FOR XML PATH('')), 1, 2, '') \
                 FROM {db}.sys.triggers t WHERE t.parent_id = (SELECT o.object_id FROM {this}) \
                 ORDER BY t.name"
            ))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| Some(TriggerInfo { name: opt_cell(&r, 0)?, fires: format!("{} {}", cell(&r, 1), cell(&r, 2)).trim().to_string() }))
            .collect())
    }

    /// A table's description (`MS_Description`), checks, a view's body, and its columns'
    /// defaults, computed expressions and descriptions.
    async fn extra(&mut self, at: &Place, table: &str) -> Result<TableExtra, DbError> {
        let (db, this) = (&at.db, at.object(table));
        let mut out = TableExtra::default();
        let rows = self
            .query_text(&format!(
                "SELECT CONVERT(nvarchar(4000), (SELECT TOP 1 ep.value FROM {db}.sys.extended_properties ep \
                   WHERE ep.class = 1 AND ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.name = N'MS_Description')), \
                   (SELECT m.definition FROM {db}.sys.sql_modules m WHERE m.object_id = o.object_id AND o.type = 'V') \
                 FROM {this}"
            ))
            .await?;
        if let Some(r) = rows.into_iter().next() {
            out.comment = opt_cell(&r, 0);
            out.definition = opt_cell(&r, 1);
        }
        let rows = self
            .query_text(&format!(
                "SELECT k.definition FROM {db}.sys.check_constraints k WHERE k.parent_object_id = (SELECT o.object_id FROM {this}) \
                 ORDER BY k.name"
            ))
            .await?;
        out.checks = rows.into_iter().filter_map(|r| r.into_iter().next().flatten()).collect();
        let rows = self
            .query_text(&format!(
                "SELECT c.name, COALESCE(d.definition, cc.definition), CONVERT(nvarchar(4000), ep.value) FROM {db}.sys.columns c \
                 LEFT JOIN {db}.sys.default_constraints d ON d.object_id = c.default_object_id \
                 LEFT JOIN {db}.sys.computed_columns cc ON cc.object_id = c.object_id AND cc.column_id = c.column_id \
                 LEFT JOIN {db}.sys.extended_properties ep ON ep.class = 1 AND ep.major_id = c.object_id \
                   AND ep.minor_id = c.column_id AND ep.name = N'MS_Description' \
                 WHERE c.object_id = (SELECT o.object_id FROM {this}) ORDER BY c.column_id"
            ))
            .await?;
        for r in rows {
            let x = ColumnExtra { name: cell(&r, 0), default: opt_cell(&r, 1), comment: opt_cell(&r, 2), enum_values: Vec::new() };
            if x.default.is_some() || x.comment.is_some() {
                out.columns.push(x);
            }
        }
        Ok(out)
    }

    /// The state, the version and the rights, which every login may ask; then how far the store
    /// goes back, which needs the right to read it.
    async fn query_store(&mut self, database: Option<&str>) -> Result<Status, DbError> {
        let db = self.named(database);
        let rows = match self.query_text(&Status::state_text(&db)).await {
            Ok(rows) => rows,
            // Invalid object name: a server from before Query Store (SQL Server 2014).
            Err(e) if e.code == Some(ErrorCode::Number(208)) => return Ok(Status::absent(&db)),
            Err(e) => return Err(e),
        };
        let mut status = Status::read(&db, rows.first().map(Vec::as_slice).unwrap_or_default());
        if status.may_read {
            let rows = self.query_text(&Status::reach_text(&db)).await?;
            status.reach(rows.first().map(Vec::as_slice).unwrap_or_default());
        }
        // Whether the database is in an availability group, which tells the replicas apart. A
        // failure leaves it alone, as the store's answer stands without it.
        if status.asks_group() {
            match self.query_text(&Status::group_text(&db)).await {
                Ok(rows) => status.group(rows.first().map(Vec::as_slice).unwrap_or_default()),
                Err(e) if !self.is_alive() => return Err(e),
                Err(_) => {}
            }
        }
        // Azure SQL Database wants more for these two views than for the requests on its small
        // tiers, and has no function that says so: they are tried.
        if status.server.azure && status.may_see_others {
            for view in ["sys.dm_exec_connections", "sys.dm_os_waiting_tasks"] {
                let tried = self.query_text(&format!("SELECT TOP (1) 1 FROM {view}")).await;
                if tried.is_err() {
                    if !self.is_alive() {
                        return tried.map(|_| status);
                    }
                    status.server.sees_waiting = false;
                }
            }
        }
        Ok(status)
    }
}

impl MssqlSession {
    /// The database part of a three-part name, quoted: the one asked for, else the current one.
    fn catalog(&self, database: Option<&str>) -> String {
        Engine::Mssql.quote(&self.named(database))
    }

    /// `database`, else the one the session works in.
    fn named(&self, database: Option<&str>) -> String {
        database.or(self.database.as_deref()).unwrap_or("master").to_string()
    }
}

/// One row of one column: 1 when the login can change anything, 0 when it cannot (see
/// [`Driver::can_write`](crate::driver::Driver::can_write)). What counts: any fixed server role
/// but those that only read or connect (SQL Server 2022's `##MS_…Reader##` and
/// `##MS_DatabaseConnector##`), any fixed database role but `db_datareader` and the two denying
/// ones, `CONTROL SERVER`, the writing rights on the database, and the same rights on any single
/// object. For a role the server does not know (the `##MS_…##` ones before 2022)
/// `IS_SRVROLEMEMBER` is documented to answer NULL, which counts as no. Built once, from the
/// lists of roles and rights.
pub(super) static CAN_WRITE: LazyLock<String> = LazyLock::new(|| {
    const SERVER_ROLES: &[&str] = &[
        "sysadmin", "serveradmin", "securityadmin", "processadmin", "setupadmin", "bulkadmin", "diskadmin", "dbcreator", "##MS_DatabaseManager##",
        "##MS_LoginManager##", "##MS_ServerStateManager##",
    ];
    const DATABASE_ROLES: &[&str] = &["db_owner", "db_accessadmin", "db_securityadmin", "db_ddladmin", "db_backupoperator", "db_datawriter"];
    const RIGHTS: &[&str] = &["INSERT", "UPDATE", "DELETE", "EXECUTE", "ALTER", "CONTROL"];
    const OBJECT: &str = "QUOTENAME(SCHEMA_NAME(o.schema_id)) + '.' + QUOTENAME(o.name)";
    let mut any: Vec<String> = Vec::new();
    any.extend(SERVER_ROLES.iter().map(|r| format!("IS_SRVROLEMEMBER('{r}') = 1")));
    any.extend(DATABASE_ROLES.iter().map(|r| format!("IS_MEMBER('{r}') = 1")));
    any.push("HAS_PERMS_BY_NAME(NULL, NULL, 'CONTROL SERVER') = 1".to_string());
    any.extend(RIGHTS.iter().map(|r| format!("HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', '{r}') = 1")));
    let on_object: Vec<String> = RIGHTS.iter().filter(|r| **r != "CONTROL").map(|r| format!("HAS_PERMS_BY_NAME({OBJECT}, 'OBJECT', '{r}') = 1")).collect();
    any.push(format!(
        "EXISTS (SELECT 1 FROM sys.objects o WHERE o.is_ms_shipped = 0 \
         AND o.type IN ('U', 'V', 'P', 'PC', 'X', 'FN', 'IF', 'TF', 'FS', 'FT') AND ({}))",
        on_object.join(" OR ")
    ));
    format!("SELECT CASE WHEN {} THEN 1 ELSE 0 END", any.join(" OR "))
});

/// The declared type from `sys.columns` and `sys.types`, as written in DDL.
fn declared_type(base: &str, max_length: i64, precision: i64, scale: i64) -> String {
    let len = |chars: i64| if max_length == -1 { "max".to_string() } else { chars.to_string() };
    match base {
        "varchar" | "char" | "varbinary" | "binary" => format!("{base}({})", len(max_length)),
        "nvarchar" | "nchar" => format!("{base}({})", len(max_length / 2)),
        "decimal" | "numeric" => format!("{base}({precision},{scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{base}({scale})"),
        _ => base.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A schema's and a table's name go into the catalog queries as SQL Server's literals: a quote
    /// doubled, and a backslash before a line break kept, not read as a line continuation.
    #[test]
    fn declared_types_and_quoting() {
        assert_eq!(declared_type("nvarchar", -1, 0, 0), "nvarchar(max)");
        assert_eq!(declared_type("nchar", 20, 0, 0), "nchar(10)");
        assert_eq!(declared_type("decimal", 9, 10, 2), "decimal(10,2)");
        assert_eq!(Engine::Mssql.quote("a]b"), "[a]]b]");
        let at = Place { db: "[erp]".into(), schema: "o'k".into() };
        assert_eq!(
            at.object("a\\\nb"),
            "[erp].sys.objects o JOIN [erp].sys.schemas s ON s.schema_id = o.schema_id WHERE s.name = 'o''k' AND o.name = 'a\\' + '\nb'"
        );
    }

    /// The query that asks whether the login can write names the writing roles and rights, and
    /// none that only reads.
    #[test]
    fn the_write_check_names_the_writing_roles() {
        let sql = CAN_WRITE.as_str();
        assert!(sql.starts_with("SELECT CASE WHEN IS_SRVROLEMEMBER('sysadmin') = 1 OR "), "{sql}");
        assert!(sql.ends_with(") THEN 1 ELSE 0 END"), "{sql}");
        for part in [
            "IS_MEMBER('db_datawriter') = 1",
            "HAS_PERMS_BY_NAME(NULL, NULL, 'CONTROL SERVER') = 1",
            "HAS_PERMS_BY_NAME(DB_NAME(), 'DATABASE', 'CONTROL') = 1",
            "'OBJECT', 'INSERT') = 1",
        ] {
            assert!(sql.contains(part), "{part}: {sql}");
        }
        assert!(!sql.contains("db_datareader") && !sql.contains("'OBJECT', 'CONTROL'"), "{sql}");
    }
}

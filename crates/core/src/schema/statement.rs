//! The text Kvero writes for an object of the schema: its name as a statement refers to it from
//! a session ([`sql_name`]), qualified only as far as that session needs, and the query that
//! shows a table's first rows ([`select_first_rows`]), or in KQL its latest by its time column
//! ([`latest_rows`]). The sidebar's tree inserts the one and opens the other; it only says
//! which object and which session.

use super::SchemaPath;
use crate::driver::Engine;

/// Table (or routine) `name` at `path` as SQL refers to it from a session that works at
/// `session`: its database after `USE` (`None`: `home`, where a new session starts), and the
/// schema it looks names up in (`None`: the engine's default). `home` is the database the
/// connection's profile names, which a path's `None` stands for too. The name is qualified only
/// as far as needed, each part quoted when the dialect needs it: SQL Server adds database and
/// schema for another database and the schema for another schema, MySQL the database, and
/// PostgreSQL and SQLite the schema; a table group of Azure Monitor Logs is never part of a
/// name. Database names compare without case, as the servers' default collations do.
pub fn sql_name(engine: Engine, home: Option<&str>, path: &SchemaPath, name: &str, session: &SchemaPath) -> String {
    let d = engine;
    let default_schema = if d.has_schemas() { session.schema.as_deref().or(d.default_schema()) } else { None };
    // Where the table is, and where the session works: `None` in a path is the profile's
    // database.
    let there = path.database.as_deref().or(home);
    let here = session.database.as_deref().or(home);
    let other_database = match (there, here) {
        (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
        (Some(_), None) => path.database.is_some(),
        // The profile names no database: its own tables cannot be named from another one.
        (None, _) => false,
    };
    let other_schema = path.schema.is_some() && path.schema.as_deref() != default_schema;
    let mut parts: Vec<&str> = Vec::new();
    match d {
        Engine::Mssql if other_database => {
            parts.extend(there);
            parts.extend(path.schema.as_deref().or(d.default_schema()));
        }
        Engine::Mysql if other_database => parts.extend(there),
        Engine::Mysql => {}
        Engine::Mssql | Engine::Postgres | Engine::Sqlite if other_schema => parts.extend(path.schema.as_deref()),
        Engine::Mssql | Engine::Postgres | Engine::Sqlite => {}
        // A table group of Azure Monitor Logs is never part of a name.
        Engine::AzureLogs => {}
    }
    parts.push(name);
    parts.iter().map(|p| d.quote_ident(p).into_owned()).collect::<Vec<_>>().join(".")
}

/// The query that shows the first `n` rows of `table` (its name as a statement writes it,
/// [`sql_name`]), laid out a clause to a line for the editor: in a SQL dialect a `SELECT *` with
/// SQL Server's `TOP` or the others' `LIMIT` ([`crate::sql::Dialect::select_first`]), ended by
/// `;`; in KQL the table, then `| take n`.
pub fn select_first_rows(engine: Engine, table: &str, n: usize) -> String {
    match engine.sql_dialect() {
        Some(dialect) => format!("{};", dialect.select_first(n, "*", table, "\n")),
        None => format!("{table}\n| take {n}"),
    }
}

/// The KQL query that shows the latest `n` rows of `table` (its name as a statement writes it)
/// by its time column `time_column`, newest first: the table, then `| top n by <column> desc`.
/// `take` gives any `n` rows, which on a log table are seldom the ones wanted.
pub fn latest_rows(table: &str, time_column: &str, n: usize) -> String {
    format!("{table}\n| top {n} by {} desc", Engine::AzureLogs.quote_ident(time_column))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(database: Option<&str>, schema: Option<&str>) -> SchemaPath {
        SchemaPath::new(database, schema)
    }

    /// A session that works in database `db` after `USE` (`None`: the profile's).
    fn in_db(db: Option<&str>) -> SchemaPath {
        SchemaPath::new(db, None)
    }

    /// SQL Server with the profile in `erp`: a table of the session's database and schema goes
    /// unqualified, one in another schema with it, one in another database with database and
    /// schema, the default schema filled in where the path names none.
    #[test]
    fn sql_server_qualifies_other_databases_and_schemas() {
        let name = |path: &SchemaPath, table: &str, session: &SchemaPath| sql_name(Engine::Mssql, Some("erp"), path, table, session);
        assert_eq!(name(&at(None, Some("dbo")), "Order Lines", &in_db(None)), "[Order Lines]");
        assert_eq!(name(&at(None, Some("sales")), "x", &in_db(None)), "sales.x");
        assert_eq!(name(&at(Some("archive"), Some("dbo")), "x", &in_db(None)), "archive.dbo.x");
        assert_eq!(name(&at(Some("archive"), None), "x", &in_db(None)), "archive.dbo.x", "the default schema");
        assert_eq!(name(&at(Some("archive"), Some("sales")), "x", &in_db(None)), "archive.sales.x");
        // Each name goes by the session that runs it (B33): a tab after `USE archive` names
        // the profile's database's tables in full, and archive's without it.
        let archive_orders = at(Some("archive"), Some("dbo"));
        let erp_orders = at(None, Some("dbo"));
        assert_eq!(name(&archive_orders, "orders", &in_db(None)), "archive.dbo.orders", "a new tab starts in erp");
        assert_eq!(name(&erp_orders, "orders", &in_db(Some("archive"))), "erp.dbo.orders", "inserted in the USE archive tab");
        assert_eq!(name(&archive_orders, "orders", &in_db(Some("archive"))), "orders");
        assert_eq!(name(&erp_orders, "orders", &in_db(Some("ERP"))), "orders", "database names ignore case");
        assert_eq!(name(&at(Some("ERP"), Some("dbo")), "orders", &in_db(None)), "orders", "the profile's database by name");
        // A session whose schema is not the default: dbo's tables take theirs.
        let in_sales = at(None, Some("sales"));
        assert_eq!(name(&at(None, Some("sales")), "x", &in_sales), "x");
        assert_eq!(name(&at(None, Some("dbo")), "x", &in_sales), "dbo.x");
    }

    /// A profile without a database: its own tables cannot be named from another database, and
    /// another database's are named in full.
    #[test]
    fn a_profile_without_a_database() {
        let name = |path: &SchemaPath, session: &SchemaPath| sql_name(Engine::Mssql, None, path, "x", session);
        assert_eq!(name(&at(None, Some("dbo")), &in_db(Some("archive"))), "x");
        assert_eq!(name(&at(Some("archive"), Some("dbo")), &in_db(None)), "archive.dbo.x");
        assert_eq!(name(&at(Some("archive"), Some("dbo")), &in_db(Some("Archive"))), "x");
        let my = |path: &SchemaPath, session: &SchemaPath| sql_name(Engine::Mysql, None, path, "x", session);
        assert_eq!(my(&at(Some("shop"), None), &in_db(None)), "shop.x");
        assert_eq!(my(&at(None, None), &in_db(Some("shop"))), "x");
    }

    /// MySQL has no schemas below the database: only another database is named.
    #[test]
    fn mysql_qualifies_other_databases() {
        let name = |path: &SchemaPath, session: &SchemaPath| sql_name(Engine::Mysql, Some("erp"), path, "orders", session);
        assert_eq!(name(&at(Some("archive"), None), &in_db(None)), "archive.orders");
        assert_eq!(name(&at(None, None), &in_db(Some("archive"))), "erp.orders");
        assert_eq!(name(&at(None, None), &in_db(None)), "orders");
        assert_eq!(name(&at(Some("Archive"), None), &in_db(Some("archive"))), "orders");
    }

    /// After `SET search_path = sales`, a PostgreSQL table in `sales` goes unqualified, one in
    /// `public` with its schema (B31). A new session starts in `public`.
    #[test]
    fn postgres_names_follow_the_session_schema() {
        let name = |path: &SchemaPath, table: &str, session: &SchemaPath| sql_name(Engine::Postgres, Some("app"), path, table, session);
        let sales = at(None, Some("sales"));
        let public = at(None, Some("public"));
        let here = at(None, Some("sales"));
        assert_eq!(name(&sales, "leads", &here), "leads");
        assert_eq!(name(&public, "orders", &here), "public.orders");
        assert_eq!(name(&public, "orders", &SchemaPath::default()), "orders");
        assert_eq!(name(&sales, "leads", &SchemaPath::default()), "sales.leads");
    }

    /// SQLite has no schema level: a table of the main file goes unqualified, one of an
    /// attached file with its name. Azure Monitor Logs never names a table's group.
    #[test]
    fn engines_without_a_schema_level() {
        assert_eq!(sql_name(Engine::Sqlite, Some("/x.sqlite"), &at(None, None), "orders", &SchemaPath::default()), "orders");
        assert_eq!(sql_name(Engine::Sqlite, Some("/x.sqlite"), &at(None, Some("aux")), "orders", &SchemaPath::default()), "aux.orders");
        // The tree's SQLite paths name no schema. One that names `main` keeps it: SQLite looks
        // an unqualified name up in `temp` first, so `orders` may be a temporary table.
        assert_eq!(sql_name(Engine::Sqlite, Some("/x.sqlite"), &at(None, Some("main")), "orders", &SchemaPath::default()), "main.orders");
        let group = at(None, Some("kvero-logs"));
        assert_eq!(sql_name(Engine::AzureLogs, None, &group, "AppRequests", &SchemaPath::default()), "AppRequests");
        assert_eq!(sql_name(Engine::AzureLogs, None, &group, "Custom-Table_CL", &at(None, Some("other"))), "['Custom-Table_CL']");
    }

    /// Each part is quoted on its own, and only when the dialect needs it.
    #[test]
    fn each_part_is_quoted_when_needed() {
        assert_eq!(sql_name(Engine::Mssql, Some("erp"), &at(Some("my db"), Some("order")), "x y", &in_db(None)), "[my db].[order].[x y]");
        assert_eq!(sql_name(Engine::Postgres, None, &at(None, Some("Sales")), "Leads", &SchemaPath::default()), "\"Sales\".\"Leads\"");
        assert_eq!(sql_name(Engine::Mysql, Some("erp"), &at(Some("my-db"), None), "select", &in_db(None)), "`my-db`.`select`");
        assert_eq!(sql_name(Engine::Sqlite, None, &at(None, Some("aux")), "my table", &SchemaPath::default()), "aux.\"my table\"");
    }

    /// The first rows: SQL Server's `TOP`, the other SQL dialects' `LIMIT`, KQL's `| take`.
    #[test]
    fn first_rows_per_engine() {
        assert_eq!(select_first_rows(Engine::Mssql, "[Order Lines]", 100), "SELECT TOP 100 *\nFROM [Order Lines];");
        assert_eq!(select_first_rows(Engine::Postgres, "sales.leads", 100), "SELECT *\nFROM sales.leads\nLIMIT 100;");
        assert_eq!(select_first_rows(Engine::Mysql, "archive.orders", 100), "SELECT *\nFROM archive.orders\nLIMIT 100;");
        assert_eq!(select_first_rows(Engine::Sqlite, "orders", 100), "SELECT *\nFROM orders\nLIMIT 100;");
        assert_eq!(select_first_rows(Engine::AzureLogs, "AppRequests", 100), "AppRequests\n| take 100");
        assert_eq!(select_first_rows(Engine::AzureLogs, "['My Logs_CL']", 5), "['My Logs_CL']\n| take 5");
    }

    /// KQL's latest rows: newest first by the table's time column, quoted when it needs it.
    #[test]
    fn latest_rows_by_the_time_column() {
        assert_eq!(latest_rows("AppRequests", "TimeGenerated", 100), "AppRequests\n| top 100 by TimeGenerated desc");
        assert_eq!(latest_rows("['My Logs_CL']", "event time", 5), "['My Logs_CL']\n| top 5 by ['event time'] desc");
    }
}

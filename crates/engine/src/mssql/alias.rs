//! The names of alias types (`CREATE TYPE dbo.Phone FROM varchar(20)`) in a result. SQL Server
//! sends a column's alias type as an id alone (COLMETADATA's `UserType`), and an id is only
//! unique within a database: a column from another database's function or procedure carries
//! that database's id (`b.dbo.f()` in a tab in `a`), so looking the id up where the tab is
//! would name the wrong type. The server itself names the type and its database once it
//! describes the statement (`sp_describe_first_result_set`), which the connection's schema
//! session asks, in the tab's database, while the rows come.
//!
//! Only a batch that is one `SELECT` is described: its one result set has the same columns
//! whenever it is compiled, where a batch with several statements, or an `IF`, may return
//! another result first than the one described. A column takes the name only where the
//! description agrees with the result: the same name, base type and id.

use std::sync::Arc;

use kvero_core::driver::{Column, DbError, FromSchema, SchemaSource, Stage};
use kvero_core::sql::{Dialect, Script};

use super::{Described, MssqlSession};

/// The lowest id of a type a user made; below are the system's (`sysname` is 256).
const FIRST_USER_TYPE: u32 = 257;

/// What a result of the batch `sql`, run in `database`, may ask the schema about its alias
/// types: the database and the statement, for a batch that is one `SELECT`; None otherwise.
pub(super) fn describable(sql: &str, database: Option<&str>) -> Option<(String, Arc<str>)> {
    let database = database.filter(|d| !d.is_empty())?;
    let script = Script::new(Dialect::Mssql, sql);
    let mut statements = script.statements();
    let one = statements.next()?;
    (statements.next().is_none() && one.head().first_is(&["SELECT", "WITH"])).then(|| (database.to_string(), Arc::from(sql)))
}

/// The source of a result column whose type has the id `user_type`, in a result set of the
/// batch `describable` says may be described: one for an alias type only.
pub(super) fn source(user_type: u32, describable: Option<&(String, Arc<str>)>) -> Option<SchemaSource> {
    let (database, statement) = describable.filter(|_| user_type >= FIRST_USER_TYPE)?;
    Some(SchemaSource::MssqlAlias { database: database.clone(), statement: statement.clone(), user_type })
}

impl MssqlSession {
    /// The names of the alias types of `columns`, from the server's description of the
    /// statement their [`SchemaSource::MssqlAlias`] names, made in the database the tab ran it
    /// in: `Phone (varchar(20))`, as the schema tree writes it. A column whose description does
    /// not match it (another name, base type or id, or another number of columns) keeps its
    /// type; a statement the server cannot describe (it uses a temporary table, or a table the
    /// tab's transaction is changing, past the schema session's lock timeout) names none.
    pub(super) async fn alias_names(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        let mut found = vec![FromSchema::default(); columns.len()];
        let Some((database, statement)) = columns.iter().find_map(|c| match &c.schema_source {
            Some(SchemaSource::MssqlAlias { database, statement, .. }) => Some((database.clone(), statement.clone())),
            _ => None,
        }) else {
            return Ok(found);
        };
        // Described in the database the tab ran the statement in. A description that fails names
        // nothing, unless the session is gone with it.
        let described = match self.describe(Some(&database), &statement).await {
            Ok(described) => described,
            Err(e) if e.stage == Stage::Disconnected => return Err(e),
            Err(_) => return Ok(found),
        };
        let shown: Vec<&Described> = described.iter().filter(|d| !d.hidden).collect();
        if shown.len() != columns.len() {
            return Ok(found);
        }
        for ((c, d), f) in columns.iter().zip(shown).zip(found.iter_mut()) {
            let Some(SchemaSource::MssqlAlias { user_type, .. }) = &c.schema_source else { continue };
            let same =
                d.name.as_deref() == Some(c.name.as_str()) && d.system_type == c.type_name && d.user_type == Some(*user_type) && d.type_database.is_some();
            if let Some(alias) = d.type_name.as_ref().filter(|_| same) {
                f.type_name = Some(format!("{alias} ({})", c.type_name));
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_batch_of_one_select_is_described() {
        let db = Some("app");
        assert!(describable("SELECT phone FROM t", db).is_some());
        assert!(describable("-- the phones\nWITH x AS (SELECT phone FROM t) SELECT phone FROM x;", db).is_some());
        assert!(describable("SELECT phone FROM t", None).is_none());
        assert!(describable("SELECT 1; SELECT phone FROM t", db).is_none());
        assert!(describable("SELECT 1 SELECT phone FROM t", db).is_none());
        assert!(describable("IF 1 = 1 SELECT phone FROM t ELSE SELECT plain FROM t", db).is_none());
        assert!(describable("EXEC dbo.phones", db).is_none());
        assert!(describable("USE other; SELECT phone FROM t", db).is_none());
    }

    #[test]
    fn only_alias_types_have_a_source() {
        let d = describable("SELECT phone FROM t", Some("app"));
        assert!(source(0, d.as_ref()).is_none());
        assert!(source(256, d.as_ref()).is_none(), "sysname is the system's");
        assert!(matches!(source(257, d.as_ref()), Some(SchemaSource::MssqlAlias { user_type: 257, .. })));
        assert!(source(257, None).is_none());
    }
}

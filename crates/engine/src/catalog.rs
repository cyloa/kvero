//! The schema tree as a driver reads it from its server's catalog: one function per level and
//! per part of a table ([`Catalog`]), and the one place that answers a request with them
//! ([`answer`]) or puts a table's details together ([`details`]).
//!
//! A driver says how to read each part, with its SQL; what a request is made of is said here
//! once. The tree's level under a table is its indexes and triggers, so opening a table reads
//! nothing else (B30), and a table's details for `describe` are its foreign keys and indexes,
//! with the code around it only when asked for.

use kvero_core::driver::{DbError, Stage};
use kvero_core::query_store;
use kvero_core::schema::{
    ColumnInfo, ForeignKey, IndexInfo, RoutineInfo, SchemaPart, SchemaPath, SchemaRequest, TableDetails, TableExtra, TableInfo, TableObjects, TriggerInfo,
};

/// What a driver reads from its server's catalog, level by level.
///
/// Like [`crate::driver::Driver`], it is driven on the engine's single-threaded runtime and
/// never through `dyn`.
#[allow(async_fn_in_trait)]
pub(crate) trait Catalog {
    /// Where a path's objects are, as the driver's queries name them, with the defaults filled
    /// in: the engine's default schema, the session's database.
    type Place;

    /// The place of `path`, worked out once per request.
    fn place(&self, path: &SchemaPath) -> Self::Place;
    async fn databases(&mut self) -> Result<Vec<String>, DbError>;
    /// The schemas of `database` (`None`: the session's); in MySQL, its databases.
    async fn schemas(&mut self, database: Option<&str>) -> Result<Vec<String>, DbError>;
    /// The schemas as the tree loads them (including F5, which drops cached metadata and backoff
    /// on drivers that cache them). `describe` calls [`Catalog::schemas`], which reuses cached
    /// metadata and respects backoff.
    async fn tree_schemas(&mut self, database: Option<&str>) -> Result<Vec<String>, DbError> {
        self.schemas(database).await
    }
    async fn tables(&mut self, at: &Self::Place) -> Result<Vec<TableInfo>, DbError>;
    /// The tables as the tree shows them: [`Catalog::tables`], with what only the tree shows
    /// (a Log Analytics workspace's recent volumes, [`TableInfo::recent`]). `describe` reads
    /// [`Catalog::tables`], which asks the server for nothing more.
    async fn tree_tables(&mut self, at: &Self::Place) -> Result<Vec<TableInfo>, DbError> {
        self.tables(at).await
    }
    async fn columns(&mut self, at: &Self::Place, table: &str) -> Result<Vec<ColumnInfo>, DbError>;
    /// The stored procedures and functions; none where the server keeps none (SQLite).
    async fn routines(&mut self, at: &Self::Place) -> Result<Vec<RoutineInfo>, DbError>;
    async fn foreign_keys(&mut self, at: &Self::Place, table: &str) -> Result<Vec<ForeignKey>, DbError>;
    /// With `texts`, also the texts of expressions and of partial indexes' conditions, which can
    /// hold values; without, an expression is there without its text.
    async fn indexes(&mut self, at: &Self::Place, table: &str, texts: bool) -> Result<Vec<IndexInfo>, DbError>;
    async fn triggers(&mut self, at: &Self::Place, table: &str) -> Result<Vec<TriggerInfo>, DbError>;
    /// The code around a table: comments, checks, defaults, a view's body.
    async fn extra(&mut self, at: &Self::Place, table: &str) -> Result<TableExtra, DbError>;
    /// What the server says of `database`'s Query Store (`None`: the session's database). SQL
    /// Server alone has one, and only its tree asks.
    async fn query_store(&mut self, _database: Option<&str>) -> Result<query_store::Status, DbError> {
        Err(DbError::new(Stage::Schema, "this server has no Query Store"))
    }
}

/// The level `req` asks for, read through `c`.
pub(crate) async fn answer<C: Catalog>(c: &mut C, req: &SchemaRequest) -> Result<SchemaPart, DbError> {
    Ok(match req {
        SchemaRequest::Databases => SchemaPart::Databases(c.databases().await?),
        SchemaRequest::Schemas { database } => SchemaPart::Schemas(c.tree_schemas(database.as_deref()).await?),
        SchemaRequest::Tables { path } => SchemaPart::Tables(c.tree_tables(&c.place(path)).await?),
        SchemaRequest::Columns { path, table } => SchemaPart::Columns(c.columns(&c.place(path), table).await?),
        SchemaRequest::Routines { path } => SchemaPart::Routines(c.routines(&c.place(path)).await?),
        SchemaRequest::TableObjects { path, table } => {
            let at = c.place(path);
            let indexes = c.indexes(&at, table, false).await?;
            SchemaPart::TableObjects(TableObjects { indexes, triggers: c.triggers(&at, table).await? })
        }
        SchemaRequest::QueryStore { database } => SchemaPart::QueryStore(Box::new(c.query_store(database.as_deref()).await?)),
    })
}

/// A table's foreign keys and indexes for `describe`, and with `extra` the code around it, with
/// the texts of its index expressions and conditions.
pub(crate) async fn details<C: Catalog>(c: &mut C, path: &SchemaPath, table: &str, extra: bool) -> Result<TableDetails, DbError> {
    let at = c.place(path);
    let foreign_keys = c.foreign_keys(&at, table).await?;
    let indexes = c.indexes(&at, table, extra).await?;
    let extra = if extra { Some(c.extra(&at, table).await?) } else { None };
    Ok(TableDetails { foreign_keys, indexes, extra })
}

/// Cell `i` of a catalog row read as text (MySQL, SQL Server), empty for NULL or a cell that is
/// not there.
pub(crate) fn cell(row: &[Option<String>], i: usize) -> String {
    opt_cell(row, i).unwrap_or_default()
}

/// Cell `i` of a catalog row read as text, `None` for NULL or a cell that is not there.
pub(crate) fn opt_cell(row: &[Option<String>], i: usize) -> Option<String> {
    row.get(i).cloned().flatten()
}

/// Catalog rows that come ordered by the object they are part of (a foreign key's columns, an
/// index's), folded into one object each: `key` tells a row's object, `start` makes the object
/// from its first row, and `add` adds each row to it.
pub(crate) fn fold<R, K: PartialEq, T>(
    rows: impl IntoIterator<Item = R>,
    key: impl Fn(&R) -> K,
    start: impl Fn(&R) -> T,
    mut add: impl FnMut(&mut T, R),
) -> Vec<T> {
    let mut out: Vec<(K, T)> = Vec::new();
    for r in rows {
        let k = key(&r);
        if out.last().is_none_or(|(last, _)| *last != k) {
            out.push((k, start(&r)));
        }
        add(&mut out.last_mut().expect("just pushed").1, r);
    }
    out.into_iter().map(|(_, t)| t).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::schema::IndexPart;

    /// A catalog that answers every part with nothing and notes which parts were read.
    #[derive(Default)]
    struct Noted(Vec<&'static str>);

    impl Catalog for Noted {
        type Place = ();
        fn place(&self, _: &SchemaPath) {}
        async fn databases(&mut self) -> Result<Vec<String>, DbError> {
            self.0.push("databases");
            Ok(Vec::new())
        }
        async fn schemas(&mut self, _: Option<&str>) -> Result<Vec<String>, DbError> {
            self.0.push("schemas");
            Ok(Vec::new())
        }
        async fn tables(&mut self, _: &()) -> Result<Vec<TableInfo>, DbError> {
            self.0.push("tables");
            Ok(Vec::new())
        }
        async fn columns(&mut self, _: &(), _: &str) -> Result<Vec<ColumnInfo>, DbError> {
            self.0.push("columns");
            Ok(Vec::new())
        }
        async fn routines(&mut self, _: &()) -> Result<Vec<RoutineInfo>, DbError> {
            self.0.push("routines");
            Ok(Vec::new())
        }
        async fn foreign_keys(&mut self, _: &(), _: &str) -> Result<Vec<ForeignKey>, DbError> {
            self.0.push("foreign keys");
            Ok(Vec::new())
        }
        async fn indexes(&mut self, _: &(), _: &str, texts: bool) -> Result<Vec<IndexInfo>, DbError> {
            self.0.push(if texts { "indexes with texts" } else { "indexes" });
            Ok(Vec::new())
        }
        async fn triggers(&mut self, _: &(), _: &str) -> Result<Vec<TriggerInfo>, DbError> {
            self.0.push("triggers");
            Ok(Vec::new())
        }
        async fn extra(&mut self, _: &(), _: &str) -> Result<TableExtra, DbError> {
            self.0.push("extra");
            Ok(TableExtra::default())
        }
    }

    /// The tree's level under a table reads its indexes and triggers only, not its foreign keys
    /// (B30); `describe` reads the foreign keys and indexes, and the rest when asked for.
    #[tokio::test(flavor = "current_thread")]
    async fn each_request_reads_only_its_parts() {
        let t = || "orders".to_string();
        let path = SchemaPath::default();
        let mut c = Noted::default();
        answer(&mut c, &SchemaRequest::TableObjects { path: path.clone(), table: t() }).await.unwrap();
        assert_eq!(c.0, ["indexes", "triggers"]);
        let mut c = Noted::default();
        answer(&mut c, &SchemaRequest::Columns { path: path.clone(), table: t() }).await.unwrap();
        assert_eq!(c.0, ["columns"]);
        let mut c = Noted::default();
        details(&mut c, &path, "orders", false).await.unwrap();
        assert_eq!(c.0, ["foreign keys", "indexes"]);
        let mut c = Noted::default();
        details(&mut c, &path, "orders", true).await.unwrap();
        assert_eq!(c.0, ["foreign keys", "indexes with texts", "extra"]);
    }

    #[test]
    fn rows_fold_into_their_objects() {
        let rows = [("a", "x"), ("a", "y"), ("b", "z"), ("a", "w")];
        let folded = fold(
            rows,
            |r| r.0,
            |r| IndexInfo { name: r.0.into(), parts: Vec::new(), unique: false, primary: false, partial: false, clustered: false, predicate: None },
            |ix, r| ix.parts.push(IndexPart::Column(r.1.into())),
        );
        let got: Vec<(&str, usize)> = folded.iter().map(|ix| (ix.name.as_str(), ix.parts.len())).collect();
        assert_eq!(got, [("a", 2), ("b", 1), ("a", 1)]);
    }
}

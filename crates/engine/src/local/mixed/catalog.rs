//! The tables and indexes of the file a statement's program reads: which table column each of
//! its cursors' columns is, with the collation it compares by.

use rusqlite::Connection;

use kvero_core::driver::Engine;

use super::budget::{Budget, QUERY};
use super::program::{Cursor, Program, Source};

/// A column of a table in the file, with what its comparisons go by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TableColumn {
    /// `table.column`, as the user names it.
    pub(super) name: String,
    /// Its collation as declared (`BINARY` when it declares none).
    pub(super) collation: String,
    /// Whether its values are numbers by its declared type (INTEGER, REAL or NUMERIC affinity),
    /// so that the exact rule it compares by says nothing about text.
    pub(super) numeric: bool,
}

/// The tables and indexes of the file that the program reads, looked up once each.
pub(super) struct Catalog<'c> {
    conn: &'c Connection,
    /// The reading's work: each query of the catalog takes some.
    budget: &'c Budget<'c>,
    /// Per table: its columns in the order SQLite stores them.
    tables: Vec<(TableName, Option<Vec<TableColumn>>)>,
    /// Per root page (file number, page): what it holds.
    roots: Vec<((i64, i64), Option<Root>)>,
}

/// A table by the name of its file (`main`, `temp`, an attached one's) and its own.
type TableName = (String, String);

/// What a root page of the file holds: a table, or an index with the table column of each of
/// its key's columns (None for an expression or the rowid).
#[derive(Clone)]
enum Root {
    Table { db: String, name: String },
    Index { db: String, table: String, columns: Vec<Option<i64>> },
}

impl<'c> Catalog<'c> {
    pub(super) fn new(conn: &'c Connection, budget: &'c Budget<'c>) -> Catalog<'c> {
        Catalog { conn, budget, tables: Vec::new(), roots: Vec::new() }
    }

    /// The table column `s` reads, through the index of the file it may read it from.
    pub(super) fn column(&mut self, program: &Program, s: Source) -> Option<TableColumn> {
        let Cursor::Stored { db, root, keys } = program.cursor(s.cursor)? else { return None };
        match self.root(db, root)? {
            // A table opened with a key is one WITHOUT ROWID, which stores its columns in
            // another order.
            Root::Table { .. } if keys.is_some() => None,
            Root::Table { db, name } => self.table(&db, &name)?.get(usize::try_from(s.column).ok()?).cloned(),
            Root::Index { db, table, columns } => {
                let cid = (*columns.get(usize::try_from(s.column).ok()?)?)?;
                self.table_by_cid(&db, &table, cid)
            }
        }
    }

    fn root(&mut self, db: i64, root: i64) -> Option<Root> {
        if let Some((_, r)) = self.roots.iter().find(|(k, _)| *k == (db, root)) {
            return r.clone();
        }
        let r = self.read_root(db, root);
        self.roots.push(((db, root), r.clone()));
        r
    }

    fn read_root(&self, db: i64, root: i64) -> Option<Root> {
        if !self.budget.spend(2 * QUERY) {
            return None;
        }
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        // The first two files are always `main` and `temp`; an attached one is looked up.
        let name: String = match db {
            0 => "main".to_string(),
            1 => "temp".to_string(),
            _ => self.conn.query_row("SELECT name FROM pragma_database_list WHERE seq = ?1", [db], |r| r.get(0)).ok()?,
        };
        let (kind, object, table): (String, String, String) = self
            .conn
            .prepare(&format!("SELECT type, name, tbl_name FROM {}.sqlite_schema WHERE rootpage = ?1", q(&name)))
            .ok()?
            .query_row([root], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .ok()?;
        if kind == "table" {
            return Some(Root::Table { db: name, name: object });
        }
        let mut st = self.conn.prepare(&format!("SELECT cid FROM {}.pragma_index_xinfo(?1) ORDER BY seqno", q(&name))).ok()?;
        let columns = st.query_map([&object], |r| r.get::<_, i64>(0)).ok()?.map(|c| c.ok().filter(|c| *c >= 0)).collect();
        Some(Root::Index { db: name, table, columns })
    }

    /// The columns of `table` in the order SQLite stores them: those it stores in the order
    /// declared, then the virtual generated ones, which it computes.
    fn table(&mut self, db: &str, table: &str) -> Option<&Vec<TableColumn>> {
        let key = (db.to_string(), table.to_string());
        let i = match self.tables.iter().position(|(k, _)| *k == key) {
            Some(i) => i,
            None => {
                let columns = self.read_table(db, table);
                self.tables.push((key, columns));
                self.tables.len() - 1
            }
        };
        self.tables[i].1.as_ref()
    }

    /// The column numbered `cid` in the table's declaration.
    fn table_by_cid(&mut self, db: &str, table: &str, cid: i64) -> Option<TableColumn> {
        let declared = self.declared(db, table)?;
        declared.into_iter().nth(usize::try_from(cid).ok()?).map(|(c, _)| c)
    }

    /// The table's columns as declared, each with whether SQLite computes it (a virtual
    /// generated column).
    fn declared(&self, db: &str, table: &str) -> Option<Vec<(TableColumn, bool)>> {
        if !self.budget.spend(QUERY) {
            return None;
        }
        let q = |s: &str| Engine::Sqlite.quote_ident(s).into_owned();
        let mut st = self.conn.prepare(&format!("SELECT name, type, hidden FROM {}.pragma_table_xinfo(?1) ORDER BY cid", q(db))).ok()?;
        let rows: Vec<(String, String, i64)> = st.query_map([table], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok()?.collect::<Result<_, _>>().ok()?;
        rows.into_iter()
            .map(|(name, decl, hidden)| {
                if !self.budget.spend(QUERY / 4) {
                    return None;
                }
                let (_, collation, ..) = self.conn.column_metadata(Some(db), table, name.as_str()).ok()?;
                let collation = collation.map_or_else(|| "BINARY".to_string(), |c| c.to_string_lossy().into_owned());
                Some((TableColumn { name: format!("{table}.{name}"), collation, numeric: numeric_affinity(&decl) }, hidden == 2))
            })
            .collect()
    }

    fn read_table(&self, db: &str, table: &str) -> Option<Vec<TableColumn>> {
        let declared = self.declared(db, table)?;
        let (computed, stored): (Vec<_>, Vec<_>) = declared.into_iter().partition(|(_, computed)| *computed);
        Some(stored.into_iter().chain(computed).map(|(c, _)| c).collect())
    }
}

/// Whether SQLite gives a column of the declared type `decl` INTEGER, REAL or NUMERIC affinity
/// (its rules, in order: `INT`; `CHAR`, `CLOB` or `TEXT`; `BLOB` or none; `REAL`, `FLOA`,
/// `DOUB`; else NUMERIC).
fn numeric_affinity(decl: &str) -> bool {
    let d = decl.to_ascii_uppercase();
    if d.contains("INT") {
        return true;
    }
    !(["CHAR", "CLOB", "TEXT", "BLOB"].iter().any(|w| d.contains(w)) || d.trim().is_empty())
}

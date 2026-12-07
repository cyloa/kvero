//! Turning a completion context into candidates from what the schema cache holds, with the
//! requests for what it still lacks: a SQL statement's ([`candidates`]) and a KQL query's
//! ([`kql_candidates`]).

use std::cell::{OnceCell, RefCell};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use super::{ColumnInfo, KeyKind, Lookup, SchemaCache, SchemaPath, SchemaRequest, TableInfo, TableKind};
use crate::driver::Engine;
use crate::kql::{self, Catalog, TableColumns, Want};
use crate::sql::{CompletionContext, CompletionKind, TableRef, keywords};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CandidateKind {
    Database,
    Schema,
    Table,
    View,
    Column,
    /// A table alias or table name of the statement, to type `alias.`.
    Alias,
    Keyword,
    /// A saved function of a KQL target, which a query starts from like a table.
    Function,
    /// A KQL tabular operator, after a `|`.
    Operator,
    /// A function of the language: KQL's scalar functions and aggregations.
    Builtin,
    /// A name a KQL `let` of the query binds.
    Let,
}

/// One completion item, not yet ranked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The name as the server has it; what fuzzy ranking matches against.
    pub label: String,
    /// What to insert: the name quoted for the dialect when it needs it.
    pub insert: String,
    pub kind: CandidateKind,
    /// What it belongs to: a table's schema (or database), a column's table as the statement
    /// names it, the table an alias stands for.
    pub of: Option<String>,
    /// A column's type, as the server names it.
    pub ty: Option<String>,
    /// A column of the table's primary key.
    pub primary: bool,
}

/// Candidates for a completion context, plus what the cache still has to load. The app sends
/// `missing`, marks it loading, and asks again when the parts arrive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Completions {
    pub items: Vec<Candidate>,
    pub missing: Vec<SchemaRequest>,
}

struct Collector<'c> {
    engine: Engine,
    cache: &'c SchemaCache,
    out: Completions,
}

impl Collector<'_> {
    fn need(&mut self, req: SchemaRequest) {
        if !self.out.missing.contains(&req) {
            self.out.missing.push(req);
        }
    }

    fn push(&mut self, label: &str, kind: CandidateKind, of: Option<String>) {
        let verbatim = matches!(kind, CandidateKind::Keyword | CandidateKind::Operator | CandidateKind::Builtin);
        let insert = if verbatim { label.to_string() } else { self.engine.quote_ident(label).into_owned() };
        self.out.items.push(Candidate { label: label.to_string(), insert, kind, of, ty: None, primary: false });
    }

    fn databases(&mut self) {
        match self.cache.databases() {
            Lookup::Ready(list) => {
                for d in list {
                    self.push(d, CandidateKind::Database, None);
                }
            }
            Lookup::Loading => {}
            Lookup::Missing => self.need(SchemaRequest::Databases),
        }
    }

    fn schemas(&mut self, database: Option<String>) {
        match self.cache.schemas(&database) {
            Lookup::Ready(list) => {
                for s in list {
                    self.push(s, CandidateKind::Schema, None);
                }
            }
            Lookup::Loading => {}
            Lookup::Missing => self.need(SchemaRequest::Schemas { database }),
        }
    }

    fn tables(&mut self, path: SchemaPath) {
        match self.cache.tables(&path) {
            Lookup::Ready(list) => {
                for t in list {
                    let kind = match t.kind {
                        TableKind::View | TableKind::MaterializedView => CandidateKind::View,
                        _ => CandidateKind::Table,
                    };
                    self.push(&t.name, kind, path.schema.clone().or(path.database.clone()));
                }
            }
            Lookup::Loading => {}
            Lookup::Missing => self.need(SchemaRequest::Tables { path }),
        }
    }

    /// The columns of `cols`, of the table the statement calls `label`.
    fn push_columns(&mut self, cols: &[ColumnInfo], label: &str) {
        for c in cols {
            self.push(&c.name, CandidateKind::Column, Some(label.to_string()));
            if let Some(last) = self.out.items.last_mut() {
                last.ty = Some(c.type_name.clone());
                last.primary = c.key == KeyKind::Primary;
            }
        }
    }

    /// The columns of the table `name` refers to; returns whether the table was found. A
    /// session's temporary table hides one of the same name, as it does on the server.
    fn columns_of(&mut self, name: &[String], label: &str) -> bool {
        if let [one] = name
            && let Some(t) = self.cache.temporary(one)
        {
            self.push_columns(&t.columns, label);
            return true;
        }
        let (path, table) = match self.cache.resolve(name) {
            Ok((path, info)) => (path, info.name.clone()),
            Err(Some(req)) => {
                self.need(req);
                return false;
            }
            Err(None) => return false,
        };
        match self.cache.columns(&path, &table) {
            Lookup::Ready(cols) => {
                let cols = cols.clone();
                self.push_columns(&cols, label);
            }
            Lookup::Loading => {}
            Lookup::Missing => self.need(SchemaRequest::Columns { path, table }),
        }
        true
    }

    fn table_level(&mut self, qualifier: &[String]) {
        let d = self.engine;
        self.tables(self.cache.path_for(qualifier));
        match qualifier {
            [] => {
                // The session's temporary tables, as statements write them (`#fixes`).
                for t in self.cache.temporary_tables() {
                    let c = Candidate {
                        label: t.name.clone(),
                        insert: t.name.clone(),
                        kind: CandidateKind::Table,
                        of: Some("temporary".into()),
                        ty: None,
                        primary: false,
                    };
                    self.out.items.push(c);
                }
                if d.has_schemas() {
                    self.schemas(self.cache.default_path().database);
                }
                if d.has_databases() {
                    self.databases();
                }
            }
            // `erp.` may be a database whose schemas come next, if it is a known one.
            [db] if d.has_databases() && d.has_schemas() => {
                if let Lookup::Ready(list) = self.cache.databases()
                    && list.iter().any(|d| d.eq_ignore_ascii_case(db))
                {
                    self.schemas(Some(db.clone()));
                }
            }
            _ => {}
        }
    }
}

/// Turns a completion context into unranked candidates using what `cache` holds. None for KQL,
/// whose completion reads the pipes rather than a SQL context: see [`kql_candidates`].
pub fn candidates(ctx: &CompletionContext, cache: &SchemaCache) -> Completions {
    let Some(dialect) = cache.engine().sql_dialect() else { return Completions::default() };
    let mut c = Collector { engine: cache.engine(), cache, out: Completions::default() };
    match &ctx.kind {
        CompletionKind::None => {}
        CompletionKind::Database => c.databases(),
        CompletionKind::Table { qualifier } => c.table_level(qualifier),
        CompletionKind::Member { qualifier } => {
            let named: Option<&TableRef> = match qualifier.as_slice() {
                [q] => ctx.tables.iter().find(|t| t.is_named(q)),
                _ => None,
            };
            let found = match named {
                Some(t) => c.columns_of(&t.name, t.alias.as_deref().unwrap_or(t.table())),
                // `orders.` for a table the statement does not name, or `schema.table.`.
                None => {
                    let label = qualifier.last().cloned().unwrap_or_default();
                    cache.resolve(qualifier).is_ok() && c.columns_of(qualifier, &label)
                }
            };
            if !found {
                c.table_level(qualifier);
            }
        }
        CompletionKind::Column => {
            for t in &ctx.tables {
                let label = t.alias.clone().unwrap_or_else(|| t.table().to_string());
                c.columns_of(&t.name, &label);
            }
            for t in &ctx.tables {
                let label = t.alias.as_deref().unwrap_or(t.table());
                if !c.out.items.iter().any(|i| i.kind == CandidateKind::Alias && i.label == label) {
                    c.push(label, CandidateKind::Alias, Some(t.name.join(".")));
                }
            }
            for k in keywords(dialect) {
                c.push(k, CandidateKind::Keyword, None);
            }
        }
    }
    c.out
}

/// What KQL completion found at a cursor: where the name being typed is, and the unranked
/// candidates for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KqlCompletions {
    /// What is typed of the name, without the `['` of a bracketed one.
    pub prefix: String,
    /// The bytes a chosen candidate replaces ([`kql::Completion::replace`]).
    pub replace: Range<usize>,
    /// The cursor is where nothing completes: a string, a comment, after a `.`.
    pub nothing_here: bool,
    pub found: Completions,
}

/// The schema cache as KQL completion sees it: the tables of the whole target, by their exact
/// names, and the requests for what is not loaded yet, also those on their way: the caller
/// sends only those not on their way ([`SchemaCache::mark_loading`]), and waits for all of
/// them, so a name typed while the tables load is offered when they arrive. A `union *` asks
/// for every table, so a table is looked up by its name and a request kept once by a set: each
/// costs the same however many tables there are.
struct CacheCatalog<'c> {
    cache: &'c SchemaCache,
    /// Where the target's tables are: the connection's default path, which for Azure Monitor
    /// Logs holds every group's.
    path: SchemaPath,
    missing: RefCell<Vec<SchemaRequest>>,
    /// The requests in `missing`.
    asked: RefCell<HashSet<SchemaRequest>>,
    /// The names of the target's tables but its saved functions, once the list is loaded.
    names: OnceCell<HashSet<&'c str>>,
}

impl<'c> CacheCatalog<'c> {
    fn new(cache: &'c SchemaCache) -> CacheCatalog<'c> {
        CacheCatalog { cache, path: cache.default_path(), missing: RefCell::default(), asked: RefCell::default(), names: OnceCell::new() }
    }

    fn need(&self, req: SchemaRequest) {
        if self.asked.borrow_mut().insert(req.clone()) {
            self.missing.borrow_mut().push(req);
        }
    }

    /// The table list, asking for it while it is not loaded.
    fn tables(&self) -> Option<&'c [TableInfo]> {
        match self.cache.tables(&self.path) {
            Lookup::Ready(list) => Some(list),
            Lookup::Loading | Lookup::Missing => {
                self.need(SchemaRequest::Tables { path: self.path.clone() });
                None
            }
        }
    }

    /// Whether the target has a table named `name`; none while the list is not loaded.
    fn is_table(&self, name: &str) -> Option<bool> {
        let tables = self.tables()?;
        // A saved function is no table: its columns are not in the metadata.
        let names = self.names.get_or_init(|| tables.iter().filter(|t| t.kind != TableKind::Function).map(|t| t.name.as_str()).collect());
        Some(names.contains(name))
    }
}

impl Catalog for CacheCatalog<'_> {
    fn columns(&self, name: &str) -> TableColumns {
        match self.known_columns(name) {
            Ok(cols) => TableColumns::Known(cols.to_vec()),
            Err(not) => not,
        }
    }

    /// The columns as the cache keeps them read for KQL ([`SchemaCache::kql_columns`]).
    fn known_columns(&self, name: &str) -> Result<Arc<[kql::Column]>, TableColumns> {
        match self.is_table(name) {
            None => return Err(TableColumns::Pending),
            Some(false) => return Err(TableColumns::NotATable),
            Some(true) => {}
        }
        if let Some(cols) = self.cache.kql_columns(&self.path, name) {
            return Ok(cols.clone());
        }
        match self.cache.columns(&self.path, name) {
            // Loaded, and not read for KQL: a cache of another engine.
            Lookup::Ready(cols) => Ok(cols
                .iter()
                .map(|c| kql::Column { name: c.name.clone(), ty: Some(c.type_name.to_lowercase()).filter(|t| !t.is_empty()), table: Some(name.to_string()) })
                .collect()),
            Lookup::Loading | Lookup::Missing => {
                self.need(SchemaRequest::Columns { path: self.path.clone(), table: name.to_string() });
                Err(TableColumns::Pending)
            }
        }
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some(self.tables()?.iter().filter(|t| t.kind != TableKind::Function).map(|t| t.name.clone()).collect())
    }
}

/// The KQL candidates at byte `cursor` of `text` ([`kql::complete`]) from what `cache` holds,
/// with the requests for what it still lacks (also those already on their way, see
/// [`CacheCatalog`]): where a query starts, the `let` names, the tables
/// and the saved functions (and the words that start a statement, where one starts); after a
/// `|` the operators; after `render` the chart kinds; elsewhere the columns at that point of the
/// pipes, the `let` names, `$left` and `$right` in a join's condition, then the functions and
/// the words of an expression (`and`, `has`, `by` …).
pub fn kql_candidates(text: &str, cursor: usize, cache: &SchemaCache) -> KqlCompletions {
    let catalog = CacheCatalog::new(cache);
    let at = kql::complete(text, cursor, &catalog);
    let mut c = Collector { engine: cache.engine(), cache, out: Completions::default() };
    let nothing_here = at.want == Want::Nothing;
    match &at.want {
        Want::Nothing => {}
        Want::Sources { statement } => {
            for l in &at.lets {
                c.push(l, CandidateKind::Let, None);
            }
            if let Some(tables) = catalog.tables() {
                for t in tables {
                    let kind = if t.kind == TableKind::Function { CandidateKind::Function } else { CandidateKind::Table };
                    c.push(&t.name, kind, None);
                }
            }
            if *statement {
                for w in kql::STATEMENT_WORDS {
                    c.push(w, CandidateKind::Keyword, None);
                }
            }
        }
        Want::Operators => {
            for op in kql::pipe_operators() {
                c.push(op, CandidateKind::Operator, None);
            }
        }
        Want::Charts => {
            for chart in kql::words::CHARTS {
                c.push(chart, CandidateKind::Keyword, None);
            }
        }
        Want::Columns { columns, functions, sides } => {
            for col in columns {
                c.push(&col.name, CandidateKind::Column, col.table.clone());
                if let Some(last) = c.out.items.last_mut() {
                    last.ty = col.ty.clone();
                }
            }
            let named: HashSet<&str> = columns.iter().map(|c| c.name.as_str()).collect();
            for l in &at.lets {
                if !named.contains(l.as_str()) {
                    c.push(l, CandidateKind::Let, None);
                }
            }
            if *sides {
                c.push("$left", CandidateKind::Keyword, None);
                c.push("$right", CandidateKind::Keyword, None);
            }
            if *functions {
                let mut builtins: Vec<&str> = kql::words::AGGREGATIONS.iter().chain(kql::words::SCALAR_FUNCTIONS).copied().collect();
                builtins.sort_unstable();
                builtins.dedup();
                for f in builtins {
                    c.push(f, CandidateKind::Builtin, None);
                }
                let words = kql::words::STRING_OPERATORS.iter().chain(kql::words::KEYWORDS).filter(|w| !w.starts_with('$'));
                for w in words {
                    c.push(w, CandidateKind::Keyword, None);
                }
            }
        }
    }
    c.out.missing = catalog.missing.into_inner();
    KqlCompletions { prefix: at.prefix, replace: at.replace, nothing_here, found: c.out }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ColumnKind;
    use crate::schema::{Arrival, ColumnInfo, SchemaPart, TableInfo};
    use crate::sql::{Dialect, completion_context};

    fn table(name: &str) -> TableInfo {
        TableInfo::new(name, TableKind::Table)
    }

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo { name: name.to_string(), type_name: "int".into(), kind: ColumnKind::Integer, nullable: false, key: KeyKind::None }
    }

    fn at(d: Dialect, marked: &str, cache: &SchemaCache) -> Completions {
        let cursor = marked.find('|').unwrap();
        let text = marked.replacen('|', "", 1);
        candidates(&completion_context(d, &text, cursor), cache)
    }

    fn labels(c: &Completions, kind: CandidateKind) -> Vec<&str> {
        c.items.iter().filter(|i| i.kind == kind).map(|i| i.label.as_str()).collect()
    }

    fn load(cache: &mut SchemaCache, req: SchemaRequest, part: SchemaPart) {
        assert_eq!(cache.apply(&req, part), Arrival::Taken);
    }

    #[test]
    fn completion_asks_for_what_is_missing_then_offers_it() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        let public = SchemaPath::new(None, Some("public"));

        let c = at(Dialect::Postgres, "select * from |", &cache);
        assert_eq!(c.missing, [SchemaRequest::Tables { path: public.clone() }, SchemaRequest::Schemas { database: None }]);
        for r in &c.missing {
            cache.mark_loading(r);
        }
        assert!(at(Dialect::Postgres, "select * from |", &cache).missing.is_empty());

        load(&mut cache, SchemaRequest::Tables { path: public.clone() }, SchemaPart::Tables(vec![table("orders"), table("Customers")]));
        load(&mut cache, SchemaRequest::Schemas { database: None }, SchemaPart::Schemas(vec!["public".into(), "audit".into()]));
        let c = at(Dialect::Postgres, "select * from |", &cache);
        assert_eq!(labels(&c, CandidateKind::Table), ["orders", "Customers"]);
        assert_eq!(labels(&c, CandidateKind::Schema), ["public", "audit"]);
        assert!(c.items.iter().any(|i| i.insert == "\"Customers\""));

        // Columns: first the request, then the names.
        let orders = SchemaRequest::Columns { path: public.clone(), table: "orders".into() };
        let c = at(Dialect::Postgres, "select o.| from orders o", &cache);
        assert_eq!(c.missing, std::slice::from_ref(&orders));
        load(&mut cache, orders, SchemaPart::Columns(vec![column("id"), column("total")]));
        let c = at(Dialect::Postgres, "select o.| from orders o", &cache);
        assert_eq!(labels(&c, CandidateKind::Column), ["id", "total"]);
        assert!(labels(&c, CandidateKind::Keyword).is_empty());

        // Elsewhere: columns of every table, the aliases, then keywords.
        let c = at(Dialect::Postgres, "select | from ORDERS o", &cache);
        assert_eq!(labels(&c, CandidateKind::Column), ["id", "total"]);
        assert_eq!(labels(&c, CandidateKind::Alias), ["o"]);
        assert!(labels(&c, CandidateKind::Keyword).contains(&"SELECT"));

        // A schema qualifier lists that schema's tables.
        let c = at(Dialect::Postgres, "select audit.| ", &cache);
        assert_eq!(c.missing, [SchemaRequest::Tables { path: SchemaPath::new(None, Some("audit")) }]);

        cache.clear();
        assert_eq!(cache.tables(&public), Lookup::Missing);
    }

    /// PostgreSQL folds unquoted names: `Orders` is `orders`, `"Orders"` is `Orders`.
    #[test]
    fn postgres_folds_unquoted_names() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        let public = SchemaPath::new(None, Some("public"));
        let columns = |table: &str| SchemaRequest::Columns { path: public.clone(), table: table.into() };
        load(&mut cache, SchemaRequest::Tables { path: public.clone() }, SchemaPart::Tables(vec![table("Orders"), table("orders")]));
        load(&mut cache, columns("orders"), SchemaPart::Columns(vec![column("lower")]));
        load(&mut cache, columns("Orders"), SchemaPart::Columns(vec![column("upper")]));
        let c = at(Dialect::Postgres, "select | from Orders", &cache);
        assert_eq!(labels(&c, CandidateKind::Column), ["lower"]);
        let c = at(Dialect::Postgres, "select | from \"Orders\"", &cache);
        assert_eq!(labels(&c, CandidateKind::Column), ["upper"]);
    }

    fn kql_at(marked: &str, cache: &SchemaCache) -> KqlCompletions {
        let cursor = marked.find('‸').unwrap();
        kql_candidates(&marked.replace('‸', ""), cursor, cache)
    }

    fn kql_labels(c: &KqlCompletions, kind: CandidateKind) -> Vec<&str> {
        labels(&c.found, kind)
    }

    /// KQL completion asks for the table list, then for the columns of the table a query starts
    /// from, and offers them quoted as KQL quotes, with their types; a saved function is offered
    /// with the tables, and gives no columns.
    #[test]
    fn kql_asks_for_tables_then_columns() {
        let mut cache = SchemaCache::new(Engine::AzureLogs);
        let all = cache.default_path();
        let tables = SchemaRequest::Tables { path: all.clone() };
        let c = kql_at("‸", &cache);
        assert_eq!(c.found.missing, std::slice::from_ref(&tables));
        assert!(!c.nothing_here);
        assert!(kql_labels(&c, CandidateKind::Keyword).contains(&"let"));
        // On its way, it is still waited for.
        assert!(cache.mark_loading(&tables));
        assert_eq!(kql_at("App‸", &cache).found.missing, std::slice::from_ref(&tables));
        let list =
            vec![TableInfo::new("AppRequests", TableKind::Table), TableInfo::new("My Table", TableKind::Table), TableInfo::new("MyFunc", TableKind::Function)];
        load(&mut cache, tables, SchemaPart::Tables(list));
        let c = kql_at(
            "let t = 1;
App‸", &cache,
        );
        assert_eq!((c.prefix.as_str(), c.replace.clone()), ("App", 11..14));
        assert_eq!(kql_labels(&c, CandidateKind::Let), ["t"]);
        assert_eq!(kql_labels(&c, CandidateKind::Table), ["AppRequests", "My Table"]);
        assert_eq!(kql_labels(&c, CandidateKind::Function), ["MyFunc"]);
        assert_eq!(c.found.items.iter().find(|i| i.label == "My Table").unwrap().insert, "['My Table']");

        let requests = SchemaRequest::Columns { path: all.clone(), table: "AppRequests".into() };
        let c = kql_at("AppRequests | where ‸", &cache);
        assert_eq!(c.found.missing, std::slice::from_ref(&requests));
        let col = |n: &str, t: &str| ColumnInfo { name: n.into(), type_name: t.into(), kind: ColumnKind::Text, nullable: true, key: KeyKind::None };
        load(&mut cache, requests, SchemaPart::Columns(vec![col("Name", "string"), col("Duration Ms", "real")]));
        let c = kql_at("AppRequests | summarize n = count() by Name, ['Duration Ms'] | where ‸", &cache);
        assert!(c.found.missing.is_empty());
        assert_eq!(kql_labels(&c, CandidateKind::Column), ["Name", "Duration Ms", "n"]);
        let d = c.found.items.iter().find(|i| i.label == "Duration Ms").unwrap();
        assert_eq!((d.insert.as_str(), d.ty.as_deref(), d.of.as_deref()), ("['Duration Ms']", Some("real"), Some("AppRequests")));
        assert!(kql_labels(&c, CandidateKind::Builtin).contains(&"strlen"));
        assert!(kql_labels(&c, CandidateKind::Keyword).contains(&"has"));
        // A saved function asks for nothing and gives no columns.
        let c = kql_at("MyFunc | where ‸", &cache);
        assert!(c.found.missing.is_empty() && kql_labels(&c, CandidateKind::Column).is_empty());

        let c = kql_at("AppRequests | proj‸", &cache);
        assert!(kql_labels(&c, CandidateKind::Operator).contains(&"project-away"));
        assert!(c.found.items.iter().all(|i| i.insert == i.label));
        assert!(kql_at("AppRequests | where Name == 'x‸", &cache).nothing_here);
        assert!(kql_at("AppRequests | where Name.‸", &cache).nothing_here);
        let c = kql_at("AppRequests | join (AppRequests) on ‸", &cache);
        assert!(kql_labels(&c, CandidateKind::Keyword).contains(&"$left"));
        assert!(kql_labels(&c, CandidateKind::Builtin).is_empty());
    }

    /// After `SET search_path = sales`, `FROM` offers the tables of `sales` (B31).
    #[test]
    fn completion_looks_in_the_session_schema() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        cache.set_default_schema(Some("sales".into()));
        let sales = SchemaPath::new(None, Some("sales"));
        let c = at(Dialect::Postgres, "select * from |", &cache);
        assert_eq!(c.missing[0], SchemaRequest::Tables { path: sales.clone() });
        load(&mut cache, SchemaRequest::Tables { path: sales }, SchemaPart::Tables(vec![table("leads")]));
        assert_eq!(labels(&at(Dialect::Postgres, "select * from |", &cache), CandidateKind::Table), ["leads"]);
    }

    /// An upload's temporary table is offered after `FROM` with the tables, and its columns after
    /// its alias, without asking the server for what no level lists (PLAN-UPLOAD section 2).
    #[test]
    fn completion_offers_the_sessions_temporary_tables() {
        use crate::schema::TemporaryTable;
        let mut cache = SchemaCache::new(Engine::Mssql);
        let column = |name: &str, ty: &str| ColumnInfo { name: name.into(), type_name: ty.into(), kind: ColumnKind::Text, nullable: true, key: KeyKind::None };
        cache.set_temporary(vec![TemporaryTable { name: "#fixes".into(), columns: vec![column("id", "bigint"), column("new_price", "decimal(10,2)")] }]);
        let c = at(Dialect::Mssql, "select * from |", &cache);
        assert!(labels(&c, CandidateKind::Table).contains(&"#fixes"), "{c:?}");
        let c = at(Dialect::Mssql, "select f.| from #fixes f", &cache);
        assert_eq!(labels(&c, CandidateKind::Column), ["id", "new_price"]);
        assert!(c.missing.is_empty(), "{c:?}");
        assert_eq!(c.items[1].ty.as_deref(), Some("decimal(10,2)"));
    }
}

//! The schema of one connection as far as it has been loaded.
//!
//! The cache is filled lazily, one level at a time, by the connection's schema session.
//! Completion never waits for it: it returns what is loaded plus the requests for what is
//! missing, and is asked again when those arrive. Each answer is filed under the request it
//! answers, and the cache knows which requests are on their way, so none is sent twice and an
//! answer from before [`SchemaCache::clear`] is dropped.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::Arc;

use super::{ColumnInfo, RoutineInfo, SchemaPart, SchemaPath, SchemaRequest, TableInfo, TableObjects};
use crate::driver::{Engine, Language};
use crate::kql;
use crate::query_store;

/// What the cache knows about one level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup<'a, T> {
    Ready(&'a T),
    /// Requested and not here yet.
    Loading,
    /// Never requested: load it with this request.
    Missing,
}

/// What became of an answer that arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Arrival {
    /// The cache took it: a level stored, or a failure forgotten so a later request asks again.
    Taken,
    /// It was asked for before the last [`SchemaCache::clear`], so it tells of the schema as it
    /// was: dropped, and the cache is as before.
    Stale,
}

/// The levels of the cache: what is loaded and what is on its way, by the request that loads
/// it.
///
/// A clear starts a new generation. The requests sent before it are still answered, so each
/// send is noted with its generation and an answer from an older one is dropped. A key is on its
/// way at most once per generation ([`Level::mark_loading`], [`Level::ask_again`]), and the schema
/// session answers in the order sent, so an answer is for the oldest send of its key.
#[derive(Clone, Debug)]
struct Level<K, T> {
    generation: u64,
    loaded: HashMap<K, T>,
    /// The generations each key was sent in and not answered yet, oldest first.
    sent: HashMap<K, VecDeque<u64>>,
}

impl<K: Clone + Eq + Hash, T> Level<K, T> {
    fn new() -> Level<K, T> {
        Level { generation: 0, loaded: HashMap::new(), sent: HashMap::new() }
    }

    fn lookup(&self, key: &K) -> Lookup<'_, T> {
        match self.loaded.get(key) {
            Some(v) => Lookup::Ready(v),
            None if self.on_its_way(key) => Lookup::Loading,
            None => Lookup::Missing,
        }
    }

    /// Whether `key` was sent since the last clear and is not answered yet.
    fn on_its_way(&self, key: &K) -> bool {
        self.sent.get(key).and_then(VecDeque::back) == Some(&self.generation)
    }

    fn note_sent(&mut self, key: &K) {
        self.sent.entry(key.clone()).or_default().push_back(self.generation);
    }

    /// Notes that `key` is sent, unless it is here or on its way; returns whether it is to be
    /// sent.
    fn mark_loading(&mut self, key: &K) -> bool {
        let missing = matches!(self.lookup(key), Lookup::Missing);
        if missing {
            self.note_sent(key);
        }
        missing
    }

    /// Notes that `key` is sent though it may be here, unless it is on its way; returns whether
    /// it is to be sent. What is here stays until the answer takes its place, also when that is
    /// a failure.
    fn ask_again(&mut self, key: &K) -> bool {
        let send = !self.on_its_way(key);
        if send {
            self.note_sent(key);
        }
        send
    }

    /// The answer for `key` arrived: `Some` the level, `None` a failure. An answer no send was
    /// noted for (a test filling the cache) is taken as it comes.
    fn answer(&mut self, key: &K, value: Option<T>) -> Arrival {
        let sent_in = match self.sent.get_mut(key) {
            Some(queue) => {
                let g = queue.pop_front();
                if queue.is_empty() {
                    self.sent.remove(key);
                }
                g
            }
            None => None,
        };
        if sent_in.is_some_and(|g| g != self.generation) {
            return Arrival::Stale;
        }
        if let Some(v) = value {
            self.loaded.insert(key.clone(), v);
        }
        Arrival::Taken
    }

    /// Forgets what is loaded. What is on its way stays noted, under its old generation, for its
    /// answer to be dropped.
    fn clear(&mut self) {
        self.generation += 1;
        self.loaded.clear();
    }
}

/// The schema of one connection as far as it has been loaded.
#[derive(Clone, Debug)]
pub struct SchemaCache {
    engine: Engine,
    default_database: Option<String>,
    /// The schema the session looks unqualified names up in, when it said (PostgreSQL's
    /// `search_path`); else the engine's default.
    session_schema: Option<String>,
    levels: Level<SchemaRequest, SchemaPart>,
    /// The columns of each table loaded, as KQL completion reads them, by path and table, for
    /// an engine that speaks KQL. They are made once as they arrive: completion reads them on
    /// every keystroke, a `union *` those of hundreds of tables, and making them again each
    /// time cost more than following the query.
    kql: HashMap<SchemaPath, HashMap<String, Arc<[kql::Column]>>>,
    /// The temporary tables of the session completion is for (an upload's, PLAN-UPLOAD section
    /// 2), which no level lists: the caller sets them for the tab at hand, and they stay when
    /// the rest is forgotten.
    temporary: Vec<TemporaryTable>,
}

/// A temporary table of one session, with its columns, as completion offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporaryTable {
    /// The name as statements write it (SQL Server's with its `#`).
    pub name: String,
    pub columns: Vec<ColumnInfo>,
}

impl SchemaCache {
    /// An empty cache. Unqualified names are looked up in the engine's default schema
    /// ([`Engine::default_schema`]), or the current database.
    pub fn new(engine: Engine) -> SchemaCache {
        SchemaCache { engine, default_database: None, session_schema: None, levels: Level::new(), kql: HashMap::new(), temporary: Vec::new() }
    }

    /// The engine the names come from, which decides the levels and how a name is quoted.
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// Follows `USE` (MSSQL, MySQL): unqualified names now mean this database.
    pub fn set_default_database(&mut self, database: Option<String>) {
        self.default_database = database;
    }

    /// Follows the session's schema for unqualified names (PostgreSQL's `search_path`); `None`
    /// goes back to the engine's default. An engine without schemas has none to follow.
    pub fn set_default_schema(&mut self, schema: Option<String>) {
        self.session_schema = schema.filter(|_| self.engine.has_schemas());
    }

    /// The temporary tables of the session completion is for now.
    pub fn set_temporary(&mut self, tables: Vec<TemporaryTable>) {
        self.temporary = tables;
    }

    pub fn temporary_tables(&self) -> &[TemporaryTable] {
        &self.temporary
    }

    /// The temporary table an unqualified `name` refers to, whatever its case.
    pub fn temporary(&self, name: &str) -> Option<&TemporaryTable> {
        self.temporary.iter().find(|t| t.name.eq_ignore_ascii_case(name))
    }

    /// Where unqualified names are looked up.
    pub fn default_path(&self) -> SchemaPath {
        let default = self.engine.default_schema().filter(|_| self.engine.has_schemas());
        SchemaPath { database: self.default_database.clone(), schema: self.session_schema.clone().or(default.map(str::to_string)) }
    }

    /// Forgets everything (F5). Answers to the requests on their way are dropped when they come
    /// ([`Arrival::Stale`]).
    pub fn clear(&mut self) {
        self.levels.clear();
        self.kql.clear();
    }

    /// Forgets everything, as [`SchemaCache::clear`] does, for a target of `engine` from now
    /// on: the connection's profile points elsewhere. Answers to the requests on their way,
    /// which the old target's session still sends, are dropped when they come
    /// ([`Arrival::Stale`]).
    pub fn retarget(&mut self, engine: Engine) {
        self.clear();
        self.engine = engine;
        self.default_database = None;
        self.session_schema = None;
    }

    /// Whether the cache holds `req`'s level, is loading it, or never asked for it.
    pub fn lookup(&self, req: &SchemaRequest) -> Lookup<'_, SchemaPart> {
        self.levels.lookup(req)
    }

    /// Notes that `req` is sent, so it is not requested twice. Returns whether it is to be sent:
    /// false when its level is here or on its way.
    pub fn mark_loading(&mut self, req: &SchemaRequest) -> bool {
        self.levels.mark_loading(req)
    }

    /// Notes that `req` is sent again, for a level that changes by itself on the server. Returns
    /// whether it is to be sent: false when it is on its way. The level it holds stays until the
    /// new one comes.
    pub fn ask_again(&mut self, req: &SchemaRequest) -> bool {
        self.levels.ask_again(req)
    }

    /// `req`'s level arrived: stored under `req`. A part of another level than asked for is
    /// taken as a failure.
    pub fn apply(&mut self, req: &SchemaRequest, part: SchemaPart) -> Arrival {
        let fits = part.answers(req);
        let arrival = self.levels.answer(req, fits.then_some(part));
        if arrival == Arrival::Taken
            && self.engine.language() == Language::Kql
            && let SchemaRequest::Columns { path, table } = req
            && let Some(SchemaPart::Columns(cols)) = self.levels.loaded.get(req)
        {
            let read = cols.iter().map(|c| kql::Column {
                name: c.name.clone(),
                ty: Some(c.type_name.to_lowercase()).filter(|t| !t.is_empty()),
                table: Some(table.clone()),
            });
            self.kql.entry(path.clone()).or_default().insert(table.clone(), read.collect());
        }
        arrival
    }

    /// `req` failed: it is no longer on its way, so a later completion asks again.
    pub fn failed(&mut self, req: &SchemaRequest) -> Arrival {
        self.levels.answer(req, None)
    }

    /// `req`'s level as `get` takes it out of its part, which [`SchemaCache::apply`] made sure is
    /// of that level.
    fn level<T>(&self, req: SchemaRequest, get: impl FnOnce(&SchemaPart) -> Option<&T>) -> Lookup<'_, T> {
        match self.lookup(&req) {
            Lookup::Ready(part) => get(part).map_or(Lookup::Missing, Lookup::Ready),
            Lookup::Loading => Lookup::Loading,
            Lookup::Missing => Lookup::Missing,
        }
    }

    pub fn databases(&self) -> Lookup<'_, Vec<String>> {
        self.level(SchemaRequest::Databases, |p| if let SchemaPart::Databases(v) = p { Some(v) } else { None })
    }

    pub fn schemas(&self, database: &Option<String>) -> Lookup<'_, Vec<String>> {
        let req = SchemaRequest::Schemas { database: database.clone() };
        self.level(req, |p| if let SchemaPart::Schemas(v) = p { Some(v) } else { None })
    }

    pub fn tables(&self, path: &SchemaPath) -> Lookup<'_, Vec<TableInfo>> {
        self.level(SchemaRequest::Tables { path: path.clone() }, |p| if let SchemaPart::Tables(v) = p { Some(v) } else { None })
    }

    /// Every table loaded so far, with where it is, in the order of the paths: to find one by
    /// its name wherever it is.
    pub fn every_table(&self) -> impl Iterator<Item = (&SchemaPath, &TableInfo)> {
        let mut lists: Vec<_> = self.loaded_tables().collect();
        lists.sort_by_key(|(p, _)| (&p.database, &p.schema));
        lists.into_iter().flat_map(|(p, list)| list.iter().map(move |t| (p, t)))
    }

    pub fn columns(&self, path: &SchemaPath, table: &str) -> Lookup<'_, Vec<ColumnInfo>> {
        let req = SchemaRequest::Columns { path: path.clone(), table: table.to_string() };
        self.level(req, |p| if let SchemaPart::Columns(v) = p { Some(v) } else { None })
    }

    /// The columns of `table` at `path` as KQL reads them, while they are loaded, for an engine
    /// that speaks KQL: shared, not copied.
    pub fn kql_columns(&self, path: &SchemaPath, table: &str) -> Option<&Arc<[kql::Column]>> {
        self.kql.get(path)?.get(table)
    }

    pub fn routines(&self, path: &SchemaPath) -> Lookup<'_, Vec<RoutineInfo>> {
        self.level(SchemaRequest::Routines { path: path.clone() }, |p| if let SchemaPart::Routines(v) = p { Some(v) } else { None })
    }

    pub fn table_objects(&self, path: &SchemaPath, table: &str) -> Lookup<'_, TableObjects> {
        let req = SchemaRequest::TableObjects { path: path.clone(), table: table.to_string() };
        self.level(req, |p| if let SchemaPart::TableObjects(v) = p { Some(v) } else { None })
    }

    /// What the server says of `database`'s Query Store (`None`: the profile's database).
    pub fn query_store(&self, database: &Option<String>) -> Lookup<'_, query_store::Status> {
        let req = SchemaRequest::QueryStore { database: database.clone() };
        self.level(req, |p| if let SchemaPart::QueryStore(v) = p { Some(&**v) } else { None })
    }

    /// The tables of every schema loaded, by their path.
    fn loaded_tables(&self) -> impl Iterator<Item = (&SchemaPath, &Vec<TableInfo>)> {
        self.levels.loaded.iter().filter_map(|(req, part)| match (req, part) {
            (SchemaRequest::Tables { path }, SchemaPart::Tables(list)) => Some((path, list)),
            _ => None,
        })
    }

    /// The path a qualifier (`schema`, `database`, `database.schema`) names in this engine.
    pub(super) fn path_for(&self, qualifier: &[String]) -> SchemaPath {
        let own = |s: &String| Some(s.clone());
        match (self.engine, qualifier) {
            (_, []) => self.default_path(),
            // A table group of Azure Monitor Logs is never part of a name: a qualifier there
            // (`workspace('…').T`) is another resource's, not a group of this one.
            (Engine::AzureLogs, _) => self.default_path(),
            (e, [db, ..]) if e.databases_are_schemas() => SchemaPath { database: own(db), schema: None },
            // SQLite's attached files are named as schemas; its own file is its default one.
            (Engine::Sqlite, [s, ..]) if self.engine.default_schema().is_some_and(|d| s.eq_ignore_ascii_case(d)) => self.default_path(),
            (Engine::Sqlite, [s, ..]) => SchemaPath { database: None, schema: own(s) },
            (_, [schema]) => SchemaPath { database: self.default_database.clone(), schema: own(schema) },
            (_, [db, schema, ..]) => SchemaPath { database: own(db), schema: own(schema) },
        }
    }

    /// Finds the table a statement's name refers to: exact name first, then ignoring case, and
    /// for an unqualified name also in the other loaded schemas of the database, in the order
    /// the server lists them (else by name), so a name found in two of them always resolves the
    /// same way. On a miss, returns the request that would load the table list, if it is not
    /// loaded or loading. PostgreSQL names come folded to lower case unless they were quoted
    /// ([`crate::sql::table_refs`]).
    pub fn resolve(&self, name: &[String]) -> Result<(SchemaPath, &TableInfo), Option<SchemaRequest>> {
        let Some((table, qualifier)) = name.split_last() else { return Err(None) };
        let path = self.path_for(qualifier);
        let find = |list: &'_ [TableInfo]| -> Option<usize> {
            list.iter().position(|t| t.name == *table).or_else(|| list.iter().position(|t| t.name.eq_ignore_ascii_case(table)))
        };
        match self.tables(&path) {
            Lookup::Ready(list) => {
                if let Some(i) = find(list) {
                    return Ok((path, &list[i]));
                }
                if qualifier.is_empty() {
                    let listed: &[String] = match self.schemas(&path.database) {
                        Lookup::Ready(v) => v,
                        _ => &[],
                    };
                    let rank = |p: &SchemaPath| {
                        let schema = p.schema.as_deref().unwrap_or("");
                        (listed.iter().position(|s| s == schema).unwrap_or(usize::MAX), schema.to_string())
                    };
                    let mut others: Vec<(&SchemaPath, &Vec<TableInfo>)> =
                        self.loaded_tables().filter(|(p, _)| p.database == path.database && **p != path).collect();
                    others.sort_by_cached_key(|(p, _)| rank(p));
                    for (p, list) in others {
                        if let Some(i) = find(list) {
                            return Ok((p.clone(), &list[i]));
                        }
                    }
                }
                Err(None)
            }
            Lookup::Loading => Err(None),
            Lookup::Missing => Err(Some(SchemaRequest::Tables { path })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{TableKind, candidates};
    use crate::sql::{Dialect, completion_context};

    fn table(name: &str) -> TableInfo {
        TableInfo::new(name, TableKind::Table)
    }

    fn load(cache: &mut SchemaCache, req: SchemaRequest, part: SchemaPart) {
        assert_eq!(cache.apply(&req, part), Arrival::Taken);
    }

    fn tables_at(path: SchemaPath) -> SchemaRequest {
        SchemaRequest::Tables { path }
    }

    /// A level that is asked for again stays until the answer comes, a failure leaves it, and no
    /// second request goes out while one is on its way.
    #[test]
    fn a_level_asked_for_again_stays_until_the_answer() {
        let mut cache = SchemaCache::new(Engine::Mssql);
        let names = |cache: &SchemaCache| if let Lookup::Ready(v) = cache.databases() { v.join(" ") } else { String::new() };
        let req = SchemaRequest::Databases;
        assert!(cache.ask_again(&req), "also one that was never asked for");
        assert!(!cache.ask_again(&req) && !cache.mark_loading(&req), "on its way");
        assert_eq!(cache.lookup(&req), Lookup::Loading);
        load(&mut cache, req.clone(), SchemaPart::Databases(vec!["shop".into()]));
        assert!(!cache.mark_loading(&req));

        assert!(cache.ask_again(&req));
        assert!(!cache.ask_again(&req));
        assert_eq!(names(&cache), "shop");
        assert_eq!(cache.failed(&req), Arrival::Taken);
        assert_eq!(names(&cache), "shop");
        assert!(cache.ask_again(&req));
        load(&mut cache, req.clone(), SchemaPart::Databases(vec!["shop".into(), "orders".into()]));
        assert_eq!(names(&cache), "shop orders");

        // One sent before a clear tells of the schema as it was.
        assert!(cache.ask_again(&req));
        cache.clear();
        assert!(cache.mark_loading(&req));
        assert_eq!(cache.apply(&req, SchemaPart::Databases(vec!["old".into()])), Arrival::Stale);
        assert_eq!(cache.lookup(&req), Lookup::Loading);
    }

    /// A request goes out once; after a clear (F5) the answers to what was on its way are
    /// dropped, also when the same level was asked for again since: the answer that comes first
    /// is the older one, and the next one is taken.
    #[test]
    fn answers_from_before_a_clear_are_dropped() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        let public = tables_at(SchemaPath::new(None, Some("public")));
        let orders = SchemaRequest::Columns { path: SchemaPath::new(None, Some("public")), table: "orders".into() };
        let tables = |names: &[&str]| SchemaPart::Tables(names.iter().map(|n| table(n)).collect());
        assert!(cache.mark_loading(&public));
        assert!(!cache.mark_loading(&public), "on its way");
        assert!(cache.mark_loading(&orders));
        assert!(cache.mark_loading(&SchemaRequest::Databases));

        cache.clear();
        assert_eq!(cache.lookup(&public), Lookup::Missing, "asked for again after a clear");
        assert!(cache.mark_loading(&public));
        assert_eq!(cache.apply(&public, tables(&["old"])), Arrival::Stale);
        assert_eq!(cache.lookup(&public), Lookup::Loading, "the one sent after the clear is still to come");
        assert_eq!(cache.apply(&public, tables(&["new"])), Arrival::Taken);
        let Lookup::Ready(list) = cache.tables(&SchemaPath::new(None, Some("public"))) else { panic!() };
        assert_eq!(list.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["new"]);

        // A failure from before is dropped too, and so is an answer nobody asked for again.
        assert_eq!(cache.failed(&orders), Arrival::Stale);
        assert_eq!(cache.lookup(&orders), Lookup::Missing);
        assert_eq!(cache.apply(&SchemaRequest::Databases, SchemaPart::Databases(vec!["shop".into()])), Arrival::Stale);
        assert_eq!(cache.databases(), Lookup::Missing);

        // A failure after the clear forgets the request, so it is asked for again.
        assert!(cache.mark_loading(&orders));
        assert_eq!(cache.failed(&orders), Arrival::Taken);
        assert!(cache.mark_loading(&orders));
        assert!(!cache.mark_loading(&public), "loaded");
    }

    /// An answer is filed under its request, and a part of another level than asked for is no
    /// answer.
    #[test]
    fn answers_are_filed_under_their_request() {
        let mut cache = SchemaCache::new(Engine::Mysql);
        let asked = tables_at(SchemaPath::default());
        assert!(cache.mark_loading(&asked));
        assert_eq!(cache.apply(&asked, SchemaPart::Tables(vec![table("orders")])), Arrival::Taken);
        assert!(matches!(cache.tables(&SchemaPath::default()), Lookup::Ready(t) if t.len() == 1));
        assert_eq!(cache.tables(&SchemaPath::new(Some("shop"), None)), Lookup::Missing);

        assert!(cache.mark_loading(&SchemaRequest::Databases));
        assert_eq!(cache.apply(&SchemaRequest::Databases, SchemaPart::Schemas(vec![])), Arrival::Taken);
        assert_eq!(cache.databases(), Lookup::Missing, "asked for again");
        assert_eq!(cache.schemas(&None), Lookup::Missing);
    }

    /// Every table that was loaded, each with where it is, in the order of the schemas and not of
    /// the answers; what is on its way or failed adds none.
    #[test]
    fn every_loaded_table_with_its_place() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        let at = |schema: &str| SchemaPath::new(None, Some(schema));
        let tables = |names: &[&str]| SchemaPart::Tables(names.iter().map(|n| table(n)).collect());
        assert_eq!(cache.every_table().count(), 0);
        load(&mut cache, tables_at(at("sales")), tables(&["orders", "lines"]));
        load(&mut cache, tables_at(at("public")), tables(&["orders"]));
        assert!(cache.mark_loading(&tables_at(at("audit"))));
        let found: Vec<_> = cache.every_table().map(|(p, t)| (p.schema.as_deref().unwrap_or(""), t.name.as_str())).collect();
        assert_eq!(found, [("public", "orders"), ("sales", "orders"), ("sales", "lines")]);
    }

    #[test]
    fn paths_per_dialect() {
        let q = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut my = SchemaCache::new(Engine::Mysql);
        my.set_default_database(Some("shop".into()));
        assert_eq!(my.path_for(&q(&[])), SchemaPath::new(Some("shop"), None));
        assert_eq!(my.path_for(&q(&["crm"])), SchemaPath::new(Some("crm"), None));

        let ms = SchemaCache::new(Engine::Mssql);
        assert_eq!(ms.path_for(&q(&[])), SchemaPath::new(None, Some("dbo")));
        assert_eq!(ms.path_for(&q(&["sales"])), SchemaPath::new(None, Some("sales")));
        assert_eq!(ms.path_for(&q(&["erp", "sales"])), SchemaPath::new(Some("erp"), Some("sales")));

        let lite = SchemaCache::new(Engine::Sqlite);
        assert_eq!(lite.path_for(&q(&["main"])), SchemaPath::default());
        assert_eq!(lite.path_for(&q(&["aux"])), SchemaPath::new(None, Some("aux")));

        let cursor = "use ".len();
        let c = candidates(&completion_context(Dialect::Mssql, "use ", cursor), &ms);
        assert_eq!(c.missing, [SchemaRequest::Databases]);
    }

    /// After the session's `search_path` names another schema, unqualified names are looked up
    /// there first; without it, in the engine's default. SQLite and MySQL have no schema to
    /// follow.
    #[test]
    fn the_session_schema_is_followed() {
        let mut pg = SchemaCache::new(Engine::Postgres);
        assert_eq!(pg.default_path(), SchemaPath::new(None, Some("public")));
        pg.set_default_schema(Some("sales".into()));
        assert_eq!(pg.default_path(), SchemaPath::new(None, Some("sales")));
        load(&mut pg, tables_at(SchemaPath::new(None, Some("public"))), SchemaPart::Tables(vec![table("orders")]));
        load(&mut pg, tables_at(SchemaPath::new(None, Some("sales"))), SchemaPart::Tables(vec![table("orders")]));
        assert_eq!(pg.resolve(&["orders".to_string()]).unwrap().0, SchemaPath::new(None, Some("sales")));
        pg.set_default_schema(None);
        assert_eq!(pg.resolve(&["orders".to_string()]).unwrap().0, SchemaPath::new(None, Some("public")));

        let mut lite = SchemaCache::new(Engine::Sqlite);
        lite.set_default_schema(Some("aux".into()));
        assert_eq!(lite.default_path(), SchemaPath::default());
        assert_eq!(SchemaCache::new(Engine::Mysql).default_path(), SchemaPath::default());
    }

    #[test]
    fn unqualified_names_search_other_loaded_schemas() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        load(&mut cache, tables_at(SchemaPath::new(None, Some("public"))), SchemaPart::Tables(vec![table("a")]));
        load(&mut cache, tables_at(SchemaPath::new(None, Some("audit"))), SchemaPart::Tables(vec![table("log")]));
        let (path, t) = cache.resolve(&["log".to_string()]).unwrap();
        assert_eq!(path.schema.as_deref(), Some("audit"));
        assert_eq!(t.name, "log");
        assert_eq!(cache.resolve(&["nope".to_string()]).unwrap_err(), None);

        let mut c2 = SchemaCache::new(Engine::Postgres);
        let req = tables_at(SchemaPath::new(None, Some("public")));
        c2.mark_loading(&req);
        assert_eq!(c2.failed(&req), Arrival::Taken);
        assert_eq!(c2.tables(&SchemaPath::new(None, Some("public"))), Lookup::Missing);
    }

    /// A name in several loaded schemas always resolves to the same one: the first the server
    /// lists, else the first by name.
    #[test]
    fn other_schemas_are_searched_in_a_fixed_order() {
        let mut cache = SchemaCache::new(Engine::Postgres);
        load(&mut cache, tables_at(SchemaPath::new(None, Some("public"))), SchemaPart::Tables(vec![table("a")]));
        for s in ["zeta", "audit", "mid"] {
            load(&mut cache, tables_at(SchemaPath::new(None, Some(s))), SchemaPart::Tables(vec![table("log")]));
        }
        let log = ["log".to_string()];
        assert_eq!(cache.resolve(&log).unwrap().0.schema.as_deref(), Some("audit"));
        let schemas = SchemaPart::Schemas(vec!["public".into(), "zeta".into(), "audit".into()]);
        load(&mut cache, SchemaRequest::Schemas { database: None }, schemas);
        assert_eq!(cache.resolve(&log).unwrap().0.schema.as_deref(), Some("zeta"));
    }
}

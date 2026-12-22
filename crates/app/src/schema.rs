//! The schema of each connection as far as it is loaded (PLAN section 6, "Schema cache"): core's
//! [`SchemaCache`], which completion reads, and the sidebar's tree over the same levels. Both
//! are filled lazily, one level at a time, by [`Command::LoadSchema`](kvero_engine::Command)
//! through the connection's schema session; a level the cache holds already is not asked for
//! again, and a request on its way is not sent twice. F5 forgets it all, and the cache drops the
//! answers to what was on its way then.
//!
//! The levels per engine: PostgreSQL schemas, tables, columns (one database per connection);
//! SQL Server databases, schemas, tables, columns; MySQL databases, tables, columns; SQLite
//! tables, columns; Azure Monitor Logs groups (in the schema level), tables, columns. Beside a
//! schema's tables the tree loads its procedures and functions (not in SQLite), and beside a
//! table's columns its indexes and triggers: a node that needs two levels fills when both are
//! here, so headings the user opened are not rebuilt under them. A Log Analytics workspace's
//! group lists the tables that received data lately first ([`TableInfo::recent`]).
//!
//! Over the top level, a "Temporary" heading lists the temporary tables uploads made in the
//! active tab's session (PLAN-UPLOAD section 2), with their columns: no level of the schema
//! session lists them, as they are the tab's own, so the app hands them in
//! ([`ConnSchema::set_temporary`]) as the active tab changes.
//!
//! The tree's filter finds what is loaded. It loads by itself the tables and routines of the
//! schemas the tab works among, which nobody may have opened yet, but no other database's and
//! no table's columns: what it did not look through it says ([`ConnSchema::unsearched`]).
//!
//! After the schemas of a SQL Server database comes its Query Store (PLAN-QUERY-STORE.md section
//! 3): whether it records, a script where one would help, and the ready queries over it.

use std::collections::HashMap;
use std::time::Instant;

use kvero_core::assist::shape::is_system_schema;
use kvero_core::config::Connection;
use kvero_core::driver::{DbError, Engine, Language};
use kvero_core::query_store::{self, Fix, Preset};
use kvero_core::schema::{
    Arrival, ColumnInfo, IndexInfo, IndexPart, KeyKind, Lookup, Recent, RoutineInfo, RoutineKind, SchemaCache, SchemaPart, SchemaPath, SchemaRequest,
    TableInfo, TableKind, TriggerInfo,
};
use kvero_ui::icons::Icon;
use kvero_ui::widgets::tree::{Children, Node, Search, Tree};

mod schemas;
pub use schemas::{Arrived, CompletionWait, Schemas};

/// What a node of the tree stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Database(String),
    Schema {
        database: Option<String>,
        name: String,
    },
    /// A heading over the objects of one kind, which it holds open: in a schema (Tables, Views,
    /// Procedures, Functions), or under `table` (Indexes, Triggers).
    Kind {
        path: SchemaPath,
        table: Option<String>,
        kind: Kind,
    },
    Table {
        path: SchemaPath,
        info: TableInfo,
    },
    Routine {
        path: SchemaPath,
        info: RoutineInfo,
    },
    /// A column of `table` in `path`; a temporary table's has no path, as it is the session's
    /// own.
    Column {
        path: Option<SchemaPath>,
        table: String,
        info: ColumnInfo,
    },
    Index {
        path: SchemaPath,
        table: String,
        info: IndexInfo,
    },
    Trigger {
        path: SchemaPath,
        table: String,
        info: TriggerInfo,
    },
    /// A line that tells about the list it stands in (an Azure Monitor Logs group whose tables
    /// with data could not be read), with nothing to insert or open.
    Note {
        path: SchemaPath,
        text: &'static str,
    },
    /// The heading over the active tab's temporary tables.
    TemporaryHeading,
    /// A temporary table of the active tab's session, by its name as statements write it
    /// (`#fixes`); `gone` once the session that held it was replaced.
    Temporary {
        table: String,
        gone: bool,
    },
    /// The Query Store of a SQL Server database, by the database as a path has it.
    QueryStore {
        database: Option<String>,
    },
    /// Its state, one line, marked with a warning when it `warns`; `tip` is the line whole and
    /// what there is to say beyond it.
    StoreState {
        database: Option<String>,
        line: String,
        warns: bool,
        tip: String,
    },
    /// The line that writes the script which would help.
    StoreScript {
        database: Option<String>,
        fix: Fix,
    },
    /// A ready query over it.
    Preset {
        database: Option<String>,
        preset: Preset,
    },
    /// The line that starts a watch of who runs what in the database.
    StoreWatch {
        database: Option<String>,
    },
    /// The line that opens the store's page.
    StorePage {
        database: Option<String>,
    },
}

/// A temporary table of the active tab's session as the tree shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporaryShown {
    /// The name as statements write it (`#fixes`).
    pub table: String,
    /// What it holds, or that it is gone with the session.
    pub detail: String,
    pub gone: bool,
    pub columns: Vec<ColumnInfo>,
}

/// What a node of the tree stands for, without what is read of it (a table's comment, a
/// column's type): a node made again for the same thing after F5 has the same key, so what was
/// expanded opens again and the cursor goes back to it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ItemKey {
    Database(String),
    Schema {
        database: Option<String>,
        name: String,
    },
    Kind {
        path: SchemaPath,
        table: Option<String>,
        kind: Kind,
    },
    Table {
        path: SchemaPath,
        name: String,
    },
    /// A routine by its name and its arguments: SQL Server and PostgreSQL overload names.
    Routine {
        path: SchemaPath,
        name: String,
        arguments: Option<String>,
    },
    /// A column, index or trigger by its table's path as well as its name: tables of the same
    /// name in two schemas each have their own.
    Column {
        path: Option<SchemaPath>,
        table: String,
        name: String,
    },
    Index {
        path: SchemaPath,
        table: String,
        name: String,
    },
    Trigger {
        path: SchemaPath,
        table: String,
        name: String,
    },
    Note {
        schema: Option<String>,
        text: &'static str,
    },
    TemporaryHeading,
    Temporary(String),
    QueryStore(Option<String>),
    StoreState(Option<String>),
    StoreScript(Option<String>),
    Preset(Option<String>, Preset),
    StoreWatch(Option<String>),
    StorePage(Option<String>),
}

impl ItemKey {
    fn of(item: &Item) -> ItemKey {
        match item {
            Item::Database(d) => ItemKey::Database(d.clone()),
            Item::Schema { database, name } => ItemKey::Schema { database: database.clone(), name: name.clone() },
            Item::Kind { path, table, kind } => ItemKey::Kind { path: path.clone(), table: table.clone(), kind: *kind },
            Item::Table { path, info } => ItemKey::Table { path: path.clone(), name: info.name.clone() },
            Item::Routine { path, info } => ItemKey::Routine { path: path.clone(), name: info.name.clone(), arguments: info.arguments.clone() },
            Item::Column { path, table, info } => ItemKey::Column { path: path.clone(), table: table.clone(), name: info.name.clone() },
            Item::Index { path, table, info } => ItemKey::Index { path: path.clone(), table: table.clone(), name: info.name.clone() },
            Item::Trigger { path, table, info } => ItemKey::Trigger { path: path.clone(), table: table.clone(), name: info.name.clone() },
            Item::Note { path, text } => ItemKey::Note { schema: path.schema.clone(), text },
            Item::TemporaryHeading => ItemKey::TemporaryHeading,
            Item::Temporary { table, .. } => ItemKey::Temporary(table.clone()),
            Item::QueryStore { database } => ItemKey::QueryStore(database.clone()),
            Item::StoreState { database, .. } => ItemKey::StoreState(database.clone()),
            Item::StoreScript { database, .. } => ItemKey::StoreScript(database.clone()),
            Item::Preset { database, preset } => ItemKey::Preset(database.clone(), *preset),
            Item::StoreWatch { database } => ItemKey::StoreWatch(database.clone()),
            Item::StorePage { database } => ItemKey::StorePage(database.clone()),
        }
    }
}

/// The kinds of object the tree groups objects by, in the order it shows them: a schema's, then
/// a table's. A kind there is none of has no heading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Tables,
    /// Views and materialized views.
    Views,
    Procedures,
    /// Functions, SQL Server's table-valued ones among them.
    Functions,
    /// What else a `FROM` takes: foreign tables, synonyms.
    Other,
    Indexes,
    Triggers,
    /// An Azure Monitor Logs workspace's tables that received data lately, each with its
    /// volume (PLAN-APPINSIGHTS section 6, "Tables with data").
    WithData,
    /// Beside those, every table of the group, folded away.
    AllTables,
}

impl Kind {
    /// The headings of a schema.
    const SCHEMA: [Kind; 5] = [Kind::Tables, Kind::Views, Kind::Procedures, Kind::Functions, Kind::Other];

    fn of(t: &TableInfo) -> Kind {
        match t.kind {
            TableKind::Table => Kind::Tables,
            TableKind::View | TableKind::MaterializedView => Kind::Views,
            TableKind::Function => Kind::Functions,
            TableKind::Other => Kind::Other,
        }
    }

    fn of_routine(r: &RoutineInfo) -> Kind {
        match r.kind {
            RoutineKind::Procedure => Kind::Procedures,
            RoutineKind::Function => Kind::Functions,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Tables => "Tables",
            Kind::Views => "Views",
            Kind::Procedures => "Procedures",
            Kind::Functions => "Functions",
            Kind::Other => "Other",
            Kind::Indexes => "Indexes",
            Kind::Triggers => "Triggers",
            Kind::WithData => "Tables with data",
            Kind::AllTables => "All tables",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Kind::Tables | Kind::Other | Kind::WithData | Kind::AllTables => Icon::Table,
            Kind::Views => Icon::View,
            Kind::Procedures => Icon::Procedure,
            Kind::Functions => Icon::Function,
            Kind::Indexes => Icon::Index,
            Kind::Triggers => Icon::Trigger,
        }
    }
}

/// The levels a node is filled from: the one its children come from, and the ones that add
/// headings beside them (a schema's routines, a table's indexes and triggers).
struct Levels {
    children: SchemaRequest,
    beside: Vec<SchemaRequest>,
}

impl Levels {
    fn all(self) -> Vec<SchemaRequest> {
        std::iter::once(self.children).chain(self.beside).collect()
    }
}

/// One connection's schema: the cache, the tree, and what is on its way. The tree's top level
/// is not asked for until it is used, so nothing connects at start.
pub struct ConnSchema {
    /// The database the profile names: the schema session works in it, so it is the cache's
    /// "current" database (`None` in a path).
    database: Option<String>,
    pub cache: SchemaCache,
    pub tree: Tree,
    items: HashMap<u64, Item>,
    next_id: u64,
    /// Requests the tree waits for, with the node that waits (`None`: the top level).
    waiting: Vec<(SchemaRequest, Option<u64>)>,
    /// The database the active tab's session works in after `USE`, when it differs from the
    /// profile's: the tree marks it as the current one.
    session_database: Option<String>,
    /// After F5: the nodes that were expanded, and the one under the cursor, by what they stand
    /// for. They open again (and the cursor goes back) as their levels arrive.
    reopen: Vec<ItemKey>,
    reselect: Option<ItemKey>,
    /// The node the cursor goes back to, made again, which the filter shows once it finds
    /// something under it.
    back_at: Option<u64>,
    /// With them the nodes that were opened or folded among what the filter found.
    returned: Vec<(ItemKey, bool)>,
    /// A table to show in the tree ([`ConnSchema::show_table`]), until the levels over it are
    /// here.
    wanted: Option<(SchemaPath, String)>,
    /// The table shown last ([`ConnSchema::show_table`]) while what is in it is on its way: it
    /// comes into sight with the table.
    opening: Option<u64>,
    /// Requests the reopening asked for, for the caller to send.
    outbox: Vec<SchemaRequest>,
    /// The schema session could not connect: until then nothing is asked by itself (completion
    /// while typing, the tree coming into use), so a server that is away is not dialled, with
    /// its password and host key questions, on every keystroke. F5, a request the user makes in
    /// the tree, or a tab of the connection connecting ends it.
    held_until: Option<std::time::Instant>,
    /// How long the last wait was; it doubles with each failure in a row.
    backoff: std::time::Duration,
    /// Levels that failed with anything but a failure to connect (Azure Monitor answering 429
    /// or 503 for the metadata), each with when completion may ask for it by itself again and
    /// how long it waited last, which doubles with each failure in a row as `backoff` does.
    /// Typing does not send them again on every keystroke: after a 429, each letter sent the
    /// hundreds of levels of a `union *` again. F5 forgets them, and so does the level
    /// arriving after all (the tree asked for it).
    failed: HashMap<SchemaRequest, (std::time::Instant, std::time::Duration)>,
    /// The active tab's temporary tables, shown under a heading over the top level once that is
    /// here.
    temporary: Vec<TemporaryShown>,
}

/// The first wait after the schema session could not connect, and the longest.
const BACKOFF: (std::time::Duration, std::time::Duration) = (std::time::Duration::from_secs(30), std::time::Duration::from_secs(300));

/// The most schemas of a database a filter loads by itself. Where there are more it looks
/// through those that were opened and the default one: each costs the server two questions.
const SEARCHED_SCHEMAS: usize = 50;

/// How many tables, views and routines make a tree without schemas long.
const LONG_TREE: usize = 12;

/// What the tree has not loaded of the databases and schemas a filter looks through.
#[derive(Default)]
struct Unread {
    /// To be loaded for it.
    load: Vec<u64>,
    loading: bool,
    /// Left out until the user opens them.
    databases: usize,
    schemas: usize,
}

/// A database's detail in the tree, with `current` the database marked so.
fn database_detail(current: Option<&str>, name: &str) -> &'static str {
    if current.is_some_and(|d| d.eq_ignore_ascii_case(name)) { "database · current" } else { "database" }
}

/// A table's detail in the tree: a materialized view says so, a table with data lately its
/// volume (`1.4 MB`); the heading says the rest.
fn table_detail(t: &TableInfo) -> String {
    match t.kind {
        TableKind::MaterializedView => "materialized".to_string(),
        _ => t.recent.label().unwrap_or_default(),
    }
}

/// What a group of Azure Monitor Logs says when its tables with data are not known: `Usage`
/// failed, or it lists none of the group's tables.
const USAGE_UNREAD: &str = "Tables with data: unknown (Usage could not be read)";
const NO_DATA: &str = "No table received data in the last 30 days";

/// An index's detail in the tree: "clustered" for the one the rows are stored by, else what it
/// indexes. An expression whose text was not loaded shows as `(…)`.
fn index_detail(ix: &IndexInfo) -> String {
    if ix.clustered {
        return "clustered".to_string();
    }
    let parts: Vec<String> = ix
        .parts
        .iter()
        .map(|p| match p {
            IndexPart::Column(c) => c.clone(),
            IndexPart::Expression(e) => e.clone().unwrap_or_else(|| "(…)".to_string()),
        })
        .collect();
    parts.join(", ")
}

/// The node that lists `items` of `kind` under a heading, unless there are none.
fn heading(s: &mut ConnSchema, path: &SchemaPath, table: Option<&str>, kind: Kind, items: Vec<Item>) -> Option<Node> {
    if items.is_empty() {
        return None;
    }
    let kids: Vec<Node> = items.into_iter().map(|it| s.node(it)).collect();
    let mut h = s.node(Item::Kind { path: path.clone(), table: table.map(str::to_string), kind });
    h.detail = kids.len().to_string();
    h.children = Children::Loaded(kids);
    Some(h)
}

impl ConnSchema {
    pub fn new(conn: &Connection) -> ConnSchema {
        ConnSchema {
            database: conn.database.clone(),
            cache: SchemaCache::new(conn.engine),
            tree: Tree::new(),
            items: HashMap::new(),
            next_id: 1,
            waiting: Vec::new(),
            session_database: None,
            reopen: Vec::new(),
            reselect: None,
            back_at: None,
            returned: Vec::new(),
            wanted: None,
            opening: None,
            outbox: Vec::new(),
            held_until: None,
            backoff: std::time::Duration::ZERO,
            failed: HashMap::new(),
            temporary: Vec::new(),
        }
    }

    /// The active tab's temporary tables are `tables` now: the heading over the top level shows
    /// them, open or folded as it was. Nothing changes while they are the same.
    pub fn set_temporary(&mut self, tables: Vec<TemporaryShown>) {
        if tables == self.temporary {
            return;
        }
        self.temporary = tables;
        if !matches!(self.tree.top(), Children::Loaded(_)) {
            return;
        }
        let mut roots = self.tree.roots().to_vec();
        let was = roots.iter().position(|n| matches!(self.items.get(&n.id), Some(Item::TemporaryHeading)));
        let expanded = was.map(|i| {
            // What the old heading held goes from the items with it.
            let old = roots.remove(i);
            let mut ids = vec![old.id];
            let mut at = 0;
            let mut nodes = vec![&old];
            while let Some(n) = nodes.get(at).copied() {
                at += 1;
                if let Children::Loaded(kids) = &n.children {
                    ids.extend(kids.iter().map(|k| k.id));
                    nodes.extend(kids.iter());
                }
            }
            for id in ids {
                self.items.remove(&id);
            }
            old.expanded
        });
        if let Some(mut h) = self.temporary_heading() {
            h.expanded = expanded.unwrap_or(true);
            roots.insert(0, h);
        }
        self.tree.set_roots(roots);
    }

    /// The heading over the temporary tables, with their columns under each; none without any.
    fn temporary_heading(&mut self) -> Option<Node> {
        if self.temporary.is_empty() {
            return None;
        }
        let tables = self.temporary.clone();
        let kids: Vec<Node> = tables
            .into_iter()
            .map(|t| {
                let columns: Vec<Node> = t.columns.iter().map(|c| self.node(Item::Column { path: None, table: t.table.clone(), info: c.clone() })).collect();
                let mut n = self.node(Item::Temporary { table: t.table.clone(), gone: t.gone });
                n.detail = t.detail;
                n.children = Children::Loaded(columns);
                n
            })
            .collect();
        let mut h = self.node(Item::TemporaryHeading);
        h.detail = kids.len().to_string();
        h.children = Children::Loaded(kids);
        Some(h)
    }

    /// The profile now points at another target (another resource, host or database): what was
    /// loaded is of the old one and goes, as after F5, but nothing is asked for; the tree loads
    /// again when it is used. What was on its way stays noted in the cache, so its answers, of
    /// the old target, are dropped when they come rather than taken for the new one's.
    pub fn retarget(&mut self, conn: &Connection) {
        self.forget();
        self.database = conn.database.clone();
        self.cache.retarget(conn.engine);
    }

    /// Forgets all that is loaded, the tree with it, as the connection is no longer what it
    /// was; answers to what was on its way are dropped when they come.
    pub fn forget(&mut self) {
        self.cache.clear();
        self.tree = Tree::new();
        self.items.clear();
        self.waiting.clear();
        self.session_database = None;
        self.reopen.clear();
        self.reselect = None;
        self.back_at = None;
        self.returned.clear();
        self.wanted = None;
        self.outbox.clear();
        self.connected();
        self.failed.clear();
    }

    /// The schema session could not connect at `now`: requests that are not the user's wait.
    pub fn connect_failed(&mut self, now: std::time::Instant) {
        self.backoff = (self.backoff * 2).clamp(BACKOFF.0, BACKOFF.1);
        self.held_until = Some(now + self.backoff);
    }

    /// Level `req` failed at `now` with something else than a failure to connect: completion
    /// does not ask for it by itself for a while, longer with each failure in a row.
    pub fn level_failed(&mut self, req: &SchemaRequest, now: std::time::Instant) {
        let last = self.failed.get(req).map_or(std::time::Duration::ZERO, |(_, wait)| *wait);
        let wait = (last * 2).clamp(BACKOFF.0, BACKOFF.1);
        self.failed.insert(req.clone(), (now + wait, wait));
    }

    /// Whether completion leaves `req` alone at `now`, as it failed a moment ago.
    pub fn failed_lately(&self, req: &SchemaRequest, now: std::time::Instant) -> bool {
        self.failed.get(req).is_some_and(|(until, _)| now < *until)
    }

    /// A session of the connection is open (or the user asks): requests go out again.
    pub fn connected(&mut self) {
        self.held_until = None;
        self.backoff = std::time::Duration::ZERO;
    }

    /// Whether requests nobody asked for in so many words wait after a failure to connect.
    pub fn held_back(&self, now: std::time::Instant) -> bool {
        self.held_until.is_some_and(|t| now < t)
    }

    /// The database marked "current": the session's after `USE`, else the profile's.
    fn current_database(&self) -> Option<&str> {
        self.session_database.as_deref().or(self.database.as_deref())
    }

    /// The active tab's session works in `db` now (`USE`), or in the profile's database (`None`).
    /// The tree's "current" mark moves there.
    pub fn set_session_database(&mut self, db: Option<String>) {
        let db = db.filter(|d| self.database.as_deref().is_none_or(|p| !p.eq_ignore_ascii_case(d)));
        if db == self.session_database {
            return;
        }
        self.session_database = db;
        if !self.tree.roots().iter().any(|n| matches!(self.items.get(&n.id), Some(Item::Database(_)))) {
            return;
        }
        let current = self.current_database().map(str::to_string);
        self.tree.update_root_details(|id, detail| {
            if let Some(Item::Database(name)) = self.items.get(&id) {
                detail.clear();
                detail.push_str(database_detail(current.as_deref(), name));
            }
        });
        // The filter looks through the database the tab works in.
        self.load_for_filter();
    }

    /// The tree's filter changed: the requests for what it is to look through.
    pub fn filter_changed(&mut self) -> Vec<SchemaRequest> {
        // The cursor goes to the best of what it finds now.
        self.back_at = None;
        self.load_for_filter();
        self.take_requests()
    }

    /// Loads what the filter is to look through and nobody opened yet ([`ConnSchema::unread`]):
    /// the requests go to the outbox.
    fn load_for_filter(&mut self) {
        if !self.tree.filtering() || self.held_back(Instant::now()) {
            return;
        }
        let load = self.unread().load;
        if load.is_empty() {
            return;
        }
        self.tree.set_loading(&load);
        for id in load {
            let more = self.expand(id);
            self.outbox.extend(more);
        }
    }

    /// What of the tree's databases and schemas is not loaded. The schemas of the current
    /// database, and of those that were opened, load for a filter, if they are not too many;
    /// where a database is what other servers call a schema (MySQL), so do the databases. The
    /// server's own schemas (`pg_catalog`) neither load nor count: they are looked through once
    /// opened.
    fn unread(&self) -> Unread {
        let mut unread = Unread::default();
        self.unread_among(self.tree.roots(), &mut unread);
        unread
    }

    fn unread_among(&self, nodes: &[Node], unread: &mut Unread) {
        let engine = self.cache.engine();
        let named = |n: &Node| match self.items.get(&n.id)? {
            Item::Database(name) => Some((true, name.clone())),
            Item::Schema { name, .. } => Some((false, name.clone())),
            _ => None,
        };
        let own = |database: bool, name: &str| (!database || engine.databases_are_schemas()) && is_system_schema(engine, name);
        let groups: Vec<(&Node, bool, String)> =
            nodes.iter().filter_map(|n| named(n).map(|(db, name)| (n, db, name))).filter(|(_, db, name)| !own(*db, name)).collect();
        // All of Azure Monitor Logs' groups come with one answer.
        let few = groups.len() <= SEARCHED_SCHEMAS || engine == Engine::AzureLogs;
        for (n, database, name) in groups {
            let at_hand = if database { self.current_database() } else { engine.default_schema() };
            let loads = at_hand.is_some_and(|a| a.eq_ignore_ascii_case(&name)) || (few && (!database || engine.databases_are_schemas()));
            match &n.children {
                Children::Loaded(kids) => {
                    if database && engine.has_schemas() {
                        self.unread_among(kids, unread);
                    }
                }
                Children::Loading => unread.loading = true,
                Children::Unloaded if loads => unread.load.push(n.id),
                _ if database => unread.databases += 1,
                _ => unread.schemas += 1,
            }
        }
    }

    /// What the filter could not look through, a line each, and whether some of it is on its
    /// way. Nothing without a filter.
    pub fn unsearched(&self) -> (Vec<String>, bool) {
        if !self.tree.filtering() {
            return (Vec::new(), false);
        }
        let unread = self.unread();
        let count = |n: usize, what: &str| match n {
            0 => None,
            1 => Some(format!("1 {what}")),
            n => Some(format!("{n} {what}s")),
        };
        let left: Vec<String> = [count(unread.databases, "database"), count(unread.schemas, "schema")].into_iter().flatten().collect();
        let mut lines = Vec::new();
        if !left.is_empty() {
            lines.push(format!("Not searched: {} not opened", left.join(", ")));
        }
        if self.tree.parts_unread() {
            lines.push("Columns: only of tables you opened".to_string());
        }
        (lines, unread.loading)
    }

    /// Whether the tree is long: it has databases or schemas to open, or a good many objects.
    pub fn is_long(&self) -> bool {
        let engine = self.cache.engine();
        let kids = |n: &Node| if let Children::Loaded(k) = &n.children { k.len() } else { 0 };
        engine.has_databases() || engine.has_schemas() || self.tree.roots().iter().map(kids).sum::<usize>() > LONG_TREE
    }

    /// Puts the tree's cursor on `table` of `path` and brings it in sight: the nodes over it
    /// open, it opens to its columns, which come into sight with it, and a filter that hides it is
    /// emptied. The levels over it that are not loaded are asked for, and the cursor goes there
    /// once they came, unless there is no such table.
    /// Without a schema in `path` it is the engine's default one, and in Azure Monitor Logs the
    /// first group with the table. The requests to send.
    pub fn show_table(&mut self, path: &SchemaPath, table: &str) -> Vec<SchemaRequest> {
        self.wanted = Some((path.clone(), table.to_string()));
        if !matches!(self.tree.top(), Children::Loading | Children::Loaded(_)) {
            let roots = self.load_roots();
            self.outbox.extend(roots);
        }
        self.show_wanted();
        self.take_requests()
    }

    /// Goes on towards the table wanted, as far as the tree is loaded.
    fn show_wanted(&mut self) {
        let Some((path, table)) = self.wanted.clone() else { return };
        let Children::Loaded(roots) = self.tree.top() else { return };
        let engine = self.cache.engine();
        let schema = path.schema.as_deref().or(engine.default_schema());
        // The nodes it may be under, level by level: the first that has it, else those to load.
        let mut level: Vec<&Node> = roots.iter().collect();
        let (mut load, mut loading) = (Vec::new(), false);
        while !level.is_empty() {
            let mut below = Vec::new();
            for n in level {
                let over = match self.items.get(&n.id) {
                    Some(Item::Table { info, .. }) if info.name == table => {
                        let id = n.id;
                        self.wanted = None;
                        self.tree.show(id);
                        if self.tree.expand(id).is_some() {
                            let more = self.expand(id);
                            self.outbox.extend(more);
                        }
                        self.opening = Some(id);
                        self.tree.show_under(id);
                        return;
                    }
                    Some(Item::Database(d)) => self.db_key(d) == path.database,
                    Some(Item::Schema { name, .. }) => schema.is_none_or(|s| s == name),
                    Some(Item::Kind { .. }) => true,
                    _ => false,
                };
                match &n.children {
                    Children::Loaded(kids) if over => below.extend(kids),
                    Children::Unloaded | Children::Failed(_) if over => load.push(n.id),
                    Children::Loading if over => loading = true,
                    _ => {}
                }
            }
            level = below;
        }
        if load.is_empty() {
            // Nothing more to come: there is no such table.
            if !loading {
                self.wanted = None;
            }
            return;
        }
        self.tree.set_loading(&load);
        for id in load {
            let more = self.expand(id);
            self.outbox.extend(more);
        }
    }

    /// Requests made by reopening nodes after F5, to be sent.
    pub fn take_requests(&mut self) -> Vec<SchemaRequest> {
        std::mem::take(&mut self.outbox)
    }

    /// Whether this was made for `conn` as it is now (the profile may have changed engine).
    pub fn fits(&self, conn: &Connection) -> bool {
        self.cache.engine() == conn.engine && self.database == conn.database
    }

    /// Whether the top level was never asked for, or is about to be asked again.
    pub fn untouched(&self) -> bool {
        *self.tree.top() == Children::Unloaded
    }

    pub fn item(&self, id: u64) -> Option<&Item> {
        self.items.get(&id)
    }

    /// What the top level is loaded with: the databases, else the schemas, else the tables.
    pub fn root_request(&self) -> SchemaRequest {
        let e = self.cache.engine();
        if e.has_databases() {
            SchemaRequest::Databases
        } else if e.has_schemas() {
            SchemaRequest::Schemas { database: None }
        } else {
            SchemaRequest::Tables { path: self.cache.default_path() }
        }
    }

    /// The database as a path has it: `None` for the one the schema session works in.
    fn db_key(&self, db: &str) -> Option<String> {
        if self.database.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(db)) { None } else { Some(db.to_string()) }
    }

    /// `db` as a request for its level names it, for a database of the tree or of a tab's
    /// session.
    pub fn database_key(&self, db: Option<&str>) -> Option<String> {
        db.and_then(|db| self.db_key(db))
    }

    /// Whether `database`, as a path has it, has a Query Store to show: one of a SQL Server's
    /// but the two the server keeps none for.
    fn has_query_store(&self, database: &Option<String>) -> bool {
        let name = database.as_deref().or(self.database.as_deref());
        self.cache.engine() == Engine::Mssql && !name.is_some_and(query_store::keeps_none)
    }

    /// The levels below `node` (`None`: the top); none for a node that has nothing below it.
    fn levels(&self, node: Option<u64>) -> Option<Levels> {
        let item = match node {
            None => return Some(Levels { children: self.root_request(), beside: Vec::new() }),
            Some(id) => self.items.get(&id)?,
        };
        let e = self.cache.engine();
        let schema_level = |path: SchemaPath| {
            let routines = e.has_routines().then(|| SchemaRequest::Routines { path: path.clone() });
            Levels { children: SchemaRequest::Tables { path }, beside: routines.into_iter().collect() }
        };
        Some(match item {
            Item::Database(db) if e.has_schemas() => Levels { children: SchemaRequest::Schemas { database: self.db_key(db) }, beside: Vec::new() },
            Item::Database(db) => schema_level(SchemaPath { database: self.db_key(db), schema: None }),
            Item::Schema { database, name } => schema_level(SchemaPath { database: database.clone(), schema: Some(name.clone()) }),
            Item::Table { path, info } => Levels {
                children: SchemaRequest::Columns { path: path.clone(), table: info.name.clone() },
                beside: vec![SchemaRequest::TableObjects { path: path.clone(), table: info.name.clone() }],
            },
            Item::QueryStore { database } => Levels { children: SchemaRequest::QueryStore { database: database.clone() }, beside: Vec::new() },
            Item::Kind { .. }
            | Item::Routine { .. }
            | Item::Column { .. }
            | Item::Index { .. }
            | Item::Trigger { .. }
            | Item::Note { .. }
            | Item::TemporaryHeading
            | Item::Temporary { .. }
            | Item::StoreState { .. }
            | Item::StoreScript { .. }
            | Item::Preset { .. }
            | Item::StoreWatch { .. }
            | Item::StorePage { .. } => return None,
        })
    }

    /// Asks for `reqs` on behalf of `node` (or the top level): filled at once when the cache has
    /// them all, else when the last of them arrives. Returns the requests to send, those not on
    /// their way already.
    fn want(&mut self, reqs: Vec<SchemaRequest>, node: Option<u64>) -> Vec<SchemaRequest> {
        let mut send = Vec::new();
        for req in reqs {
            if let Lookup::Ready(_) = self.cache.lookup(&req) {
                continue;
            }
            if self.cache.mark_loading(&req) {
                send.push(req.clone());
            }
            self.waiting.push((req, node));
        }
        if !self.waiting.iter().any(|(_, n)| *n == node) {
            self.fill(node);
        }
        send
    }

    /// Requests for completion: marks what is missing as loading and returns what to send.
    pub fn want_for_completion(&mut self, missing: Vec<SchemaRequest>) -> Vec<SchemaRequest> {
        missing.into_iter().filter(|r| self.cache.mark_loading(r)).collect()
    }

    /// Asks again for the state of `database`'s Query Store, which changes on the server by itself:
    /// the request to send, unless one is on its way. What is known of it stays until the answer.
    pub fn ask_store_again(&mut self, database: &Option<String>) -> Option<SchemaRequest> {
        let req = SchemaRequest::QueryStore { database: database.clone() };
        self.cache.ask_again(&req).then_some(req)
    }

    /// The state of `database`'s Query Store came anew: the lines under its node, where they show,
    /// are made again, and the cursor stays on its line.
    fn store_changed(&mut self, database: &Option<String>) {
        let nodes: Vec<u64> = self.items.iter().filter(|(_, it)| matches!(it, Item::QueryStore { database: d } if d == database)).map(|(id, _)| *id).collect();
        let of_it = |it: &Item| match it {
            Item::StoreState { database: d, .. }
            | Item::StoreScript { database: d, .. }
            | Item::Preset { database: d, .. }
            | Item::StoreWatch { database: d }
            | Item::StorePage { database: d } => d == database,
            _ => false,
        };
        // Nothing to make again before the node was opened.
        if !self.items.values().any(of_it) {
            return;
        }
        let at = self.tree.selected().and_then(|id| self.items.get(&id)).filter(|it| of_it(it)).map(ItemKey::of);
        self.items.retain(|_, it| !of_it(it));
        let before = std::mem::replace(&mut self.reselect, at);
        for id in nodes {
            self.fill(Some(id));
        }
        self.reselect = before;
    }

    /// Starts loading the top level unless it is loaded or on its way.
    pub fn load_roots(&mut self) -> Option<SchemaRequest> {
        if matches!(self.tree.top(), Children::Loading | Children::Loaded(_)) {
            return None;
        }
        self.tree.set_top(Children::Loading);
        self.want(vec![self.root_request()], None).into_iter().next()
    }

    /// Node `id` was expanded and wants its children: the requests to send.
    pub fn expand(&mut self, id: u64) -> Vec<SchemaRequest> {
        match self.levels(Some(id)) {
            Some(levels) => self.want(levels.all(), Some(id)),
            None => Vec::new(),
        }
    }

    /// The keys of the expanded nodes under `nodes`.
    fn expanded_keys(&self, nodes: &[Node], out: &mut Vec<ItemKey>) {
        for n in nodes {
            if n.expanded
                && let Some(it) = self.items.get(&n.id)
            {
                out.push(ItemKey::of(it));
            }
            if let Children::Loaded(kids) = &n.children {
                self.expanded_keys(kids, out);
            }
        }
    }

    /// F5: everything is forgotten and the top level asked for again. What was expanded opens
    /// again where it is still there, and the cursor goes back to its node.
    pub fn refresh(&mut self) -> Option<SchemaRequest> {
        self.connected();
        self.failed.clear();
        let mut open = Vec::new();
        self.expanded_keys(self.tree.roots(), &mut open);
        self.reopen = open;
        let turned = self.tree.take_turned();
        self.returned = turned.into_iter().filter_map(|(id, open)| Some((ItemKey::of(self.items.get(&id)?), open))).collect();
        self.reselect = self.tree.selected().or(self.back_at.take()).and_then(|id| self.items.get(&id)).map(ItemKey::of);
        self.cache.clear();
        self.items.clear();
        self.waiting.clear();
        self.tree.set_top(Children::Unloaded);
        self.load_roots()
    }

    fn node(&mut self, item: Item) -> Node {
        let id = self.next_id;
        self.next_id += 1;
        let node = match &item {
            Item::Database(name) => Node::lazy(id, name, database_detail(self.current_database(), name)),
            // Azure Monitor Logs' table groups take the schema level (PLAN-APPINSIGHTS section 6).
            Item::Schema { name, .. } => Node::lazy(id, name, if self.cache.engine() == Engine::AzureLogs { "group" } else { "schema" }),
            Item::Kind { kind, .. } => Node::heading(id, kind.label(), kind.icon(), Vec::new()),
            Item::Table { info, .. } => Node::lazy(id, &info.name, &table_detail(info)).activating().with_icon(Kind::of(info).icon()).searched(Search::Whole),
            Item::Routine { info, .. } => Node::leaf(id, &info.name, "").activating().with_icon(Kind::of_routine(info).icon()),
            // A column's detail is its type; a primary key shows as the key icon.
            Item::Column { info, .. } => Node::leaf(id, &info.name, &info.type_name).with_icon_slot((info.key == KeyKind::Primary).then_some(Icon::Key)),
            Item::Index { info, .. } => Node::leaf(id, &info.name, &index_detail(info)).with_icon(Icon::Index),
            Item::Trigger { info, .. } => Node::leaf(id, &info.name, &info.fires).with_icon(Icon::Trigger),
            Item::Note { text, .. } => Node::leaf(id, text, "").searched(Search::Skip),
            Item::TemporaryHeading => Node::heading(id, "Temporary", Icon::Table, Vec::new()),
            Item::Temporary { table, .. } => Node::branch(id, table, Vec::new()).with_icon(Icon::Table).searched(Search::Whole),
            Item::QueryStore { .. } => Node::lazy(id, "Query Store", "").with_icon(Icon::Telemetry),
            Item::StoreState { line, warns: true, .. } => Node::leaf(id, line, "").warning().searched(Search::Skip),
            Item::StoreState { line, .. } => Node::leaf(id, line, "").searched(Search::Skip),
            Item::StoreScript { fix, .. } => Node::leaf(id, fix.label, ""),
            Item::StoreWatch { .. } => Node::leaf(id, "Watch who runs what…", ""),
            Item::StorePage { .. } => Node::leaf(id, "Open the page", "page"),
            Item::Preset { preset, .. } => Node::leaf(id, preset.title(), if preset.has_chart() { "chart" } else { "" }),
        };
        self.items.insert(id, item);
        node
    }

    /// The nodes under `node` (or at the top) from the levels the cache holds, `None` while the
    /// first of them is not here. A level that adds headings and failed adds none.
    fn children(&mut self, node: Option<u64>) -> Option<Vec<Node>> {
        let levels = self.levels(node)?;
        let items: Vec<Item> = match &levels.children {
            SchemaRequest::Databases => match self.cache.databases() {
                Lookup::Ready(v) => v.iter().map(|d| Item::Database(d.clone())).collect(),
                _ => return None,
            },
            SchemaRequest::Schemas { database } => match self.cache.schemas(database) {
                Lookup::Ready(v) => {
                    let schemas = v.iter().map(|s| Item::Schema { database: database.clone(), name: s.clone() });
                    schemas.chain(self.has_query_store(database).then(|| Item::QueryStore { database: database.clone() })).collect()
                }
                _ => return None,
            },
            // The state, the script that would help, and the ready queries this server can run
            // for this login: the key's list says of the others why not.
            SchemaRequest::QueryStore { database } => {
                let Lookup::Ready(status) = self.cache.query_store(database) else { return None };
                let line = status.line();
                let more = status.more();
                let again = status.may_change().then_some("F5 asks the server again.");
                let tip = std::iter::once(line.as_str()).chain(more.iter().flat_map(|m| m.lines())).chain(again).flat_map(|l| fold(l, TIP_WIDTH));
                let tip = tip.collect::<Vec<_>>().join("\n");
                let fix = status.fix().map(|fix| Item::StoreScript { database: database.clone(), fix });
                let presets = Preset::ALL.into_iter().filter(|p| status.refuses(*p).is_none());
                let presets: Vec<Item> = presets.map(|preset| Item::Preset { database: database.clone(), preset }).collect();
                let watch = status.refuses_watch(false).is_none().then(|| Item::StoreWatch { database: database.clone() });
                // The page, under the state, where the presets run.
                let page = status.refuses(Preset::Slowest).is_none().then(|| Item::StorePage { database: database.clone() });
                std::iter::once(Item::StoreState { database: database.clone(), line, warns: status.warns(), tip })
                    .chain(page)
                    .chain(fix)
                    .chain(presets)
                    .chain(watch)
                    .collect()
            }
            // A schema's objects come under a heading per kind, each heading holding its own.
            SchemaRequest::Tables { path } => {
                let path = path.clone();
                let Lookup::Ready(tables) = self.cache.tables(&path) else { return None };
                let tables = tables.clone();
                let routines = match self.cache.routines(&path) {
                    Lookup::Ready(r) => r.clone(),
                    _ => Vec::new(),
                };
                return Some(self.schema_headings(&path, &tables, &routines));
            }
            // A table's columns, then its indexes and triggers under headings.
            SchemaRequest::Columns { path, table } => {
                let (path, table) = (path.clone(), table.clone());
                let Lookup::Ready(columns) = self.cache.columns(&path, &table) else { return None };
                let columns = columns.clone();
                let objects = match self.cache.table_objects(&path, &table) {
                    Lookup::Ready(o) => o.clone(),
                    _ => Default::default(),
                };
                let mut out: Vec<Node> =
                    columns.into_iter().map(|c| self.node(Item::Column { path: Some(path.clone()), table: table.clone(), info: c })).collect();
                let indexes = objects.indexes.into_iter().map(|i| Item::Index { path: path.clone(), table: table.clone(), info: i }).collect();
                out.extend(heading(self, &path, Some(&table), Kind::Indexes, indexes));
                let triggers = objects.triggers.into_iter().map(|t| Item::Trigger { path: path.clone(), table: table.clone(), info: t }).collect();
                out.extend(heading(self, &path, Some(&table), Kind::Triggers, triggers));
                return Some(out);
            }
            _ => return None,
        };
        Some(items.into_iter().map(|it| self.node(it)).collect())
    }

    /// A schema's headings: its tables and views, its routines, each kind in its own.
    fn schema_headings(&mut self, path: &SchemaPath, tables: &[TableInfo], routines: &[RoutineInfo]) -> Vec<Node> {
        if self.cache.engine() == Engine::AzureLogs {
            return self.group_headings(path, tables);
        }
        let mut out = Vec::new();
        for kind in Kind::SCHEMA {
            let mut items: Vec<(String, Item)> =
                tables.iter().filter(|t| Kind::of(t) == kind).map(|t| (t.name.to_lowercase(), Item::Table { path: path.clone(), info: t.clone() })).collect();
            let from_tables = items.len();
            items.extend(
                routines.iter().filter(|r| Kind::of_routine(r) == kind).map(|r| (r.name.to_lowercase(), Item::Routine { path: path.clone(), info: r.clone() })),
            );
            // SQL Server's functions come from both levels: one list by name. A list from one
            // level keeps the server's order.
            if from_tables > 0 && items.len() > from_tables {
                items.sort_by(|a, b| a.0.cmp(&b.0));
            }
            let Some(mut h) = heading(self, path, None, kind, items.into_iter().map(|(_, it)| it).collect()) else { continue };
            // An overloaded routine (PostgreSQL) shows its arguments, so the rows differ.
            if let Children::Loaded(kids) = &mut h.children {
                for k in kids {
                    let Some(Item::Routine { info, .. }) = self.items.get(&k.id) else { continue };
                    let overloaded = routines.iter().filter(|r| r.name == info.name).count() > 1;
                    if overloaded {
                        k.detail = info.arguments.clone().unwrap_or_default();
                    }
                }
            }
            out.push(h);
        }
        out
    }

    /// An Azure Monitor Logs group's headings (PLAN-APPINSIGHTS section 6, "Tables with data").
    /// On a workspace whose `Usage` answered: the tables that received data in the last 30
    /// days first, the most first, each with its volume, then every table under a heading that
    /// stays folded while the first one lists any. Where `Usage` failed: the tables as on the
    /// other engines, after a note that says so. An App Insights resource, which has no
    /// `Usage`, lists its tables as the other engines do. Saved functions under their own
    /// heading.
    fn group_headings(&mut self, path: &SchemaPath, tables: &[TableInfo]) -> Vec<Node> {
        let item = |t: &TableInfo| Item::Table { path: path.clone(), info: t.clone() };
        let of = |kind: Kind| tables.iter().filter(move |t| Kind::of(t) == kind);
        let answered = of(Kind::Tables).any(|t| matches!(t.recent, Recent::Bytes(_) | Recent::Nothing));
        let unread = of(Kind::Tables).any(|t| t.recent == Recent::Unread);
        let mut out = Vec::new();
        if answered {
            let mut with: Vec<&TableInfo> = of(Kind::Tables).filter(|t| matches!(t.recent, Recent::Bytes(_))).collect();
            with.sort_by_key(|t| std::cmp::Reverse(if let Recent::Bytes(b) = t.recent { b } else { 0 }));
            let some = !with.is_empty();
            if !some {
                let note = Item::Note { path: path.clone(), text: NO_DATA };
                out.push(self.node(note));
            }
            out.extend(heading(self, path, None, Kind::WithData, with.into_iter().map(item).collect()));
            if let Some(mut all) = heading(self, path, None, Kind::AllTables, of(Kind::Tables).map(item).collect()) {
                all.expanded = !some;
                out.push(all);
            }
        } else {
            if unread {
                let note = Item::Note { path: path.clone(), text: USAGE_UNREAD };
                out.push(self.node(note));
            }
            out.extend(heading(self, path, None, Kind::Tables, of(Kind::Tables).map(item).collect()));
        }
        for kind in [Kind::Views, Kind::Functions, Kind::Other] {
            out.extend(heading(self, path, None, kind, of(kind).map(item).collect()));
        }
        out
    }

    /// Puts what the cache holds under `node` (or at the top). Nodes that were expanded before
    /// F5 open again, which may ask for their levels, and so do a filter and a table wanted.
    fn fill(&mut self, node: Option<u64>) {
        let Some(kids) = self.children(node) else { return };
        // The nodes made, the headings' children among them, for reopening after F5.
        let ids: Vec<u64> = kids
            .iter()
            .flat_map(|n| {
                std::iter::once(n.id).chain(match &n.children {
                    Children::Loaded(k) if n.heading => k.iter().map(|c| c.id).collect::<Vec<_>>(),
                    _ => Vec::new(),
                })
            })
            .collect();
        match node {
            Some(id) => self.tree.set_children(id, kids),
            None => {
                let mut kids = kids;
                kids.splice(0..0, self.temporary_heading());
                self.tree.set_roots(kids);
            }
        }
        self.open_again(ids);
        self.load_for_filter();
        if let Some(id) = self.back_at {
            self.tree.select(id, Instant::now());
            if self.tree.selected() == Some(id) || self.waiting.is_empty() {
                self.back_at = None;
            }
        }
        self.show_wanted();
    }

    /// Of the nodes `ids`, just made, those that were expanded before F5 open again, and the
    /// cursor goes back to the one it was on.
    fn open_again(&mut self, ids: Vec<u64>) {
        if self.reopen.is_empty() && self.reselect.is_none() && self.returned.is_empty() {
            return;
        }
        for id in ids {
            let Some(key) = self.items.get(&id).map(ItemKey::of) else { continue };
            let mut load = None;
            if let Some(i) = self.reopen.iter().position(|k| *k == key) {
                self.reopen.remove(i);
                load = self.tree.unfold(id);
            }
            if let Some(i) = self.returned.iter().position(|(k, _)| *k == key) {
                if self.returned.remove(i).1 {
                    load = load.or(self.tree.expand(id));
                } else {
                    self.tree.collapse(id);
                }
            }
            if load.is_some() {
                let more = self.expand(id);
                self.outbox.extend(more);
            }
            if self.reselect.as_ref() == Some(&key) {
                self.reselect = None;
                self.back_at = Some(id);
            }
        }
    }

    /// Whether `req` is the level `node`'s children come from (rather than one that adds
    /// headings beside them).
    fn is_first_for(&self, req: &SchemaRequest, node: Option<u64>) -> bool {
        self.levels(node).is_some_and(|l| l.children == *req)
    }

    /// A level arrived (or failed): into the cache, and into the tree where it waits; a node
    /// that waits for two levels fills when the second is here. The top level fills the tree
    /// too when completion loaded it before the tree was used. An answer to a request sent
    /// before F5 or a change of the profile's target is from before, and changes nothing.
    /// Returns whether it was taken (not from before).
    pub fn apply(&mut self, req: &SchemaRequest, result: &Result<SchemaPart, DbError>) -> bool {
        let known = match req {
            SchemaRequest::QueryStore { database } => match self.cache.query_store(database) {
                Lookup::Ready(s) => Some((database, s.clone())),
                _ => None,
            },
            _ => None,
        };
        let arrival = match result {
            Ok(part) => self.cache.apply(req, part.clone()),
            Err(_) => self.cache.failed(req),
        };
        if arrival == Arrival::Stale {
            return false;
        }
        if result.is_ok() {
            self.failed.remove(req);
        }
        let waiting: Vec<Option<u64>> = {
            let mut w = Vec::new();
            self.waiting.retain(|(r, n)| {
                let hit = r == req;
                if hit {
                    w.push(*n);
                }
                !hit
            });
            w
        };
        for n in waiting {
            match result {
                // The level the children come from failed: the node shows why, and what it
                // still waited for only goes into the cache.
                Err(e) if self.is_first_for(req, n) => {
                    self.waiting.retain(|(_, m)| *m != n);
                    // A table wanted is not looked for later on, when the user is elsewhere.
                    self.wanted = None;
                    match n {
                        Some(id) => self.tree.set_failed(id, &e.message),
                        None => self.tree.set_top(Children::Failed(e.message.clone())),
                    }
                }
                _ => {
                    if !self.waiting.iter().any(|(_, m)| *m == n) {
                        self.fill(n);
                        if let Some(id) = self.opening.take_if(|o| n == Some(*o)) {
                            self.tree.show_under(id);
                        }
                    }
                }
            }
        }
        if result.is_ok() && *req == self.root_request() && self.untouched() {
            self.fill(None);
        }
        // A store's state that was asked for again.
        if let Some((database, before)) = known
            && self.cache.query_store(database) != Lookup::Ready(&before)
        {
            self.store_changed(database);
        }
        true
    }

    /// A table's (or routine's) name as SQL refers to it from a session of the connection that
    /// works at `session` ([`kvero_core::schema::sql_name`]), with `None` in a path the
    /// profile's database. It does not go by what completion last followed, which may be
    /// another tab's.
    fn sql_name(&self, path: &SchemaPath, name: &str, session: &SchemaPath) -> String {
        kvero_core::schema::sql_name(self.cache.engine(), self.database.as_deref(), path, name, session)
    }

    /// What Enter on a node inserts into an editor whose session works at `session` (see
    /// [`ConnSchema::sql_name`]): a table's (qualified) name or a column's name, quoted when
    /// the dialect needs it.
    pub fn insert_text(&self, id: u64, session: &SchemaPath) -> Option<String> {
        let quoted = |name: &str| Some(self.cache.engine().quote_ident(name).into_owned());
        match self.items.get(&id)? {
            Item::Table { path, info } => Some(self.sql_name(path, &info.name, session)),
            // A routine is qualified as a table is: the same rules name it from the session.
            Item::Routine { path, info } => Some(self.sql_name(path, &info.name, session)),
            Item::Column { info, .. } => quoted(&info.name),
            Item::Index { info, .. } => quoted(&info.name),
            Item::Trigger { info, .. } => quoted(&info.name),
            Item::Database(name) | Item::Schema { name, .. } => quoted(name),
            // As statements write it: SQL Server's `#fixes` takes no brackets.
            Item::Temporary { table, .. } => Some(table.clone()),
            Item::Kind { .. }
            | Item::Note { .. }
            | Item::TemporaryHeading
            | Item::QueryStore { .. }
            | Item::StoreState { .. }
            | Item::StoreScript { .. }
            | Item::Preset { .. }
            | Item::StoreWatch { .. }
            | Item::StorePage { .. } => None,
        }
    }

    /// The first entry of a table's menu: what it is called and the query it runs in a new
    /// tab, whose session starts in the profile's database and the engine's default schema. A
    /// SQL dialect's "SELECT first 100 rows" in its own syntax
    /// ([`kvero_core::schema::select_first_rows`]); in KQL the latest 100 rows by the table's
    /// time column ([`kvero_core::schema::latest_rows`]), as `take` would give any 100 of a log,
    /// or the first 100 of a table without one. `None` for what takes arguments.
    pub fn first_rows(&self, id: u64) -> Option<(&'static str, String)> {
        let Item::Table { path, info } = self.items.get(&id)? else { return None };
        // A table-valued function takes arguments the tree does not know.
        if info.kind == TableKind::Function {
            return None;
        }
        let name = self.sql_name(path, &info.name, &SchemaPath::default());
        let engine = self.cache.engine();
        Some(match (engine.language(), &info.time_column) {
            (Language::Kql, Some(time)) => ("Latest 100 rows", kvero_core::schema::latest_rows(&name, time, FIRST_ROWS)),
            (Language::Kql, None) => ("First 100 rows", kvero_core::schema::select_first_rows(engine, &name, FIRST_ROWS)),
            _ => ("SELECT first 100 rows", kvero_core::schema::select_first_rows(engine, &name, FIRST_ROWS)),
        })
    }

    /// What the tree says on hover over node `id`: a table's or column's description, where the
    /// server gives one (Azure Monitor Logs' metadata), under its name, the lines folded to
    /// [`TIP_WIDTH`] characters; a Query Store's state whole, and what a ready query answers.
    pub fn tip(&self, id: u64) -> Option<String> {
        let (head, about) = match self.items.get(&id)? {
            Item::Table { info, .. } => (info.name.clone(), info.description.as_deref()?),
            Item::Column { info, .. } => (format!("{} · {}", info.name, info.type_name), info.description.as_deref()?),
            Item::StoreState { tip, .. } => return Some(tip.clone()),
            Item::Preset { preset, .. } => (preset.title().to_string(), preset.answers()),
            Item::StoreWatch { .. } => ("Watch who runs what".to_string(), "Looks once a second who runs which query, and keeps it in Local until you stop it"),
            _ => return None,
        };
        Some(std::iter::once(head).chain(fold(about, TIP_WIDTH)).collect::<Vec<_>>().join("\n"))
    }
}

/// How many rows the first entry of a table's menu shows.
const FIRST_ROWS: usize = 100;

/// The characters a line of a description's tooltip holds at most.
const TIP_WIDTH: usize = 64;

/// `text` in lines of at most `width` characters, broken between words; a word longer than a
/// line stands on one of its own.
fn fold(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.extend((!line.is_empty()).then_some(line));
    lines
}

#[cfg(test)]
mod tests;

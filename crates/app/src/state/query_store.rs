//! SQL Server's Query Store in the window (PLAN-QUERY-STORE.md section 3): its ready queries
//! opened in a tab beside the one that shows and run, from the schema tree or from the list of
//! Ctrl+Shift+Q; what is asked about the one query of a result's row, from the grid's menu; the
//! scripts that change something, written into a tab for the user to run; the time range that
//! stands in a statement's text, picked anew; and what a right the login lacks means, in the
//! messages. The texts, and what a server says of its store, are core's
//! (`kvero_core::query_store`).

use std::time::Instant;

use kvero_core::config::Connection;
use kvero_core::driver::{DbError, Engine, ErrorCode, MessageLevel, TimeRange};
use kvero_core::kql;
use kvero_core::query_store::{self, InText, Named, OFFERED, OneQuery, Preset, QueryHash, Script, Server, Span, Status};
use kvero_core::schema::{Lookup, SchemaRequest};
use kvero_core::value::write_plain;
use kvero_engine::{Command, LOCAL_CONNECTION_ID, TabId};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::grid::Cell as GridCell;
use kvero_ui::widgets::menu::{Entry, MenuItem};
use kvero_ui::widgets::palette::{Palette, PaletteItem};

use crate::schema::Item;
use crate::tab::{QueryTab, TabKind};

use super::menu::{MenuCmd, item};
use super::results::replace_statement;
use super::schema::used_database;
use super::tabs::Place;
use super::{AppState, Modal};

/// What the window keeps of Query Store between two events.
#[derive(Default)]
pub(super) struct StoreState {
    /// What was asked before its store's state was known: it opens once the state came.
    wanted: Option<(StoreOf, Ask)>,
    /// The query whose hash the engine was asked for, by the job's number: the script of its
    /// event session is written once it came.
    hashing: Option<(u64, StoreOf, i64)>,
}

/// What is asked of a store, which opens a tab: its text depends on the server's version.
#[derive(Clone, Copy, Debug)]
pub(super) enum Ask {
    /// One of the ready queries, run.
    Preset(Preset),
    /// A question about query `.1`, run.
    One(OneQuery, i64),
    /// A script for the user to run.
    Write(Script),
    /// The script that catches every run of a query, which names the query by its hash.
    Catch(i64),
    /// A watch of a query, or of all that runs in the database.
    Watch(Option<i64>),
    /// What the watch that runs saw so far, and its end.
    WhoRan,
    StopWatch,
    /// The store's page (PLAN-QUERY-STORE.md section 15).
    Page,
}

/// What its lines and items are called.
const WATCH_ALL: &str = "Watch who runs what…";
const WATCH_ONE: &str = "Watch who runs it…";
pub(super) const CATCH: &str = "Catch every run…";
const FIND_IN_LOGS: &str = "Find it in App Insights…";
const SHOW_PLAN: &str = "Show this plan";
/// The line of the tree and of the key's list that opens the store's page.
pub(super) const OPEN_PAGE: &str = "Open the page";
/// The column of "Its plans" with the plan's XML.
const PLAN_COLUMN: &str = "query_plan";

impl Ask {
    /// The name of its tab.
    fn name(self) -> String {
        match self {
            Ask::Preset(p) => p.title().to_string(),
            Ask::One(which, query) => which.tab_name(query),
            Ask::Write(script) => script.tab_name(),
            Ask::Catch(query) => format!("Query {query}: catch every run"),
            Ask::Watch(Some(query)) => format!("Watch query {query}"),
            Ask::Watch(None) => "Watch who runs what".to_string(),
            Ask::WhoRan => "Who ran it".to_string(),
            Ask::StopWatch => "Stop the watch".to_string(),
            Ask::Page => OPEN_PAGE.to_string(),
        }
    }

    /// Its text, for what opens a tab as it stands.
    fn text(self, database: &str, server: Server) -> Option<String> {
        match self {
            Ask::Preset(p) => Some(p.text(database, server)),
            Ask::One(which, query) => Some(which.text(database, query, server)),
            Ask::Write(script) => Some(script.text(database, server)),
            Ask::Catch(_) | Ask::Watch(_) | Ask::WhoRan | Ask::StopWatch | Ask::Page => None,
        }
    }

    /// Why the store whose state is `status` cannot answer it.
    fn refused(self, status: &Status) -> Option<String> {
        match self {
            Ask::Preset(p) => status.refuses(p),
            Ask::One(which, _) => status.refuses_one(which),
            Ask::Catch(_) => status.refuses_one(OneQuery::Caught),
            Ask::Watch(query) => status.refuses_watch(query.is_some()),
            // The page runs where the presets run (section 7).
            Ask::Page => status.refuses(Preset::Slowest),
            Ask::Write(_) | Ask::WhoRan | Ask::StopWatch => None,
        }
    }
}

/// The store of one database of a connection.
#[derive(Clone, Debug)]
pub(super) struct StoreOf {
    pub(super) connection: String,
    /// The database as the request for its level names it: `None` is the profile's.
    pub(super) database: Option<String>,
    /// Its name, where a tab, the tree or the profile says it.
    pub(super) name: Option<String>,
}

/// A query of a result's row, and what its row says of it.
struct StoreRow {
    of: StoreOf,
    query: i64,
    /// The row's plan, and whether it is forced.
    plan: Option<(i64, bool)>,
    /// The replica group of the row's numbers, where the result tells replicas apart: the
    /// one a plan is forced for.
    replica: Option<i64>,
    /// Whether the row has the plan's XML ("Its plans" has), which the cell viewer shows.
    has_plan_xml: bool,
    text: Option<String>,
    /// The range of the result's statement, as KQL writes it; a day where it has none.
    ago: String,
}

impl StoreOf {
    /// The store of database `name`, whose level in the tree is `database`.
    pub(super) fn new(connection: String, database: Option<String>, name: String) -> StoreOf {
        StoreOf { connection, database, name: Some(name) }
    }

    fn request(&self) -> SchemaRequest {
        SchemaRequest::QueryStore { database: self.database.clone() }
    }

    /// Whether `request` on `connection` asks for this store's state.
    fn is(&self, connection: &str, request: &SchemaRequest) -> bool {
        self.connection == connection && *request == self.request()
    }
}

/// The list of the ready queries over one database's store (Ctrl+Shift+Q), over the window.
pub struct StoreList {
    pub palette: Box<Palette>,
    of: StoreOf,
    lines: Vec<Ask>,
    /// What the watch that runs looks at, for the lines about it.
    watching: Option<String>,
}

impl StoreList {
    /// The list over `of`, whose state is `status` if it is known, while a watch of `watching`
    /// runs.
    fn new(of: StoreOf, status: Option<&Status>, watching: Option<String>) -> StoreList {
        let mut palette = Palette::new(Vec::new(), "");
        palette.set_footer(&[("Enter", "open and run"), ("Esc", "close")]);
        let mut list = StoreList { palette: Box::new(palette), of, lines: Vec::new(), watching };
        list.show(status);
        list
    }

    /// Shows what `status` says: a query the server cannot run is greyed and says why, and the
    /// script that would help comes first. While it is not known every query can be chosen. The
    /// watch, which runs whatever tab shows, has its lines at the end beside the question who
    /// runs what.
    fn show(&mut self, status: Option<&Status>) {
        let (mut items, mut lines) = (Vec::new(), Vec::new());
        // The page first, where the presets run.
        let refused = status.and_then(|s| Ask::Page.refused(s));
        let dim = refused.is_some();
        items.push(PaletteItem {
            extra: "page load list slowest history plans waits who".to_string(),
            dim,
            ..PaletteItem::new(OPEN_PAGE, &refused.unwrap_or_else(|| "page".to_string()))
        });
        lines.push(Ask::Page);
        if let Some(fix) = status.and_then(Status::fix) {
            items.push(PaletteItem::new(fix.label, "into a tab"));
            lines.push(Ask::Write(fix.script));
        }
        for p in Preset::ALL.into_iter().filter(|p| p.listed(status)) {
            let refused = status.and_then(|s| s.refuses(p));
            let dim = refused.is_some();
            let detail = refused.unwrap_or_else(|| if p.has_chart() { "chart".to_string() } else { String::new() });
            // Found by what it answers too.
            items.push(PaletteItem { extra: p.answers().to_string(), dim, ..PaletteItem::new(p.title(), &detail) });
            lines.push(Ask::Preset(p));
        }
        let refused = status.and_then(|s| Ask::Watch(None).refused(s));
        let dim = refused.is_some();
        items.push(PaletteItem {
            extra: "who ran runs it user login slow record over time".to_string(),
            dim,
            ..PaletteItem::new(WATCH_ALL, &refused.unwrap_or_else(|| "once a second".to_string()))
        });
        lines.push(Ask::Watch(None));
        if let Some(watching) = &self.watching {
            let seen = PaletteItem::new("Who ran it", &format!("the watch of {watching} so far"));
            items.push(PaletteItem { extra: "watch user login seen".to_string(), ..seen });
            lines.push(Ask::WhoRan);
            items.push(PaletteItem::new("Stop the watch", watching));
            lines.push(Ask::StopWatch);
        }
        let name = status.map(|s| s.database.as_str()).or(self.of.name.as_deref());
        let of = name.map(|n| format!(" of {n}")).unwrap_or_default();
        let state = status.map(|s| format!(" · {}", s.line())).unwrap_or_default();
        self.palette.set_placeholder(&format!("Query Store{of}{state}"));
        self.palette.set_items(items);
        self.lines = lines;
    }
}

/// The connections to Azure Monitor Logs, to look for the calls of a query on one of them.
pub struct LogsList {
    pub palette: Box<Palette>,
    ids: Vec<String>,
    query: i64,
    piece: String,
    ago: String,
}

impl AppState {
    /// The store of the database the active tab works in, or why it has none.
    fn store_here(&mut self) -> Result<StoreOf, String> {
        if let Some(of) = self.page_store() {
            return Ok(of);
        }
        let t = self.tabs.active();
        let c = t.connection();
        if t.is_mcp() {
            return Err("Query Store opens from a tab of yours, not from an MCP tab".to_string());
        }
        if c.id == LOCAL_CONNECTION_ID || c.engine != Engine::Mssql {
            let what = if c.id == LOCAL_CONNECTION_ID { "Local has none".to_string() } else { format!("{} is {}", c.name, c.engine.label()) };
            return Err(format!("Query Store is the record SQL Server keeps of its queries: {what}"));
        }
        let name = t.info().and_then(|i| i.database.clone()).or_else(|| c.database.clone());
        if let Some(n) = name.as_deref().filter(|n| query_store::keeps_none(n)) {
            return Err(format!("The server keeps no Query Store for {n}: choose another database first"));
        }
        let (connection, used) = (c.id.clone(), used_database(t));
        let database = self.schemas.of(c).database_key(used.as_deref());
        Ok(StoreOf { connection, database, name })
    }

    /// What is known of the store `of`.
    pub(super) fn store_status(&self, of: &StoreOf) -> Option<&Status> {
        match self.schemas.get(&of.connection)?.cache.query_store(&of.database) {
            Lookup::Ready(s) => Some(s),
            _ => None,
        }
    }

    /// The connection `id` as a tab on it has it, else as the profiles do.
    pub(super) fn store_connection(&self, id: &str) -> Option<Connection> {
        let active = self.tabs.active().connection();
        if active.id == id { Some(active.clone()) } else { self.conns.standing_for(id) }
    }

    /// Asks for the state of the store `of`, unless it is on its way, or is here and keeps nothing
    /// from the user that could be otherwise by now ([`Status::may_change`]): a store that was
    /// switched on has recorded something since, an administrator has given the right. The user
    /// asked for it, so a schema session that could not connect a moment ago tries again.
    pub(super) fn ask_store(&mut self, of: &StoreOf) {
        let Some(c) = self.store_connection(&of.connection) else { return };
        let again = self.store_status(of).is_some_and(Status::may_change);
        let cs = self.schemas.of(&c);
        cs.connected();
        let send = if again { cs.ask_store_again(&of.database).into_iter().collect() } else { cs.want_for_completion(vec![of.request()]) };
        self.send_schema(&of.connection, send);
    }

    /// Ctrl+Shift+Q: the ready queries over the store of the database the tab works in. The list
    /// opens at once with what is known, and says what the server cannot run as soon as its state
    /// has come.
    pub(super) fn open_store_list(&mut self, host: &mut dyn Host, now: Instant) {
        let of = match self.store_here() {
            Ok(of) => of,
            Err(why) => return self.note(why, false, now),
        };
        self.ask_store(&of);
        let list = StoreList::new(of.clone(), self.store_status(&of), self.watch.running_name());
        self.push_modal(host, Modal::StoreList(Box::new(list)));
    }

    /// Line `index` of the list was chosen: the list closes and the query opens, or the script
    /// is written. A greyed query keeps the list open, and the status bar says why.
    pub(super) fn store_line_chosen(&mut self, host: &mut dyn Host, index: usize, now: Instant) {
        let Some(Modal::StoreList(list)) = self.modals.last_mut() else { return };
        let Some(ask) = list.lines.get(index).copied() else { return };
        let of = list.of.clone();
        if let Some(why) = self.store_status(&of).and_then(|s| ask.refused(s)) {
            return self.note(format!("{}: {why}", ask.name()), false, now);
        }
        self.pop_modal(host);
        self.ask_of_store(host, of, ask, now);
    }

    /// Enter, a double click or "Open" on a line of a store in the tree of the active tab's
    /// connection: whether node `id` was one.
    pub(super) fn store_node_chosen(&mut self, host: &mut dyn Host, id: u64, now: Instant) -> bool {
        let c = self.tabs.active().connection();
        let connection = c.id.clone();
        let of = |database: &Option<String>| StoreOf { connection, database: database.clone(), name: database.clone().or_else(|| c.database.clone()) };
        let (of, ask) = match self.schemas.get(&c.id).and_then(|cs| cs.item(id)) {
            Some(Item::Preset { database, preset }) => (of(database), Ask::Preset(*preset)),
            Some(Item::StoreScript { database, fix }) => (of(database), Ask::Write(fix.script)),
            Some(Item::StoreWatch { database }) => (of(database), Ask::Watch(None)),
            Some(Item::StorePage { database }) => (of(database), Ask::Page),
            Some(Item::StoreState { .. }) => return true,
            _ => return false,
        };
        self.ask_of_store(host, of, ask, now);
        true
    }

    /// Opens `ask` over the store `of` in a new tab: a query runs, as it only reads; a script
    /// does not; a watch is asked about first. The text depends on the server's version, so
    /// before the state is known it waits for it ([`AppState::store_answered`]); and so does what
    /// the state known refuses, where the server may say otherwise by now.
    pub(super) fn ask_of_store(&mut self, host: &mut dyn Host, of: StoreOf, ask: Ask, now: Instant) {
        match ask {
            Ask::WhoRan => {
                // The watch can end while the list is open.
                return match (self.watch.table(), self.watch.running_name()) {
                    (Some(table), _) => self.open_who_ran(host, &table, now),
                    (None, Some(_)) => self.note("The watch still connects: it saw nothing yet", false, now),
                    (None, None) => self.note("The watch is over: what it saw is in Local, in the sidebar", false, now),
                };
            }
            Ask::StopWatch => return self.stop_watch(),
            Ask::Page if self.tabs.active().is_mcp() => return self.note("The page opens from a tab of yours, not from an MCP tab", false, now),
            _ => {}
        }
        if self.store_status(&of).is_none_or(|s| s.may_change() && ask.refused(s).is_some()) {
            self.ask_store(&of);
            let name = ask.name();
            self.store.wanted = Some((of, ask));
            return self.note(format!("{name}: asking the server about its Query Store…"), false, now);
        }
        self.ask_by_state(host, of, ask, now);
    }

    /// [`AppState::ask_of_store`], once the state of the store is here: it opens, or the status
    /// bar says why not.
    fn ask_by_state(&mut self, host: &mut dyn Host, of: StoreOf, ask: Ask, now: Instant) {
        let Some(status) = self.store_status(&of) else { return };
        if let Some(why) = ask.refused(status) {
            return self.note(format!("{}: {why}", ask.name()), false, now);
        }
        let (database, server) = (status.database.clone(), status.server);
        match ask {
            Ask::Page => self.open_store_page(host, of, now),
            Ask::Watch(query) => self.ask_to_watch(host, &of, &database, server, query),
            Ask::Catch(query) => {
                let job = self.new_id();
                self.send(Command::HashQuery { job, connection: of.connection.clone(), database, query, server });
                self.store.hashing = Some((job, of, query));
                self.note(format!("Query {query}: asking the server for its hash, which the script names it by…"), false, now);
            }
            _ => {
                let text = ask.text(&database, server).unwrap_or_default();
                self.open_ask(host, &of.connection, ask, &text, now);
            }
        }
    }

    /// The hash of the query whose event session's script was asked for came: the script is
    /// written. A query with variants has none that works: the events of its variants come
    /// without a hash, so the session would catch nothing.
    pub(super) fn query_hashed(&mut self, host: &mut dyn Host, job: u64, result: &Result<Option<QueryHash>, DbError>, now: Instant) -> bool {
        let Some((_, of, query)) = self.store.hashing.take_if(|(j, ..)| *j == job) else { return false };
        match result {
            Ok(Some(QueryHash { variants: 1.., .. })) => self.note(
                format!("Query {query} has variants for its parameters, or is one: their runs raise events without its hash. \"{WATCH_ONE}\" sees them"),
                false,
                now,
            ),
            Ok(Some(QueryHash { hash, .. })) => self.ask_of_store(host, of, Ask::Write(Script::Catch { query, hash: *hash }), now),
            Ok(None) => self.note(format!("The Query Store has no query {query} any more"), false, now),
            Err(e) => self.note(format!("Query {query}: {}", e.describe(Engine::Mssql)), true, now),
        }
        true
    }

    /// `ask` as `text` in its tab.
    fn open_ask(&mut self, host: &mut dyn Host, connection: &str, ask: Ask, text: &str, now: Instant) {
        let script = matches!(ask, Ask::Write(_));
        self.open_store_text(host, connection, &ask.name(), text, !script, now);
        if script {
            self.note("Nothing ran yet: Ctrl+Shift+Enter runs the script", false, now);
        }
    }

    /// `text` in a new tab of the user's, called `name`, right after the one that shows, on the
    /// same connection; run at once if `run`. The caret stays at its start, where one reads.
    pub(super) fn open_store_text(&mut self, host: &mut dyn Host, connection: &str, name: &str, text: &str, run: bool, now: Instant) {
        match self.store_connection(connection) {
            Some(conn) => {
                self.open_text_beside(host, conn, name, text, run, now);
            }
            None => self.note("That connection is gone: nothing was opened", false, now),
        }
    }

    /// [`AppState::open_store_text`] on the connection `conn`.
    pub(super) fn open_text_beside(&mut self, host: &mut dyn Host, conn: Connection, name: &str, text: &str, run: bool, now: Instant) -> TabId {
        let t = self.open_tab(TabKind::User { proposed: false }, conn, Place::Beside);
        t.set_name(Some(name));
        t.editor.set_text(text);
        let tab = t.id();
        self.show_editor(host, tab);
        if run {
            self.run(host, true, now);
        }
        tab
    }

    /// A level of `connection`'s schema came, or failed with `error`: if it was a store's state,
    /// the list that shows says what it says, and a ready query that waited for it opens. Where
    /// the state cannot be read, the query runs as SQL Server 2016 takes it, and says itself
    /// what is wrong; not where the server cannot be reached.
    pub(super) fn store_answered(&mut self, host: &mut dyn Host, connection: &str, request: &SchemaRequest, error: Option<&DbError>, now: Instant) {
        if !matches!(request, SchemaRequest::QueryStore { .. }) {
            return;
        }
        // The list can lie under another panel: a question of the server's login.
        let list = self.modals.iter().find_map(|m| match m {
            Modal::StoreList(l) if l.of.is(connection, request) => Some(l.of.clone()),
            _ => None,
        });
        if let Some(status) = list.and_then(|of| self.store_status(&of).cloned()) {
            for m in &mut self.modals {
                if let Modal::StoreList(l) = m {
                    l.show(Some(&status));
                }
            }
        }
        self.pages_store_answered(connection, request, error.is_some());
        let Some((of, ask)) = self.store.wanted.take_if(|(of, _)| of.is(connection, request)) else { return };
        match error {
            None if self.store_status(&of).is_some() => self.ask_by_state(host, of, ask, now),
            // The profile changed, or the schema was refreshed, while the server answered.
            None => self.note(format!("{}: the schema loads again, choose it once more", ask.name()), false, now),
            Some(e) => match &of.name {
                Some(name)
                    if !e.stage.is_connect()
                        && let Some(text) = ask.text(name, self.store_status(&of).map_or(Server::unknown(), |s| s.server)) =>
                {
                    self.open_ask(host, &of.connection, ask, &text, now);
                }
                _ => self.note(format!("{}: {}", ask.name(), e.describe(Engine::Mssql)), true, now),
            },
        }
    }

    /// The query of row `row` (of the result set) of result `r` of the active tab (the one it
    /// shows, or on a page its list), if the result is one over a Query Store: its statement names one of the store's views and it has
    /// a `query_id`, as a table of the user's may have one too. `None` where "Show this
    /// operation" is missing as well: on an MCP tab, on a stale result, and on one from where
    /// the profile connected before it changed; and where a statement reads several stores, as
    /// nobody knows whose query a number is.
    fn store_row_of(&self, r: &crate::results::ResultView, row: u64) -> Option<StoreRow> {
        let t = self.tabs.active();
        if t.is_mcp() || t.engine() != Engine::Mssql {
            return None;
        }
        let r = Some(r).filter(|r| !r.profile.changed())?;
        let name = match query_store::reads(&r.sql)? {
            Named::Database(name) => Some(name),
            Named::Session => r.database.clone().or_else(|| t.connection().database.clone()),
            Named::Several => return None,
        };
        let cell = |name: &str| {
            let col = r.set.columns().iter().position(|c| c.name.eq_ignore_ascii_case(name))?;
            let cell = r.set.cell(row, col).filter(|c| !c.is_null())?;
            let mut text = String::new();
            write_plain(cell, &mut text);
            Some(text)
        };
        let query = cell("query_id")?.parse().ok()?;
        let connection = t.connection().id.clone();
        let database = self.schemas.get(&connection)?.database_key(name.as_deref());
        let forced = cell("forced").is_some_and(|f| f == "true");
        let has_plan_xml =
            r.set.columns().iter().position(|c| c.name.eq_ignore_ascii_case(PLAN_COLUMN)).is_some_and(|col| r.set.cell(row, col).is_some_and(|c| !c.is_null()));
        Some(StoreRow {
            of: StoreOf { connection, database, name },
            query,
            plan: cell("plan_id").and_then(|p| p.parse().ok()).map(|p| (p, forced)),
            replica: cell("replica").as_deref().and_then(query_store::replica_group),
            has_plan_xml,
            text: cell("query_sql_text"),
            ago: match query_store::range_of(&r.sql) {
                Some(InText::Last(span)) => span.kql(),
                _ => "24h".to_string(),
            },
        })
    }

    /// The grid's menu on a row with a query of a Query Store ([`AppState::store_row_of`]): what
    /// can be asked about that query. What the login or the server cannot answer is greyed, its
    /// reason in `tips`.
    pub(super) fn store_entries(&self, row: u64, tips: &mut Vec<(String, String)>) -> Vec<Entry<MenuCmd>> {
        let Some(r) = self.tabs.active().current_result() else { return Vec::new() };
        self.store_entries_of(r, row, tips)
    }

    /// [`AppState::store_entries`] for row `row` of result `r`: on a page, its list's.
    pub(super) fn store_entries_of(&self, result: &crate::results::ResultView, row: u64, tips: &mut Vec<(String, String)>) -> Vec<Entry<MenuCmd>> {
        let Some(r) = self.store_row_of(result, row) else { return Vec::new() };
        let status = self.store_status(&r.of);
        let mut entries = vec![Entry::Separator, Entry::Title(format!("Query {}", r.query))];
        let mut add = |label: &str, refused: Option<String>, cmd: MenuCmd| match refused {
            Some(why) => {
                tips.push((label.to_string(), why));
                entries.push(Entry::Item(MenuItem::new(label, "").disabled(), cmd));
            }
            None => entries.push(item(label, "", cmd)),
        };
        let one = |which: OneQuery| (which.title(), Ask::One(which, r.query));
        for (label, ask) in [
            one(OneQuery::History),
            one(OneQuery::Plans),
            one(OneQuery::WhoNow),
            one(OneQuery::LastSessions),
            (WATCH_ONE, Ask::Watch(Some(r.query))),
            (CATCH, Ask::Catch(r.query)),
            one(OneQuery::Caught),
        ] {
            add(label, status.and_then(|s| ask.refused(s)), MenuCmd::AskStore(r.of.clone(), ask));
        }
        // Only a piece of the statement without its values goes into the other system.
        let piece = r.text.as_deref().map(query_store::fragment);
        let why = match &piece {
            None => Some("this result does not have the query's text: \"Slowest queries\" does"),
            Some(None) => Some("its text has no stretch long enough to look for without its values"),
            _ if !self.conns.profiles().iter().any(|c| c.engine == Engine::AzureLogs) => Some("there is no connection to Azure Monitor Logs"),
            _ => None,
        };
        let find = MenuCmd::FindInLogs { query: r.query, piece: piece.flatten().unwrap_or_default(), ago: r.ago.clone() };
        add(FIND_IN_LOGS, why.map(str::to_string), find);
        if let Some(text) = r.text {
            add("Open its text in a tab", None, MenuCmd::OpenStoreText { of: r.of.clone(), query: r.query, text });
        }
        if r.plan.is_some() && r.has_plan_xml {
            add(SHOW_PLAN, None, MenuCmd::ShowStorePlan(row));
        }
        if let Some((plan, forced)) = r.plan {
            let (query, replica) = (r.query, r.replica);
            let (label, script) = if forced {
                ("Stop forcing this plan…", Script::StopForcing { query, plan, replica })
            } else {
                ("Force this plan…", Script::Force { query, plan, replica })
            };
            // A secondary can show temporary negative IDs until the primary saves the plan.
            let why = (query <= 0 || plan <= 0).then(|| "Wait for the primary to assign positive query and plan IDs, then run this query again.".to_string());
            add(label, why, MenuCmd::AskStore(r.of, Ask::Write(script)));
        }
        entries
    }

    /// "Show this plan": the grid's cursor on the plan of result row `row`, and the cell viewer
    /// open on it, which shows it as its steps.
    pub(super) fn show_store_plan(&mut self, host: &mut dyn Host, row: u64, now: Instant) {
        let Some(r) = self.tabs.active_mut().current_result_mut() else { return };
        let Some(col) = r.set.columns().iter().position(|c| c.name.eq_ignore_ascii_case(PLAN_COLUMN)) else { return };
        let Some(display) = r.display_of(row) else { return };
        r.grid.select_cell(GridCell { row: display, col }, now);
        if !self.viewer_open {
            self.toggle_viewer(host);
        }
        self.follow_cell();
    }

    /// An item of [`AppState::store_entries`], unless the profile changed where it connects while
    /// the menu was open: the number is the old server's.
    pub(super) fn store_item_chosen(&mut self, host: &mut dyn Host, of: StoreOf, ask: Ask, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        self.ask_of_store(host, of, ask, now);
    }

    /// "Open its text in a tab": the recorded statement as it can be run, its parameters as
    /// variables without values, in the database it ran in.
    pub(super) fn open_recorded_text(&mut self, host: &mut dyn Host, of: &StoreOf, query: i64, text: &str, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        let text = query_store::parameters_as_declare(text);
        // A new tab's session starts in the profile's database.
        let text = match &of.database {
            Some(other) => format!("USE {};\n{text}", Engine::Mssql.quote(other)),
            None => text,
        };
        self.open_store_text(host, &of.connection, &format!("Query {query}: text"), &text, false, now);
    }

    /// "Find it in App Insights…": the connections there are to Azure Monitor Logs, to choose
    /// where the calls of a statement with `piece` in it are looked for.
    pub(super) fn find_in_logs(&mut self, host: &mut dyn Host, query: i64, piece: String, ago: String, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        let logs: Vec<&Connection> = self.conns.profiles().iter().filter(|c| c.engine == Engine::AzureLogs).collect();
        let mut palette = Palette::new(logs.iter().map(|c| PaletteItem::new(&c.name, c.group.as_deref().unwrap_or_default())).collect(), "");
        palette.set_placeholder(&format!("Look for the calls of query {query} on…"));
        palette.set_footer(&[("Enter", "open and run"), ("Esc", "close")]);
        let ids = logs.iter().map(|c| c.id.clone()).collect();
        self.push_modal(host, Modal::LogsList(Box::new(LogsList { palette: Box::new(palette), ids, query, piece, ago })));
    }

    /// Line `index` of those connections was chosen: the search opens beside and runs. It has
    /// its time in its text, so the tab's range is "set in query".
    pub(super) fn logs_line_chosen(&mut self, host: &mut dyn Host, index: usize, now: Instant) {
        let Some(Modal::LogsList(list)) = self.modals.last() else { return };
        let Some(conn) = list.ids.get(index).and_then(|id| self.conns.get(id)) else { return };
        let Some(kind) = conn.azure_target().map(|t| t.kind()) else {
            return self.note(format!("{} names no resource to ask", conn.name), true, now);
        };
        let (name, text) = (format!("Query {}: in App Insights", list.query), kql::dependencies_query(kind, &list.piece, &list.ago));
        self.pop_modal(host);
        let tab = self.open_text_beside(host, conn, &name, &text, false, now);
        if let Some(t) = self.tabs.get_mut(tab) {
            t.set_time_range(TimeRange::Query);
        }
        self.run(host, true, now);
    }

    /// Whether the number asked about is of a server the connection no longer goes to, which the
    /// status bar says then.
    pub(super) fn store_row_is_old(&mut self, now: Instant) -> bool {
        let t = self.tabs.active();
        // A page forgets its answers with their session. Only while a change of the profile waits
        // for that session does it show the old server's.
        if t.page().is_some() {
            let old = t.pending_profile().is_some();
            if old {
                self.note("The connection's profile changed, and this page still shows the server from before: wait until its session has ended", true, now);
            }
            return old;
        }
        let old = self.tabs.active().current_result().is_none_or(|r| r.profile.changed());
        if old {
            self.note("This result came from where the connection's profile connected before it changed: run its query again first", true, now);
        }
        old
    }

    /// The list of ranges for the statement under the caret, which reads a Query Store: the range
    /// that stands in its text is ticked, among those offered if it is none of them.
    pub(super) fn store_ranges(current: Span) -> Vec<Entry<MenuCmd>> {
        let hours = |s: &Span| s.n * if s.unit == query_store::Unit::Day { 24 } else { 1 };
        let mut spans = OFFERED.to_vec();
        if !spans.contains(&current) {
            let at = spans.iter().position(|s| hours(s) > hours(&current)).unwrap_or(spans.len());
            spans.insert(at, current);
        }
        spans.into_iter().map(|s| Entry::Item(MenuItem::new(&s.label(), "").checked(s == current), MenuCmd::StoreRange(s))).collect()
    }

    /// A range picked from that list: it takes the old one's place wherever that stands in the
    /// statement, as one edit that Ctrl+Z takes back, and the statement runs.
    pub(super) fn pick_store_range(&mut self, host: &mut dyn Host, span: Span, now: Instant) {
        let t = self.tabs.active_mut();
        if t.activity().running() {
            return self.note("A query is running in this tab: Esc cancels it", true, now);
        }
        let Some(InText::Last(old)) = t.store_range_here() else { return };
        if span != old {
            let Some(here) = t.run_text(false) else { return };
            let Some(to) = query_store::with_range(&here.sql, span) else { return };
            replace_statement(t, here.offset, &here.sql, &to);
            self.touched();
        }
        self.run(host, false, now);
    }

    /// Tab `tab`'s run ended with `e`: where the server refused what reads Query Store or the
    /// sessions, the messages say which right it takes and who gives it, as the server's own
    /// words do not.
    pub(super) fn explain_store_refusal(&mut self, tab: TabId, e: &DbError) {
        let Some(ErrorCode::Number(number)) = e.code else { return };
        let Some(t) = self.tabs.get(tab).filter(|t| t.engine() == Engine::Mssql) else { return };
        let Some(sql) = t.run_sql().filter(|sql| query_store::reads(sql).is_some() || sql.contains("dm_exec_")) else { return };
        let named = match query_store::reads(sql) {
            Some(Named::Database(name)) => Some(name),
            _ => None,
        };
        let azure = self.on_azure(t, named.as_deref());
        if let Some(text) = query_store::explain_refusal(number, &e.message, azure)
            && let Some(t) = self.tabs.get_mut(tab)
        {
            t.messages_mut().push(MessageLevel::Info, text);
        }
    }

    /// Tab `tab`'s run ended well: where its empty result would read as "nobody", and the server
    /// cannot say so, the messages and the status bar do.
    pub(super) fn explain_store_nobody(&mut self, tab: TabId, now: Instant) {
        let Some(t) = self.tabs.get_mut(tab).filter(|t| t.engine() == Engine::Mssql) else { return };
        if !t.results().last().is_some_and(|r| r.set.rows() == 0) {
            return;
        }
        if let Some(text) = t.run_sql().and_then(query_store::explain_nobody) {
            t.messages_mut().push(MessageLevel::Info, text.to_string());
            self.note("Cannot tell: no open session sent this text last", false, now);
        }
    }

    /// Whether tab `t` is on an Azure SQL Database: as the state of the store of `database` says,
    /// else by the version, which is 12 there and on SQL Server 2014, which has no Query Store.
    fn on_azure(&self, t: &QueryTab, database: Option<&str>) -> bool {
        let known = self.schemas.get(&t.connection().id).and_then(|cs| match cs.cache.query_store(&cs.database_key(database)) {
            Lookup::Ready(s) => Some(s.server.azure),
            _ => None,
        });
        known.unwrap_or_else(|| t.info().and_then(|i| i.server_version.as_deref()).is_some_and(|v| v.starts_with("12.")))
    }
}

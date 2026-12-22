//! The schema of each connection: its tree in the sidebar, loading and refreshing it, and
//! completion in the editor from it, and what a KQL error that names no place may have meant.

use std::time::Instant;

use kvero_core::driver::{DbError, Language};
use kvero_core::result::ResultState;
use kvero_core::schema::{SchemaPart, SchemaPath, SchemaRequest};
use kvero_engine::{Command, LOCAL_CONNECTION_ID, RunId, TabId};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::tree::{Tree, TreeAction};

use crate::complete;
use crate::keymap::Focus;
use crate::results::ResultKey;
use crate::schema::{CompletionWait, Item, Schemas};
use crate::sidebar::SchemaPane;
use crate::tab::QueryTab;

use super::AppState;

/// The window's part of the schemas: the tree of the active tab's connection, which the sidebar
/// shows and gives input to. It stays with the window as the schemas move (PLAN-TUI section 3).
impl Schemas {
    /// The schema pane of tab `t`'s connection, lent to the sidebar.
    pub(super) fn pane<'a>(&'a mut self, t: &'a QueryTab) -> Option<SchemaPane<'a>> {
        let s = self.get_mut(&t.connection().id)?;
        let ((unsearched, loading), long) = (s.unsearched(), s.is_long());
        Some(SchemaPane { tree: &mut s.tree, title: &t.connection().name, long, unsearched, loading })
    }

    /// The schema tree of tab `t`'s connection.
    pub(super) fn tree(&self, t: &QueryTab) -> Option<&Tree> {
        self.get(&t.connection().id).map(|s| &s.tree)
    }

    /// The schema tree of tab `t`'s connection, to tell it something (a frame of its glide, the
    /// keyboard).
    pub(super) fn tree_mut(&mut self, t: &QueryTab) -> Option<&mut Tree> {
        self.get_mut(&t.connection().id).map(|s| &mut s.tree)
    }
}

impl AppState {
    /// Asks the engine for the levels of `connection`'s schema that [`Schemas`] said are to be
    /// loaded: they come back as [`AppState::schema_arrived`].
    pub(super) fn send_schema(&self, connection: &str, requests: impl IntoIterator<Item = SchemaRequest>) {
        for request in requests {
            self.send(Command::LoadSchema { connection: connection.to_string(), request });
        }
    }

    /// Loads the top level of the active connection's tree unless it is there or on its way.
    /// `asked`: the user asked for it (Enter on the pane), so a schema session that could not
    /// connect a moment ago tries again; otherwise it waits.
    pub(super) fn load_schema_roots(&mut self, asked: bool) {
        let conn = self.tabs.active().connection();
        let cs = self.schemas.of(conn);
        if asked {
            cs.connected();
        } else if cs.held_back(Instant::now()) {
            return;
        }
        let req = cs.load_roots();
        self.send_schema(&conn.id, req);
    }

    /// F5: the active connection's schema is forgotten and loaded again.
    pub(super) fn refresh_schema(&mut self, now: Instant) {
        let conn = self.tabs.active().connection();
        let cs = self.schemas.of(conn);
        let req = cs.refresh();
        let more = cs.take_requests();
        self.send_schema(&conn.id, req.into_iter().chain(more));
        self.schemas.completion = None;
        self.note(format!("Loading the schema of {} again…", conn.name), false, now);
        // The tab's temporary tables are asked for again too.
        let tab = self.tabs.active().id();
        self.check_temporary(tab);
    }

    /// The filter of the active connection's tree changed: what it is to look through loads.
    pub(super) fn schema_filter_changed(&mut self) {
        let conn = self.tabs.active().connection();
        let requests = self.schemas.of(conn).filter_changed();
        self.send_schema(&conn.id, requests);
    }

    /// The keyboard goes to the filter over the schema tree of the tab that shows, for typing: the
    /// sidebar and the pane open for it, and a tree that is not here loads.
    pub(super) fn ask_schema_filter(&mut self, host: &mut dyn Host) {
        self.panes.side_folded = false;
        self.sidebar.open_schema();
        self.set_focus(host, Focus::Sidebar);
        self.sidebar.ask_schema_filter();
        self.load_schema_roots(true);
        self.touched();
    }

    /// Esc while the schema tree has the keys: its filter empties, and a field that was asked for
    /// goes. Whether there was either.
    pub(super) fn clear_schema_filter(&mut self) -> bool {
        if !self.sidebar.tree_takes_keys() {
            return false;
        }
        let asked = self.sidebar.leave_schema_filter();
        let tree = self.schemas.tree_mut(self.tabs.active()).filter(|t| !t.filter().is_empty());
        let Some(tree) = tree else { return asked };
        tree.set_filter("");
        true
    }

    /// Shows `table` of `path` in the schema tree of the tab that shows, with the keys on it
    /// ([`ConnSchema::show_table`](crate::schema::ConnSchema::show_table)): the sidebar and the
    /// pane open for it.
    pub fn show_in_tree(&mut self, host: &mut dyn Host, path: &SchemaPath, table: &str) {
        self.panes.side_folded = false;
        self.sidebar.open_schema();
        let conn = self.tabs.active().connection();
        let cs = self.schemas.of(conn);
        // The user asked: a schema session that could not connect a moment ago tries again.
        cs.connected();
        let requests = cs.show_table(path, table);
        self.send_schema(&conn.id, requests);
        self.set_focus(host, Focus::Sidebar);
        self.touched();
    }

    /// The tables of `connection` have changed (a pin arrived in Local, a run created or
    /// dropped something): its schema, if it was loaded, loads again by itself. What was
    /// expanded stays open.
    pub(super) fn schema_changed(&mut self, connection: &str) {
        let Some(cs) = self.schemas.get_mut(connection) else { return };
        if cs.untouched() {
            return;
        }
        let req = cs.refresh();
        let more = cs.take_requests();
        self.send_schema(connection, req.into_iter().chain(more));
    }

    /// The schema tree asked for something.
    pub(super) fn tree_action(&mut self, host: &mut dyn Host, a: TreeAction, now: Instant) {
        let conn = self.tabs.active().connection();
        match a {
            TreeAction::Load(id) => {
                let cs = self.schemas.of(conn);
                let req = cs.expand(id);
                let more = cs.take_requests();
                self.send_schema(&conn.id, req.into_iter().chain(more));
            }
            TreeAction::Select(_) => {}
            TreeAction::Activate(id) => {
                if !self.store_node_chosen(host, id, now) {
                    self.insert_schema_name(host, id);
                }
            }
            TreeAction::Menu(id, at) => {
                let item = self.schemas.of(conn).item(id).cloned();
                // A temporary table of the tab's: its own menu.
                if let Some(Item::Temporary { table, gone }) = &item {
                    let connection = conn.id.clone();
                    return self.temporary_menu(&connection, id, table, *gone, at);
                }
                // The first rows (KQL's latest) of what a FROM takes without arguments.
                let first_rows = self.schemas.of(conn).first_rows(id).map(|(label, _)| label);
                // What Enter does on a line of a database's Query Store.
                let opens = match &item {
                    Some(Item::Preset { .. }) => Some("Open and run"),
                    Some(Item::StoreScript { fix, .. }) => Some(fix.label),
                    Some(Item::StoreWatch { .. }) => Some("Watch who runs what…"),
                    Some(Item::StorePage { .. }) => Some("Open the page"),
                    _ => None,
                };
                // A heading (Tables, Views), a note or a line of a Query Store has no name to
                // insert: only the refresh.
                let no_name = matches!(item, Some(Item::Kind { .. } | Item::Note { .. } | Item::QueryStore { .. } | Item::StoreState { .. }));
                let connection = conn.id.clone();
                self.schema_menu(&connection, id, first_rows, opens, !no_name && opens.is_none(), at);
            }
        }
    }

    /// "SELECT first 100 rows" (KQL's latest or first 100) on table `id` of the tree: in a new
    /// tab on the same connection, run at once, as it only reads.
    pub(super) fn select_first_rows(&mut self, host: &mut dyn Host, id: u64, now: Instant) {
        let conn = self.tabs.active().connection();
        let Some((_, sql)) = self.schemas.of(conn).first_rows(id) else { return };
        self.new_tab(host);
        self.tabs.active_mut().editor.set_text(&sql);
        self.run(host, true, now);
    }

    /// What the schema tree says on hover at (x, y): the description of the table or column
    /// there, where the server gives one, else the whole of a row the tree has no room for.
    /// Folded away, the tree is not where it was drawn last.
    pub(super) fn schema_tip(&self, x: f64, y: f64) -> Option<String> {
        if self.panes.side_folded || !self.sidebar.over_tree(x, y) {
            return None;
        }
        let s = self.schemas.get(&self.tabs.active().connection().id)?;
        s.tree.node_id_at(x, y).and_then(|id| s.tip(id)).or_else(|| s.tree.cut_at(x, y))
    }

    /// "Copy the name" on node `id` of the tree: copied as Enter inserts it, for the editor of
    /// the tab at hand.
    pub(super) fn copy_schema_name(&mut self, host: &mut dyn Host, id: u64, now: Instant) {
        let t = self.tabs.active();
        let here = session_path(t);
        if let Some(text) = self.schemas.of(t.connection()).insert_text(id, &here) {
            self.copy_and_note(host, &text, &format!("Copied {text}"), now);
        }
    }

    /// Enter or a double click on a table or column: its quoted name at the editor's caret. A
    /// Query Store page has no editor that shows: the name starts a new tab beside it, on its
    /// connection.
    pub(super) fn insert_schema_name(&mut self, host: &mut dyn Host, id: u64) {
        let conn = self.tabs.active().connection();
        let here = session_path(self.tabs.active());
        let Some(text) = self.schemas.of(conn).insert_text(id, &here) else { return };
        if self.tabs.active().page().is_some() {
            let conn = conn.clone();
            let t = self.open_tab(crate::tab::TabKind::User { proposed: false }, conn, super::tabs::Place::Beside);
            t.editor.insert(&text);
            let tab = t.id();
            self.show_editor(host, tab);
            self.touched();
            return;
        }
        let t = self.tabs.active_mut();
        t.editor.insert(&text);
        self.touched();
        self.set_focus(host, Focus::Editor);
    }

    /// Result `set` of run `run` of tab `tab` is now `state`: once a KQL result has loaded, the
    /// keys of its `dynamic` columns join its connection's for completion, read off the
    /// window's thread ([`complete::DynamicKeys`]). Not those of a result from where the
    /// profile connected before it changed, as one a run under way when it changed gives: its
    /// keys are of the old target's data, and the connection's keys are the new target's now.
    pub(super) fn learn_keys(&self, tab: TabId, run: RunId, set: u32, state: ResultState) {
        if !matches!(state, ResultState::Complete | ResultState::Truncated) {
            return;
        }
        let Some(t) = self.tabs.get(tab).filter(|t| t.engine().language() == Language::Kql) else { return };
        if let Some(r) = t.results().iter().find(|r| r.key() == ResultKey { run, set } && !r.profile.changed()) {
            self.dynamic_keys.learn(&t.connection().id, &r.set);
        }
    }

    /// Offers completion at the active editor's caret: Ctrl+Space (`explicit`), or by itself
    /// while typing. What the schema cache lacks is asked for; the popup fills in when it comes.
    pub(super) fn complete(&mut self, explicit: bool, now: Instant) {
        if self.focus_in_use() != Focus::Editor {
            return;
        }
        let t = self.tabs.active();
        let conn = t.connection();
        let (tab, version) = (t.id(), t.editor.field().version());
        let field = t.editor.field();
        let (text, caret) = (field.text(), field.offset_of(field.cursor()));
        // After `USE` or a `SET search_path`, unqualified names mean the database and schema
        // the session works in now.
        let here = session_path(t);
        let temporary = t.temporary().iter().filter_map(crate::upload::Temporary::for_completion).collect();
        let cs = self.schemas.of(conn);
        cs.cache.set_default_database(here.database);
        cs.cache.set_default_schema(here.schema);
        cs.cache.set_temporary(temporary);
        let offer = self.dynamic_keys.with(&conn.id, |keys| complete::offer(cs.cache.engine(), &text, caret, &cs.cache, keys));
        // After the schema session failed to connect, typing does not dial the server again;
        // nor does it ask again for a level that failed a moment ago.
        let held = cs.held_back(now);
        let (missing, failed): (Vec<SchemaRequest>, Vec<SchemaRequest>) = offer.missing.iter().cloned().partition(|r| !cs.failed_lately(r, now));
        let send = if held { Vec::new() } else { cs.want_for_completion(missing.clone()) };
        self.send_schema(&conn.id, send);
        self.schemas.completion = (!missing.is_empty() && !held).then(|| CompletionWait {
            tab,
            connection: conn.id.clone(),
            explicit,
            version,
            awaiting: missing.into_iter().collect(),
            ready_at: None,
        });
        let quiet = offer.nothing_here || (!explicit && complete::not_worth_showing(&offer));
        let empty = offer.items.is_empty();
        let note = if held && empty {
            Some(format!("The schema of {} could not be loaded a moment ago: F5 tries again", conn.name))
        } else if !held && !failed.is_empty() {
            Some(format!("Part of the schema of {} could not be loaded a moment ago: F5 tries again", conn.name))
        } else if let Some(of) = offer.keys_of.as_ref().filter(|_| empty) {
            // The keys come from results, which the server is not asked for.
            Some(format!("No keys of {of} yet: they come from this connection's results that hold it"))
        } else if empty && !offer.nothing_here && !held {
            let what = if self.schemas.completion.is_some() { "Loading names from the schema…" } else { "Nothing to complete here" };
            Some(what.to_string())
        } else {
            None
        };
        let ed = &mut self.tabs.active_mut().editor;
        if quiet {
            ed.close_completion();
        } else {
            // The whole name at the caret, its quotes too: the item brings its own.
            let f = ed.field();
            let replace = Some(f.pos_of(offer.replace.start)..f.pos_of(offer.replace.end));
            ed.open_completion(kvero_ui::widgets::editor::Offer { items: offer.items, header: offer.header, replace });
        }
        if let Some(note) = note.filter(|_| explicit) {
            self.note(note, false, now);
        }
    }

    /// A level of `connection`'s schema arrived, or could not be loaded: the tree takes it, and
    /// completion waiting for it is offered again once it was the last it waited for. They
    /// arrive whichever tab shows; while another does, completion is offered when its tab shows
    /// again ([`AppState::completion_came_back`]). Returns whether the cache accepted the
    /// arrival (false when it was stale from before a retarget or F5 refresh).
    pub(super) fn schema_arrived(&mut self, connection: &str, request: &SchemaRequest, result: &Result<SchemaPart, DbError>, now: Instant) -> bool {
        let a = self.schemas.arrived(connection, request, result, now);
        self.send_schema(connection, a.more);
        if a.completion_ready {
            self.completion_came_back();
        }
        let waiting: Vec<TabId> = self.tabs.iter().filter(|t| t.connection().id == connection && t.waits_to_explain()).map(QueryTab::id).collect();
        for tab in waiting {
            self.explain_unresolved(tab, now);
        }
        a.taken
    }

    /// A KQL semantic error of tab `tab` that names no place ([`QueryTab::explain_unresolved`]):
    /// read with what the schema cache holds of its connection. What that lacks (the table
    /// list, the columns of the tables the block reads) is asked for as completion asks, and
    /// the error is explained again as it comes ([`AppState::schema_arrived`]).
    pub(super) fn explain_unresolved(&mut self, tab: TabId, now: Instant) {
        let Some(t) = self.tabs.get(tab) else { return };
        let Some((block, message)) = t.unresolved_error() else { return };
        let (conn, naming) = (t.connection(), t.naming());
        let cs = self.schemas.of(conn);
        let found = kvero_core::schema::kql_error_help(block, message, &cs.cache, naming);
        let held = cs.held_back(now);
        let missing: Vec<SchemaRequest> = found.missing.into_iter().filter(|r| !cs.failed_lately(r, now)).collect();
        let waiting = !held && !missing.is_empty();
        let send = if held { Vec::new() } else { cs.want_for_completion(missing) };
        let connection = conn.id.clone();
        self.send_schema(&connection, send);
        if let Some(t) = self.tabs.get_mut(tab) {
            t.explain_unresolved(found.help.as_ref(), waiting);
        }
    }

    /// Offers completion again in the tab that waited for levels of the schema, once they have
    /// all come, as soon as that tab shows: at once, or on coming back to it, if the text is as
    /// it was or the popup still shows, once the editor has the keyboard. Text changed since
    /// ends the wait: what was typed asked for itself. Run after every input and event.
    pub(super) fn completion_came_back(&mut self) {
        let Some(w) = &self.schemas.completion else { return };
        let t = self.tabs.active();
        let Some(at) = w.ready_at.filter(|_| t.id() == w.tab) else { return };
        let (explicit, version) = (w.explicit, w.version);
        if !t.editor.completion_open() && t.editor.field().version() != version {
            self.schemas.completion = None;
        } else if self.focus_in_use() == Focus::Editor {
            // Coming back later, it is offered as of then: the input that came back has no
            // clock here, the system's is the one it reads.
            self.complete(explicit, at.max(Instant::now()));
        }
    }

    /// The active connection's schema exists, so the sidebar can show and route to it.
    pub(super) fn ensure_active_schema(&mut self) {
        let t = self.tabs.active();
        let c = t.connection();
        // After `USE`, the tree marks the database the tab's session works in.
        let used = t.info().and_then(|i| i.database.clone()).filter(|_| c.engine.has_databases());
        let cs = self.schemas.of(c);
        cs.set_session_database(used);
        let more = cs.take_requests();
        self.send_schema(&c.id, more);
        let cs = self.schemas.of(c);
        // Local is a file of our own: its tables show without a query having to connect first.
        if c.id == LOCAL_CONNECTION_ID
            && cs.untouched()
            && let Some(req) = cs.load_roots()
        {
            self.send_schema(&c.id, Some(req));
        }
    }
}

/// The database tab `t`'s session works in after `USE` (SQL Server, MySQL), when it is not
/// the profile's.
pub(super) fn used_database(t: &QueryTab) -> Option<String> {
    let c = t.connection();
    t.info().and_then(|i| i.database.clone()).filter(|d| c.engine.has_databases() && c.database.as_ref() != Some(d))
}

/// Where tab `t`'s session looks unqualified names up: the database it works in after `USE`
/// (`None`: the profile's), and the schema its server says (PostgreSQL's `search_path`;
/// `None`: the engine's default).
pub(super) fn session_path(t: &QueryTab) -> SchemaPath {
    SchemaPath { database: used_database(t), schema: t.info().and_then(|i| i.schema.clone()) }
}

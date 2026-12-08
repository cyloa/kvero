//! The schema of each connection: its tree in the sidebar, loading and refreshing it, and
//! completion in the editor from it.

use std::time::Instant;

use kvero_core::driver::DbError;
use kvero_core::schema::{SchemaPart, SchemaPath, SchemaRequest};
use kvero_engine::{Command, LOCAL_CONNECTION_ID};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::tree::{Tree, TreeAction};

use crate::complete;
use crate::keymap::Focus;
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
        Some(SchemaPane { tree: &mut s.tree, title: &t.connection().name })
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
    pub(super) fn tree_action(&mut self, host: &mut dyn Host, a: TreeAction) {
        let conn = self.tabs.active().connection();
        match a {
            TreeAction::Load(id) => {
                let cs = self.schemas.of(conn);
                let req = cs.expand(id);
                let more = cs.take_requests();
                self.send_schema(&conn.id, req.into_iter().chain(more));
            }
            TreeAction::Select(_) => {}
            TreeAction::Activate(id) => self.insert_schema_name(host, id),
            TreeAction::Menu(id, at) => {
                let item = self.schemas.of(conn).item(id).cloned();
                // A temporary table of the tab's: its own menu.
                if let Some(Item::Temporary { table, gone }) = &item {
                    let connection = conn.id.clone();
                    return self.temporary_menu(&connection, id, table, *gone, at);
                }
                // "Select first rows" for what a FROM takes without arguments.
                let is_table = matches!(&item, Some(Item::Table { info, .. }) if info.kind != kvero_core::schema::TableKind::Function);
                // A heading (Tables, Views) or a note has no name to insert: only the refresh.
                let named = !matches!(item, Some(Item::Kind { .. } | Item::Note { .. }));
                let connection = conn.id.clone();
                self.schema_menu(&connection, id, is_table, named, at);
            }
        }
    }

    /// "SELECT first 100 rows" on table `id` of the tree: in a new tab on the same connection,
    /// run at once, as it only reads.
    pub(super) fn select_first_rows(&mut self, host: &mut dyn Host, id: u64, now: Instant) {
        let conn = self.tabs.active().connection();
        let Some(sql) = self.schemas.of(conn).select_first_rows(id) else { return };
        self.new_tab(host);
        self.tabs.active_mut().editor.set_text(&sql);
        self.run(host, true, now);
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

    /// Enter or a double click on a table or column: its quoted name at the editor's caret.
    pub(super) fn insert_schema_name(&mut self, host: &mut dyn Host, id: u64) {
        let conn = self.tabs.active().connection();
        let here = session_path(self.tabs.active());
        let Some(text) = self.schemas.of(conn).insert_text(id, &here) else { return };
        let t = self.tabs.active_mut();
        t.editor.insert(&text);
        self.touched();
        self.set_focus(host, Focus::Editor);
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
        let offer = complete::offer(cs.cache.engine(), &text, caret, &cs.cache);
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
        a.taken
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

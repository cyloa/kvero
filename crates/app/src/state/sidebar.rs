//! The sidebar's rows and what they do, and the history: the sidebar's last statements
//! and the Ctrl+R search.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use kvero_core::driver::RunRange;
use kvero_engine::{History, HistoryLimits};
use kvero_ui::widgets::{Host, Reply};

use crate::azure_tree::TreeAsk;
use crate::history::{HistoryView, one_line, run_tip};
use crate::keymap::Focus;
use crate::sidebar::{AzNode, AzRow, Button, HistoryLine, Row, SideAction, View};
use crate::tab::TabKind;

use super::{AppState, Modal};

/// How many of the last statements the sidebar shows; Ctrl+R searches them all.
const SIDE_HISTORY: usize = 10;

/// The history file, as the window reads it: the sidebar's last statements, a statement chosen
/// from them, and whether a tab's text is in it. The handle opens when it is first used (the
/// engine records into the file through its own).
pub(super) struct HistoryFile {
    /// None when no history is kept.
    path: Option<PathBuf>,
    handle: Option<History>,
}

impl HistoryFile {
    pub(super) fn new(path: Option<PathBuf>) -> HistoryFile {
        HistoryFile { path, handle: None }
    }

    /// Where the history is kept, if it is.
    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The handle, opened the first time it is asked for. None when no history is kept or the
    /// file cannot be opened, which the next ask tries again.
    pub(super) fn handle(&mut self) -> Option<&History> {
        if self.handle.is_none()
            && let Some(path) = &self.path
        {
            self.handle = History::open(path, HistoryLimits::default()).ok();
        }
        self.handle.as_ref()
    }
}

/// The last statements of one connection, as the sidebar shows them.
#[derive(Default)]
pub(super) struct SideHistory {
    /// The connection they are of; None before they were first read.
    connection: Option<String>,
    lines: Vec<HistoryLine>,
    /// A run ended (or a statement chosen was found pruned) since they were read: they are
    /// read again before the next frame.
    stale: bool,
}

impl SideHistory {
    pub(super) fn lines(&self) -> &[HistoryLine] {
        &self.lines
    }

    /// The history changed since the lines were read.
    pub(super) fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// Whether the lines are to be read (again) for the sidebar on connection `id`.
    fn due(&self, id: &str) -> bool {
        self.stale || self.connection.as_deref() != Some(id)
    }

    /// The lines just read for connection `id`.
    fn read(&mut self, id: String, lines: Vec<HistoryLine>) {
        *self = SideHistory { connection: Some(id), lines, stale: false };
    }
}

impl AppState {
    pub(super) fn rebuild_sidebar(&mut self) {
        let cloud = kvero_core::config::Cloud::Global;
        self.sidebar.set_azure_set_up(self.conns.azure(cloud).is_some());
        // The Azure view's tree, only while it shows: its rows are made for what is open.
        if self.sidebar.view() == View::Azure
            && let Some(a) = self.conns.azure(cloud)
        {
            let running = self.azure.running(cloud);
            let sidebar = &self.sidebar;
            let open = |n: &AzNode| sidebar.is_open(n);
            let ask = TreeAsk {
                cfg: self.conns.file.azure(cloud),
                listing: running,
                failed: self.azure.failed_of(cloud),
                open: &open,
                filter: sidebar.filter(),
                now: self.wall(),
                profiles: self.conns.profiles(),
                show: self.azure.show,
            };
            let tree = crate::azure_tree::build(a, &ask);
            let at = a.listing.oldest(None).map(|s| SystemTime::UNIX_EPOCH + Duration::from_secs(s));
            self.sidebar.set_azure(tree.rows, tree.notes, running, at);
        }
        let history = self.history.path().map(|_| self.side_history.lines());
        self.sidebar.rebuild(self.conns.profiles(), self.pins.list(), self.pins.under_way(), history);
    }

    /// The sidebar's history is the active connection's, as of the last run: read again when the
    /// active tab is on another connection or a run ended since.
    pub(super) fn ensure_side_history(&mut self) {
        if self.history.path().is_none() {
            return;
        }
        let id = self.tabs.active().connection().id.clone();
        if !self.side_history.due(&id) {
            return;
        }
        // A history that cannot be read shows as empty; Ctrl+R says why. Each statement is
        // kept as its line: the whole of it is read from the file when it is opened.
        let entries = self.history.handle().and_then(|h| h.recent(Some(&id), SIDE_HISTORY, one_line).ok()).unwrap_or_default();
        let lines = entries.into_iter().map(|(run, line)| HistoryLine { run, line }).collect();
        self.side_history.read(id, lines);
        self.rebuild_sidebar();
    }

    pub(super) fn side_reply(&mut self, host: &mut dyn Host, r: Reply<SideAction>, now: Instant) -> bool {
        match r {
            Reply::Action(a) => {
                self.side_action(host, a, now);
                true
            }
            r => r.redraw(),
        }
    }

    fn side_action(&mut self, host: &mut dyn Host, a: SideAction, now: Instant) {
        match a {
            SideAction::Activate(Row::Conn { id, .. }, alt) => self.open_connection(host, &id, alt),
            SideAction::Activate(Row::Button(Button::UseAzureCli), _) => self.use_azure_cli(host, kvero_core::config::Cloud::Global, now),
            SideAction::Activate(Row::Button(Button::NewConnection), _) => self.new_connection(host, None, now),
            SideAction::Activate(Row::Button(Button::CopySignIn), _) => self.azure_sign_in(host, now),
            SideAction::Activate(Row::Local, _) => {
                self.local_tab(host);
            }
            SideAction::Activate(Row::Pin(name), _) if self.pins.get(&name).is_none() => {
                self.note(format!("{name} is still being pinned"), false, now);
            }
            SideAction::Activate(Row::Pin(name), _) if self.pins.get(&name).is_some_and(|p| p.watch.is_some()) => self.open_who_ran(host, &name, now),
            SideAction::Activate(Row::Pin(name), _) => self.query_pin(host, &name),
            SideAction::Activate(Row::History(id), new_tab) => self.side_history_chosen(host, id, new_tab, now),
            SideAction::Delete(Row::Conn { id, .. }) => self.confirm_delete(host, &id),
            SideAction::Delete(Row::Pin(name)) if self.pins.is_pinning(&name) => self.cancel_pin(&name),
            SideAction::Delete(Row::Pin(name)) => self.confirm_drop(host, &name),
            SideAction::Edit(Row::Conn { id, .. }) => self.edit_connection(host, &id, false),
            SideAction::Tree(a) => self.tree_action(host, a, now),
            SideAction::LoadSchema => self.load_schema_roots(true),
            SideAction::Activate(Row::Az(AzRow { node: AzNode::Resource(id), .. }), alt) => self.open_connection(host, &id, alt),
            SideAction::Folded => {
                self.touched();
                // The tree's rows under a header are made once it opens.
                if self.sidebar.view() == View::Azure {
                    if let Some(node) = self.sidebar.take_opened() {
                        self.azure_opened(&node);
                    }
                    self.rebuild_sidebar();
                }
            }
            SideAction::Refresh(Row::Az(r)) => self.refresh_azure(Some(&r.node)),
            SideAction::Refresh(_) => self.refresh_azure(None),
            SideAction::StopListing => self.stop_azure(host, now),
            SideAction::Filter => self.rebuild_sidebar(),
            SideAction::SchemaFilter => self.schema_filter_changed(),
            SideAction::Menu(row, at) => self.side_menu(row, at),
            _ => {}
        }
    }

    /// Ctrl+R: the history of this tab's connection; Ctrl+Shift+R (`all`): every connection's.
    pub(super) fn open_history(&mut self, host: &mut dyn Host, all: bool, now: Instant) {
        let Some(path) = self.history.path().map(Path::to_path_buf) else {
            return self.note("History is not kept (no history file)", true, now);
        };
        let t = self.tabs.active();
        let conn = (!all).then(|| (t.connection().id.clone(), t.connection().name.clone()));
        let wall = self.wall();
        match HistoryView::open(&path, conn.as_ref().map(|(id, n)| (id.as_str(), n.as_str())), &self.conns, &self.theme, wall) {
            Ok(h) => self.push_modal(host, Modal::History(Box::new(h))),
            Err(e) => self.note(format!("History: {e}"), true, now),
        }
    }

    /// A statement from the sidebar's history, as [`AppState::history_chosen`], read whole from
    /// the file. One pruned since the list was read says so, and the list is read again.
    pub(super) fn side_history_chosen(&mut self, host: &mut dyn Host, id: i64, new_tab: bool, now: Instant) {
        let Some(e) = self.side_history.lines().iter().find(|e| e.run.id == id) else { return };
        let (connection, range) = (e.run.connection.clone(), e.run.range);
        let sql = self.history.handle().map(|h| h.statement(id));
        match sql {
            Some(Ok(Some(sql))) => self.history_chosen(host, &sql, &connection, range, new_tab, now),
            Some(Ok(None)) => {
                self.side_history.mark_stale();
                self.note("That statement is no longer in the history", true, now);
            }
            Some(Err(e)) => self.note(format!("History: {e}"), true, now),
            None => {}
        }
    }

    /// What the tooltip of statement `id` of the sidebar's history says: how its run went, and
    /// the statement as the file has it, or its line where the file does not say.
    pub(super) fn statement_tip(&mut self, id: i64) -> Option<String> {
        let now = self.wall();
        let e = self.side_history.lines().iter().find(|e| e.run.id == id)?;
        let sql = self.history.handle().and_then(|h| h.statement(id).ok().flatten());
        Some(run_tip(&e.run, sql.as_deref().unwrap_or(&e.line), now))
    }

    /// A statement from the history: into the editor at the caret, or (`new_tab`, and always
    /// from a Query Store page) into a new tab on the connection it ran on. The time range it ran with (Azure Monitor Logs) becomes
    /// that tab's ([`AppState::range_from_history`]).
    pub(super) fn history_chosen(&mut self, host: &mut dyn Host, sql: &str, connection: &str, range: Option<RunRange>, new_tab: bool, now: Instant) {
        // A Query Store page has no editor that shows: the statement takes a tab of its own.
        let new_tab = new_tab || self.tabs.active().page().is_some();
        let tab = if new_tab {
            let conn = self.conns.standing_for(connection).unwrap_or_else(|| self.tabs.active().connection().clone());
            let t = self.open_tab(TabKind::User { proposed: false }, conn, super::tabs::Place::Beside);
            t.editor.set_text(sql);
            let end = t.editor.field().end();
            t.editor.field_mut().set_cursor(end);
            let tab = t.id();
            self.show_editor(host, tab);
            tab
        } else {
            self.tabs.active_mut().editor.insert(sql);
            self.set_focus(host, Focus::Editor);
            self.tabs.active().id()
        };
        self.range_from_history(tab, range, now);
        self.touched();
    }
}

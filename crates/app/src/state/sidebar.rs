//! The sidebar's rows and what they do, and the history: the sidebar's last statements
//! and the Ctrl+R search.

use std::path::{Path, PathBuf};
use std::time::Instant;

use kvero_core::driver::RunRange;
use kvero_engine::{History, HistoryLimits, LOCAL_CONNECTION_ID};
use kvero_ui::widgets::{Host, Reply};

use crate::history::{HistoryView, one_line};
use crate::keymap::Focus;
use crate::sidebar::{HistoryLine, Row, SideAction};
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
        let history = self.history.path().map(|_| self.side_history.lines());
        self.sidebar.rebuild(self.conns.list(), self.pins.list(), self.pins.under_way(), history);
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
            SideAction::Activate(Row::Local, _) => {
                self.local_tab(host);
            }
            SideAction::Activate(Row::Pin(name), _) if self.pins.get(&name).is_none() => {
                self.note(format!("{name} is still being pinned"), false, now);
            }
            SideAction::Activate(Row::Pin(name), _) => self.query_pin(host, &name),
            SideAction::Activate(Row::History(id), new_tab) => self.side_history_chosen(host, id, new_tab, now),
            SideAction::Delete(Row::Conn { id, .. }) => self.confirm_delete(host, &id),
            SideAction::Delete(Row::Pin(name)) if self.pins.is_pinning(&name) => self.cancel_pin(&name),
            SideAction::Delete(Row::Pin(name)) => self.confirm_drop(host, &name),
            SideAction::Edit(Row::Conn { id, .. }) => self.edit_connection(host, &id, false),
            SideAction::Tree(a) => self.tree_action(host, a),
            SideAction::LoadSchema => self.load_schema_roots(true),
            SideAction::Folded => self.touched(),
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

    /// A statement from the history: into the editor at the caret, or (`new_tab`) into a new
    /// tab on the connection it ran on. The time range it ran with (Azure Monitor Logs) becomes
    /// that tab's ([`AppState::range_from_history`]).
    pub(super) fn history_chosen(&mut self, host: &mut dyn Host, sql: &str, connection: &str, range: Option<RunRange>, new_tab: bool, now: Instant) {
        let tab = if new_tab {
            let conn = if connection == LOCAL_CONNECTION_ID { Some(kvero_engine::local_connection()) } else { self.conns.get(connection) };
            let conn = conn.unwrap_or_else(|| self.tabs.active().connection().clone());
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

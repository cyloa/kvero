//! The tabs: the [`TabSet`] that holds them, opening, choosing, closing and switching them
//! to another connection, the saved session they are restored from, and the titles of the tab
//! strip.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};
use std::path::Path;
use std::time::{Duration, Instant};

use kvero_core::config::Connection;
use kvero_core::driver::Engine;
use kvero_core::query::first_table;
use kvero_engine::{Command, History, HistoryLimits, LOCAL_CONNECTION_ID, TabId, TxState};
use kvero_ui::widgets::textfield::Pos;
use kvero_ui::widgets::{ButtonKind, Host};

use crate::keymap::Focus;
use crate::session::{SavedTab, Session};
use crate::tab::{QueryTab, TabKind};

use super::modal::confirmation;
use super::transactions::AfterTx;
use super::{AppState, Confirm};

/// The session is saved this long after the last edit.
const SESSION_DELAY: Duration = Duration::from_secs(3);

/// The history entries from before the file kept the hashes of the texts that a close looks
/// through for a tab's text, newest first: as many as Ctrl+R ranks. Text that ran only before
/// them is asked about.
const HISTORY_LOOKED_AT: usize = 2000;

/// The window's query tabs and the one that shows. Once the state has opened its first tab
/// there is always one, and the active one is always one of them. Tabs get their numbers here
/// and only here, as they are opened.
pub struct TabSet {
    tabs: Vec<QueryTab>,
    active: usize,
    /// The number the next tab gets; they rise, and are never used again.
    next_id: TabId,
    /// What an untitled tab's text reads from, for its title, by the text's version and the
    /// engine it was read for: a tab moved to a connection of another engine reads the same
    /// text in another language (KQL or SQL) or dialect.
    title_hints: HashMap<TabId, (u64, Engine, Option<String>)>,
}

impl TabSet {
    /// No tabs yet: the state opens the first one before anything reads the set.
    pub(super) fn new() -> TabSet {
        TabSet { tabs: Vec::new(), active: 0, next_id: 1, title_hints: HashMap::new() }
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Only before the state opened its first tab.
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, QueryTab> {
        self.tabs.iter()
    }

    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, QueryTab> {
        self.tabs.iter_mut()
    }

    pub fn last(&self) -> Option<&QueryTab> {
        self.tabs.last()
    }

    /// The tab that shows.
    pub fn active(&self) -> &QueryTab {
        &self.tabs[self.active]
    }

    pub fn active_mut(&mut self) -> &mut QueryTab {
        &mut self.tabs[self.active]
    }

    /// Where the tab that shows is in the strip.
    pub fn active_index(&self) -> usize {
        self.active
    }

    /// Makes tab `id` the one that shows, if it is open, and nothing else: the state's
    /// `activate` also moves the focus and the find bar.
    fn set_active(&mut self, id: TabId) {
        if let Some(i) = self.index_of(id) {
            self.active = i;
        }
    }

    /// Where tab `id` is in the strip, if it is still open.
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id() == id)
    }

    /// The tab at place `i` of the strip.
    pub fn id_at(&self, i: usize) -> Option<TabId> {
        self.tabs.get(i).map(QueryTab::id)
    }

    /// Tab `id`, if it is still open.
    pub fn get(&self, id: TabId) -> Option<&QueryTab> {
        self.tabs.iter().find(|t| t.id() == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut QueryTab> {
        self.tabs.iter_mut().find(|t| t.id() == id)
    }

    /// A number for a new tab.
    fn new_id(&mut self) -> TabId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Adds a tab of `kind` on `conn` at the end of the strip, and gives it its number. It does
    /// not show until it is made the active one.
    fn open(&mut self, kind: TabKind, conn: Connection) -> &mut QueryTab {
        let id = self.new_id();
        self.tabs.push(QueryTab::new(id, kind, conn));
        self.tabs.last_mut().expect("just pushed")
    }

    /// Takes tab `id` out. The active tab stays the active one at its new place; when it is the
    /// one taken out, the tab that took its place shows, or the one before when it was the last.
    fn remove(&mut self, id: TabId) -> Option<QueryTab> {
        let i = self.index_of(id)?;
        let t = self.tabs.remove(i);
        if i < self.active || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        Some(t)
    }
    /// Each tab's name and connection, as the tab strip shows them: the name first, since it
    /// is what tells tabs apart. The name is the file's, "MCP" for an MCP tab, else the first
    /// table the text reads (worked out again only when the text changed), else "untitled".
    pub fn labels(&mut self) -> Vec<(String, String)> {
        let live: Vec<TabId> = self.tabs.iter().map(|t| t.id()).collect();
        self.title_hints.retain(|id, _| live.contains(id));
        let mut labels = Vec::with_capacity(self.tabs.len());
        for t in &self.tabs {
            let connection = t.connection().name.clone();
            if t.is_mcp() {
                labels.push(("MCP".to_string(), connection));
                continue;
            }
            if let Some(name) = t.file().and_then(Path::file_name) {
                labels.push((name.to_string_lossy().into_owned(), connection));
                continue;
            }
            let (version, engine) = (t.editor.field().version(), t.engine());
            let hint = match self.title_hints.get(&t.id()) {
                Some((v, e, h)) if (*v, *e) == (version, engine) => h.clone(),
                _ => {
                    let h = first_table(engine, &t.editor.text());
                    self.title_hints.insert(t.id(), (version, engine, h.clone()));
                    h
                }
            };
            labels.push((hint.unwrap_or_else(|| UNTITLED.to_string()), connection));
        }
        labels
    }
}

/// The name of a tab whose text names no table yet.
const UNTITLED: &str = "untitled";

impl Index<usize> for TabSet {
    type Output = QueryTab;

    fn index(&self, i: usize) -> &QueryTab {
        &self.tabs[i]
    }
}

impl IndexMut<usize> for TabSet {
    fn index_mut(&mut self, i: usize) -> &mut QueryTab {
        &mut self.tabs[i]
    }
}

impl<'a> IntoIterator for &'a TabSet {
    type Item = &'a QueryTab;
    type IntoIter = std::slice::Iter<'a, QueryTab>;

    fn into_iter(self) -> Self::IntoIter {
        self.tabs.iter()
    }
}

impl<'a> IntoIterator for &'a mut TabSet {
    type Item = &'a mut QueryTab;
    type IntoIter = std::slice::IterMut<'a, QueryTab>;

    fn into_iter(self) -> Self::IntoIter {
        self.tabs.iter_mut()
    }
}

impl AppState {
    /// Opens the tabs of the saved session, without connecting; whether there was one. The
    /// choices of the last export come back even without tabs.
    pub(super) fn restore_session(&mut self) -> bool {
        let Some(saved) = self.session_path.as_deref().and_then(Session::load) else { return false };
        if let Some(choices) = &saved.export {
            self.export_choices = choices.clone();
        }
        if saved.tabs.is_empty() {
            return false;
        }
        let mut lost = 0;
        // Files changed on disk since the session was saved: read again, or (with unsaved
        // changes in the tab) only said, so Ctrl+S asks before replacing them.
        let (mut reread, mut changed) = (Vec::new(), Vec::new());
        for st in &saved.tabs {
            let conn = if st.connection == LOCAL_CONNECTION_ID { Some(kvero_engine::local_connection()) } else { self.conns.get(&st.connection) };
            let conn = conn.unwrap_or_else(|| {
                lost += 1;
                kvero_engine::local_connection()
            });
            let t = self.open_tab(TabKind::User { proposed: false }, conn);
            t.editor.set_text(&st.text);
            // The file's byte order mark and line breaks, kept for saving, are as the file has
            // them now (the session does not keep them).
            let seen = crate::files::Seen { stamp: st.stamp, digest: st.digest };
            match (&st.file, st.modified) {
                // Read whatever its stamp says, which an edit can keep: the text is compared.
                (Some(f), false) => match crate::files::read_sql(f) {
                    Ok((text, format, now)) => {
                        if text != st.text {
                            t.editor.set_text(&text);
                            reread.push(crate::files::display(f));
                        }
                        t.set_file(f, format, now);
                    }
                    // Gone or unreadable: the tab keeps the text, which is now in no file.
                    Err(_) => {
                        t.set_file_modified(f.clone(), seen, crate::files::format_of(f));
                        changed.push(crate::files::display(f));
                    }
                },
                (Some(f), true) => {
                    t.set_file_modified(f.clone(), seen, crate::files::format_of(f));
                    if seen.changed(f) {
                        changed.push(crate::files::display(f));
                    }
                }
                (None, _) => {}
            }
            t.editor.field_mut().set_cursor(Pos::new(st.caret.0, st.caret.1));
            t.chart.kind = st.chart;
            t.chart.columns = st.chart_columns.clone();
            // The range as chosen; a tab without one has its profile's from its start.
            if let Some(range) = st.range {
                t.set_time_range(range);
            }
        }
        if let Some(w) = saved.sidebar {
            self.side_split.pos = w;
        }
        if let Some(h) = saved.editor {
            self.edit_split.pos = h;
        }
        self.sidebar.set_folded(&saved.folded);
        if let Some(tab) = self.tabs.id_at(saved.active.min(self.tabs.len() - 1)) {
            self.tabs.set_active(tab);
        }
        self.strip.set_active(self.tabs.active_index());
        if lost > 0 {
            let what =
                if lost == 1 { "A restored tab's connection is gone: the tab is on Local" } else { "Restored tabs whose connection is gone are on Local" };
            self.note(what, true, Instant::now());
        } else if !changed.is_empty() {
            self.note(
                format!("{} changed on disk since; the tab keeps its unsaved text, and Ctrl+S asks before replacing the file", changed.join(", ")),
                true,
                Instant::now(),
            );
        } else if !reread.is_empty() {
            self.note(format!("{} changed on disk since and was read again", reread.join(", ")), false, Instant::now());
        }
        true
    }

    /// The session as it is now.
    pub fn session(&self) -> Session {
        let tabs = self
            .tabs
            .iter()
            .filter(|t| !t.is_mcp())
            .map(|t| {
                let c = t.editor.field().cursor();
                SavedTab {
                    connection: t.connection().id.clone(),
                    text: t.editor.text(),
                    caret: (c.line, c.index),
                    file: t.file().map(Path::to_path_buf),
                    modified: t.modified(),
                    stamp: t.file_seen().and_then(|s| s.stamp),
                    digest: t.file_seen().and_then(|s| s.digest),
                    chart: t.chart().kind,
                    chart_columns: t.chart().columns,
                    range: t.time_range(),
                }
            })
            .collect();
        // MCP tabs are not kept: their position among the kept ones is the active tab's.
        let active = self.tabs.iter().take(self.tabs.active_index() + 1).filter(|t| !t.is_mcp()).count().saturating_sub(1);
        Session {
            tabs,
            active,
            sidebar: Some(self.side_split.pos),
            editor: Some(self.edit_split.pos),
            folded: self.sidebar.folded(),
            export: Some(self.export_choices.clone()),
        }
    }

    /// Writes the session file now (on exit, and when the delay after an edit is over).
    pub fn save_session(&mut self) {
        self.session_due = None;
        let Some(path) = self.session_path.clone() else { return };
        if let Err(e) = self.session().save(&path) {
            self.note(format!("The session could not be saved: {e}"), true, Instant::now());
        }
    }

    /// Something the session keeps changed: it is saved a few seconds from now.
    pub(super) fn touched(&mut self) {
        if self.session_path.is_some() {
            self.session_due = Some(Instant::now() + SESSION_DELAY);
        }
    }

    /// When the session will be saved, for tests.
    pub fn session_due(&self) -> Option<Instant> {
        self.session_due
    }

    /// Sends the `Open` (an MCP tab's `OpenMcp`) that gives tab `tab` a session on its
    /// connection, under the tab's session number.
    pub(super) fn open_session(&self, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        let (session, connection) = (t.session(), t.connection().id.clone());
        let open = match t.kind() {
            TabKind::Mcp => Command::OpenMcp { tab, session, connection },
            TabKind::User { .. } => Command::Open { tab, session, connection, connect: false },
        };
        self.send(open);
    }

    /// Opens a tab of `kind` on `conn` with its engine session (not connected yet): the one way
    /// a tab is made. It does not show until it is activated.
    pub(super) fn open_tab(&mut self, kind: TabKind, conn: Connection) -> &mut QueryTab {
        let tab = self.tabs.open(kind, conn).id();
        self.open_session(tab);
        // MCP tabs are not kept in the session.
        if kind != TabKind::Mcp {
            self.touched();
        }
        self.tabs.get_mut(tab).expect("just opened")
    }

    /// Opens a tab of the user's on `conn` and shows it, the editor taking the focus.
    pub(super) fn show_new_tab(&mut self, host: &mut dyn Host, conn: Connection) -> TabId {
        let tab = self.open_tab(TabKind::User { proposed: false }, conn).id();
        self.show_editor(host, tab);
        tab
    }

    /// Shows tab `tab` with its editor taking the focus (a tab just opened, a file or a request
    /// to edit put into it). The find bar closes, as on any switch: it belongs to the editor it
    /// searched.
    pub(super) fn show_editor(&mut self, host: &mut dyn Host, tab: TabId) {
        self.focus = Focus::Editor;
        self.activate(host, tab);
    }

    /// Shows the tab at place `i` of the strip (a click on it, Ctrl+1…9), as
    /// [`AppState::activate`].
    pub(super) fn activate_at(&mut self, host: &mut dyn Host, i: usize) {
        if let Some(tab) = self.tabs.id_at(i) {
            self.activate(host, tab);
        }
    }

    /// Shows tab `tab`. The focus stays where it was asked for: on results that have nothing
    /// to focus, the editor has the keyboard in their place ([`AppState::focus_in_use`]). The
    /// find bar closes on a switch, and its focus goes to the editor.
    pub(super) fn activate(&mut self, host: &mut dyn Host, tab: TabId) {
        let Some(i) = self.tabs.index_of(tab) else { return };
        if i != self.tabs.active_index() {
            // The find bar belongs to the editor it searched.
            self.find = None;
        }
        self.tabs.set_active(tab);
        self.strip.set_active(i);
        self.tabs.active_mut().seen();
        if self.focus == Focus::Find && self.find.is_none() {
            self.focus = Focus::Editor;
        }
        self.reconcile_focus(host);
    }

    pub(super) fn new_tab(&mut self, host: &mut dyn Host) {
        let conn = self.tabs.active().connection().clone();
        self.show_new_tab(host, conn);
    }

    /// Closes tab `tab` without asking ([`AppState::request_close`] asks first).
    pub(super) fn close_tab(&mut self, host: &mut dyn Host, tab: TabId) {
        let was_active = self.tabs.active().id() == tab;
        let Some(t) = self.tabs.remove(tab) else { return };
        self.send(Command::Close { tab });
        self.mcp_tab_closed(tab);
        self.commits.retain(|c| c.tab != tab);
        self.touched();
        if !self.tabs.iter().any(|t| !t.is_mcp()) {
            // The window always has a tab of the user's: a fresh one keeps the connection. It
            // shows in place of the closed tab, not an MCP tab beside it; a tab that was showing
            // stays.
            let fresh = self.open_tab(TabKind::User { proposed: false }, t.connection().clone()).id();
            if was_active {
                self.tabs.set_active(fresh);
            }
        }
        if was_active {
            // The find bar belongs to the editor it searched, which is gone.
            self.find = None;
        }
        self.show_editor(host, self.tabs.active().id());
    }

    /// The tab works on `conn` from now on; its session is replaced. An open transaction is
    /// asked about first.
    fn switch_connection(&mut self, host: &mut dyn Host, tab: TabId, conn: Connection) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.is_mcp() {
            // An MCP tab belongs to its connection: the switch opens a tab of the user's.
            self.show_new_tab(host, conn);
            return;
        }
        if t.connection().id == conn.id {
            self.set_focus(host, Focus::Editor);
            return;
        }
        if t.tx() != TxState::Idle {
            let then = AfterTx::Switch { tab, connection: conn.id.clone() };
            return self.ask_transaction(host, then);
        }
        self.switch_now(host, tab, conn);
    }

    pub(super) fn switch_now(&mut self, host: &mut dyn Host, tab: TabId, conn: Connection) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        t.switch_to(conn);
        self.open_session(tab);
        self.touched();
        self.set_focus(host, Focus::Editor);
    }

    /// Closes tab `tab`, asking first about an open transaction, then when its text would be
    /// lost ([`QueryTab::would_lose_text`]).
    pub(super) fn request_close(&mut self, host: &mut dyn Host, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.tx() != TxState::Idle {
            return self.ask_transaction(host, AfterTx::Close(tab));
        }
        self.close_unless_text(host, tab);
    }

    /// Closes tab `tab`, asking first when its text is neither in its file nor in the history.
    pub(super) fn close_unless_text(&mut self, host: &mut dyn Host, tab: TabId) {
        if !self.tabs.get(tab).is_some_and(QueryTab::would_lose_text) || self.history_holds_text(tab) {
            return self.close_tab(host, tab);
        }
        let Some(t) = self.tabs.get(tab) else { return };
        let dialog = match t.file().and_then(Path::file_name) {
            Some(name) => confirmation(
                &format!("Close {} without saving?", name.to_string_lossy()),
                "The changes since it was last saved are lost. Ctrl+S saves them.",
                "Close without saving",
                ButtonKind::Destructive,
            ),
            None => confirmation(
                "Close this tab and its text?",
                "The text, or some of it as it is now, is in neither the history nor a file. Ctrl+S saves it to a file.",
                "Close",
                ButtonKind::Destructive,
            ),
        };
        self.ask(host, dialog, Confirm::CloseTab(tab));
    }

    /// Whether the history file holds all of untitled tab `tab`'s text as it is now. The file is
    /// the one to ask, not the tab nor the saved session: it is capped by age and size and
    /// pruned whenever a handle opens it, so what the tab ran may be gone, and text that ran
    /// before the app was started again, or came from the history, is there though the tab does
    /// not know it. It is asked by the hashes of the tab's own runs, and failing those by the
    /// hashes of its texts, which it looks up in its index whatever connection they ran on and
    /// however long ago; no entry is read. The entries recorded before the file kept those hashes are read as before: the
    /// last ones of the tab's connection.
    fn history_holds_text(&mut self, tab: TabId) -> bool {
        let Some(path) = self.history_path.as_deref() else { return false };
        if self.history.is_none() {
            self.history = History::open(path, HistoryLimits::default()).ok();
        }
        let (Some(h), Some(t)) = (&self.history, self.tabs.get(tab)) else { return false };
        // What the tab's own runs cover holds while the file has every one of them: one lookup
        // a run, the common case of a tab whose text all ran.
        if let Some(runs) = t.held_by_own_runs()
            && h.holding(&runs).is_ok_and(|found| found.len() == runs.len())
        {
            return true;
        }
        // A history that cannot be read holds nothing the tab could count on.
        let Ok(found) = h.holding(&t.wanted_hashes()) else { return false };
        if t.history_holds_text(found.iter().copied(), []) {
            return true;
        }
        let Ok(older) = h.unhashed(&t.connection().id, HISTORY_LOOKED_AT) else { return false };
        !older.is_empty() && t.history_holds_text(found, older.iter().map(String::as_str))
    }

    pub(super) fn open_connection(&mut self, host: &mut dyn Host, id: &str, new_tab: bool) {
        let Some(conn) = self.conns.get(id) else { return };
        self.conns.touch(id);
        if new_tab {
            self.show_new_tab(host, conn);
        } else {
            self.switch_connection(host, self.tabs.active().id(), conn);
        }
    }

    /// A Local tab: the active one if it is Local, else a new one.
    pub(super) fn local_tab(&mut self, host: &mut dyn Host) -> TabId {
        let t = self.tabs.active();
        if t.connection().id == LOCAL_CONNECTION_ID {
            return t.id();
        }
        self.show_new_tab(host, kvero_engine::local_connection())
    }
    /// The tab strip's labels: each tab's name and connection ([`TabSet::labels`]).
    pub(super) fn tab_labels(&mut self) -> Vec<(String, String)> {
        self.tabs.labels()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An untitled tab's name is read again when the tab moves to a connection of another
    /// engine, whose language reads the same text otherwise, though the text did not change.
    #[test]
    fn a_title_follows_the_engine() {
        let mut set = TabSet::new();
        let id = set.open(TabKind::User { proposed: false }, Connection::new(Engine::Mysql)).id();
        set.get_mut(id).unwrap().editor.set_text("AppRequests | take 5");
        assert_eq!(set.labels()[0].0, UNTITLED);
        set.get_mut(id).unwrap().switch_to(Connection::new(Engine::AzureLogs));
        assert_eq!(set.labels()[0].0, "AppRequests");
    }
}

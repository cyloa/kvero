//! The tabs: the [`TabSet`] that holds them, opening, choosing, moving, closing and switching
//! them to another connection, the saved session they are restored from, the titles of the tab
//! strip, and the closed tabs kept to be reopened. What the strip's menu does to a tab (rename,
//! duplicate, close several at once) is in `tab_menu`.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};
use std::path::Path;
use std::time::Instant;

use kvero_core::config::Connection;
use kvero_core::driver::Engine;
use kvero_core::query::first_table;
use kvero_engine::{Command, LOCAL_CONNECTION_ID, TabId, TxState};
use kvero_ui::widgets::textfield::Pos;
use kvero_ui::widgets::{ButtonKind, Host};

use crate::keymap::Focus;
use crate::session::{SavedTab, Session};
use crate::tab::{QueryTab, TabKind};

use super::modal::confirmation;
use super::transactions::AfterTx;
use super::{AppState, Confirm};

/// The history entries from before the file kept the hashes of the texts that a close looks
/// through for a tab's text, newest first: as many as Ctrl+R ranks. Text that ran only before
/// them is asked about.
const HISTORY_LOOKED_AT: usize = 2000;

/// How many closed tabs are kept to be reopened (Ctrl+Shift+T), the latest first.
const CLOSED_KEPT: usize = 20;

/// Where a new tab goes in the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// After the last tab: the tabs of the saved session, and those an MCP client opens, which
    /// do not push in among the user's.
    End,
    /// Right after the tab that shows: a tab the user opens.
    Beside,
    /// At place `.0`, or at the end when there are fewer tabs: a closed tab reopened where it
    /// was, a copy right after the tab it copies.
    At(usize),
}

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
    /// The user's tabs closed in this run of the app, as the session would keep them, with the
    /// place each was at; the latest last. Only in memory: the session file keeps open tabs.
    closed: Vec<(SavedTab, usize)>,
}

impl TabSet {
    /// No tabs yet: the state opens the first one before anything reads the set.
    pub(super) fn new() -> TabSet {
        TabSet { tabs: Vec::new(), active: 0, next_id: 1, title_hints: HashMap::new(), closed: Vec::new() }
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

    /// Adds a tab of `kind` on `conn` where `place` says, and gives it its number. It does not
    /// show until it is made the active one; the tab that shows stays the one that shows.
    fn open(&mut self, kind: TabKind, conn: Connection, place: Place) -> &mut QueryTab {
        let id = self.new_id();
        let n = self.tabs.len();
        let at = match place {
            Place::End => n,
            Place::Beside => (self.active + 1).min(n),
            Place::At(i) => i.min(n),
        };
        self.tabs.insert(at, QueryTab::new(id, kind, conn));
        if n > 0 && at <= self.active {
            self.active += 1;
        }
        &mut self.tabs[at]
    }

    /// Moves the tab at place `from` to place `to`, the tabs between moving up one; the tab
    /// that shows stays the one that shows. Whether it moved.
    fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let n = self.tabs.len();
        if from >= n || to >= n || from == to {
            return false;
        }
        let shown = self.tabs[self.active].id();
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = self.index_of(shown).unwrap_or(0);
        true
    }

    /// Keeps closed tab `saved`, which was at place `at`, to be reopened; past
    /// [`CLOSED_KEPT`] the one closed longest ago goes.
    fn keep_closed(&mut self, saved: SavedTab, at: usize) {
        if self.closed.len() == CLOSED_KEPT {
            self.closed.remove(0);
        }
        self.closed.push((saved, at));
    }

    /// The tab closed last, taken out of those kept, with the place it was at.
    fn take_closed(&mut self) -> Option<(SavedTab, usize)> {
        self.closed.pop()
    }

    /// How many closed tabs can be reopened.
    pub fn closed_count(&self) -> usize {
        self.closed.len()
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
    /// is what tells tabs apart. The name is the one the user gave the tab, else the one worked
    /// out for it ([`TabSet::automatic_name`]).
    pub fn labels(&mut self) -> Vec<(String, String)> {
        let live: Vec<TabId> = self.tabs.iter().map(|t| t.id()).collect();
        self.title_hints.retain(|id, _| live.contains(id));
        let mut labels = Vec::with_capacity(self.tabs.len());
        for i in 0..self.tabs.len() {
            let connection = self.tabs[i].connection().name.clone();
            let name = match self.tabs[i].name() {
                Some(name) => name.to_string(),
                None => self.automatic_name(i),
            };
            labels.push((name, connection));
        }
        labels
    }

    /// The name the strip works out for the tab at place `i` when the user gave it none: the
    /// file's, "MCP" for an MCP tab, else the first table the text reads (worked out again only
    /// when the text changed), else "untitled".
    pub(super) fn automatic_name(&mut self, i: usize) -> String {
        let t = &self.tabs[i];
        if t.is_mcp() {
            return "MCP".to_string();
        }
        if let Some(name) = t.file().and_then(Path::file_name) {
            return name.to_string_lossy().into_owned();
        }
        let (id, version, engine) = (t.id(), t.editor.field().version(), t.engine());
        let hint = match self.title_hints.get(&id) {
            Some((v, e, h)) if (*v, *e) == (version, engine) => h.clone(),
            _ => {
                let h = first_table(engine, &t.editor.text());
                self.title_hints.insert(id, (version, engine, h.clone()));
                h
            }
        };
        hint.unwrap_or_else(|| UNTITLED.to_string())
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

/// What restoring a saved tab found besides the tab: its connection gone (the tab is on Local),
/// or its file changed on disk since, and read again or (under unsaved text) only noticed.
#[derive(Default)]
struct Restored {
    lost: bool,
    reread: Option<String>,
    changed: Option<String>,
}

/// Tab `t` as the session keeps it, and as a closed tab is kept to be reopened.
fn saved_tab(t: &QueryTab) -> SavedTab {
    let c = t.editor.field().cursor();
    SavedTab {
        connection: t.connection().id.clone(),
        name: t.name().map(str::to_string),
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
}

/// Whether closed tab `t` is worth reopening: it holds text, a file or a name. An empty tab is
/// not kept, so Ctrl+Shift+T does not bring back the blank ones first.
fn worth_reopening(t: &QueryTab) -> bool {
    !t.is_mcp() && (!t.editor.text().trim().is_empty() || t.file().is_some() || t.name().is_some())
}

/// Whether tab `t` of the user's holds nothing and did nothing yet: the empty tab the window
/// opens when its last one closes, which a tab reopened takes the place of.
fn untouched(t: &QueryTab) -> bool {
    !t.is_mcp() && !worth_reopening(t) && !t.busy() && t.tx() == TxState::Idle && t.current_result().is_none()
}

impl AppState {
    /// Opens the tabs of the saved session, without connecting; whether there was one. The
    /// choices of the last export come back even without tabs.
    pub(super) fn restore_session(&mut self) -> bool {
        let Some(saved) = self.session_file.load() else { return false };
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
            let (_, found) = self.restore_tab(st, Place::End);
            lost += usize::from(found.lost);
            reread.extend(found.reread);
            changed.extend(found.changed);
        }
        if let Some(w) = saved.sidebar {
            self.panes.side_split.pos = w;
        }
        if let Some(h) = saved.editor {
            self.panes.edit_split.pos = h;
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

    /// Opens a tab of the user's at `place` as `st` saved it, without connecting: on its
    /// connection (on Local when that is gone), with its text, file, caret, name, chart and time
    /// range. A file the tab held no unsaved changes of is read again, as it may have changed
    /// on disk since; one with unsaved changes keeps the tab's text, and Ctrl+S asks before
    /// replacing it if it changed.
    fn restore_tab(&mut self, st: &SavedTab, place: Place) -> (TabId, Restored) {
        let mut found = Restored::default();
        let conn = if st.connection == LOCAL_CONNECTION_ID { Some(kvero_engine::local_connection()) } else { self.conns.get(&st.connection) };
        let conn = conn.unwrap_or_else(|| {
            found.lost = true;
            kvero_engine::local_connection()
        });
        let t = self.open_tab(TabKind::User { proposed: false }, conn, place);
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
                        found.reread = Some(crate::files::display(f));
                    }
                    t.set_file(f, format, now);
                }
                // Gone or unreadable: the tab keeps the text, which is now in no file.
                Err(_) => {
                    t.set_file_modified(f.clone(), seen, crate::files::format_of(f));
                    found.changed = Some(crate::files::display(f));
                }
            },
            (Some(f), true) => {
                t.set_file_modified(f.clone(), seen, crate::files::format_of(f));
                if seen.changed(f) {
                    found.changed = Some(crate::files::display(f));
                }
            }
            (None, _) => {}
        }
        t.editor.field_mut().set_cursor(Pos::new(st.caret.0, st.caret.1));
        t.set_name(st.name.as_deref());
        t.chart.kind = st.chart;
        t.chart.columns = st.chart_columns.clone();
        // The range as chosen; a tab without one has its profile's from its start.
        if let Some(range) = st.range {
            t.set_time_range(range);
        }
        (t.id(), found)
    }

    /// The session as it is now.
    pub fn session(&self) -> Session {
        let tabs = self.tabs.iter().filter(|t| !t.is_mcp()).map(saved_tab).collect();
        // MCP tabs are not kept: their position among the kept ones is the active tab's.
        let active = self.tabs.iter().take(self.tabs.active_index() + 1).filter(|t| !t.is_mcp()).count().saturating_sub(1);
        Session {
            tabs,
            active,
            sidebar: Some(self.panes.side_split.pos),
            editor: Some(self.panes.edit_split.pos),
            folded: self.sidebar.folded(),
            export: Some(self.export_choices.clone()),
        }
    }

    /// Writes the session file now (on exit, and when the delay after an edit is over).
    pub fn save_session(&mut self) {
        let Some(path) = self.session_file.saving() else { return };
        if let Err(e) = self.session().save(&path) {
            self.note(format!("The session could not be saved: {e}"), true, Instant::now());
        }
    }

    /// Something the session keeps changed: it is saved a few seconds from now.
    pub(super) fn touched(&mut self) {
        self.session_file.touched(Instant::now());
    }

    /// When the session will be saved, for tests.
    pub fn session_due(&self) -> Option<Instant> {
        self.session_file.due()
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

    /// Opens a tab of `kind` on `conn` at `place` with its engine session (not connected yet):
    /// the one way a tab is made. It does not show until it is activated.
    pub(super) fn open_tab(&mut self, kind: TabKind, conn: Connection, place: Place) -> &mut QueryTab {
        let tab = self.tabs.open(kind, conn, place).id();
        self.open_session(tab);
        // MCP tabs are not kept in the session.
        if kind != TabKind::Mcp {
            self.touched();
        }
        self.tabs.get_mut(tab).expect("just opened")
    }

    /// Opens a tab of the user's on `conn` right after the one that shows, and shows it, the
    /// editor taking the focus.
    pub(super) fn show_new_tab(&mut self, host: &mut dyn Host, conn: Connection) -> TabId {
        let tab = self.open_tab(TabKind::User { proposed: false }, conn, Place::Beside).id();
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

    /// Closes tab `tab` without asking ([`AppState::request_close`] asks first). A tab of the
    /// user's that holds something is kept to be reopened (Ctrl+Shift+T), and its name typed in
    /// place, if it was, is given up.
    pub(super) fn close_tab(&mut self, host: &mut dyn Host, tab: TabId) {
        let was_active = self.tabs.active().id() == tab;
        let Some(at) = self.tabs.index_of(tab) else { return };
        let Some(t) = self.tabs.remove(tab) else { return };
        if worth_reopening(&t) {
            self.tabs.keep_closed(saved_tab(&t), at);
        }
        self.send(Command::Close { tab });
        self.mcp_tab_closed(tab);
        self.commits.tab_closed(tab);
        self.touched();
        if !self.tabs.iter().any(|t| !t.is_mcp()) {
            // The window always has a tab of the user's: a fresh one keeps the connection. It
            // shows in place of the closed tab, not an MCP tab beside it; a tab that was showing
            // stays.
            let fresh = self.open_tab(TabKind::User { proposed: false }, t.connection().clone(), Place::End).id();
            if was_active {
                self.tabs.set_active(fresh);
            }
        }
        // Only now: giving up the field hands the keyboard back, to a tab that has to be there.
        self.drop_rename(host, tab);
        if was_active {
            // The find bar belongs to the editor it searched, which is gone.
            self.find = None;
        }
        self.show_editor(host, self.tabs.active().id());
    }

    /// Ctrl+Shift+T: the tab closed last opens again where it was, with its text, file, caret,
    /// name, chart and time range, and shows. It gets a new session: what the old one held
    /// (results, temporary tables, settings, a transaction) went with it, which the status bar
    /// says. A file another tab has open by now shows in that tab, or, with changes the closed
    /// tab held, the tab comes back without it, so two tabs never write one file. The empty tab
    /// that took the place of the last one closed gives way to it.
    pub(super) fn reopen_closed(&mut self, host: &mut dyn Host, now: Instant) {
        let Some((mut st, at)) = self.tabs.take_closed() else {
            // Ctrl+Shift+T was the time range's key until the tabs took it.
            let what = if self.tabs.active().time_range().is_some() {
                "No closed tab to reopen. The list of time ranges is on Ctrl+Shift+D"
            } else {
                "No closed tab to reopen"
            };
            return self.note(what, false, now);
        };
        let mut unfiled = None;
        if let Some(f) = st.file.clone()
            && let Some(open) = self.tabs.iter().find(|t| t.file() == Some(f.as_path())).map(QueryTab::id)
        {
            if !st.modified {
                self.show_editor(host, open);
                return self.note(format!("{} is open already", crate::files::display(&f)), false, now);
            }
            (st.file, st.stamp, st.digest, st.modified) = (None, None, None, false);
            unfiled = Some(crate::files::display(&f));
        }
        let lone = (self.tabs.len() == 1 && untouched(self.tabs.active())).then(|| self.tabs.active().id());
        let (tab, found) = self.restore_tab(&st, Place::At(at));
        self.show_editor(host, tab);
        if let Some(lone) = lone {
            self.close_tab(host, lone);
        }
        let title = self.tab_label(tab).unwrap_or_default();
        let (what, warn) = if found.lost {
            (format!("Reopened {title}: its connection is gone, so the tab is on Local"), true)
        } else if let Some(f) = unfiled {
            (format!("Reopened {title} without its file: {f} is open in another tab"), true)
        } else if let Some(f) = found.changed {
            (format!("Reopened {title}: {f} changed on disk since, and Ctrl+S asks before replacing it"), true)
        } else if let Some(f) = found.reread {
            (format!("Reopened {title}: {f} changed on disk since and was read again"), false)
        } else {
            (format!("Reopened {title} on a new session"), false)
        };
        self.note(what, warn, now);
    }

    /// Moves the tab at place `from` to place `to` (a drag in the strip, Ctrl+Shift+PageUp and
    /// PageDown); the session keeps the order.
    pub(super) fn move_tab(&mut self, from: usize, to: usize) {
        if self.tabs.move_tab(from, to) {
            self.strip.set_active(self.tabs.active_index());
            self.touched();
        }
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
    /// The question names a tab that does not show (its × or its menu), and points to Ctrl+S
    /// only for the one that does, which Ctrl+S would save.
    pub(super) fn close_unless_text(&mut self, host: &mut dyn Host, tab: TabId) {
        if !self.tabs.get(tab).is_some_and(QueryTab::would_lose_text) || self.history_holds_text(tab) {
            return self.close_tab(host, tab);
        }
        let shown = self.tabs.active().id() == tab;
        let label = self.tab_label(tab).unwrap_or_default();
        let Some(t) = self.tabs.get(tab) else { return };
        let dialog = match t.file().and_then(Path::file_name) {
            Some(name) => confirmation(
                &format!("Close {} without saving?", name.to_string_lossy()),
                if shown { "The changes since it was last saved are lost. Ctrl+S saves them." } else { "The changes since it was last saved are lost." },
                "Close without saving",
                ButtonKind::Destructive,
            ),
            None => confirmation(
                &if shown { "Close this tab and its text?".to_string() } else { format!("Close {label} and its text?") },
                if shown {
                    "The text, or some of it as it is now, is in neither the history nor a file. Ctrl+S saves it to a file."
                } else {
                    "The text, or some of it as it is now, is in neither the history nor a file."
                },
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
    pub(super) fn history_holds_text(&mut self, tab: TabId) -> bool {
        let (Some(h), Some(t)) = (self.history.handle(), self.tabs.get(tab)) else { return false };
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
        let id = set.open(TabKind::User { proposed: false }, Connection::new(Engine::Mysql), Place::End).id();
        set.get_mut(id).unwrap().editor.set_text("AppRequests | take 5");
        assert_eq!(set.labels()[0].0, UNTITLED);
        set.get_mut(id).unwrap().switch_to(Connection::new(Engine::AzureLogs));
        assert_eq!(set.labels()[0].0, "AppRequests");
    }

    /// The ids of the tabs in strip order, and the one that shows.
    fn order(set: &TabSet) -> (Vec<TabId>, TabId) {
        (set.iter().map(QueryTab::id).collect(), set.active().id())
    }

    /// A tab the user opens goes right after the one that shows, one an MCP client opens at the
    /// end, a reopened one where it was; the tab that shows stays the one that shows, also as
    /// tabs move.
    #[test]
    fn where_tabs_go_and_move() {
        let mut set = TabSet::new();
        let open = |set: &mut TabSet, place| set.open(TabKind::User { proposed: false }, Connection::new(Engine::Sqlite), place).id();
        let a = open(&mut set, Place::End);
        let b = open(&mut set, Place::End);
        let c = open(&mut set, Place::End);
        set.set_active(a);
        let d = open(&mut set, Place::Beside);
        assert_eq!(order(&set), (vec![a, d, b, c], a));
        let e = open(&mut set, Place::At(0));
        assert_eq!(order(&set), (vec![e, a, d, b, c], a), "one opened before it moves the one that shows along");
        let f = open(&mut set, Place::At(99));
        assert_eq!(order(&set), (vec![e, a, d, b, c, f], a));
        assert!(set.move_tab(1, 4));
        assert_eq!(order(&set), (vec![e, d, b, c, a, f], a));
        assert!(set.move_tab(5, 0));
        assert_eq!(order(&set), (vec![f, e, d, b, c, a], a));
        assert!(!set.move_tab(5, 6) && !set.move_tab(2, 2), "past the end, or nowhere");
    }

    /// A name the user gave wins over the one worked out; blanks give the worked-out one back.
    #[test]
    fn a_given_name_wins() {
        let mut set = TabSet::new();
        let id = set.open(TabKind::User { proposed: false }, Connection::new(Engine::Sqlite), Place::End).id();
        set.get_mut(id).unwrap().editor.set_text("SELECT * FROM orders");
        assert_eq!(set.labels()[0].0, "orders");
        set.get_mut(id).unwrap().set_name(Some("  Monthly\n report "));
        assert_eq!(set.labels()[0].0, "Monthly report", "on one line, without the spaces around it");
        assert_eq!(set.automatic_name(0), "orders");
        set.get_mut(id).unwrap().set_name(Some("  "));
        assert_eq!(set.labels()[0].0, "orders");
    }

    /// Closed tabs are kept the latest last, and the oldest goes past the limit.
    #[test]
    fn closed_tabs_are_kept_up_to_a_limit() {
        let mut set = TabSet::new();
        for i in 0..CLOSED_KEPT + 2 {
            set.keep_closed(SavedTab { text: i.to_string(), ..SavedTab::default() }, i);
        }
        assert_eq!(set.closed_count(), CLOSED_KEPT);
        assert_eq!(set.take_closed().map(|(t, at)| (t.text, at)), Some(((CLOSED_KEPT + 1).to_string(), CLOSED_KEPT + 1)));
        while set.take_closed().is_some_and(|(t, _)| t.text != "2") {}
        assert_eq!(set.closed_count(), 0, "the first two went");
    }
}

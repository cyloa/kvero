//! The tabs: the [`TabSet`] that holds them, opening, choosing, moving, pinning, closing and
//! switching them to another connection, the saved session they are restored from, the titles
//! of the tab strip, and the closed tabs kept to be reopened. What the strip's menu does to a
//! tab (rename, duplicate, close several at once) is in `tab_menu`.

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
use crate::session::{ClosedTab, SavedTab, Session};
use crate::tab::{KeptOutput, QueryTab, TabKind};

use super::config::target_changed;
use super::modal::{confirmation, unsaved_question};
use super::transactions::AfterTx;
use super::{AppState, Confirm, Modal};

/// The history entries from before the file kept the hashes of the texts that a close looks
/// through for a tab's text, newest first: as many as Ctrl+R ranks. Text that ran only before
/// them is asked about.
const HISTORY_LOOKED_AT: usize = 2000;

/// How many closed tabs are kept to be reopened (Ctrl+Shift+T), the latest first.
pub(super) const CLOSED_KEPT: usize = 20;

/// A closed tab kept to be reopened: as the session keeps it, the place it was at, the close it
/// went with (tabs closed at once share one, and come back at once), whether it showed, and,
/// for a while, what it showed of its runs.
pub(super) struct Closed {
    saved: SavedTab,
    at: usize,
    batch: u64,
    shown: bool,
    /// Only in memory, and only while the results of the closed tabs kept take no more than
    /// the memory budget, the latest first.
    output: Option<KeptOutput>,
}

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
/// and only here, as they are opened. The pinned tabs are always the first ones.
pub struct TabSet {
    tabs: Vec<QueryTab>,
    active: usize,
    /// The number the next tab gets; they rise, and are never used again.
    next_id: TabId,
    /// What an untitled tab's text reads from, for its title, by the text's version and the
    /// engine it was read for: a tab moved to a connection of another engine reads the same
    /// text in another language (KQL or SQL) or dialect.
    title_hints: HashMap<TabId, (u64, Engine, Option<String>)>,
    /// The user's tabs closed lately, the latest last; the session keeps them too.
    closed: Vec<Closed>,
    /// The number of the next close, and the one tabs closing now share, if several close at
    /// once.
    next_batch: u64,
    batch: Option<u64>,
    /// The empty tab the window was given when it had none of the user's (at the start, or
    /// once the last closed), until another tab opens: tabs reopened into it replace it. An
    /// empty tab the user kept stays.
    filler: Option<TabId>,
}

impl TabSet {
    /// The connections a tab has a session on, and Local, which needs none: their dot is filled
    /// wherever a connection is listed, and the others' hollow.
    pub fn live(&self) -> Vec<&str> {
        let on = self.iter().filter(|t| t.live()).map(|t| t.connection().id.as_str());
        std::iter::once(LOCAL_CONNECTION_ID).chain(on).collect()
    }

    /// No tabs yet: the state opens the first one before anything reads the set.
    pub(super) fn new() -> TabSet {
        TabSet { tabs: Vec::new(), active: 0, next_id: 1, title_hints: HashMap::new(), closed: Vec::new(), next_batch: 1, batch: None, filler: None }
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

    /// Adds a tab of `kind` on `conn` where `place` says, but after the pinned ones, and gives
    /// it its number. It does not show until it is made the active one; the tab that shows
    /// stays the one that shows.
    fn open(&mut self, kind: TabKind, conn: Connection, place: Place) -> &mut QueryTab {
        let id = self.new_id();
        let n = self.tabs.len();
        let at = match place {
            Place::End => n,
            Place::Beside => (self.active + 1).min(n),
            Place::At(i) => i.min(n),
        }
        .max(self.pinned_count());
        self.tabs.insert(at, QueryTab::new(id, kind, conn));
        if n > 0 && at <= self.active {
            self.active += 1;
        }
        &mut self.tabs[at]
    }

    /// How many tabs are pinned: the first ones.
    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned()).count()
    }

    /// Moves the tab at place `from` to place `to`, the tabs between moving up one, a pinned
    /// tab no further than the pinned ones and another no further than those; the tab that
    /// shows stays the one that shows. Whether it moved.
    fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let (n, p) = (self.tabs.len(), self.pinned_count());
        if from >= n || to >= n {
            return false;
        }
        let to = if from < p { to.min(p - 1) } else { to.max(p) };
        if from == to {
            return false;
        }
        let shown = self.tabs[self.active].id();
        let t = self.tabs.remove(from);
        self.tabs.insert(to, t);
        self.active = self.index_of(shown).unwrap_or(0);
        true
    }

    /// Pins tab `id`, or unpins it: a tab pinned goes after the pinned ones, a tab unpinned
    /// before the others. The tab that shows stays the one that shows. Whether it changed.
    fn set_pinned(&mut self, id: TabId, on: bool) -> bool {
        let Some(i) = self.index_of(id).filter(|&i| self.tabs[i].pinned() != on && !self.tabs[i].is_mcp()) else { return false };
        let shown = self.tabs[self.active].id();
        let mut t = self.tabs.remove(i);
        t.set_pinned(on);
        let p = self.pinned_count();
        self.tabs.insert(p, t);
        self.active = self.index_of(shown).unwrap_or(0);
        true
    }

    /// Tabs closed from now on until [`TabSet::end_batch`] come back at once.
    pub(super) fn begin_batch(&mut self) {
        self.batch = Some(self.next_batch);
        self.next_batch += 1;
    }

    pub(super) fn end_batch(&mut self) {
        self.batch = None;
    }

    /// Keeps closed tab `saved`, which was at place `at` and showed or not, to be reopened,
    /// with what it showed of its runs, if anything; past [`CLOSED_KEPT`] the one closed
    /// longest ago goes. The results kept take no more than `budget` bytes: the latest closed
    /// keep theirs first, and results that do not fit beside those are not kept.
    fn keep_closed(&mut self, saved: SavedTab, at: usize, shown: bool, output: Option<KeptOutput>, budget: u64) {
        if self.closed.len() == CLOSED_KEPT {
            self.closed.remove(0);
        }
        let batch = self.batch.unwrap_or_else(|| {
            self.next_batch += 1;
            self.next_batch - 1
        });
        self.closed.push(Closed { saved, at, batch, shown, output });
        let sizes: Vec<u64> = self.closed.iter().rev().map(|c| c.output.as_ref().map_or(0, KeptOutput::bytes)).collect();
        for (c, keep) in self.closed.iter_mut().rev().zip(within_budget(sizes, budget)) {
            if !keep {
                c.output = None;
            }
        }
    }

    /// The tabs closed last, at once, taken out of those kept: the one closed last first.
    fn take_closed(&mut self) -> Vec<Closed> {
        let Some(batch) = self.closed.last().map(|c| c.batch) else { return Vec::new() };
        let mut taken = Vec::new();
        while self.closed.last().is_some_and(|c| c.batch == batch) {
            taken.extend(self.closed.pop());
        }
        taken
    }

    /// How many closed tabs can be reopened, and how many of them the next reopen brings back.
    pub fn closed_count(&self) -> (usize, usize) {
        let last = self.closed.last().map(|c| c.batch);
        (self.closed.len(), self.closed.iter().rev().take_while(|c| Some(c.batch) == last).count())
    }

    /// The connections of the closed tabs that can be reopened.
    pub(super) fn closed_connections(&self) -> impl Iterator<Item = &str> {
        self.closed.iter().map(|c| c.saved.connection.as_str())
    }

    /// The closed tabs as the session keeps them: without their results.
    fn closed_saved(&self) -> Vec<ClosedTab> {
        self.closed.iter().map(|c| ClosedTab { tab: c.saved.clone(), at: c.at, batch: c.batch, shown: c.shown }).collect()
    }

    /// The closed tabs of the saved session, kept to be reopened.
    fn restore_closed(&mut self, closed: Vec<ClosedTab>) {
        let skip = closed.len().saturating_sub(CLOSED_KEPT);
        self.closed = closed.into_iter().skip(skip).map(|c| Closed { saved: c.tab, at: c.at, batch: c.batch, shown: c.shown, output: None }).collect();
        self.next_batch = self.closed.iter().map(|c| c.batch.saturating_add(1)).max().unwrap_or(1).max(self.next_batch);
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
            let name = match (self.tabs[i].name(), self.tabs[i].page()) {
                (Some(name), _) => name.to_string(),
                (None, Some(page)) => page.title(),
                (None, None) => self.automatic_name(i),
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

/// A closed tab opened again ([`AppState::reopen_one`]): the tab, what to say of it beyond its
/// being back, and whether its results came back; or the tab that has its file open by now.
enum Reopened {
    Tab { tab: TabId, what: Option<(String, bool)>, results: bool },
    OpenAlready { tab: TabId, what: String },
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
        pinned: t.pinned(),
        page: t.page().map(|p| crate::session::SavedPage {
            name: p.of().name.clone(),
            database: p.of().database.clone(),
            span: Some(p.ask().span),
            measure: Some(p.ask().measure),
            window: p.ask().window,
            query: p.chosen(),
            pane: Some(p.pane()),
        }),
    }
}

/// Which closed tabs keep their results within `budget` bytes together, given the size of each
/// tab's results from the tab closed last back: the latest closed first, then each older one
/// whose results still fit beside those. Results larger than the budget are not kept, and leave
/// the room to older ones.
fn within_budget(sizes: impl IntoIterator<Item = u64>, budget: u64) -> Vec<bool> {
    let mut held = 0u64;
    sizes
        .into_iter()
        .map(|bytes| {
            let fits = held + bytes <= budget;
            if fits {
                held += bytes;
            }
            fits
        })
        .collect()
}

/// Whether closed tab `t` is worth reopening: it holds text, a file or a name, was pinned, or
/// is a Query Store page.
/// An empty tab is not kept, so Ctrl+Shift+T does not bring back the blank ones first.
pub(super) fn worth_reopening(t: &QueryTab) -> bool {
    !t.is_mcp() && (!t.editor.text().trim().is_empty() || t.file().is_some() || t.name().is_some() || t.pinned() || t.page().is_some())
}

/// Whether tab `t` of the user's holds nothing and did nothing yet: the empty tab the window
/// opens when its last one closes, which a tab reopened takes the place of.
fn untouched(t: &QueryTab) -> bool {
    !t.is_mcp() && !worth_reopening(t) && !t.busy() && t.tx() == TxState::Idle && t.current_result().is_none()
}

impl AppState {
    /// Takes the lone tab the window starts with, if it holds nothing, for a filler: tabs
    /// reopened into it replace it.
    pub(super) fn starting_filler(&mut self) {
        let t = self.tabs.active();
        self.tabs.filler = (self.tabs.len() == 1 && untouched(t)).then(|| t.id());
    }

    /// Opens the tabs of the saved session, without connecting; whether there was one. The
    /// choices of the last export come back even without tabs.
    pub(super) fn restore_session(&mut self) -> bool {
        let Some(saved) = self.session_file.load() else { return false };
        if let Some(choices) = &saved.export {
            self.export_choices = choices.clone();
        }
        self.recent_files.clone_from(&saved.recent_files);
        // The view and the fold as they were, even without tabs; a view the settings now hide
        // gives way to Connections.
        if let Some(v) = saved.view.filter(|v| self.views().contains(v)) {
            self.sidebar.set_view(v);
        }
        self.panes.side_folded = saved.side_folded;
        self.sidebar.set_opened(&saved.azure_open);
        if let Some(show) = saved.azure_show {
            self.azure.show = show;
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
        self.tabs.restore_closed(saved.closed);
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
    /// range, pinned if it was (among the pinned ones at `place`, or after them). A file the tab held no unsaved changes of is read again, as it may have changed
    /// on disk since; one with unsaved changes keeps the tab's text, and Ctrl+S asks before
    /// replacing it if it changed.
    fn restore_tab(&mut self, st: &SavedTab, place: Place) -> (TabId, Restored) {
        let mut found = Restored::default();
        let conn = self.conns.standing_for(&st.connection).unwrap_or_else(|| {
            found.lost = true;
            kvero_engine::local_connection()
        });
        let wall = self.wall();
        let t = self.open_tab(TabKind::User { proposed: false }, conn, place);
        // A page comes back as it was, and asks once it first shows; one whose connection is
        // gone is a plain tab on Local, which has no Query Store.
        if let Some(sp) = st.page.as_ref().filter(|_| !found.lost) {
            let of = crate::store_page::PageOf { connection: st.connection.clone(), database: sp.database.clone(), name: sp.name.clone() };
            let defaults = crate::store_page::StorePage::new(of.clone(), None).ask();
            let ask = kvero_core::query_store::page::PageAsk {
                span: sp.span.unwrap_or(defaults.span),
                measure: sp.measure.unwrap_or(defaults.measure),
                window: sp.window,
            };
            t.set_page(crate::store_page::StorePage::restored(of, ask, sp.query, sp.pane.unwrap_or_default(), wall));
        }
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
        let tab = t.id();
        if st.pinned && self.tabs.set_pinned(tab, true) {
            let (i, last) = (self.tabs.index_of(tab).unwrap_or(0), self.tabs.pinned_count() - 1);
            if let Place::At(at) = place {
                self.tabs.move_tab(i, at.min(last));
            }
        }
        (tab, found)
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
            view: Some(self.sidebar.view()),
            side_folded: self.panes.side_folded,
            azure_open: self.sidebar.opened(),
            azure_show: Some(self.azure.show),
            export: Some(self.export_choices.clone()),
            closed: self.tabs.closed_saved(),
            recent_files: self.recent_files.clone(),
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
        self.tabs.filler = None;
        if kind != TabKind::Mcp {
            let waiting = self.problems.take_waiting();
            if !waiting.is_empty() {
                self.tabs.get_mut(tab).expect("just opened").notes(waiting);
            }
        }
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
        // The name being typed for the tab that showed is kept, as a press elsewhere keeps it:
        // its field sits over that tab, which the strip would no longer show as the current one.
        if let Some(at) = self.modals.iter().position(|m| matches!(m, Modal::Rename { tab: t, .. } if *t != tab))
            && let Some(Modal::Rename { tab: named, edit }) = self.remove_modal(host, at)
        {
            self.renamed(named, &edit.text());
        }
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
    /// user's that holds something is kept to be reopened (Ctrl+Shift+T), with what it shows of
    /// its runs while those of the tabs closed lately fit the memory budget; its name typed in
    /// place, if it was, is given up.
    pub(super) fn close_tab(&mut self, host: &mut dyn Host, tab: TabId) {
        let was_active = self.tabs.active().id() == tab;
        let Some(at) = self.tabs.index_of(tab) else { return };
        let Some(mut t) = self.tabs.remove(tab) else { return };
        if worth_reopening(&t) {
            let saved = saved_tab(&t);
            let output = t.take_output(self.seen.ssh());
            self.tabs.keep_closed(saved, at, was_active, output, self.settings.memory_budget_bytes());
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
            self.tabs.filler = Some(fresh);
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
    /// name, chart and time range, and the results it showed if they were kept, and shows. Tabs
    /// closed at once (Close others, to the right, all) come back at once, each where it was,
    /// and the one that showed then shows. Each gets a new session: what the old one held
    /// (temporary tables, settings, a transaction, the rest of a paused result) went with it,
    /// which the status bar says. A file another tab has open by now shows in that tab, or,
    /// with changes the closed tab held, the tab comes back without it, so two tabs never write
    /// one file. The empty tab that took the place of the last one closed gives way.
    pub(super) fn reopen_closed(&mut self, host: &mut dyn Host, now: Instant) {
        let closed = self.tabs.take_closed();
        if closed.is_empty() {
            // Ctrl+Shift+T was the time range's key until the tabs took it.
            let what = if self.tabs.active().time_range().is_some() {
                "No closed tab to reopen. The list of time ranges is on Ctrl+Shift+D"
            } else {
                "No closed tab to reopen"
            };
            return self.note(what, false, now);
        }
        let lone = self.tabs.filler.filter(|&f| self.tabs.len() == 1 && self.tabs.active().id() == f && untouched(self.tabs.active()));
        let many = closed.len() > 1;
        let (mut show, mut last, mut count, mut results) = (None, None, 0, false);
        let mut said: Option<(String, bool)> = None;
        for c in closed {
            let shown = c.shown;
            let (tab, what) = match self.reopen_one(c) {
                Reopened::Tab { tab, what, results: r } => {
                    count += 1;
                    results |= r;
                    last = Some(tab);
                    (tab, what)
                }
                Reopened::OpenAlready { tab, what } => (tab, Some((what, false))),
            };
            if shown || !many {
                show = Some(tab);
            }
            // One thing is said: the first warning, else the first thing worth saying.
            if let Some(w) = what
                && said.as_ref().is_none_or(|(_, warn)| !warn && w.1)
            {
                said = Some(w);
            }
        }
        // Tabs closed at once with the one that showed kept open (Close others, to the right)
        // come back beside it, and it goes on showing.
        if let Some(tab) = show.or(lone.and(last)) {
            self.show_editor(host, tab);
        }
        if let Some(lone) = lone.filter(|&l| self.tabs.len() > 1 && self.tabs.active().id() != l) {
            self.close_tab(host, lone);
        }
        // What came back, then the first thing said of one of them; for a single tab, whatever
        // was said of it says it is back.
        let back = match count {
            0 => None,
            1 => {
                let title = last.and_then(|t| self.tab_label(t)).unwrap_or_default();
                let with = if results { " with its results," } else { "" };
                Some(format!("Reopened {title}{with} on a new session"))
            }
            _ => {
                let with = if results { " with the results they showed," } else { "" };
                Some(format!("Reopened {count} tabs{with} on new sessions"))
            }
        };
        let what = match (back, said) {
            (Some(back), Some((w, warn))) if many => (format!("{back}. {w}"), warn),
            (_, Some(said)) => said,
            (Some(back), None) => (back, false),
            (None, None) => ("No closed tab to reopen".to_string(), false),
        };
        self.note(what.0, what.1, now);
    }

    /// Opens closed tab `c` again, not showing it yet: where it was, with the results it showed
    /// if they were kept and its connection is still there. What to say of it, if anything
    /// more than that it is back.
    fn reopen_one(&mut self, c: Closed) -> Reopened {
        let Closed { saved: mut st, at, output, .. } = c;
        let mut unfiled = None;
        if let Some(f) = st.file.clone()
            && let Some(open) = self.tabs.iter().find(|t| t.file() == Some(f.as_path())).map(QueryTab::id)
        {
            if !st.modified {
                return Reopened::OpenAlready { tab: open, what: format!("{} is open already", crate::files::display(&f)) };
            }
            (st.file, st.stamp, st.digest, st.modified) = (None, None, None, false);
            unfiled = Some(crate::files::display(&f));
        }
        let (tab, found) = self.restore_tab(&st, Place::At(at));
        let results = output.is_some() && !found.lost;
        let mut moved = false;
        if let (Some(out), false) = (output, found.lost)
            && let Some(t) = self.tabs.get_mut(tab)
        {
            // The profile may connect elsewhere since the tab closed: its results stay to be
            // read, but their SQL run again (a pin, a full export) would read the new place.
            let (from, from_ssh) = out.from();
            moved = target_changed(from, t.connection(), from_ssh, self.seen.ssh());
            t.adopt_output(out, &st.text);
            if moved {
                t.mark_results_from_before();
            }
        }
        let title = self.tab_label(tab).unwrap_or_default();
        let what = if found.lost {
            Some((format!("Reopened {title}: its connection is gone, so the tab is on Local"), true))
        } else if let Some(f) = unfiled {
            Some((format!("Reopened {title} without its file: {f} is open in another tab"), true))
        } else if let Some(f) = found.changed {
            Some((format!("Reopened {title}: {f} changed on disk since, and Ctrl+S asks before replacing it"), true))
        } else if moved {
            Some((
                format!(
                    "Reopened {title}: its results came from where its connection pointed before it changed, so pinning them or exporting them in full waits for its query to run again"
                ),
                true,
            ))
        } else {
            found.reread.map(|f| (format!("Reopened {title}: {f} changed on disk since and was read again"), false))
        };
        Reopened::Tab { tab, what, results }
    }

    /// Pins tab `tab` at the left of the strip, or unpins it; the session keeps it.
    pub(super) fn pin_tab(&mut self, tab: TabId, on: bool) {
        if self.tabs.set_pinned(tab, on) {
            self.strip.set_active(self.tabs.active_index());
            self.touched();
        }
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

    /// Closes tab `tab`, asking first about an open transaction, then about changes not saved
    /// to its file ([`AppState::close_unless_unsaved`]).
    pub(super) fn request_close(&mut self, host: &mut dyn Host, tab: TabId, now: Instant) {
        let Some(t) = self.tabs.get(tab) else { return };
        if t.tx() != TxState::Idle {
            return self.ask_transaction(host, AfterTx::Close(tab));
        }
        self.close_unless_unsaved(host, tab, false, now);
    }

    /// Whether tab `tab` holds text that is neither in its file nor in the history
    /// ([`QueryTab::would_lose_text`]): once the tab closes, only Ctrl+Shift+T brings it back.
    pub fn text_only_in_tab(&mut self, tab: TabId) -> bool {
        self.tabs.get(tab).is_some_and(QueryTab::would_lose_text) && !self.history_holds_text(tab)
    }

    /// Closes tab `tab`, asking first when it has changes not saved to its file, which it can
    /// save first: the file is what other programs read. Text in no file closes unasked, as
    /// Ctrl+Shift+T brings the tab back with it, which the status bar says; an MCP tab's, which
    /// is not kept, is asked about. The question names a tab that does not show (its × or its
    /// menu). `given_up`: the user chose already to roll back the transaction it has open.
    pub(super) fn close_unless_unsaved(&mut self, host: &mut dyn Host, tab: TabId, given_up: bool, now: Instant) {
        if !self.text_only_in_tab(tab) {
            return self.close_tab(host, tab);
        }
        let shown = self.tabs.active().id() == tab;
        let label = self.tab_label(tab).unwrap_or_default();
        let Some(t) = self.tabs.get(tab) else { return };
        let (file, kept) = (t.file().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()), worth_reopening(t));
        let dialog = match file {
            Some(name) => {
                let mut said = "Its changes are not in the file.".to_string();
                if kept {
                    said.push_str(" If it closes without saving, Ctrl+Shift+T brings the tab back with them.");
                }
                unsaved_question(&format!("Close {name} without saving?"), vec![said])
            }
            None if kept => {
                self.close_tab(host, tab);
                return self.note(format!("Closed {label}. Ctrl+Shift+T brings it back with its text"), false, now);
            }
            None => confirmation(
                &if shown { "Close this tab and its text?".to_string() } else { format!("Close {label} and its text?") },
                "The text, or some of it as it is now, is in neither the history nor a file.",
                "Close",
                ButtonKind::Destructive,
            ),
        };
        self.ask(host, dialog, Confirm::CloseTab { tab, given_up });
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
        // A page stays on its store: the connection opens beside it.
        if new_tab || self.tabs.active().page().is_some() {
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

    /// Closed tabs are kept the latest last, and the oldest goes past the limit. Those closed
    /// at once come back at once, the one closed last first; one closed by itself alone.
    #[test]
    fn closed_results_within_the_budget() {
        assert_eq!(within_budget([5, 20, 3, 4], 10), [true, false, true, false]);
        assert_eq!(within_budget([11, 2], 10), [false, true], "too large for the budget: older ones keep theirs");
        assert_eq!(within_budget([0, 0], 0), [true, true], "nothing kept takes nothing");
    }

    #[test]
    fn closed_tabs_are_kept_up_to_a_limit_and_by_their_close() {
        let mut set = TabSet::new();
        let keep = |set: &mut TabSet, i: usize| set.keep_closed(SavedTab { text: i.to_string(), ..SavedTab::default() }, i, false, None, 0);
        for i in 0..CLOSED_KEPT + 2 {
            keep(&mut set, i);
        }
        assert_eq!(set.closed_count(), (CLOSED_KEPT, 1));
        let texts = |c: Vec<Closed>| c.into_iter().map(|c| (c.saved.text, c.at)).collect::<Vec<_>>();
        assert_eq!(texts(set.take_closed()), [((CLOSED_KEPT + 1).to_string(), CLOSED_KEPT + 1)]);
        while set.take_closed().first().is_some_and(|c| c.saved.text != "2") {}
        assert_eq!(set.closed_count().0, 0, "the first two went");
        keep(&mut set, 7);
        set.begin_batch();
        for i in [0, 1, 1] {
            keep(&mut set, i);
        }
        set.end_batch();
        assert_eq!(set.closed_count(), (4, 3));
        assert_eq!(set.take_closed().into_iter().map(|c| c.at).collect::<Vec<_>>(), [1, 1, 0], "the one closed last first");
        assert_eq!(texts(set.take_closed()), [("7".to_string(), 7)]);
        // As the session keeps them, and back.
        set.begin_batch();
        keep(&mut set, 3);
        keep(&mut set, 4);
        set.end_batch();
        let saved = set.closed_saved();
        let mut back = TabSet::new();
        back.restore_closed(saved.clone());
        assert_eq!(back.closed_saved(), saved);
        assert_eq!(back.closed_count(), (2, 2));
        back.keep_closed(SavedTab::default(), 0, false, None, 0);
        assert_eq!(back.closed_count(), (3, 1), "a close after them is one of its own");
    }

    /// Pinned tabs are the first ones: a tab pinned goes after them, one unpinned before the
    /// others, a new tab never among them, and a move keeps each tab among its kind.
    #[test]
    fn pinned_tabs_come_first() {
        let mut set = TabSet::new();
        let open = |set: &mut TabSet, place| set.open(TabKind::User { proposed: false }, Connection::new(Engine::Sqlite), place).id();
        let [a, b, c, d] = [(); 4].map(|_| open(&mut set, Place::End));
        set.set_active(c);
        assert!(set.set_pinned(c, true));
        assert_eq!(order(&set), (vec![c, a, b, d], c));
        assert!(set.set_pinned(d, true) && !set.set_pinned(d, true));
        assert_eq!((order(&set), set.pinned_count()), ((vec![c, d, a, b], c), 2));
        let e = open(&mut set, Place::At(0));
        set.set_active(d);
        let f = open(&mut set, Place::Beside);
        assert_eq!(order(&set).0, vec![c, d, f, e, a, b], "new tabs after the pinned ones, one beside a pinned tab first");
        assert!(set.move_tab(0, 5));
        assert_eq!(order(&set).0, vec![d, c, f, e, a, b], "a pinned tab stays among them");
        assert!(set.move_tab(5, 0));
        assert_eq!(order(&set).0, vec![d, c, b, f, e, a], "another stays out of them");
        assert!(set.set_pinned(d, false));
        assert_eq!((order(&set), set.pinned_count()), ((vec![c, d, b, f, e, a], d), 1));
        let m = set.open(TabKind::Mcp, Connection::new(Engine::Sqlite), Place::End).id();
        assert!(!set.set_pinned(m, true), "an MCP tab is not pinned");
    }
}

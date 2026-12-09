//! The tab strip's menu of a tab (a right click on it), and what its items do that is not done
//! elsewhere: the tab's name typed in place over it, a copy of the tab, the path of its file,
//! and closing several tabs at once with one question.

use std::time::Instant;

use kvero_engine::{TabId, TxState};
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::tabs::NameEdit;
use kvero_ui::widgets::{ButtonKind, Host};

use crate::tab::{QueryTab, TabKind};

use super::menu::{MenuCmd, Scope, scoped};
use super::modal::confirmation_paragraphs;
use super::tabs::Place;
use super::{AppState, Confirm, Modal};

/// Which tabs "Close others", "Close to the right" and "Close all" close, beside or after the
/// tab whose menu it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing {
    Others,
    Right,
    All,
}

/// How many tabs a question or the status bar names before it counts the rest.
const NAMES_LISTED: usize = 4;

impl AppState {
    /// The menu of the tab at place `i` of the strip, at `at`. Its items act on that tab while
    /// it is open, whether it shows or not; "Reopen closed tab" on the window.
    pub(super) fn tab_strip_menu(&mut self, i: usize, at: (i32, i32)) {
        let Some(tab) = self.tabs.id_at(i) else { return };
        let n = self.tabs.len();
        let active = i == self.tabs.active_index();
        let (has_file, mcp) = (self.tabs[i].file().is_some(), self.tabs[i].is_mcp());
        // A key shows beside what it does only where it would do it: on the tab that shows.
        let key = |k: &'static str| if active { k } else { "" };
        let item = |label: &str, hint: &str, on: bool, cmd: MenuCmd| {
            let it = MenuItem::new(label, hint);
            Entry::Item(if on { it } else { it.disabled() }, cmd)
        };
        let mut entries = vec![
            item("Rename…", key("F2"), !mcp, MenuCmd::RenameTab(tab)),
            item("Duplicate", "", true, MenuCmd::DuplicateTab(tab)),
            item("Change connection…", key("Ctrl+P"), true, MenuCmd::TabConnection(tab)),
            Entry::Separator,
            item("Close", key("Ctrl+W"), true, MenuCmd::CloseTab(tab)),
            item("Close others", "", n > 1, MenuCmd::CloseTabs(tab, Closing::Others)),
            item("Close to the right", "", i + 1 < n, MenuCmd::CloseTabs(tab, Closing::Right)),
            item("Close all", "", true, MenuCmd::CloseTabs(tab, Closing::All)),
            Entry::Separator,
            item("Reopen closed tab", "Ctrl+Shift+T", self.tabs.closed_count() > 0, MenuCmd::ReopenTab),
        ];
        if has_file {
            entries.extend([Entry::Separator, item("Copy file path", "", true, MenuCmd::CopyTabPath(tab))]);
        }
        let scope = |cmd: &MenuCmd| match cmd {
            MenuCmd::ReopenTab => Scope::Window,
            _ => Scope::Open(tab),
        };
        self.menu = Some(Menu::new(scoped(entries, scope), at));
    }

    /// Lets the name of tab `tab` be typed in place (a double click on it, "Rename…", F2): the
    /// tab shows, and comes into view, and a field over it holds the name it shows, selected.
    /// An MCP tab keeps its name, which says a client drives it.
    pub(super) fn start_rename(&mut self, host: &mut dyn Host, tab: TabId) {
        let Some(i) = self.tabs.index_of(tab) else { return };
        self.activate(host, tab);
        if self.tabs[i].is_mcp() {
            return;
        }
        let shown = match self.tabs[i].name() {
            Some(name) => name.to_string(),
            None => self.tabs.automatic_name(i),
        };
        let mut edit = NameEdit::new(&shown);
        // Where the strip drew it last; each frame puts it where the strip draws it then.
        if let Some(r) = self.strip.tab_rect(i) {
            edit.place(r, self.strip.bounds());
        }
        self.push_modal(host, Modal::Rename { tab, edit: Box::new(edit) });
    }

    /// The name typed for tab `tab`. An empty one gives the tab back the name the strip works
    /// out for it, and so does that name typed unchanged, so a tab not given one goes on
    /// following its file or its text.
    pub(super) fn renamed(&mut self, tab: TabId, typed: &str) {
        let Some(i) = self.tabs.index_of(tab) else { return };
        let typed = typed.trim();
        let unchanged = self.tabs[i].name().is_none() && typed == self.tabs.automatic_name(i);
        let before = self.tabs[i].name().map(str::to_string);
        self.tabs[i].set_name((!unchanged).then_some(typed));
        if self.tabs[i].name() != before.as_deref() {
            self.touched();
        }
    }

    /// The name of tab `tab` is no longer typed: the tab closed under the field.
    pub(super) fn drop_rename(&mut self, host: &mut dyn Host, tab: TabId) {
        if let Some(at) = self.modals.iter().position(|m| matches!(m, Modal::Rename { tab: t, .. } if *t == tab)) {
            self.remove_modal(host, at);
        }
    }

    /// A copy of tab `tab` right after it, which shows: the same connection, text, caret, name,
    /// chart and time range, on a session of its own, so what the tab's session holds
    /// (results, temporary tables, settings, a transaction) does not come along. The tab's file
    /// does not either: the copy is untitled, so two tabs never write one file. A copy of an
    /// MCP tab is a tab of the user's.
    pub(super) fn duplicate_tab(&mut self, host: &mut dyn Host, tab: TabId, now: Instant) {
        let Some(i) = self.tabs.index_of(tab) else { return };
        let src = &self.tabs[i];
        let (conn, text, caret) = (src.connection().clone(), src.editor.text(), src.editor.field().cursor());
        let (name, chart, range) = (src.name().map(str::to_string), src.chart(), src.time_range());
        let t = self.open_tab(TabKind::User { proposed: false }, conn, Place::At(i + 1));
        t.editor.set_text(&text);
        t.editor.field_mut().set_cursor(caret);
        t.set_name(name.as_deref());
        t.chart.kind = chart.kind;
        t.chart.columns = chart.columns;
        if let Some(range) = range {
            t.set_time_range(range);
        }
        let copy = t.id();
        self.show_editor(host, copy);
        let title = self.tab_label(copy).unwrap_or_default();
        self.note(format!("Duplicated {title} on a new session"), false, now);
    }

    /// "Copy file path": the path of tab `tab`'s file onto the clipboard.
    pub(super) fn copy_tab_path(&mut self, host: &mut dyn Host, tab: TabId, now: Instant) {
        let Some(path) = self.tabs.get(tab).and_then(QueryTab::file).map(|p| p.display().to_string()) else { return };
        self.copy_and_note(host, &path, &format!("Copied {path}"), now);
    }

    /// "Close others", "Close to the right" and "Close all" on the menu of tab `anchor`. One
    /// question comes first when any of them would lose text (in neither a file nor the history,
    /// or changes not saved to its file), naming those; none when none would. Tabs with a
    /// transaction open stay open: closing several never decides a commit or a rollback, which
    /// Ctrl+W on the tab asks about. The answer closes the tabs the question was about, no more.
    pub(super) fn close_tabs(&mut self, host: &mut dyn Host, anchor: TabId, which: Closing, now: Instant) {
        let Some(at) = self.tabs.index_of(anchor) else { return };
        let picked: Vec<TabId> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| match which {
                Closing::Others => *i != at,
                Closing::Right => *i > at,
                Closing::All => true,
            })
            .map(|(_, t)| t.id())
            .collect();
        let show = (which != Closing::All).then_some(anchor);
        let open_tx = |s: &AppState, id: TabId| s.tabs.get(id).is_some_and(|t| t.tx() != TxState::Idle);
        let closing: Vec<TabId> = picked.iter().copied().filter(|&id| !open_tx(self, id)).collect();
        let mut losing = Vec::new();
        for &id in &closing {
            if self.tabs.get(id).is_some_and(QueryTab::would_lose_text) && !self.history_holds_text(id) {
                losing.push(id);
            }
        }
        if losing.is_empty() {
            return self.close_tabs_now(host, &picked, show, now);
        }
        let n = closing.len();
        let title = if n == 1 { format!("Close {}?", self.tab_names(&closing)) } else { format!("Close {n} tabs?") };
        let (filed, unfiled): (Vec<TabId>, Vec<TabId>) = losing.iter().partition(|&&id| self.tabs.get(id).is_some_and(|t| t.file().is_some()));
        let mut paragraphs = Vec::new();
        if !unfiled.is_empty() {
            paragraphs.push(format!("Text in neither a file nor the history: {}.", self.tab_names(&unfiled)));
        }
        if !filed.is_empty() {
            let files = if filed.len() == 1 { "its file" } else { "their files" };
            paragraphs.push(format!("Changes not saved to {files}: {}.", self.tab_names(&filed)));
        }
        let staying: Vec<TabId> = picked.iter().copied().filter(|&id| open_tx(self, id)).collect();
        if !staying.is_empty() {
            paragraphs.push(format!("Left open, with a transaction open: {}.", self.tab_names(&staying)));
        }
        let go = if n == 1 { "Close".to_string() } else { format!("Close {n} tabs") };
        let dialog = confirmation_paragraphs(&title, paragraphs, &go, ButtonKind::Destructive);
        self.ask(host, dialog, Confirm::CloseTabs { tabs: closing, show });
    }

    /// Closes those of `tabs` still open, but not those with a transaction open by now, which
    /// the status bar names; then `show` shows if it is open and the tab that showed was closed.
    pub(super) fn close_tabs_now(&mut self, host: &mut dyn Host, tabs: &[TabId], show: Option<TabId>, now: Instant) {
        let shown = self.tabs.active().id();
        let mut staying = Vec::new();
        for &id in tabs {
            match self.tabs.get(id) {
                Some(t) if t.tx() != TxState::Idle => staying.push(id),
                Some(_) => self.close_tab(host, id),
                None => {}
            }
        }
        if let Some(s) = show.filter(|&s| self.tabs.get(s).is_some() && self.tabs.get(shown).is_none()) {
            self.activate(host, s);
        }
        let names = self.tab_names(&staying);
        match staying.len() {
            0 => {}
            1 => self.note(format!("Kept {names} open: its transaction is open"), false, now),
            k => self.note(format!("Kept {k} tabs open, as their transactions are open: {names}"), false, now),
        }
    }

    /// Tab `tab` for a sentence: its name in the strip, and its connection, which together tell
    /// it from the other tabs ("orders (ERP prod)"); untitled tabs differ by their connection
    /// at best.
    pub(super) fn tab_label(&mut self, tab: TabId) -> Option<String> {
        let i = self.tabs.index_of(tab)?;
        let name = match self.tabs[i].name() {
            Some(name) => name.to_string(),
            None => self.tabs.automatic_name(i),
        };
        Some(format!("{name} ({})", self.tabs[i].connection().name))
    }

    /// `tabs` for a sentence ([`AppState::tab_label`]), the first few named and the rest counted.
    fn tab_names(&mut self, tabs: &[TabId]) -> String {
        let names: Vec<String> = tabs.iter().filter_map(|&id| self.tab_label(id)).collect();
        match names.len() {
            0 => String::new(),
            1 => names[0].clone(),
            n if n <= NAMES_LISTED => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
            n => format!("{} and {} more", names[..NAMES_LISTED].join(", "), n - NAMES_LISTED),
        }
    }
}

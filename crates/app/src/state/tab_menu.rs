//! The tab strip's menu of a tab (a right click on it, Shift+F10 or the Menu key in the results,
//! "This tab" in the editor's menu) and of the strip past its tabs, and what their items do that
//! is not done elsewhere: the tab's name typed in place over it, a copy of the tab, the path of
//! its file, and closing several tabs at once with one question; and a tab found by typing
//! (Ctrl+Shift+O).

use std::collections::HashSet;
use std::time::Instant;

use kvero_engine::{TabId, TxState};
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::palette::{Palette, PaletteItem};
use kvero_ui::widgets::tabs::NameEdit;
use kvero_ui::widgets::{ButtonKind, Host};

use crate::colors::look;
use crate::tab::{News, QueryTab, TabKind};

use super::menu::{MenuCmd, Scope, scoped};
use super::modal::{confirmation_paragraphs, unsaved_question};
use super::tabs::{CLOSED_KEPT, Place, worth_reopening};
use super::{AppState, Confirm, Modal};

/// Which tabs "Close others", "Close to the right" and "Close all" close, beside or after the
/// tab whose menu it was: never a pinned one, which closes only by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closing {
    Others,
    Right,
    All,
}

/// Why a tab stays open when several close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Staying {
    Transaction,
    Mcp,
}

/// Why a Query Store page is not duplicated.
const ONE_PAGE: &str = "There is one Query Store page per database";

/// How many tabs a question or the status bar names before it counts the rest.
const NAMES_LISTED: usize = 4;

/// A tab found by typing (Ctrl+Shift+O): a palette of every tab in strip order, by its name,
/// its connection's environment and engine, the connection, its file and what it is doing;
/// and the tab each item is.
pub struct TabFinder {
    pub palette: Box<Palette>,
    tabs: Vec<TabId>,
}

impl TabFinder {
    /// The tab of item `i`.
    pub fn tab(&self, i: usize) -> Option<TabId> {
        self.tabs.get(i).copied()
    }
}

impl AppState {
    /// The menu of the tab at place `i` of the strip, at `at`; with `keys`, opened from the
    /// keyboard, its first item lit. Its items act on that tab while it is open, whether it
    /// shows or not; "Reopen closed tab" on the window. The tab that shows starts it with
    /// rewriting its block in the target's names when its KQL error offers that
    /// ([`AppState::rewrite_item`]), which acts while it shows.
    pub(super) fn tab_strip_menu(&mut self, i: usize, at: (i32, i32), keys: bool) {
        let Some(tab) = self.tabs.id_at(i) else { return };
        let active = i == self.tabs.active_index();
        let (has_file, mcp, pinned) = (self.tabs[i].file().is_some(), self.tabs[i].is_mcp(), self.tabs[i].pinned());
        // What closing several would close: the tabs that are not pinned.
        let free = |j: usize| !self.tabs[j].pinned();
        let n = self.tabs.len();
        let (others, right, all) = ((0..n).any(|j| j != i && free(j)), (i + 1..n).any(free), (0..n).any(free));
        // A key shows beside what it does only where it would do it: on the tab that shows.
        let key = |k: &'static str| if active { k } else { "" };
        let item = |label: &str, hint: &str, on: bool, cmd: MenuCmd| {
            let it = MenuItem::new(label, hint);
            Entry::Item(if on { it } else { it.disabled() }, cmd)
        };
        // There is one page per database, which a copy would be a second one of.
        let duplicate = MenuItem::new("Duplicate", "");
        let duplicate = if self.tabs[i].page().is_some() { duplicate.disabled().why(ONE_PAGE) } else { duplicate };
        let rewrite = if active { Self::rewrite_item(&self.tabs[i]) } else { None };
        let mut entries: Vec<Entry<MenuCmd>> = rewrite.into_iter().flatten().collect();
        entries.extend([
            item("Rename…", key("F2"), !mcp, MenuCmd::RenameTab(tab)),
            Entry::Item(duplicate, MenuCmd::DuplicateTab(tab)),
            item(if pinned { "Unpin tab" } else { "Pin tab" }, "", !mcp, MenuCmd::PinTab(tab, !pinned)),
            item("Change connection…", key("Ctrl+P"), true, MenuCmd::TabConnection(tab)),
            Entry::Separator,
            item("Close", key("Ctrl+W"), true, MenuCmd::CloseTab(tab)),
            item("Close others", "", others, MenuCmd::CloseTabs(tab, Closing::Others)),
            item("Close to the right", "", right, MenuCmd::CloseTabs(tab, Closing::Right)),
            item("Close all", "", all, MenuCmd::CloseTabs(tab, Closing::All)),
            Entry::Separator,
            self.reopen_item(),
        ]);
        if has_file {
            entries.extend([Entry::Separator, item("Copy file path", "", true, MenuCmd::CopyTabPath(tab))]);
        }
        let scope = |cmd: &MenuCmd| match cmd {
            MenuCmd::ReopenTab => Scope::Window,
            MenuCmd::RewriteNames => Scope::Tab(tab),
            _ => Scope::Open(tab),
        };
        let menu = Menu::new(scoped(entries, scope), at);
        self.menu = Some(if keys { menu.highlight_first() } else { menu });
    }

    /// What the tooltip of the tab at place `i` of the strip says: its whole name (the strip
    /// may cut it), its connection and where that goes, its file, and what the strip shows of
    /// it only as marks.
    pub(super) fn tab_tip(&mut self, i: usize) -> Option<String> {
        let name = match self.tabs.get(self.tabs.id_at(i)?)?.name() {
            Some(name) => name.to_string(),
            None => self.tabs.automatic_name(i),
        };
        let t = &self.tabs[i];
        let mut lines = vec![name, format!("{} · {}", t.connection().name, crate::connections::describe(t.connection()))];
        if let Some(f) = t.file() {
            let unsaved = if t.modified() { " · unsaved changes" } else { "" };
            lines.push(format!("{}{unsaved}", crate::files::display(f)));
        }
        match t.tx() {
            TxState::Open => lines.push("Transaction open".to_string()),
            TxState::Failed => lines.push("Transaction failed: it can only be rolled back".to_string()),
            TxState::Idle => {}
        }
        match t.news() {
            Some(News::Failed) => lines.push("Its run failed while another tab showed".to_string()),
            Some(News::Ended) => lines.push("Its run ended while another tab showed".to_string()),
            None => {}
        }
        if t.pinned() {
            lines.push("Pinned: Close others and Close all leave it open".to_string());
        }
        Some(lines.join("\n"))
    }

    /// Ctrl+Shift+O: every tab, to find one by typing its name, connection or file; it says
    /// which shows and which are pinned.
    pub(super) fn open_tab_finder(&mut self, host: &mut dyn Host) {
        let labels = self.tab_labels();
        let shown = self.tabs.active().id();
        let mut items = Vec::with_capacity(labels.len());
        for (t, (name, connection)) in self.tabs.iter().zip(labels) {
            let l = look(&self.theme, t.connection());
            let file = t.file().map(crate::files::display);
            let state = match (t.tx(), t.activity().running(), t.news()) {
                (TxState::Open, ..) => Some("transaction open"),
                (TxState::Failed, ..) => Some("transaction failed"),
                (_, true, _) => Some("running"),
                (.., Some(News::Failed)) => Some("its run failed"),
                (.., Some(News::Ended)) => Some("its run ended"),
                _ => None,
            };
            let unsaved = t.modified().then_some("unsaved");
            // Which tab shows, and which are pinned, as the strip tells them.
            let (shows, pinned) = ((t.id() == shown).then_some("shows"), t.pinned().then_some("pinned"));
            let detail = [Some(connection.as_str()), shows, pinned, file.as_deref(), unsaved, state].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            let extra = [Some(connection.as_str()), file.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ");
            let tag = l.word.zip(l.colors).map(|(w, e)| (w.to_string(), e.tinted()));
            items.push(PaletteItem {
                color: Some(l.dot(self.theme.fg_faint)),
                hollow: !t.live(),
                extra,
                tag,
                kind: l.engine.to_string(),
                ..PaletteItem::new(&name, &detail)
            });
        }
        let mut palette = Palette::new(items, "Go to tab…");
        palette.set_footer(&[("Enter", "show"), ("Esc", "close")]);
        let tabs = self.tabs.iter().map(QueryTab::id).collect();
        self.push_modal(host, Modal::TabFinder(Box::new(TabFinder { palette: Box::new(palette), tabs })));
    }

    /// Shift+F10 or the Menu key in the results, or the last item of the editor's menu: the menu
    /// of the tab that shows, under it.
    pub(super) fn tab_menu_from_keys(&mut self) {
        let i = self.tabs.active_index();
        let r = self.strip.tab_rect(i).unwrap_or_else(|| self.strip.bounds());
        self.tab_strip_menu(i, (r.x, r.bottom()), true);
    }

    /// The menu of the strip past its tabs (a right click there), at `at`: a new tab, the
    /// closed one back, a tab found by its name.
    pub(super) fn empty_strip_menu(&mut self, at: (i32, i32)) {
        let entries = vec![
            Entry::Item(MenuItem::new("New tab", "Ctrl+T"), MenuCmd::NewTab),
            self.reopen_item(),
            Entry::Item(MenuItem::new("Find a tab…", "Ctrl+Shift+O"), MenuCmd::FindTab),
        ];
        self.menu = Some(Menu::new(scoped(entries, |_| Scope::Window), at));
    }

    /// "Reopen closed tab", or the number of tabs closed at once that it brings back; greyed
    /// with none to reopen.
    fn reopen_item(&self) -> Entry<MenuCmd> {
        let (kept, next) = self.tabs.closed_count();
        let label = if next > 1 { format!("Reopen {next} closed tabs") } else { "Reopen closed tab".to_string() };
        let it = MenuItem::new(&label, "Ctrl+Shift+T");
        Entry::Item(if kept > 0 { it } else { it.disabled() }, MenuCmd::ReopenTab)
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
        if src.page().is_some() {
            return self.note(ONE_PAGE, false, now);
        }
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

    /// Closes the tabs `which` names, from tab `anchor` (Close others, to the right, all) but
    /// pinned ones, as one close, which one Ctrl+Shift+T undoes. A single question comes first
    /// when any would lose what Ctrl+Shift+T cannot bring back as it was: changes not saved to
    /// a file, which other programs read, an MCP tab's text in no history, which is not kept,
    /// and the unsaved text of tabs past the [`CLOSED_KEPT`] that Ctrl+Shift+T brings back.
    /// Some stay open: tabs with a transaction open, as closing several never decides a commit
    /// or a rollback, which Ctrl+W on the tab asks about, and MCP tabs that do something for a
    /// client, which closing would cancel. The answer closes the tabs the question was about,
    /// no more.
    pub(super) fn close_tabs(&mut self, host: &mut dyn Host, anchor: TabId, which: Closing, now: Instant) {
        let Some(at) = self.tabs.index_of(anchor) else { return };
        let mut picked: Vec<TabId> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                !t.pinned()
                    && match which {
                        Closing::Others => *i != at,
                        Closing::Right => *i > at,
                        Closing::All => true,
                    }
            })
            .map(|(_, t)| t.id())
            .collect();
        // Ctrl+Shift+T keeps CLOSED_KEPT closed tabs, the latest: past them, the first tabs this
        // close keeps are pushed out by its own later ones. Those whose text is nowhere else
        // close last, to be among the ones kept; any pushed out all the same lose their text.
        let reopenable = |s: &AppState, id: TabId| s.stays_open(id).is_none() && s.tabs.get(id).is_some_and(worth_reopening);
        let over = picked.iter().filter(|&&id| reopenable(self, id)).count().saturating_sub(CLOSED_KEPT);
        let mut pushed_out = Vec::new();
        if over > 0 {
            let mut only_here = HashSet::new();
            for &id in &picked {
                if self.text_only_in_tab(id) {
                    only_here.insert(id);
                }
            }
            picked.sort_by_key(|id| only_here.contains(id));
            pushed_out = picked.iter().copied().filter(|&id| reopenable(self, id)).take(over).collect();
        }
        let show = (which != Closing::All).then_some(anchor);
        let closing: Vec<TabId> = picked.iter().copied().filter(|&id| self.stays_open(id).is_none()).collect();
        let mut asked = Vec::new();
        for &id in &closing {
            let kept_whole = !pushed_out.contains(&id) && self.tabs.get(id).is_some_and(|t| t.file().is_none() && worth_reopening(t));
            if !kept_whole && self.text_only_in_tab(id) {
                asked.push(id);
            }
        }
        if asked.is_empty() {
            return self.close_tabs_now(host, &picked, show, Vec::new(), now);
        }
        let n = closing.len();
        let title = if n == 1 { format!("Close {}?", self.tab_names(&closing)) } else { format!("Close {n} tabs?") };
        // Saved first, they lose nothing: offered where every one of them has a file to go to.
        let has_file = |s: &AppState, id: TabId| s.tabs.get(id).is_some_and(|t| t.file().is_some());
        let unsaved = if asked.iter().all(|&id| has_file(self, id)) { asked.clone() } else { Vec::new() };
        let (lost, asked): (Vec<TabId>, Vec<TabId>) = asked.iter().partition(|id| pushed_out.contains(id));
        let (filed, unfiled): (Vec<TabId>, Vec<TabId>) = asked.iter().partition(|&&id| has_file(self, id));
        let mut paragraphs = Vec::new();
        if !filed.is_empty() {
            let (files, back) = if filed.len() == 1 { ("its file", "the tab") } else { ("their files", "the tabs") };
            paragraphs.push(format!("Changes not saved to {files}: {}. Ctrl+Shift+T brings {back} back with them.", self.tab_names(&filed)));
        }
        if !unfiled.is_empty() {
            paragraphs.push(format!("Text in neither a file nor the history: {}.", self.tab_names(&unfiled)));
        }
        if !lost.is_empty() {
            paragraphs.push(format!("Unsaved text lost, as Ctrl+Shift+T brings back {CLOSED_KEPT} closed tabs at most: {}.", self.tab_names(&lost)));
        }
        let staying: Vec<(TabId, Staying)> = picked.iter().filter_map(|&id| self.stays_open(id).map(|s| (id, s))).collect();
        let of = |why: Staying| staying.iter().filter(|(_, s)| *s == why).map(|(id, _)| *id).collect::<Vec<_>>();
        let (tx, mcp) = (of(Staying::Transaction), of(Staying::Mcp));
        if !tx.is_empty() {
            paragraphs.push(format!("Left open, with a transaction open: {}.", self.tab_names(&tx)));
        }
        if !mcp.is_empty() {
            let using = if mcp.len() == 1 { "an MCP client is using it" } else { "MCP clients are using them" };
            paragraphs.push(format!("Left open, as {using}: {}.", self.tab_names(&mcp)));
        }
        let dialog = if unsaved.is_empty() {
            let go = if n == 1 { "Close".to_string() } else { format!("Close {n} tabs") };
            confirmation_paragraphs(&title, paragraphs, &go, ButtonKind::Destructive)
        } else {
            unsaved_question(&title, paragraphs)
        };
        self.ask(host, dialog, Confirm::CloseTabs { tabs: closing, unsaved, show });
    }

    /// Why tab `tab` stays open when several close, if it does: a transaction open, or an MCP
    /// client it does something for.
    fn stays_open(&self, tab: TabId) -> Option<Staying> {
        let t = self.tabs.get(tab)?;
        if t.tx() != TxState::Idle {
            Some(Staying::Transaction)
        } else if t.is_mcp() && self.mcp.serving(tab) {
            Some(Staying::Mcp)
        } else {
            None
        }
    }

    /// Closes those of `tabs` still open, but not those that stay open by now
    /// ([`AppState::stays_open`]), which the status bar names; then `show` shows if it is open
    /// and the tab that showed was closed. One Ctrl+Shift+T brings them back, which the status
    /// bar says too, after `failed`: what went wrong with saving the ones that are not among
    /// `tabs` for it.
    pub(super) fn close_tabs_now(&mut self, host: &mut dyn Host, tabs: &[TabId], show: Option<TabId>, failed: Vec<String>, now: Instant) {
        let shown = self.tabs.active().id();
        let (mut tx, mut mcp, mut back) = (Vec::new(), Vec::new(), 0);
        self.tabs.begin_batch();
        for &id in tabs {
            match self.stays_open(id) {
                Some(Staying::Transaction) => tx.push(id),
                Some(Staying::Mcp) => mcp.push(id),
                None => {
                    back += usize::from(self.tabs.get(id).is_some_and(worth_reopening));
                    self.close_tab(host, id);
                }
            }
        }
        self.tabs.end_batch();
        if let Some(s) = show.filter(|&s| self.tabs.get(s).is_some() && self.tabs.get(shown).is_none()) {
            self.activate(host, s);
        }
        let error = !failed.is_empty();
        let mut said = failed;
        match tx.len() {
            0 => {}
            1 => said.push(format!("Kept {} open: its transaction is open", self.tab_names(&tx))),
            k => said.push(format!("Kept {k} tabs open, as their transactions are open: {}", self.tab_names(&tx))),
        }
        match mcp.len() {
            0 => {}
            1 => said.push(format!("Kept {} open: an MCP client is using it", self.tab_names(&mcp))),
            k => said.push(format!("Kept {k} tabs open, as MCP clients are using them: {}", self.tab_names(&mcp))),
        }
        match back {
            0 => {}
            1 => said.push("Ctrl+Shift+T brings the closed tab back".to_string()),
            k if k > CLOSED_KEPT => said.push(format!("Ctrl+Shift+T brings back {CLOSED_KEPT} of the {k} closed tabs")),
            k => said.push(format!("Ctrl+Shift+T brings the {k} closed tabs back")),
        }
        if !said.is_empty() {
            self.note(said.join(". "), error, now);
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

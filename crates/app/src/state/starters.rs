//! The starter queries of a tab on Azure Monitor Logs (how they look is `crate::starters`'):
//! which the active tab offers, and what choosing one does, by a click on its line in the empty
//! editor, by its key (Alt+1 …), or from the editor's menu. Choosing one puts its text into the
//! editor and runs nothing.
//!
//! The editor's menu is here too (a right click, Shift+F10 or the Menu key), on every tab.

use kvero_core::driver::Engine;
use kvero_core::kql::{self, Starter};
use kvero_core::schema::{Lookup, TableKind};
use kvero_ui::widgets::Host;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};

use crate::keymap::Focus;
use crate::starters::{insertion, key_label};

use super::AppState;
use super::menu::{MenuCmd, on_tab};

/// What the editor's menu says over the starters.
const MENU_TITLE: &str = "Insert a starter query";

impl AppState {
    /// The starters the active tab offers: on a tab of the user's on Azure Monitor Logs, those of
    /// its target ([`kql::offered_starters`]), a workspace's as far as the schema cache knows its
    /// tables (asking for none: completion and the tree load them); none on an MCP tab, whose
    /// editor holds the client's query, and none on another engine.
    pub(super) fn offered_starters(&self) -> Vec<&'static Starter> {
        let t = self.tabs.active();
        let c = t.connection();
        if t.is_mcp() || c.engine != Engine::AzureLogs {
            return Vec::new();
        }
        let Some(target) = c.azure_target() else { return Vec::new() };
        let cache = self.schemas.get(&c.id).filter(|cs| cs.fits(c)).map(|cs| &cs.cache);
        let tables = cache.and_then(|cache| match cache.tables(&cache.default_path()) {
            Lookup::Ready(list) => Some(list),
            Lookup::Loading | Lookup::Missing => None,
        });
        let has = |name: &str| tables.is_some_and(|list| list.iter().any(|t| t.kind != TableKind::Function && t.name == name));
        kql::offered_starters(target.kind(), tables.map(|_| &has as &dyn Fn(&str) -> bool))
    }

    /// The starters the active tab's editor lists: those it offers, while it is empty (and its
    /// completion popup, which would be under the list, is not open).
    pub(super) fn listed_starters(&self) -> Vec<&'static Starter> {
        let editor = &self.tabs.active().editor;
        if !editor.field().is_empty() || editor.completion_open() {
            return Vec::new();
        }
        self.offered_starters()
    }

    /// Puts `text`, a starter, into the active tab's editor: as its text when it is empty, else
    /// as a block of its own at the caret ([`insertion`]); one step to undo, with the caret at
    /// its end and the editor taking the keys. It does not run.
    pub(super) fn insert_starter(&mut self, host: &mut dyn Host, text: &str) {
        let t = self.tabs.active_mut();
        let f = t.editor.field();
        let ins = insertion(&f.text(), f.offset_of(f.cursor()), text);
        let at = f.pos_of(ins.at);
        t.editor.field_mut().set_cursor(at);
        t.editor.insert(&ins.text);
        let end = t.editor.field().pos_of(ins.caret);
        t.editor.field_mut().set_cursor(end);
        self.touched();
        self.set_focus(host, Focus::Editor);
    }

    /// Alt+1 … in the editor: starter `i` of those the tab offers goes in. Whether the tab
    /// offers one with that key.
    pub(super) fn starter_key(&mut self, host: &mut dyn Host, i: usize) -> bool {
        let Some(s) = self.offered_starters().get(i).copied() else { return false };
        self.insert_starter(host, s.text);
        true
    }

    /// A click at (x, y) on a line of the empty editor's starters: its starter goes in.
    /// Whether it was on one.
    pub(super) fn starter_clicked(&mut self, host: &mut dyn Host, x: f64, y: f64) -> bool {
        let Some(i) = self.starters.hit(x, y) else { return false };
        let Some(s) = self.listed_starters().get(i).copied() else { return false };
        self.insert_starter(host, s.text);
        true
    }

    /// The editor's menu at `at`: run, the clipboard, the starters the tab offers under a title,
    /// each with its key, to put in at the caret, and the way on to the tab's own menu. It
    /// starts with rewriting the block after a KQL error that asks for it, as the messages'
    /// menu does. What cannot be done is greyed.
    pub(super) fn editor_menu(&mut self, at: (i32, i32)) {
        let t = self.tabs.active();
        let tab = t.id();
        let f = t.editor.field();
        let on = |label: &str, key: &str, on: bool, cmd: MenuCmd| {
            let it = MenuItem::new(label, key);
            Entry::Item(if on { it } else { it.disabled() }, cmd)
        };
        // What an MCP client's tab runs, and when, is the request's to say.
        let runs = t.is_mcp() || (!t.activity().running() && !f.is_empty());
        let selected = f.selection().is_some();
        let mut entries: Vec<Entry<MenuCmd>> = Self::rewrite_item(t).into_iter().flatten().collect();
        entries.extend([
            on(if selected { "Run the selection" } else { "Run" }, "Ctrl+Enter", runs, MenuCmd::RunEditor { all: false }),
            on("Run all", "Ctrl+Shift+Enter", runs, MenuCmd::RunEditor { all: true }),
            Entry::Separator,
            on("Cut", "Ctrl+X", selected, MenuCmd::EditorKey("Ctrl+X")),
            on("Copy", "Ctrl+C", selected, MenuCmd::EditorKey("Ctrl+C")),
            on("Paste", "Ctrl+V", true, MenuCmd::EditorKey("Ctrl+V")),
            on("Select all", "Ctrl+A", !f.is_empty(), MenuCmd::EditorKey("Ctrl+A")),
            Entry::Separator,
        ]);
        let offered = self.offered_starters();
        if !offered.is_empty() {
            entries.push(Entry::Title(MENU_TITLE.to_string()));
            entries.extend(offered.iter().enumerate().map(|(i, s)| Entry::Item(MenuItem::new(s.title, &key_label(i)), MenuCmd::InsertStarter(s.text))));
            entries.push(Entry::Separator);
        }
        entries.push(on("This tab ▸", "", true, MenuCmd::TabMenu));
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// Shift+F10 or the Menu key in the editor: its menu under the caret, the first item lit.
    pub(super) fn editor_menu_from_keys(&mut self) {
        let caret = self.tabs.active_mut().editor.field_mut().caret_rect(&mut self.text);
        // A caret scrolled out of sight: the editor's corner nearest to it.
        let e = self.panes.layout.editor;
        let at = (caret.x.clamp(e.x, e.right().max(e.x)), caret.bottom().clamp(e.y, e.bottom().max(e.y)));
        self.editor_menu(at);
        self.menu = self.menu.take().map(Menu::highlight_first);
    }
}

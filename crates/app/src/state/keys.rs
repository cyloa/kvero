//! The keyboard: keys for the widget with the focus, Esc, and the find bar over the editor.

use std::time::Instant;

use kvero_ui::widgets::editor::EditorAction;
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};

use crate::complete;
use crate::find::FindBar;
use crate::keymap::{self, Action, Focus};
use crate::results::View;

use super::AppState;

impl AppState {
    pub(super) fn key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> bool {
        use kvero_ui::window::{Key, NamedKey};
        // Esc while a tab is dragged puts it back where it was pressed.
        if k.key == Key::Named(NamedKey::Escape) && self.strip.dragging() {
            if let Some((from, to)) = self.strip.cancel_drag() {
                self.move_tab(from, to);
            }
            self.let_go_of_tab();
            return true;
        }
        let focus = self.focus_in_use();
        // A Query Store's page takes its own keys first, and leaves the editor's alone.
        if focus == Focus::Editor && self.tabs.active().page().is_some() {
            return self.page_key(host, k, now)
                || keymap::action(k, Focus::Results).is_some_and(|a| {
                    self.act(host, a, now);
                    true
                });
        }
        // The find bar's own keys come before the application's (Enter steps, not runs).
        if focus == Focus::Find && !k.mods.control_key() && matches!(k.key, Key::Named(NamedKey::Enter | NamedKey::ArrowUp | NamedKey::ArrowDown)) {
            return self.find_input(host, &Input::Key(k.clone()), now);
        }
        // Alt+1 … in the editor of a tab on Azure Monitor Logs: a starter query.
        if focus == Focus::Editor
            && let Some(i) = crate::starters::key_index(k)
            && self.starter_key(host, i)
        {
            return true;
        }
        // Ctrl+C in the messages is theirs: they copy their selection, as the cell viewer does.
        let messages = focus == Focus::Results && self.tabs.active().view() == View::Messages;
        if let Some(a) = keymap::action(k, focus).filter(|a| !(messages && matches!(a, Action::Copy { .. }))) {
            self.act(host, a, now);
            return true;
        }
        self.focused_input(host, &Input::Key(k.clone()), now)
    }

    /// A key or input method event for the widget with the focus.
    pub(super) fn focused_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        match self.focus_in_use() {
            // A page has no editor to type into.
            Focus::Editor if self.tabs.active().page().is_some() => false,
            Focus::Editor => {
                // What a key types, to see whether the popup opens by itself.
                let typed = match input {
                    Input::Key(k) if !k.mods.control_key() && !k.mods.alt_key() => k.text.clone(),
                    _ => None,
                };
                let mut ui = ui!(self, now);
                let t = self.tabs.active_mut();
                let reply = t.editor.handle(&mut ui, host, input);
                match reply {
                    Reply::Action(EditorAction::Complete { explicit, .. }) => self.complete(explicit, now),
                    Reply::Action(EditorAction::Changed) => {
                        self.touched();
                        let t = self.tabs.active();
                        if let Some(typed) = typed
                            && !t.editor.completion_open()
                        {
                            let f = t.editor.field();
                            let (text, caret) = (f.text(), f.offset_of(f.cursor()));
                            if complete::opens_by_itself(t.connection().engine, &text[..caret], &typed) {
                                self.complete(false, now);
                            }
                        }
                    }
                    Reply::Action(EditorAction::Completed(_)) => {
                        self.schemas.completion = None;
                        self.touched();
                    }
                    r => return r.redraw(),
                }
                true
            }
            Focus::Results => {
                if self.tabs.active().view() == View::Messages {
                    return self.messages_input(host, input, now);
                }
                if let Some(redraw) = self.filter_input(host, input, now) {
                    return redraw;
                }
                matches!(input, Input::Key(_)) && self.grid_input(host, input, now)
            }
            Focus::Viewer => self.viewer_input(host, input, now),
            Focus::Find => self.find_input(host, input, now),
            Focus::Sidebar => {
                let mut ui = ui!(self, now);
                let r = self.sidebar.handle(&mut ui, host, input, self.schemas.pane(self.tabs.active()));
                let redraw = self.side_reply(host, r, now);
                // Moving into the tree is using it: its top level loads.
                if self.sidebar.tree_focused {
                    self.load_schema_roots(false);
                }
                redraw
            }
        }
    }

    /// Esc: the completion popup closes, then the find bar, then the cell viewer gives the
    /// keyboard back and a chart gives way to the grid, then the filter is cleared (the grid's or
    /// the schema tree's, wherever the keyboard is), then the running query is cancelled, then a
    /// running export.
    pub(super) fn escape(&mut self, host: &mut dyn Host, now: Instant) {
        let focus = self.focus_in_use();
        // On a page: the hours picked go, then what it asks is cancelled.
        if focus == Focus::Editor && self.page_escape(now) {
            return;
        }
        // The schema tree's filter empties while the tree has the keys, and the tree is as it was;
        // a field that was asked for goes, also an empty one.
        if focus == Focus::Sidebar && self.clear_schema_filter() {
            return;
        }
        let t = self.tabs.active_mut();
        if focus == Focus::Editor && t.editor.completion_open() {
            t.editor.close_completion();
            self.schemas.completion = None;
            return;
        }
        if focus == Focus::Find {
            return self.close_find(host);
        }
        if focus == Focus::Viewer {
            return self.set_focus(host, Focus::Results);
        }
        // The Azure view's filter empties, and the tree is folded as it was.
        if focus == Focus::Sidebar && self.sidebar.clear_filter() {
            return self.rebuild_sidebar();
        }
        if focus == Focus::Results && t.current_result().is_some_and(|r| r.chart.has_keys()) {
            return self.leave_chart();
        }
        if focus == Focus::Results
            && let Some(r) = t.current_result_mut()
            && r.filter_open()
        {
            // The filter loses the keyboard with its text.
            r.clear_filter();
            return;
        }
        self.cancel_what_runs(now);
    }

    /// Ctrl+F: the find bar over the editor, its field taking the selection or the word at the
    /// caret; again: its text selected.
    pub(super) fn open_find(&mut self, host: &mut dyn Host) {
        let t = self.tabs.active();
        let seed = t
            .editor
            .field()
            .selected_text()
            .filter(|s| !s.contains('\n') && !s.is_empty())
            .or_else(|| Some(t.editor.word_at_caret().1).filter(|w| !w.is_empty()));
        let f = self.find.get_or_insert_with(FindBar::new);
        if let Some(seed) = seed
            && self.focus != Focus::Find
        {
            f.field.set_text(&seed);
        }
        f.field.select_all();
        self.set_focus(host, Focus::Find);
        self.find_go(false, None);
    }

    pub(super) fn close_find(&mut self, host: &mut dyn Host) {
        self.find = None;
        self.set_focus(host, Focus::Editor);
    }

    /// Finds the matches again and selects one in the editor: the first from the caret
    /// (`step` none), or the next or previous (`Some(back)`).
    pub(super) fn find_go(&mut self, keep: bool, step: Option<bool>) {
        let t = self.tabs.active_mut();
        let Some(f) = &mut self.find else { return };
        let field = t.editor.field();
        let (text, version) = (field.text(), field.version());
        let changed = f.refresh(&text, version);
        let from = match field.selection() {
            Some((a, _)) => field.offset_of(a),
            None => field.offset_of(field.cursor()),
        };
        let m = match step {
            Some(back) => {
                if changed {
                    f.go_from(from);
                }
                f.step(back)
            }
            None if keep && !changed => return,
            None => f.go_from(from),
        };
        if let Some(m) = m {
            let fm = t.editor.field_mut();
            let (a, b) = (fm.pos_of(m.start), fm.pos_of(m.end));
            fm.select(a, b);
        }
    }

    /// A key in the find bar: Enter and Shift+Enter (or ↓ and ↑) step through the matches;
    /// typing searches as it goes.
    fn find_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        use kvero_ui::window::{Key, NamedKey};
        if let Input::Key(k) = input
            && !k.mods.control_key()
            && !k.mods.alt_key()
        {
            match k.key {
                Key::Named(NamedKey::Enter) => {
                    self.find_go(false, Some(k.mods.shift_key()));
                    return true;
                }
                Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::ArrowUp) => {
                    self.find_go(false, Some(k.key == Key::Named(NamedKey::ArrowUp)));
                    return true;
                }
                _ => {}
            }
        }
        let mut ui = ui!(self, now);
        let Some(f) = &mut self.find else { return false };
        match f.field.handle(&mut ui, host, input) {
            Reply::Action(kvero_ui::widgets::textfield::FieldAction::Changed) => {
                // Searching from where the match was: typing on keeps it if it still matches.
                let t = self.tabs.active_mut();
                if let Some((a, _)) = t.editor.field().selection() {
                    t.editor.field_mut().set_cursor(a);
                }
                self.find_go(false, None);
                true
            }
            r => r.redraw(),
        }
    }
}

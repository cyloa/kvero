//! Which widget has the keyboard. It is worked out from the top modal, `focus`, the active tab
//! and the find bar ([`AppState::focus_target`]), never switched on and off by hand: code
//! changes those, and [`AppState::reconcile_focus`] tells the widgets, once per input or
//! event, and where something must have the keyboard at once (a modal shown, a click that
//! moves the focus).
//!
//! `focus` keeps the part the user asked for. The results (and the cell viewer beside them)
//! can only have the keyboard while the active tab has something there
//! ([`QueryTab::results_focusable`](crate::tab::QueryTab::results_focusable)); until then the
//! editor has it in their place ([`AppState::focus_in_use`]), and the viewer only while a
//! result shows, the messages having it otherwise. So a run that ends in an error keeps the
//! focus on its messages, and a tab switch or a run that clears the results gives it back to
//! them once there is something to show, without anything moving it by hand.

use kvero_engine::TabId;
use kvero_ui::widgets::Host;

use crate::keymap::Focus;

use super::AppState;

/// Who has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusTarget {
    /// The modal at this depth of the stack: the top one takes all input.
    Modal(usize),
    Editor(TabId),
    /// The results of the tab: the grid and the messages keep no focus of their own; the
    /// filter of result `filter` has the keyboard once something is typed in it, or Ctrl+F
    /// opened it.
    Results {
        tab: TabId,
        filter: Option<usize>,
    },
    Viewer,
    Find,
    /// The sidebar, which shows the schema tree of the tab's connection.
    Sidebar(TabId),
}

impl AppState {
    /// The part of the window that has the keyboard under the modals: the one the user asked
    /// for, or the editor while that is the results and the active tab has nothing in them, or
    /// the sidebar folded away.
    /// The cell viewer shows a cell of the result that shows: over the messages it is not
    /// drawn, and they have the keyboard in its place.
    pub(super) fn focus_in_use(&self) -> Focus {
        let t = self.tabs.active();
        match self.focus {
            // A page is in the editor's place, and has the keyboard there.
            Focus::Results | Focus::Viewer | Focus::Find if t.page().is_some() => Focus::Editor,
            Focus::Results | Focus::Viewer if !t.results_focusable() => Focus::Editor,
            // A sidebar folded away has nothing to type into.
            Focus::Sidebar if self.panes.side_folded => Focus::Editor,
            Focus::Viewer if t.current_result().is_none() => Focus::Results,
            f => f,
        }
    }

    /// Who has the keyboard now.
    pub(super) fn focus_target(&self) -> FocusTarget {
        if let Some(top) = self.modals.len().checked_sub(1) {
            return FocusTarget::Modal(top);
        }
        let t = self.tabs.active();
        match self.focus_in_use() {
            Focus::Editor => FocusTarget::Editor(t.id()),
            Focus::Results => {
                let filter = t.current_index().ok().filter(|&i| t.results()[i].filter_open());
                FocusTarget::Results { tab: t.id(), filter }
            }
            Focus::Viewer => FocusTarget::Viewer,
            Focus::Find => FocusTarget::Find,
            Focus::Sidebar => FocusTarget::Sidebar(t.id()),
        }
    }

    /// Tells the widgets who has the keyboard, if that changed since they were last told.
    pub(super) fn reconcile_focus(&mut self, host: &mut dyn Host) {
        let target = self.focus_target();
        if self.focused != Some(target) {
            self.move_focus(host, target);
        }
        // The sidebar shows the schema tree of the active tab's connection, which a tab switch
        // or a schema made again changes without the focus moving: the tree that shows is told
        // each time whether it has the keys.
        let lit = self.sidebar.focused && self.sidebar.tree_focused;
        if let Some(tree) = self.schemas.tree_mut(self.tabs.active()) {
            tree.set_focused(host, lit);
        }
    }

    /// A modal was just put on top: it takes the keyboard, even when one that was at its depth
    /// had it.
    pub(super) fn focus_new_modal(&mut self, host: &mut dyn Host) {
        let target = self.focus_target();
        self.move_focus(host, target);
    }

    /// The widget that had the keyboard loses it, then `to` takes it.
    fn move_focus(&mut self, host: &mut dyn Host, to: FocusTarget) {
        if let Some(from) = self.focused.replace(to) {
            self.unfocus(host, from, to);
        }
        self.focus_on(host, to);
    }

    /// Tells `from`'s widget it lost the keyboard to `to`. One that is gone (a closed tab, a
    /// modal taken off) is told nothing.
    fn unfocus(&mut self, host: &mut dyn Host, from: FocusTarget, to: FocusTarget) {
        match from {
            FocusTarget::Modal(depth) => {
                if let Some(m) = self.modals.get_mut(depth) {
                    m.set_focused(host, false);
                }
            }
            FocusTarget::Editor(tab) => {
                if let Some(t) = self.tabs.get_mut(tab) {
                    t.editor.set_focused(host, false);
                }
            }
            FocusTarget::Results { tab, .. } => {
                // A filter typed into keeps the keyboard it took as typing started.
                let keep = match to {
                    FocusTarget::Results { tab: t, filter } if t == tab => filter,
                    _ => None,
                };
                let Some(t) = self.tabs.get_mut(tab) else { return };
                for (i, r) in t.results_mut().enumerate() {
                    if r.filter.focused() && Some(i) != keep {
                        r.filter.set_focused(host, false);
                        // Left empty, it goes.
                        r.filter_asked = false;
                    }
                }
                // A filter typed into when the run started is now of the stale result.
                if let Some(s) = t.stale_mut() {
                    s.release_keyboard(host);
                }
            }
            FocusTarget::Viewer => self.viewer.focused = false,
            FocusTarget::Find => {
                if let Some(f) = &mut self.find
                    && f.field.focused()
                {
                    f.field.set_focused(host, false);
                }
            }
            FocusTarget::Sidebar(_) => self.sidebar.focused = false,
        }
    }

    /// Tells `to`'s widget it has the keyboard.
    fn focus_on(&mut self, host: &mut dyn Host, to: FocusTarget) {
        match to {
            FocusTarget::Modal(depth) => {
                if let Some(m) = self.modals.get_mut(depth) {
                    m.set_focused(host, true);
                }
            }
            // A page's editor stays without the keyboard, so nothing is typed into it.
            FocusTarget::Editor(tab) => {
                if let Some(t) = self.tabs.get_mut(tab).filter(|t| t.page().is_none()) {
                    t.editor.set_focused(host, true);
                }
            }
            FocusTarget::Results { tab, filter } => {
                if let Some(r) = self.tabs.get_mut(tab).zip(filter).and_then(|(t, i)| t.result_mut(i))
                    && !r.filter.focused()
                {
                    r.filter.set_focused(host, true);
                }
            }
            FocusTarget::Viewer => self.viewer.focused = true,
            FocusTarget::Find => {
                if let Some(f) = &mut self.find
                    && !f.field.focused()
                {
                    f.field.set_focused(host, true);
                }
            }
            FocusTarget::Sidebar(_) => {
                self.sidebar.focused = true;
                // Coming back to the tree is using it: its top level loads.
                if self.sidebar.tree_focused {
                    self.load_schema_roots(false);
                }
            }
        }
    }

    /// Gives `f` the keyboard (under a modal: once the modals are gone).
    pub(super) fn set_focus(&mut self, host: &mut dyn Host, f: Focus) {
        self.focus = f;
        self.reconcile_focus(host);
    }
}

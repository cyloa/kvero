//! The activity bar's side of the state (PLAN-AZURE-VIEW section 3): which view the sidebar's
//! upper zone shows, and whether the sidebar is folded away. Both are kept in the session.

use std::time::Instant;

use kvero_ui::widgets::{Host, Input, Ui};
use kvero_ui::window::MouseButton;

use crate::activity::{ActivityBar, Button};
use crate::keymap::Focus;
use crate::sidebar::{SideTip, View};

use super::AppState;
use super::pointer::Capture;

impl AppState {
    /// What the sidebar's list says at (x, y) ([`crate::sidebar::Sidebar::tip`]).
    pub(super) fn side_tip(&mut self, x: f64, y: f64) -> Option<String> {
        if self.panes.side_folded {
            return None;
        }
        match self.sidebar.tip(x, y)? {
            SideTip::Text(text) => Some(text),
            SideTip::Statement(id) => self.statement_tip(id),
        }
    }

    /// The views the activity bar offers ([`ActivityBar::views`]).
    pub(super) fn views(&self) -> Vec<View> {
        ActivityBar::views(self.settings.azure_view)
    }

    /// Shows `view` in the sidebar's upper zone, bringing the sidebar back if it was folded
    /// away; with `focus` (its key) the keyboard goes to the sidebar too. A view the settings
    /// hide is not shown.
    pub(super) fn show_view(&mut self, host: &mut dyn Host, view: View, focus: bool) {
        if !self.views().contains(&view) {
            return;
        }
        let changed = self.sidebar.view() != view || self.panes.side_folded;
        self.panes.side_folded = false;
        self.sidebar.set_view(view);
        self.rebuild_sidebar();
        if view == View::Azure && changed {
            self.azure_shown();
        }
        if focus {
            self.sidebar.tree_focused = false;
            self.set_focus(host, Focus::Sidebar);
        }
        if changed {
            self.touched();
        }
    }

    /// Ctrl+B, or a click on the view that shows: the sidebar folds away, or comes back. The
    /// keyboard leaves a sidebar that folds for the editor, and so does the pointer, with what
    /// it drags there.
    pub(super) fn toggle_sidebar(&mut self, host: &mut dyn Host, now: Instant) {
        self.panes.side_folded = !self.panes.side_folded;
        if self.panes.side_folded {
            if self.focus == Focus::Sidebar {
                self.set_focus(host, Focus::Editor);
            }
            self.pointer_leaves_sidebar(host, now);
        }
        if !self.panes.side_folded && self.sidebar.view() == View::Azure {
            self.azure_shown();
        }
        self.touched();
    }

    /// The sidebar folded away under the pointer: nothing of it stays lit, no tooltip of it
    /// shows, and a drag in it or of its divider is over, as the release will not reach it.
    fn pointer_leaves_sidebar(&mut self, host: &mut dyn Host, now: Instant) {
        self.panes.side_split.let_go();
        self.tip.hide();
        let mut ui = ui!(self, now);
        if self.panes.capture == Some(Capture::Sidebar) {
            let (x, y) = self.panes.pointer;
            let release = Input::Release { x, y, button: MouseButton::Left };
            self.sidebar.handle(&mut ui, host, &release, self.schemas.pane(self.tabs.active()));
        }
        self.sidebar.handle(&mut ui, host, &Input::PointerLeft, self.schemas.pane(self.tabs.active()));
        if matches!(self.panes.capture, Some(Capture::Sidebar | Capture::SideSplit)) {
            self.panes.capture = None;
        }
    }

    /// A click on the activity bar's `button`: another view shows, the one that shows folds the
    /// sidebar away or brings it back, and one at the bar's foot does what its key does.
    pub(super) fn activity_click(&mut self, host: &mut dyn Host, button: Button, now: Instant) {
        match button {
            Button::View(view) if view == self.sidebar.view() => self.toggle_sidebar(host, now),
            Button::View(view) => self.show_view(host, view, false),
            Button::Does(action) => self.act(host, action, now),
        }
    }
}

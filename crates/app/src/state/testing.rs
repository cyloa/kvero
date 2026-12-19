//! What the app's tests (and the measuring example) read and change of the state, behind the
//! `testing` feature, which only the app's own dev-dependency turns on: the binary carries none
//! of it, and the state's fields stay private. The tests reach this through their rig
//! (`tests/gui/support`) only, so a change to the state's shape changes this file and the rig,
//! not the tests.
//!
//! The readers hand out what is drawn from. The few writers do what a test cannot do with keys
//! and clicks without walking the window by position: put text and a caret into an editor,
//! select a row or a tree node, fix the wall clock for pin ages, forget the schemas loaded so
//! far, hold a grant the card would not offer, load the rest of a paused result without
//! its question (the measuring example), or give a result the render hint a KQL query's
//! `render` makes, which no SQL engine sends.

use std::sync::Arc;
use std::time::{Instant, SystemTime};

use kvero_core::config::Connection;
use kvero_core::result::chart::Render;
use kvero_engine::PinInfo;
use kvero_ui::canvas::Rect;
use kvero_ui::text::Text;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::editor::Editor;
use kvero_ui::widgets::menu::{Entry, Menu};
use kvero_ui::widgets::tabs::Tabs;

use super::{AppState, Modal, TabSet};
use crate::connections::Connections;
use crate::control::BridgeId;
use crate::export::Job;
use crate::find::FindBar;
use crate::keymap::Focus;
use crate::layout::Layout;
use crate::mcp_hub::{GrantFor, Hub};
use crate::pins::Pinning;
use crate::schema::ConnSchema;
use crate::sidebar::{Row, Sidebar};
use crate::viewer::CellViewer;

/// An item of the menu that shows, as a test reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuLine {
    pub label: String,
    /// It has a tick (the time range the tab has).
    pub ticked: bool,
    /// The keys are on it.
    pub lit: bool,
}
impl AppState {
    /// The listed App Insights resources and workspaces reach a test's fake server at `url`,
    /// whose certificate the CA in `ca` signed; the engine is told at once.
    pub fn reach_azure_at(&mut self, url: String, ca: String) {
        self.conns.reach_azure_at(url, ca);
        self.rebuild_azure();
        self.send_config();
    }

    /// The tabs, in the strip's order.
    pub fn tabs(&self) -> &TabSet {
        &self.tabs
    }

    /// The tab strip, with the tabs as the last frame drew them.
    pub fn strip(&self) -> &Tabs {
        &self.strip
    }

    /// The editor of tab `i`, to put text and a caret into it as a paste and a click would.
    pub fn editor_mut(&mut self, i: usize) -> &mut Editor {
        &mut self.tabs[i].editor
    }

    /// The items of the menu that is open, as it lists them, and which is lit; empty with none
    /// open. Separators are left out. [`AppState::menu_items`] gives the lines as the list shows them.
    pub fn menu_entries(&self) -> (Vec<kvero_ui::widgets::menu::MenuItem>, Option<kvero_ui::widgets::menu::MenuItem>) {
        use kvero_ui::widgets::menu::Entry;
        let Some(m) = &self.menu else { return (Vec::new(), None) };
        let item = |e: &Entry<_>| if let Entry::Item(it, _) = e { Some(it.clone()) } else { None };
        (m.entries().iter().filter_map(item).collect(), m.hovered().and_then(|i| m.entries().get(i)).and_then(item))
    }

    /// Tab `i` sends its runs with `range` from now on, as the time range picker does.
    pub fn set_time_range(&mut self, i: usize, range: kvero_core::driver::TimeRange) {
        self.tabs[i].set_time_range(range);
    }

    /// Whether the box in the bar of the time range is lit at `now`: an entry of the history
    /// just changed the active tab's range.
    pub fn range_lit(&self, now: Instant) -> bool {
        self.range_box_look(now).lit
    }

    /// What the bar of the time range over the active editor says, if it shows: the box's
    /// label, and why the query sets the range when it does.
    pub fn range_bar(&self) -> Option<(String, Option<String>)> {
        self.range_bar_text().map(|t| (t.label, t.why))
    }

    /// The keys completion knows of the `dynamic` column `column` in the results of connection
    /// `connection`, most rows first: none until a result's have been read.
    pub fn dynamic_keys(&self, connection: &str, column: &str) -> Vec<String> {
        self.dynamic_keys.with(connection, |k| k.keys(column, &[]).to_vec())
    }

    /// The items of the context menu or list that shows, separators left out.
    pub fn menu_items(&self) -> Option<Vec<MenuLine>> {
        let m = self.menu.as_ref()?;
        let lines = m.entries().iter().enumerate().filter_map(|(i, e)| match e {
            Entry::Item(it, _) => Some(MenuLine { label: it.label.clone(), ticked: it.checked == Some(true), lit: m.hovered() == Some(i) }),
            Entry::Separator | Entry::Title(_) | Entry::About(_) => None,
        });
        Some(lines.collect())
    }

    /// The starter queries the active tab's empty editor lists, by their titles, and where the
    /// last frame drew the line of each that shows.
    pub fn starter_lines(&self) -> (Vec<&'static str>, Vec<Rect>) {
        (self.listed_starters().iter().map(|s| s.title).collect(), self.starters.rows().to_vec())
    }

    /// Where the menu that shows was drawn last.
    pub fn menu_rect(&self) -> Option<Rect> {
        self.menu.as_ref().map(Menu::rect)
    }

    /// Where the menu that shows drew its item `label` (greyed or not).
    pub fn menu_item_rect(&self, label: &str) -> Option<Rect> {
        let m = self.menu.as_ref()?;
        let r = m.rect();
        let x = f64::from(r.x + r.w / 2);
        let is = |y: &i32| m.line_at(x, f64::from(*y)).and_then(|i| m.entries().get(i)).is_some_and(|e| matches!(e, Entry::Item(it, _) if it.label == label));
        let ys: Vec<i32> = (r.y..r.bottom()).filter(is).collect();
        Some(Rect::new(r.x, *ys.first()?, r.w, ys.len() as i32))
    }

    /// Tab `i` loads the rest of its paused result, as "Load the rest" has it.
    pub fn load_all(&mut self, i: usize) {
        self.tabs[i].load_rest();
    }

    /// Presses `hit` of the open chart setup, as a click on it does, whether or not it shows;
    /// then the state settles as after an input.
    pub fn press_setup(&mut self, hit: crate::results::chart::setup::SetupHit, now: Instant) {
        self.setup_pressed(hit, now);
        self.settle();
    }

    /// The result that shows in the active tab takes `render` as its render hint, as a driver
    /// attaches the chart a query asks for; then the state settles as after an event.
    pub fn set_render(&mut self, render: Option<Render>) {
        if let Some(r) = self.tabs.active_mut().current_result_mut() {
            r.set.set_render(render.map(Arc::new));
        }
        self.settle();
    }

    /// The part of the window that has the keyboard (under the modals): the one asked for, or
    /// the editor in place of results that have nothing to focus.
    pub fn focus(&self) -> Focus {
        self.focus_in_use()
    }

    /// The modals, the one on top last.
    pub fn modals(&self) -> &[Modal] {
        &self.modals
    }

    /// The modal on top, to fill in what typing into it would.
    pub fn top_modal_mut(&mut self) -> Option<&mut Modal> {
        self.modals.last_mut()
    }

    pub fn sidebar(&self) -> &Sidebar {
        &self.sidebar
    }

    /// Puts the cursor of the sidebar's connection list, the part above the schema tree, on
    /// `row`, as the arrow keys would.
    pub fn select_in_sidebar(&mut self, row: &Row) {
        self.sidebar.select(row);
    }

    /// Gives the sidebar's keys to its connection list instead of the schema tree, as Tab does.
    pub fn focus_sidebar_list(&mut self) {
        self.sidebar.tree_focused = false;
    }

    /// The schema of connection `id`, as its tree shows it.
    pub fn schema(&self, id: &str) -> Option<&ConnSchema> {
        self.schemas.get(id)
    }

    /// Puts the cursor of connection `id`'s tree on node `node`, as the arrow keys would.
    pub fn select_in_tree(&mut self, id: &str, node: u64, now: Instant) {
        if let Some(s) = self.schemas.get_mut(id) {
            s.tree.select(node, now);
        }
    }

    /// Forgets every schema loaded so far, as at the start: what is needed is asked for again.
    pub fn forget_schemas(&mut self) {
        self.schemas.clear();
    }

    /// Where the last frame put each part of the window.
    pub fn layout(&self) -> &Layout {
        &self.panes.layout
    }

    /// The find bar over the editor, while it shows.
    pub fn find_bar(&self) -> Option<&FindBar> {
        self.find.as_ref()
    }

    /// The cell viewer, open or not.
    pub fn viewer(&self) -> &CellViewer {
        &self.viewer
    }

    pub fn viewer_open(&self) -> bool {
        self.viewer_open
    }

    /// The export under way.
    pub fn export_job(&self) -> Option<&Job> {
        self.export.as_ref()
    }

    /// The pins in Local, as the engine last reported them.
    pub fn pins(&self) -> &[PinInfo] {
        self.pins.list()
    }

    /// The pins and refreshes under way.
    pub fn pinning(&self) -> &[Pinning] {
        self.pins.under_way()
    }

    /// The MCP bridges, their requests and the MCP tabs.
    pub fn mcp(&self) -> &Hub {
        &self.mcp
    }

    /// Gives bridge `bridge` a grant on `conn`, as the card does when its grant is ticked; also
    /// where the card would offer none. Whether it was given.
    pub fn grant(&mut self, bridge: BridgeId, conn: &Connection, how: GrantFor, now: Instant) -> bool {
        self.mcp.grant(bridge, conn, self.conns.file.ssh_profiles(), how, now)
    }

    pub fn conns(&self) -> &Connections {
        &self.conns
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// The UI's text, to measure with.
    pub fn text_mut(&mut self) -> &mut Text {
        &mut self.text
    }

    /// Pin ages are measured from `at` instead of the clock, so images of them hold still.
    pub fn fix_wall_clock(&mut self, at: SystemTime) {
        self.fixed_time = Some(at);
    }
}

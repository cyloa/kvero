//! The pointer: presses, drags, the wheel and the cursor's shape over each part of the
//! window. What is under the pointer is worked out in one place ([`AppState::region_at`]). A
//! drag goes on where it started: the state keeps which widget took the press ([`Capture`]),
//! apart from the grid, which holds a press it took itself ([`Grid::held`]).
//!
//! [`Grid::held`]: kvero_ui::widgets::grid::Grid::held

use std::time::Instant;

use kvero_engine::TabId;
use kvero_ui::canvas::Rect;
use kvero_ui::widgets::statusbar::StatusAction;
use kvero_ui::widgets::tabs::TabsAction;
use kvero_ui::widgets::{Host, Input, Reply, Ui};
use kvero_ui::window::{CursorIcon, MouseButton};

use crate::find::FindHit;
use crate::keymap::Focus;
use crate::results::View;

use super::AppState;

/// What a click on a segment of the status bar does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusCmd {
    /// The connection's environment and name: the switcher.
    Switcher,
    /// The badge of the MCP requests that wait: the request card.
    McpCard,
    /// The time range (Azure Monitor Logs): the list of ranges.
    TimeRange,
    /// The watch that runs, or why it ended: its menu.
    Watch,
    /// The open transaction, or the failed one: Commit and Roll back.
    Transaction,
    /// The last of the grid's keys: every key there is.
    Keys,
}

impl StatusCmd {
    /// What the click does, and the key that does the same.
    pub(super) fn tip(self) -> &'static str {
        match self {
            StatusCmd::Switcher => "Change this tab's connection (Ctrl+P)",
            StatusCmd::McpCard => "Look at the request (Ctrl+Shift+A)",
            StatusCmd::TimeRange => "Choose the time range (Ctrl+Shift+D)",
            StatusCmd::Watch => "What there is to do with the watch",
            StatusCmd::Transaction => "Commit or roll back",
            StatusCmd::Keys => "Keyboard shortcuts (Shift+F1)",
        }
    }
}

/// What the pointer is dragging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Capture {
    SideSplit,
    EditSplit,
    /// The divider between the chart and the grid in the split view.
    ChartSplit,
    Editor,
    Sidebar,
    Viewer,
    Messages,
    /// Tab `.0`, held in the strip, which may be dragged to another place.
    Tabs(TabId),
    /// A press on a Query Store's page: hours picked on its chart, a plan's text selected.
    Page,
}

/// The part of the window at a point, as the last frame laid it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Region {
    Status,
    /// The activity bar left of the sidebar: a click on one of its buttons.
    Activity,
    /// The switch over an MCP tab's editor: whether the edited SQL goes back.
    McpSwitch,
    /// The box in the bar of the time range over the editor: its list.
    RangeBox,
    Tabs,
    Sidebar,
    /// The find bar, over the top right of the editor.
    Find(FindHit),
    Editor,
    /// The strip of the results' sub-tabs.
    ResultTabs,
    /// The band over the results while a query runs: a click cancels it.
    Band,
    /// The cell viewer, beside the grid.
    Viewer,
    /// The filter strip over the grid; `close`: its ✕.
    Filter {
        close: bool,
    },
    /// The result body showing the messages.
    Messages,
    /// The result body showing a result's grid (or nothing yet).
    Grid,
    Nothing,
}

impl Region {
    /// Whether the region is part of the result body.
    fn in_result_body(self) -> bool {
        matches!(self, Region::Viewer | Region::Filter { .. } | Region::Messages | Region::Grid)
    }
}

impl AppState {
    /// What is at (x, y). The find bar lies over the editor, and the viewer and the filter
    /// strip within the result body: those are taken first.
    pub(super) fn region_at(&self, x: f64, y: f64) -> Region {
        let l = &self.panes.layout;
        if l.status.contains(x, y) {
            Region::Status
        } else if l.activity.contains(x, y) {
            Region::Activity
        } else if l.mcp_switch.contains(x, y) {
            Region::McpSwitch
        } else if l.range_box.contains(x, y) {
            Region::RangeBox
        } else if l.tabs.contains(x, y) {
            Region::Tabs
        } else if l.sidebar.contains(x, y) {
            Region::Sidebar
        } else if let Some(hit) = self.find.as_ref().and_then(|f| f.hit(x, y)) {
            Region::Find(hit)
        } else if l.editor.contains(x, y) {
            Region::Editor
        } else if l.result_tabs.contains(x, y) {
            Region::ResultTabs
        } else if l.band.contains(x, y) {
            Region::Band
        } else if l.viewer.contains(x, y) {
            Region::Viewer
        } else if l.filter.contains(x, y) {
            Region::Filter { close: l.filter_close.contains(x, y) }
        } else if l.result_body.contains(x, y) {
            if self.tabs.active().view() == View::Messages { Region::Messages } else { Region::Grid }
        } else {
            Region::Nothing
        }
    }

    pub fn cursor(&self) -> CursorIcon {
        if let Some(c) = self.panes.divider_cursor() {
            return c;
        }
        if !self.modals.is_empty() {
            return CursorIcon::Default;
        }
        let (x, y) = self.panes.pointer;
        let region = self.region_at(x, y);
        let t = self.tabs.active();
        if region == Region::ResultTabs && self.menu.is_none() && t.result_tabs().controls.hit(x, y).is_some() {
            return CursorIcon::Pointer;
        }
        if self.strip.dragging() {
            return CursorIcon::Grabbing;
        }
        if self.band_lit() {
            return CursorIcon::Pointer;
        }
        if region == Region::Editor && self.panes.capture.is_none() && self.starters.hit(x, y).is_some() {
            return CursorIcon::Pointer;
        }
        if let Some(p) = t.page() {
            if region == Region::Editor || self.panes.capture == Some(Capture::Page) {
                return p.cursor_icon(x, y);
            }
        } else if matches!(region, Region::Editor | Region::Find(_)) || self.panes.capture == Some(Capture::Editor) {
            return t.editor.cursor_icon();
        }
        if let Some(r) = t.current_result()
            && (region.in_result_body() || r.body_held())
        {
            return r.body_cursor_icon(x, y);
        }
        // The messages' text can be selected.
        if t.view() == View::Messages && !t.messages().lines.is_empty() && (region.in_result_body() || self.panes.capture == Some(Capture::Messages)) {
            return CursorIcon::Text;
        }
        CursorIcon::Default
    }

    pub(super) fn pointer_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let (x, y) = self.panes.pointer;
        // A drag goes on where it started.
        if let Some(cap) = self.panes.capture {
            // A tab is held by the left button, and only its release lets go: the strip goes by
            // the same release, so another button's leaves the two holding together.
            let release = match cap {
                Capture::Tabs(_) => matches!(input, Input::Release { button: MouseButton::Left, .. }),
                _ => matches!(input, Input::Release { .. }),
            };
            let redraw = self.captured(host, cap, input, now);
            if release {
                self.panes.capture = None;
                if matches!(cap, Capture::SideSplit | Capture::EditSplit) {
                    self.touched();
                }
            }
            return redraw || release;
        }
        // The grid holds a press it took, or the chart a zoom's drag: it follows the pointer,
        // and the release ends it. The pointer leaving the window goes on below, where the
        // chart takes it as the end of its drag (the grid keeps its own: on X11 the pointer
        // comes back with the button held). A press while it holds is one whose release went
        // elsewhere: the hold ends, and the press goes where it lands.
        if self.tabs.active().current_result().is_some_and(|r| r.body_held()) {
            match input {
                Input::PointerMove { .. } => return self.grid_input(host, input, now),
                Input::Release { .. } => {
                    self.grid_input(host, input, now);
                    return true;
                }
                Input::Press { .. } => {
                    let mut ui = ui!(self, now);
                    if let Some(r) = self.tabs.active_mut().current_result_mut() {
                        r.end_hold(&mut ui, host);
                    }
                }
                Input::PointerLeft => {}
                _ => return false,
            }
        }
        let region = self.region_at(x, y);
        let mut ui = ui!(self, now);
        // The dividers first: they take presses a few pixels either side of the line.
        let (taken, mut redraw) = self.panes.divider_input(&mut ui, host, input);
        if taken {
            return true;
        }
        match input {
            Input::PointerMove { .. } | Input::PointerLeft => {
                let (px, py) = if matches!(input, Input::PointerLeft) { (-1.0, -1.0) } else { (x, y) };
                redraw |= self.over_band(region == Region::Band && !matches!(input, Input::PointerLeft));
                redraw |= self.range_hover_at(px, py);
                redraw |= self.starters.pointer_move(px, py);
                // The result strip's controls light under the pointer, and say what they do
                // once it rests on one.
                // So do the tabs, with their whole name and what they are doing, and a table or
                // column of the schema tree, with what it holds.
                // So does the activity bar's button, with its name and key.
                let schema_tip = self.schema_tip(px, py).is_some();
                redraw |= self.activity.pointer_move(px, py);
                // A row of the sidebar may, once it is drawn under the pointer; so may the "+"
                // after the tabs, a part of the status bar that does something, and a column's
                // header.
                let side_tip = !self.panes.side_folded && self.sidebar.may_tip(px, py);
                let frame_tip = self.band_lit() || self.strip.over_new(px, py) || self.status.action_at(px, py).is_some() || self.header_tip(px, py).is_some();
                // And what is on a Query Store's page, and the texts it cuts.
                let bar_tip = self.activity.tip(px, py).is_some() || side_tip || frame_tip || self.page_tip(px, py).is_some();
                let controls = &mut self.tabs.active_mut().result_tabs_mut().controls;
                redraw |= controls.pointer_move(px, py);
                let tip = schema_tip || bar_tip || controls.tip(px, py).is_some() || self.strip.tab_at(px, py).is_some();
                redraw |= if tip { self.tip.pointer_moved(px, py, now) } else { self.tip.hide() };
                let mut ui = ui!(self, now);
                redraw |= self.strip.handle(&mut ui, host, input).redraw();
                // A sidebar folded away keeps the rects of its last draw, which lie under the
                // editor now.
                if !self.panes.side_folded {
                    redraw |= self.sidebar.handle(&mut ui, host, input, self.schemas.pane(self.tabs.active())).redraw();
                }
                // A page lights what is under the pointer on it.
                if self.tabs.active().page().is_some() {
                    redraw |= self.page_pointer(host, input, now);
                }
                // The result body's panes: what lights under the pointer, and where the wheel
                // goes.
                redraw |= self.grid_input(host, input, now);
                if self.tabs.active().view() == View::Messages {
                    redraw |= self.messages_input(host, input, now);
                }
                if self.viewer_open {
                    redraw |= self.viewer_input(host, input, now);
                }
                redraw
            }
            Input::Press { button, .. } => self.press(host, input, *button, now),
            Input::Release { .. } => redraw,
            Input::WheelLines { .. } | Input::WheelPixels { .. } => {
                let lines = matches!(input, Input::WheelLines { .. });
                let t = self.tabs.active_mut();
                match region {
                    Region::Tabs if lines => self.strip.handle(&mut ui, host, input).redraw(),
                    Region::Sidebar => self.sidebar.handle(&mut ui, host, input, self.schemas.pane(self.tabs.active())).redraw(),
                    Region::Editor if t.page().is_some() => self.page_pointer(host, input, now),
                    Region::Find(_) | Region::Editor => t.editor.handle(&mut ui, host, input).redraw(),
                    Region::Viewer => self.viewer_input(host, input, now),
                    Region::Filter { .. } | Region::Messages | Region::Grid => match t.view() {
                        View::Messages => self.messages_input(host, input, now),
                        View::Result(_) => self.grid_input(host, input, now),
                        // The result of the run before is only shown: it does not scroll.
                        View::Stale => false,
                    },
                    Region::Status
                    | Region::Activity
                    | Region::McpSwitch
                    | Region::RangeBox
                    | Region::Tabs
                    | Region::ResultTabs
                    | Region::Band
                    | Region::Nothing => false,
                }
            }
            _ => redraw,
        }
    }

    fn press(&mut self, host: &mut dyn Host, input: &Input, button: MouseButton, now: Instant) -> bool {
        let (x, y) = self.panes.pointer;
        match self.region_at(x, y) {
            Region::Status => {
                let mut ui = ui!(self, now);
                match self.status.handle(&mut ui, host, input) {
                    Reply::Action(StatusAction::Clicked(StatusCmd::Switcher)) => self.open_switcher(host, now),
                    Reply::Action(StatusAction::Clicked(StatusCmd::McpCard)) => self.open_mcp_card(host, now),
                    Reply::Action(StatusAction::Clicked(StatusCmd::Watch)) => self.watch_menu(),
                    Reply::Action(StatusAction::Clicked(StatusCmd::Transaction)) => self.transaction_menu(),
                    Reply::Action(StatusAction::Clicked(StatusCmd::Keys)) => self.open_key_sheet(host),
                    Reply::Action(StatusAction::Clicked(StatusCmd::TimeRange)) => self.range_list(super::range::ListFrom::Status, now),
                    _ => {}
                }
                true
            }
            // A click, never a drag: the bar takes no capture.
            Region::Activity => {
                if button == MouseButton::Left
                    && let Some(b) = self.activity.hit(x, y)
                {
                    self.activity_click(host, b, now);
                }
                true
            }
            Region::McpSwitch if button == MouseButton::Left => {
                self.mcp_toggle_send_back();
                true
            }
            Region::McpSwitch => false,
            Region::RangeBox if button == MouseButton::Left => {
                self.range_list(super::range::ListFrom::Bar, now);
                true
            }
            Region::RangeBox => false,
            Region::Tabs => {
                let mut ui = ui!(self, now);
                match self.strip.handle(&mut ui, host, input) {
                    Reply::Action(TabsAction::Select(i)) => {
                        // The press holds the tab: its moves may drag it, wherever they go.
                        if self.strip.holds()
                            && let Some(tab) = self.tabs.id_at(i)
                        {
                            self.panes.capture = Some(Capture::Tabs(tab));
                        }
                        self.activate_at(host, i);
                        true
                    }
                    Reply::Action(TabsAction::Rename(i)) => {
                        if let Some(tab) = self.tabs.id_at(i) {
                            self.start_rename(host, tab);
                        }
                        true
                    }
                    Reply::Action(TabsAction::Menu(i, at)) => {
                        self.tab_strip_menu(i, at, false);
                        true
                    }
                    Reply::Action(TabsAction::StripMenu(at)) => {
                        self.empty_strip_menu(at);
                        true
                    }
                    Reply::Action(TabsAction::Close(i)) => {
                        if let Some(tab) = self.tabs.id_at(i) {
                            self.request_close(host, tab, now);
                        }
                        true
                    }
                    Reply::Action(TabsAction::New) => {
                        self.new_tab(host);
                        true
                    }
                    Reply::Action(TabsAction::More(at)) => {
                        self.tab_menu(at);
                        true
                    }
                    r => r.redraw(),
                }
            }
            Region::Sidebar => {
                if self.focus != Focus::Sidebar {
                    self.set_focus(host, Focus::Sidebar);
                }
                let mut ui = ui!(self, now);
                let r = self.sidebar.handle(&mut ui, host, input, self.schemas.pane(self.tabs.active()));
                if button == MouseButton::Left {
                    self.panes.capture = Some(Capture::Sidebar);
                }
                self.side_reply(host, r, now);
                true
            }
            Region::Find(hit) if button == MouseButton::Left => {
                match hit {
                    FindHit::Previous => self.find_go(false, Some(true)),
                    FindHit::Next => self.find_go(false, Some(false)),
                    FindHit::Close => self.close_find(host),
                    FindHit::Field => {
                        if self.focus != Focus::Find {
                            self.set_focus(host, Focus::Find);
                        }
                        let mut ui = ui!(self, now);
                        if let Some(f) = &mut self.find {
                            f.field.handle(&mut ui, host, input);
                        }
                    }
                }
                true
            }
            // A Query Store page in the editor's place takes its presses itself.
            Region::Editor if self.tabs.active().page().is_some() => {
                if self.focus != Focus::Editor {
                    self.set_focus(host, Focus::Editor);
                }
                self.page_pointer(host, input, now);
                true
            }
            // A line of the empty editor's starter queries puts its query in; a right click
            // opens the editor's menu, with the caret moved to the place clicked, where what it
            // puts in goes, unless that is in the selection, which the menu is then for.
            Region::Editor if button == MouseButton::Left && self.starters.hit(x, y).is_some() => self.starter_clicked(host, x, y),
            Region::Editor if button == MouseButton::Right => {
                if self.focus != Focus::Editor {
                    self.set_focus(host, Focus::Editor);
                }
                self.tabs.active_mut().editor.field_mut().caret_to_point(&mut self.text, x, y);
                self.editor_menu((x as i32, y as i32));
                true
            }
            // Other buttons go through the find bar to the editor under it.
            Region::Find(_) | Region::Editor => {
                if self.focus != Focus::Editor {
                    self.set_focus(host, Focus::Editor);
                }
                let mut ui = ui!(self, now);
                self.tabs.active_mut().editor.handle(&mut ui, host, input);
                if button == MouseButton::Left {
                    self.panes.capture = Some(Capture::Editor);
                }
                true
            }
            Region::ResultTabs if let Some(hit) = self.tabs.active().result_tabs().controls.hit(x, y) => {
                if button == MouseButton::Left {
                    self.strip_pressed(host, hit, now);
                }
                true
            }
            Region::ResultTabs => {
                let t = self.tabs.active_mut();
                // The strip's tabs are those of the last frame: a result's may have gone since
                // (a run started, or an MCP tab dropped it), the stale result's too (its run
                // gave a result or ended), and the tab shows only what is there.
                if let Some(v) = t.result_tabs().hit(x, y)
                    && t.show(v)
                {
                    let f = if matches!(v, View::Result(_)) { Focus::Results } else { self.focus };
                    self.set_focus(host, f);
                }
                true
            }
            Region::Band if button == MouseButton::Left => {
                self.cancel_what_runs(now);
                true
            }
            Region::Band => false,
            Region::Viewer => {
                if self.focus != Focus::Viewer {
                    self.set_focus(host, Focus::Viewer);
                }
                if button == MouseButton::Left {
                    self.viewer_input(host, input, now);
                    self.panes.capture = Some(Capture::Viewer);
                }
                true
            }
            Region::Filter { close: true } => {
                // The filter loses the keyboard with its text.
                if let Some(r) = self.tabs.active_mut().current_result_mut() {
                    r.clear_filter();
                }
                true
            }
            Region::Filter { close: false } => {
                if self.focus != Focus::Results {
                    self.set_focus(host, Focus::Results);
                }
                true
            }
            Region::Messages => {
                // The messages take the keyboard too, for Ctrl+A and Ctrl+C.
                if self.focus != Focus::Results {
                    self.set_focus(host, Focus::Results);
                }
                if button == MouseButton::Left {
                    self.messages_input(host, input, now);
                    self.panes.capture = Some(Capture::Messages);
                } else if button == MouseButton::Right {
                    // The selection stays, for the menu's Copy.
                    self.messages_menu((x as i32, y as i32), x, y);
                }
                true
            }
            Region::Grid => {
                if self.tabs.active().current_result().is_some() && self.focus != Focus::Results {
                    self.set_focus(host, Focus::Results);
                }
                // The grid holds a press it takes until the release; a right click opens its menu.
                self.grid_input(host, input, now);
                true
            }
            Region::Nothing => false,
        }
    }

    /// The pointer came over the band of a running query, or left it: whether that changes how
    /// it is drawn.
    fn over_band(&mut self, over: bool) -> bool {
        std::mem::replace(&mut self.panes.over_band, over) != over
    }

    /// Whether the band of a running query is lit: the pointer is over it, and nothing is over
    /// the window that would take the click.
    pub(super) fn band_lit(&self) -> bool {
        self.panes.over_band && !self.panes.layout.band.is_empty() && self.menu.is_none() && self.modals.is_empty()
    }

    /// Where the segment of the status bar that does `cmd` was drawn, for its menu; the bar's
    /// left end while it does not show.
    pub(super) fn status_menu_at(&self, cmd: StatusCmd) -> Rect {
        let segment = self.status.segments.iter().position(|s| s.action == Some(cmd)).and_then(|i| self.status.rect(i));
        segment.filter(|r| r.w > 0).unwrap_or_else(|| Rect::new(0, self.panes.layout.status.y, 0, 0))
    }

    /// Lets go of a tab held in the strip, if one is: the strip shows the tab that shows, in
    /// the order the tabs are in.
    pub(super) fn let_go_of_tab(&mut self) {
        if matches!(self.panes.capture, Some(Capture::Tabs(_))) {
            self.panes.capture = None;
            self.strip.let_go();
            self.strip.set_active(self.tabs.active_index());
        }
    }

    fn captured(&mut self, host: &mut dyn Host, cap: Capture, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        match cap {
            Capture::SideSplit | Capture::EditSplit | Capture::ChartSplit => self.panes.drag(cap, &mut ui, host, input),
            Capture::Sidebar => self.sidebar.handle(&mut ui, host, input, self.schemas.pane(self.tabs.active())).redraw(),
            Capture::Editor => self.tabs.active_mut().editor.handle(&mut ui, host, input).redraw(),
            Capture::Page => self.page_pointer(host, input, now),
            // A selection being dragged in a text pane takes the moves and the release only.
            Capture::Viewer | Capture::Messages if !matches!(input, Input::PointerMove { .. } | Input::Release { .. }) => false,
            Capture::Viewer => self.viewer_input(host, input, now),
            Capture::Messages => self.messages_input(host, input, now),
            // A press while a tab is held is one whose release went elsewhere: the hold ends, and
            // the press goes where it lands. The hold ends too once the held tab is no longer
            // where the strip holds it (a tab closed or opened before it, a key moved it).
            Capture::Tabs(_) if matches!(input, Input::Press { .. }) => {
                self.let_go_of_tab();
                self.pointer_input(host, input, now)
            }
            Capture::Tabs(tab) if self.strip.held() != self.tabs.index_of(tab) => {
                self.let_go_of_tab();
                true
            }
            Capture::Tabs(_) => match self.strip.handle(&mut ui, host, input) {
                Reply::Action(TabsAction::Move { from, to }) => {
                    self.move_tab(from, to);
                    true
                }
                r => r.redraw(),
            },
        }
    }
}

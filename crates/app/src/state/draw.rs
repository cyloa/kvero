//! Drawing a frame: the panes, the status bar, the modals and the menu; the glides between
//! frames; and the scale, fonts and colours it is drawn with.

use std::time::{Duration, Instant};

use kvero_core::driver::Engine as Kind;
use kvero_core::result::ResultState;
use kvero_engine::{TabState, TxState};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::icons::Icon;
use kvero_ui::metrics::{CHECKBOX_SIZE, GAP, MARK_GAP, PANE_PAD, SMALL_DOT};
use kvero_ui::text::Face;
use kvero_ui::theme::Theme;
use kvero_ui::widgets::buttons::checkbox;
use kvero_ui::widgets::statusbar::Segment;
use kvero_ui::widgets::tabs::Tab as StripTab;
use kvero_ui::widgets::{Ui, dot, keycap, keycap_width};

use crate::colors::{look, place};
use crate::fmt::{duration, query_stats, running_duration, thousands};
use crate::keymap::Focus;
use crate::layout;
use crate::results::View;
use crate::sidebar::SideContent;
use crate::tab::{Activity, News, QueryTab};
use crate::time_range;

use super::pointer::StatusCmd;
use super::{AppState, Modal};

/// The word on a tab whose transaction is open, and on one whose transaction failed (in the
/// error colour as well, so the two differ without their colours).
const TX_OPEN: &str = "TX";
const TX_FAILED: &str = "TX!";

impl AppState {
    /// Glides on (the default) or off (tests): every widget is drawn and given input with a
    /// `Ui` that says so.
    pub fn set_glide(&mut self, on: bool) {
        self.glide = on;
    }

    /// Pixels per em for a configured size (points) plus the font keys' step, at the scale.
    fn font_px(&self, size: f32) -> f32 {
        (size + self.font_step).max(6.0) * 4.0 / 3.0 * self.scale
    }

    /// The UI, the editor and the grid each at their configured size (`ui_size`,
    /// `editor_size`, `grid_size`); the font keys move all three.
    pub(super) fn apply_font(&mut self) {
        let s = &self.settings;
        let px = [self.font_px(s.ui_size), self.font_px(s.editor_size), self.font_px(s.grid_size)];
        self.text.set_sizes(px);
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.apply_font();
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.panes.resize(w, h);
    }

    /// The colours changed (the theme file or Omarchy's theme).
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn animating(&self) -> bool {
        let t = self.tabs.active();
        self.sidebar.animating(self.schemas.tree(t))
            || t.page().is_some_and(|p| p.busy() || p.animating())
            || t.editor.animating()
            || t.current_result().is_some_and(|r| r.grid.animating())
            || (t.view() == View::Messages && t.messages().animating())
            || (self.viewer_open && self.viewer.animating())
            || self.modals.iter().any(Modal::animating)
    }

    pub fn animate(&mut self, now: Instant) -> bool {
        let tree = self.schemas.tree_mut(self.tabs.active());
        let mut more = self.sidebar.animate(now, tree);
        let t = self.tabs.active_mut();
        more |= t.editor.animate(now);
        if let Some(p) = t.page_mut() {
            more |= p.animate(now);
        }
        if let Some(r) = t.current_result_mut() {
            more |= r.grid.animate(now);
        }
        if t.view() == View::Messages {
            more |= t.messages_mut().animate(now);
        }
        if self.viewer_open {
            more |= self.viewer.animate(now);
        }
        for m in &mut self.modals {
            more |= m.overlay().animate(now);
        }
        self.maintain();
        more
    }

    /// The status bar's segments, left to right: where the tab works and how, then what it
    /// shows and what was said.
    fn status_segments(&self, now: Instant) -> Vec<Segment<StatusCmd>> {
        let mut segs = self.status_left(now);
        segs.extend(self.status_right(now));
        segs
    }

    /// The left of the status bar: the connection, where it is and how the session gets there,
    /// the transaction, the result's state, the watch, and the export under way.
    fn status_left(&self, now: Instant) -> Vec<Segment<StatusCmd>> {
        let t = &self.theme;
        let tab = self.tabs.active();
        let c = tab.connection();
        let mut segs = Vec::new();
        // The environment as a word in a block: solid for production, tinted for the others.
        let look = look(t, c);
        if let (Some(word), Some(swatch)) = (look.word, look.swatch()) {
            segs.push(Segment::left(word).block(swatch).acts(StatusCmd::Switcher));
        }
        // The connection, as its environment and its name, opens the switcher.
        segs.push(Segment::left(&c.name).colored(t.fg).acts(StatusCmd::Switcher));
        // Where it is: the session's database, else the profile's.
        let database = tab.info().and_then(|i| i.database.as_deref()).or(c.database.as_deref());
        if let Some(p) = place(c, database) {
            segs.push(Segment::left(&p));
        }
        // Whom an Entra ID login signed in as; the tenant is the connection test's to show.
        if let Some(account) = tab.info().and_then(|i| i.signed_in.as_ref()).and_then(|s| s.account.as_deref()) {
            segs.push(Segment::left(&format!("as {account}")));
        }
        // How the session gets there: a jump host with the state of the hop as a dot.
        if let Some(p) = &c.ssh {
            let s = Segment::left(&format!("via {p}"));
            segs.push(match tab.session_state() {
                TabState::Connecting => s.dot(t.warn),
                TabState::Idle | TabState::Running | TabState::Paused => s.dot(t.ok),
                TabState::Disconnected => s.dot(t.error),
                _ => s,
            });
        } else if c.engine != Kind::Sqlite {
            segs.push(Segment::left("direct"));
        }
        match tab.tx() {
            TxState::Open => segs.push(Segment::left("transaction open").dot(t.warn).acts(StatusCmd::Transaction)),
            TxState::Failed => segs.push(Segment::left("transaction failed: ROLLBACK").dot(t.error).colored(t.error).acts(StatusCmd::Transaction)),
            TxState::Idle => {}
        }
        if tab.session_state() == TabState::Connecting {
            segs.push(Segment::left("connecting…").dot(t.warn));
        } else if tab.activity() == Activity::Disconnected {
            segs.push(Segment::left("not connected"));
        }
        if let Some(r) = tab.shown_or_last_result() {
            match r.set.state() {
                ResultState::Paused if tab.loading_rest() => segs.push(Segment::left("loading the rest…").dot(t.accent)),
                // The grid says why at its bottom edge; here only the state.
                ResultState::Paused => segs.push(Segment::left("paused").dot(t.warn)),
                ResultState::Truncated => {
                    let note = r.note.clone().unwrap_or_else(|| "stopped early".to_string());
                    segs.push(Segment::left(&format!("truncated: {note}")).dot(t.error).colored(t.error));
                }
                _ => {}
            }
            if let Some(work) = r.view_work() {
                segs.push(Segment::left(work).dot(t.accent));
            }
            // So that a screenshot of the grid is not read as UTC.
            if r.local_time() && r.has_times() {
                segs.push(Segment::left("times in local time"));
            }
        }
        // A chart's comparison with the day or the week before, while it runs.
        if let Some((_, shift)) = tab.comparing() {
            segs.push(Segment::left(&format!("comparing with {}… · Esc cancels", shift.what())).dot(t.accent));
        }
        // The watch runs whatever tab shows, and says why it ended until that is read.
        if let Some((line, bad)) = self.watch.line(now) {
            let s = Segment::left(&line).acts(StatusCmd::Watch);
            segs.push(if bad { s.dot(t.warn) } else { s.dot(t.accent) });
        }
        if let Some(job) = &self.export {
            let name = job.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let what = if job.cancelling {
                format!("cancelling the export to {name}")
            } else {
                format!("exporting to {name}: {} rows · Esc cancels", thousands(job.rows()))
            };
            segs.push(Segment::left(&what).dot(t.accent));
        }
        segs
    }

    /// The right of the status bar: the notice, what the sidebar's cursor offers, the MCP
    /// requests that wait, the rows, and how long the run takes or took.
    fn status_right(&self, now: Instant) -> Vec<Segment<StatusCmd>> {
        let t = &self.theme;
        let tab = self.tabs.active();
        let mut segs = Vec::new();
        // A notice: muted, as a link would be in the accent; an error in red with its dot.
        if let Some(n) = &self.notice {
            segs.push(if n.error { Segment::right(&n.text).dot(t.error).colored(t.error) } else { Segment::right(&n.text) });
        }
        // A tab's name being typed: what Enter and Esc do.
        if matches!(self.modals.last(), Some(Modal::Rename { .. })) {
            segs.push(Segment::right("keeps the name").key("Enter"));
            segs.push(Segment::right("keeps the old one").key("Esc"));
        }
        // A connection under the cursor in the sidebar: what Enter and Ctrl+Enter do with it.
        if self.focus == Focus::Sidebar && !self.sidebar.tree_focused {
            let name = match self.sidebar.selected() {
                Some(crate::sidebar::Row::Conn { id, .. }) => self.conns.get(id).map(|c| c.name.clone()),
                Some(crate::sidebar::Row::Local) => Some("Local".to_string()),
                _ => None,
            };
            if let Some(name) = name {
                segs.push(Segment::right(&format!("opens {name} in this tab")).key("Enter"));
                segs.push(Segment::right("in a new tab").key("Ctrl+Enter"));
            }
        }
        // The chart with the keys: what its keys do, as the sidebar says what Enter does.
        if self.focus_in_use() == Focus::Results
            && let Some(r) = tab.current_result().filter(|r| r.chart.has_keys() && r.chart.drawn().is_some())
        {
            // Only what this chart does: a pie has no zoom, one item nothing to show alone.
            let w = r.chart.widget();
            if r.chart.drawn().is_some_and(|(k, _)| k != kvero_core::result::chart::Kind::Pie) {
                segs.push(Segment::right("zooms").key("Drag"));
                if w.zoom().is_some() {
                    segs.push(Segment::right("back").key("Alt+Left"));
                }
            }
            if w.items() > 1 {
                segs.push(Segment::right("alone").key("Alt+S"));
            }
            segs.push(Segment::right("opens the row").key("Enter"));
            segs.push(Segment::right("menu").key("Shift+F4"));
        }
        // The grid with the keys: what they do that its looks do not say, and where all of them
        // are, as far as there is room beside the rest and nothing else is said.
        if self.notice.is_none() && self.focus_in_use() == Focus::Results && tab.current_result().is_some_and(|r| !r.chart.has_keys() && r.set.rows() > 0) {
            // With the filter open, what is typed goes there, a space with it.
            if tab.current_result().is_some_and(|r| r.filter_open()) {
                segs.push(Segment::right("clears the filter").key("Esc").spare());
            } else {
                segs.push(Segment::right("filters").key("Type").spare());
                segs.push(Segment::right("opens the row").key("Space").spare());
            }
            segs.push(Segment::right("the whole value").key("F3").spare());
            segs.push(Segment::right("every key").key("Shift+F1").spare().acts(StatusCmd::Keys));
        }
        let waiting = self.mcp.waiting();
        if waiting > 0 {
            let what = if waiting == 1 { "MCP request · Ctrl+Shift+A".to_string() } else { format!("{waiting} MCP requests · Ctrl+Shift+A") };
            segs.push(Segment::right(&what).dot(t.accent).colored(t.fg).acts(StatusCmd::McpCard));
        }
        let activity = tab.activity();
        if let Some(r) = tab.shown_or_last_result() {
            let more = matches!(r.set.state(), ResultState::Paused | ResultState::Loading) && activity.busy();
            let rows = r.set.rows();
            if r.is_viewed() && tab.current_result().is_some() {
                let shown = r.shown_rows();
                let sorted = r.sort().and_then(|(c, d)| r.set.columns().get(c).map(|col| format!("by {} {}", col.name, if d { "▼" } else { "▲" })));
                let what = match (sorted, r.filter.is_empty()) {
                    (Some(s), true) => format!("{} rows {s}", thousands(rows)),
                    (Some(s), false) => format!("{} of {} rows {s}", thousands(shown), thousands(rows)),
                    (None, _) => format!("{} of {} rows", thousands(shown), thousands(rows)),
                };
                segs.push(Segment::right(&what).mono());
            } else {
                segs.push(Segment::right(&format!("{}{} row{}", thousands(rows), if more { "+" } else { "" }, if rows == 1 { "" } else { "s" })).mono());
            }
        } else if let Some(n) = tab.summary().and_then(|s| s.rows_affected) {
            segs.push(Segment::right(&format!("{} affected", thousands(n))).mono());
        }
        // Azure Monitor Logs: what the result cost on the server, and the time range it covers
        // (the one the run was sent with, made absolute at its start), else the running one's,
        // else the tab's as chosen, which the next run is sent with ("last 24 hours"), or "set in
        // query" while the query under the caret filters on its own time. The two times are of a
        // result, the words of the tab: the bar over the editor always shows the tab's. A click
        // opens the list of ranges, as the bar's box does.
        let shown = tab.shown_or_last_result();
        if let Some(text) = shown.and_then(|r| r.stats.as_deref()).and_then(query_stats) {
            segs.push(Segment::right(&text).mono());
        }
        match shown.and_then(|r| r.range).or_else(|| tab.run_range()) {
            Some(range) => segs.push(Segment::right(&range.label()).mono().acts(StatusCmd::TimeRange)),
            None => {
                if let Some(chosen) = tab.time_range() {
                    let every = tab.time_filter_here().is_some_and(|q| q.every());
                    let next = if every { kvero_core::driver::TimeRange::Query } else { chosen };
                    segs.push(Segment::right(&next.label()).acts(StatusCmd::TimeRange));
                }
            }
        }
        match (activity, tab.summary()) {
            (Activity::Running { since }, _) => {
                segs.push(Segment::right(&format!("running {}", running_duration(now.saturating_duration_since(since)))).dot(t.accent));
            }
            // Waiting for the user, not the server: no clock.
            (Activity::Paused, _) => {}
            (_, Some(s)) => {
                // A batch that ended in an error says so, not only how long it took.
                if s.error.is_some() {
                    segs.push(Segment::right("failed").dot(t.error).colored(t.error));
                }
                segs.push(Segment::right(&duration(s.elapsed)).mono());
            }
            _ => {}
        }
        segs
    }

    /// The status bar's texts, left to right, for tests.
    pub fn status_texts(&self, now: Instant) -> Vec<String> {
        self.status_segments(now).into_iter().map(|s| s.text).collect()
    }

    /// Where the last frame drew the status bar's segment that says `text`, for tests.
    pub fn status_rect(&self, text: &str) -> Option<Rect> {
        let i = self.status.segments.iter().position(|s| s.text == text)?;
        self.status.rect(i).filter(|r| r.w > 0)
    }

    /// The tab strip's tabs as they show at `now`: each by its name and connection, whether it
    /// runs (with its clock) or connects, is pinned, and its marks: what came in since it
    /// showed is a check mark, or the error's mark for a run that failed.
    fn strip_tabs(&mut self, now: Instant) -> Vec<StripTab> {
        let labels = self.tabs.labels();
        self.tabs
            .iter()
            .zip(labels)
            .map(|(t, (name, connection))| {
                let activity = t.activity();
                // Waiting for the user to scroll, a paused query has no clock.
                let elapsed = match activity {
                    Activity::Running { since } => Some(running_duration(now.saturating_duration_since(since))),
                    _ => None,
                };
                // An open transaction holds locks on the server whichever tab shows, so every
                // tab says it, not only the status bar of the one that shows.
                let badge = match t.tx() {
                    TxState::Open => Some((TX_OPEN.to_string(), self.theme.warn)),
                    TxState::Failed => Some((TX_FAILED.to_string(), self.theme.error)),
                    TxState::Idle => None,
                };
                // A paused result's tab keeps the dot of a busy session, but news of its first
                // rows comes first.
                let paused = activity == Activity::Paused && t.news().is_none();
                StripTab {
                    detail: connection,
                    env: look(&self.theme, t.connection()).colors,
                    running: activity.running() || paused || activity == Activity::Connecting,
                    elapsed,
                    modified: t.modified(),
                    fresh: t.is_proposed(),
                    badge,
                    news: t.news().map(|n| match n {
                        News::Ended => (Icon::Check, self.theme.ok),
                        News::Failed => (Icon::Error, self.theme.error),
                    }),
                    pinned: t.pinned(),
                    ..StripTab::new(&name)
                }
            })
            .collect()
    }

    /// What the column under the active tab's strip holds, for the layout.
    fn body(&self) -> layout::Body {
        let t = self.tabs.active();
        // A page takes the editor's place, and the whole column with it.
        if t.page().is_some() {
            return layout::Body { results: false, maximized: false, ..layout::Body::default() };
        }
        let grid = match t.view() {
            View::Result(i) => t.results().get(i).map(|r| layout::GridPane {
                viewer: self.viewer_open,
                filter: r.filter_shown(),
                // A chart says itself that it waits for the rest.
                paused: r.set.state() == ResultState::Paused && !t.loading_rest() && !r.chart.shown(),
                chart: r.chart.pane(),
            }),
            // Placed as it was, so the grid does not move; its pause was given up for the run.
            View::Stale => t.stale().map(|s| layout::GridPane { viewer: self.viewer_open, filter: s.filter_shown(), paused: false, chart: s.chart_pane() }),
            View::Messages => None,
        };
        // Before anything ran in the tab, the editor has the whole column.
        let ran = t.run_id().is_some() || !t.messages().lines.is_empty() || !t.results().is_empty();
        layout::Body {
            results: ran,
            running: t.activity().running(),
            grid,
            mcp_bar: self.mcp_bar().is_some(),
            range_bar: t.time_range().is_some() || t.store_range_here().is_some(),
            maximized: self.panes.maximized,
        }
    }

    /// Draws a frame of the state as it is: what a frame shows was made ready where the state
    /// changed ([`AppState::settle`]).
    pub fn draw(&mut self, c: &mut Canvas, now: Instant) {
        let wall = self.wall();
        let segments = self.status_segments(now);
        let strip_tabs = self.strip_tabs(now);
        let mcp_bar = self.mcp_bar();
        let body = self.body();
        let focus = self.focus_in_use();
        // A connection that asks before it writes draws a rail in its colour under the strip.
        let active = self.tabs.active();
        self.strip.rail = active.is_protected().then(|| look(&self.theme, active.connection()).dot(self.theme.prod.env));
        let range = self.range_bar_text().map(|text| (text, self.range_box_look(now)));
        let controls = self.strip_controls();
        let starters = self.listed_starters();
        let language = match self.tabs.active().engine().language() {
            kvero_core::driver::Language::Sql => "SQL",
            kvero_core::driver::Language::Kql => "KQL",
        };
        // A server's tab of the user's says which key asks its Query Store.
        let store = self.tabs.active().engine() == kvero_core::driver::Engine::Mssql && !self.tabs.active().is_mcp();
        let band_lit = self.band_lit();
        let mut ui = ui!(self, now);
        let mut l = self.panes.lay_out(&mut ui, body);
        if let Some((text, _)) = &range {
            l.range_box = time_range::box_rect(&mut ui, l.range_bar, &text.label);
        }
        let t = ui.theme;
        c.reset_clip();
        c.fill(l.window, t.bg);
        let live = self.tabs.live();
        let active_index = self.tabs.active_index();
        let elsewhere: Vec<&str> = self.tabs.iter().enumerate().filter(|(i, _)| *i != active_index).map(|(_, t)| t.connection().id.as_str()).collect();
        let tab_name = strip_tabs.get(active_index).map(|t| t.title.clone()).unwrap_or_default();
        let content = SideContent {
            conns: self.conns.profiles(),
            pins: self.pins.list(),
            pinning: self.pins.under_way(),
            active: Some(self.tabs.active().connection()),
            active_live: self.tabs.active().live(),
            tab_name: &tab_name,
            elsewhere: &elsewhere,
            live: &live,
            history: self.side_history.lines(),
        };
        let views = crate::activity::ActivityBar::views(self.settings.azure_view);
        self.activity.draw(c, &mut ui, l.activity, &views, self.sidebar.view(), self.panes.side_folded);
        let pane = self.schemas.pane(self.tabs.active());
        if !self.panes.side_folded {
            self.sidebar.draw(c, &mut ui, l.sidebar, content, pane, wall);
            self.panes.side_split.draw(c, &mut ui, l.body);
        }
        self.strip.set_tabs(strip_tabs);
        // Tabs opened before the one that shows without showing (reopened at their places)
        // move it along: the strip follows, here, so no way of opening a tab can miss it. Only
        // a change scrolls it into view, so the strip still scrolls away from it.
        let active = self.tabs.active_index();
        if self.strip.active() != active {
            self.strip.set_active(active);
        }
        // The tab whose name is typed stays in view (a narrower window could push it onto
        // "+N"), so its field has a place.
        if let Some(i) = self.modals.iter().find_map(|m| if let Modal::Rename { tab, .. } = m { self.tabs.index_of(*tab) } else { None }) {
            self.strip.set_active(i);
        }
        c.fill(l.tabs, t.chrome);
        self.strip.draw(c, &mut ui, l.tabs);
        if let Some((project, send_back)) = &mcp_bar {
            draw_mcp_bar(c, &mut ui, l.mcp_bar, l.mcp_switch, project, *send_back);
        }
        if let Some((text, look)) = &range {
            time_range::draw_bar(c, &mut ui, l.range_bar, l.range_box, text, *look);
        }
        let tab = self.tabs.active_mut();
        let tab_id = tab.id();
        // The starter queries the last frame drew are gone, also where a page takes the room.
        self.starters.begin();
        if let Some(page) = tab.page_mut() {
            page.draw(c, &mut ui, l.editor, focus == Focus::Editor, wall, tab_id);
        } else {
            tab.editor.draw(c, &mut ui, l.editor);
            // An empty editor on Azure Monitor Logs lists the starter queries, at the top of its
            // room, over the keys while they show.
            let cols = keymap_columns(&ui, l.editor);
            let top = l.editor.y + ui.px(if body.results { STARTERS_TOP } else { KEYMAP_TOP });
            let under = self.starters.draw(c, &mut ui, l.editor, top, cols, &starters);
            if !body.results {
                // The keys, in the empty editor until the first keystroke.
                if tab.editor.field().is_empty() {
                    let title = if starters.is_empty() { format!("Write {language}, then:") } else { format!("Or write {language}, then:") };
                    draw_keymap(c, &mut ui, l.editor, under, &title, language, store);
                }
            } else {
                draw_results(c, &mut ui, &l, focus, now, tab, self.viewer_open.then_some(&mut self.viewer), &controls, band_lit);
                if l.chart != l.grid && !l.chart.is_empty() {
                    let both = Rect::new(l.chart.x, l.chart.y, l.chart.w, l.grid.bottom() - l.chart.y);
                    self.panes.chart_split.draw(c, &mut ui, both);
                }
            }
        }
        if let Some(f) = &mut self.find {
            f.draw(c, &mut ui, l.editor);
        }
        if body.results && !body.maximized {
            self.panes.edit_split.draw(c, &mut ui, l.content);
        }
        self.status.segments = segments;
        self.status.draw(c, &mut ui, l.status);
        for m in &mut self.modals {
            // A name typed in place goes over its tab, where the strip was just drawn.
            if let Modal::Rename { tab, edit } = m
                && let Some(r) = self.tabs.index_of(*tab).and_then(|i| self.strip.tab_rect(i))
            {
                edit.place(r, l.tabs);
            }
            m.overlay().draw(c, &mut ui, l.window);
        }
        // The chart setup closes once its result is gone.
        if self.setup.as_mut().is_some_and(|s| !s.draw(&self.tabs, c, &mut ui, l.window)) {
            self.setup = None;
        }
        if let Some(menu) = &mut self.menu {
            menu.draw(c, &mut ui, l.window);
        }
        self.tip.draw(c, &mut ui, l.window);
        self.panes.layout = l;
    }
}

/// The results under the editor: their strip (with the `controls` of the result that shows),
/// the band of a running query, then the grid (or the chart in its place, or over it) with its
/// paused band (and the cell viewer and the filter strip beside
/// it), the result of the run before washed out under the band while the run has none yet, or
/// the messages.
#[allow(clippy::too_many_arguments)]
fn draw_results(
    c: &mut Canvas,
    ui: &mut Ui,
    l: &layout::Layout,
    focus: Focus,
    now: Instant,
    tab: &mut QueryTab,
    viewer: Option<&mut crate::viewer::CellViewer>,
    controls: &crate::results::strip::StripControls,
    band_lit: bool,
) {
    let activity = tab.activity();
    let out = tab.output_parts();
    let focused = matches!(focus, Focus::Results | Focus::Viewer);
    out.result_tabs.draw(c, ui, l.result_tabs, out.stale.as_deref(), out.results, out.messages, out.view, focused, controls);
    if !l.band.is_empty() {
        let since = match activity {
            Activity::Running { since } => now.saturating_duration_since(since),
            _ => Duration::ZERO,
        };
        draw_running(c, ui, l.band, &running_duration(since), band_lit);
    }
    match out.view {
        View::Result(i) if i < out.results.len() => {
            let r = &mut out.results[i];
            if let Some(v) = viewer {
                v.draw(c, ui, l.viewer);
            }
            if !l.filter.is_empty() {
                r.draw_filter_bar(c, ui, l.filter);
            }
            r.draw_body(c, ui, l.chart, l.grid, focus == Focus::Results);
            if !l.paused.is_empty() {
                draw_paused(c, ui, l.paused, r.set.rows());
            }
        }
        View::Stale if out.stale.is_some() => {
            // The viewer shows no cell of it: it is drawn empty, where it was.
            if let Some(v) = viewer {
                v.draw(c, ui, l.viewer);
            }
            if let Some(s) = out.stale {
                s.draw(c, ui, l.filter, l.chart, l.grid);
            }
        }
        _ => {
            let body = Rect::new(l.result_body.x, l.result_body.y, l.result_body.w, l.result_body.h);
            c.fill(body, ui.theme.bg);
            out.messages.draw(c, ui, body);
        }
    }
}
/// The band over the results while a query runs: a dot, "running", how long, and the key that
/// cancels it, as a click on the band does: it is `lit` under the pointer.
fn draw_running(c: &mut Canvas, ui: &mut Ui, r: Rect, elapsed: &str, lit: bool) {
    let t = ui.theme;
    let was = c.narrow_clip(r);
    c.fill(r, if lit { t.hover_of(t.alt) } else { t.alt });
    c.fill(Rect::new(r.x, r.bottom() - 1, r.w, 1), t.line);
    let mut x = dot(c, ui, r, r.x + ui.px(PANE_PAD), SMALL_DOT, t.accent, true) + ui.px(GAP);
    x += ui.text.draw(c, (x, ui.text_y(r, Face::Small)), "running", Face::Small, t.fg, r.right() - x) + ui.px(GAP);
    ui.text.draw(c, (x, ui.text_y(r, Face::MonoTiny)), elapsed, Face::MonoTiny, t.fg_muted, r.right() - x);
    let what = "cancels";
    let ww = ui.text.measure(what, Face::Small).ceil() as i32;
    let right = r.right() - ui.px(PANE_PAD);
    let kx = right - ww - ui.px(MARK_GAP) - keycap_width(ui, "Esc");
    keycap(c, ui, r, kx, "Esc");
    ui.text.draw(c, (right - ww, ui.text_y(r, Face::Small)), what, Face::Small, if lit { t.fg } else { t.fg_muted }, ww + 1);
    c.set_clip(was);
}

/// The band along a paused grid's bottom: why no more rows come, and how many are here.
fn draw_paused(c: &mut Canvas, ui: &mut Ui, r: Rect, rows: u64) {
    let t = ui.theme;
    let was = c.narrow_clip(r);
    c.fill(r, t.alt);
    c.fill(Rect::new(r.x, r.y, r.w, 1), t.line);
    let x = dot(c, ui, r, r.x + ui.px(PANE_PAD), SMALL_DOT, t.warn, true) + ui.px(GAP);
    let count = format!("{} loaded", thousands(rows));
    let cw = ui.text.measure(&count, Face::MonoTiny).ceil() as i32;
    let right = r.right() - ui.px(PANE_PAD);
    ui.text.draw(c, (x, ui.text_y(r, Face::Small)), "paused: more rows load as you scroll", Face::Small, t.fg_muted, right - cw - ui.px(COUNT_GAP) - x);
    ui.text.draw(c, (right - cw, ui.text_y(r, Face::MonoTiny)), &count, Face::MonoTiny, t.fg_faint, cw + 1);
    c.set_clip(was);
}

/// The least room between a band's text and the count at its right, logical.
const COUNT_GAP: f32 = 12.0;

/// The keymap's sizes, logical: the keys' column, its left and its top in the editor, the
/// room from the keys to what they do, under the title and between the keys of one line, and
/// how much taller than its keycaps' line a line is, and than its text.
const KEYMAP_KEYS_W: f32 = 150.0;
const KEYMAP_LEFT: f32 = 58.0;
const KEYMAP_TOP: f32 = 96.0;
const KEYMAP_GAP: f32 = 16.0;
const KEYMAP_TITLE_GAP: f32 = 14.0;
const KEYMAP_KEY_GAP: f32 = 4.0;
const KEYMAP_KEY_PAD: f32 = 4.0;
const KEYMAP_ROW_PAD: f32 = 10.0;

/// Where the starter queries begin in an editor that shows no keys (results show under it),
/// logical: under its first line.
const STARTERS_TOP: f32 = 40.0;

/// The columns of the keys in the empty editor, which its starter queries share.
fn keymap_columns(ui: &Ui, editor: Rect) -> crate::starters::Columns {
    let keys_right = editor.x + ui.px(KEYMAP_LEFT) + ui.px(KEYMAP_KEYS_W);
    crate::starters::Columns { keys_right, text_x: keys_right + ui.px(KEYMAP_GAP) }
}

/// What the key list says that depends on the language: what Ctrl+Enter runs, and the files. A
/// query of KQL is a block between blank lines, not a statement.
fn keymap_words(language: &str) -> [&'static str; 2] {
    match language {
        "KQL" => ["runs the selection, or the query under the cursor; a blank line ends a query", "open and save .kql files"],
        _ => ["runs the selection, or the statement under the cursor", "open and save .sql files"],
    }
}

/// The keys, in the empty editor before anything ran, from `top` under `title`: each as
/// keycaps, right-aligned in a column, and what it does after it. `language`: what the tab's
/// connection is asked in, which says what Ctrl+Enter runs and which files there are. `store`:
/// the tab is on a SQL Server, whose Query Store has a key.
fn draw_keymap(c: &mut Canvas, ui: &mut Ui, editor: Rect, top: i32, title: &str, language: &str, store: bool) {
    let t = ui.theme;
    let was = c.narrow_clip(editor);
    let [runs, files] = keymap_words(language);
    let lines: [(&[&str], &str); 7] = [
        (&["Ctrl+Enter"], runs),
        (&["Ctrl+Shift+Enter"], "runs everything in the editor"),
        (&["Ctrl+P"], "switches the connection; Ctrl+Enter there opens a new tab"),
        (&["Ctrl+Shift+P"], "pins a result into Local, to join it with others"),
        (&["Ctrl+Space"], "completes table and column names"),
        (&["Ctrl+R"], "searches the history; Ctrl+Shift+R of every connection"),
        (&["Ctrl+O", "Ctrl+S"], files),
    ];
    let of_server: &[(&[&str], &str)] = if store { &[(&["Ctrl+Shift+Q"], "asks the Query Store: the load, slow queries, who runs them")] } else { &[] };
    let key_col = ui.px(KEYMAP_KEYS_W);
    let x0 = editor.x + ui.px(KEYMAP_LEFT);
    let row_h = (ui.line_h(Face::MonoTiny) + ui.px(KEYMAP_KEY_PAD)).max(ui.line_h(Face::Small)) + ui.px(KEYMAP_ROW_PAD);
    let mut y = top;
    let text_x = x0 + key_col + ui.px(KEYMAP_GAP);
    ui.text.draw(c, (text_x, y), title, Face::Bold, t.fg, editor.right() - text_x);
    y += ui.line_h(Face::Bold) + ui.px(KEYMAP_TITLE_GAP);
    // The last lines lead to all the others.
    let all: [(&[&str], &str); 2] = [(&["Shift+F1"], "all keyboard shortcuts"), (&["F1"], "every action, found by typing what it does")];
    for (keys, what) in lines.iter().chain(of_server).chain(&all) {
        let r = Rect::new(x0, y, key_col, row_h - ui.px(KEYMAP_ROW_PAD));
        let w: i32 = keys.iter().map(|k| keycap_width(ui, k)).sum::<i32>() + ui.px(KEYMAP_KEY_GAP) * (keys.len() as i32 - 1);
        let mut kx = x0 + key_col - w;
        for k in *keys {
            kx = keycap(c, ui, r, kx, k) + ui.px(KEYMAP_KEY_GAP);
        }
        ui.text.draw(
            c,
            (text_x, ui.text_y(Rect::new(text_x, r.y, 1, r.h), Face::Small)),
            what,
            Face::Small,
            t.fg_muted,
            editor.right() - text_x - ui.px(PANE_PAD),
        );
        y += row_h;
    }
    c.set_clip(was);
}

/// The strip over an MCP tab's editor while it holds a request to answer, into `bar`: what
/// Ctrl+Enter does there, and at `switch` the switch for sending the edit back with its label
/// (both as [`crate::layout::compute`] placed them).
fn draw_mcp_bar(c: &mut Canvas, ui: &mut Ui, bar: Rect, switch: Rect, project: &str, send_back: bool) {
    let t = ui.theme;
    c.fill(bar, t.accent_tint());
    c.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), t.line);
    let pad = ui.px(PANE_PAD);
    let y = ui.text_y(bar, Face::Sans);
    let what = format!("Answering an MCP request ({project}): Ctrl+Enter runs the whole text for it");
    let bx = ui.px(CHECKBOX_SIZE);
    let check = Rect::new(switch.x, bar.y + (bar.h - bx) / 2, bx, bx);
    ui.text.draw(c, (bar.x + pad, y), &what, Face::Sans, t.fg, check.x - bar.x - 2 * pad);
    checkbox(c, ui, check, send_back, t.line);
    let label_x = check.right() + ui.px(GAP);
    ui.text.draw(c, (label_x, y), crate::layout::SEND_BACK, Face::Sans, t.fg_muted, switch.right() - pad - label_x + 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::Engine;
    use kvero_core::query;

    /// The key list of a KQL tab speaks of its files and of what Ctrl+Enter runs there, which is
    /// the block between blank lines and no statement up to a `;`.
    #[test]
    fn the_key_list_speaks_the_tab_s_language() {
        assert_eq!(keymap_words("SQL"), ["runs the selection, or the statement under the cursor", "open and save .sql files"]);
        let [runs, files] = keymap_words("KQL");
        assert_eq!(files, "open and save .kql files");
        assert!(runs.contains("a blank line ends a query") && !runs.contains("statement"), "{runs}");
        let text = "let n = 5;\nAppTraces | take n\n\nAppRequests";
        let ran: Vec<_> = query::run_at(Engine::AzureLogs, text, 0).iter().map(|b| text[b.sql.clone()].to_string()).collect();
        assert_eq!(ran, ["let n = 5;\nAppTraces | take n"]);
    }
}

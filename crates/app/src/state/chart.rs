//! The chart in the grid's place (PLAN-APPINSIGHTS section 7): F4 switches the result that shows
//! between its grid and its chart, Shift+F4 opens the menu of its kinds (with the stacking,
//! the log scale and More… for the rest), a right click on the chart the chart's menu and on a
//! legend row the menu of that series, Esc and Enter go back to the grid, Ctrl+C copies the chart's data and Ctrl+Alt+C the
//! chart as a picture. Typing still goes to the filter, which filters the chart too; the
//! arrows, Home and End move the chart's crosshair, a drag along x zooms in and Alt+Left out,
//! Alt+S shows the series in focus alone. On a tab with a time range (Azure Monitor Logs),
//! Alt+Enter makes the times zoomed into the tab's range and runs the query of the result again
//! over them. What the chart draws is `results::chart`'s.
//!
//! The result strip shows the chart's state and does the same by the mouse (charts plan 1.1):
//! Grid, Chart and Split (the chart over the grid, [`AppState::show_pane`]), the kind and the
//! stacking, the log scale, the zoom and its Reset, running the query again for it, copying the
//! picture, maximizing the results pane and the chart's menu ([`AppState::strip_pressed`]). The
//! buttons of the chart's pane (Open row, Show alone, Load all rows, ...) come to
//! [`AppState::pane_pressed`]. Save picture writes the chart as a PNG or an SVG file.
//!
//! The kind menu greys the kinds the result cannot draw, saying why; the chart setup picks
//! its columns (`chart_setup`). Ctrl+click on a legend row, a bar or a slice filters the
//! result by it; a click on x's title over times switches between UTC and local time; the
//! chart's menu orders categories, shows every one, draws a reference line, compares with the
//! run before and writes the chart into the query as a hint comment.

use std::time::Instant;

use kvero_core::driver::TimeRange;
use kvero_core::result::ResultState;
use kvero_core::result::chart::{Kind, Order, Stacking, XKind};
use kvero_engine::{Split, TabId};
use kvero_ui::canvas::Rect;
use kvero_ui::png;
use kvero_ui::widgets::chart::{ChartAction, Figure, PointRef, Reference};
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::FormDialog;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::{ButtonKind, Host, Input, Picture, Reply, Ui};
use kvero_ui::window::{Key, NamedKey};

use crate::files::{PathPrompt, PathPurpose, PictureFormat};
use crate::fmt::thousands;
use crate::keymap::Focus;
use crate::latest::{Latest, Threads};
use crate::layout::ChartPane;
use crate::results::chart::pane::PaneHit;
use crate::results::chart::shifted::Shift;
use crate::results::chart::{TSV_CELLS, TooLarge};
use crate::results::strip::{ChartControls, StripControls, StripHit, kind_label, stacking_label};
use crate::results::{ResultKey, View, stale_note};
use crate::tab::{NoResult, ResultAt, RunText};

use super::AppState;
use super::menu::{MenuCmd, Scoped, on_result};
use super::modal::{Choice, Confirm};

/// What an item of a menu does to the chart of the result that shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ChartCmd {
    /// F4: the chart, or the grid again.
    Toggle,
    Kind(Kind),
    Stacking(Stacking),
    /// The values on a log scale, or a linear one again.
    LogY,
    /// Alt+Left: out a step of the zoom.
    ZoomOut,
    /// The whole range again, however deep the zoom.
    WholeRange,
    /// Alt+Enter: the times zoomed into become the tab's time range, and the query runs again.
    RunZoomed,
    /// Alt+S: legend item `.0` alone (and back).
    Alone(usize),
    /// Every series again after one alone.
    ShowAll,
    /// Ctrl+C: the chart's data as TSV.
    Copy,
    /// Ctrl+Alt+C: the chart as a picture.
    CopyPicture,
    /// The chart as a picture in a PNG file, or an SVG one, through the path prompt.
    SavePicture(PictureFormat),
    /// The legend's figure.
    Figure(Figure),
    /// Times in local time, or in UTC again: the chart's and the grid's
    /// ([`crate::results::ResultView::set_local_time`]).
    LocalTime(bool),
    /// The order of a text x's categories.
    Order(Order),
    /// Every category, none folded into Other; or folded again.
    EveryCategory,
    /// A reference line for the series in focus, or none.
    Reference(Option<Reference>),
    /// The run before drawn under the chart, or no longer.
    Compare,
    /// The block run over the range a day or a week before drawn under the chart, or no longer
    /// ([`AppState::compare_shifted`]).
    CompareShifted(Shift),
    /// The strip's Panels: one panel per series, or one plot again.
    Panels,
    /// The chart setup, under the strip's Setup pill (or where `.0` says).
    Setup(Option<(i32, i32)>),
    /// The chart into the statement, as a hint comment.
    WriteHint,
    /// Legend item `.0` hidden, or shown again.
    Hide(usize),
    /// The result filtered by legend item `.0`.
    FilterItem(usize),
    /// The menu of the legend's figures, at `.0` (else where the chart's menu opens).
    FigureMenu(Option<(i32, i32)>),
    /// The chart's menu, after Shift+F4's kinds.
    More,
    /// A reference line at a value typed in.
    ReferenceValue,
}

/// Where the chart's menu opens from the keyboard: this far into the chart from its top left,
/// logical pixels.
const MENU_INSET: f32 = 16.0;

/// The room between a control of the result strip and the menu it opens, logical pixels.
const MENU_GAP: f32 = 3.0;

/// A chart's picture being made into a PNG on a thread of its own (Ctrl+Alt+C): at a window's
/// size that takes a tenth of a second and more, which the window does not wait for. It goes on
/// the clipboard when the window next wakes ([`AppState::poll_picture`]), unless something else
/// was copied meanwhile: the clipboard holds what was copied last. A copy asked for again
/// replaces it: the encoder has no way to stop, so the new one gets a thread of its own, and the
/// old one's PNG is not taken.
pub(super) struct PictureJob {
    threads: Latest<(u32, u32, Vec<u32>), Made>,
    /// The host's copies when the picture was asked for ([`Host::copies`]).
    copies: u64,
}

impl Default for PictureJob {
    fn default() -> PictureJob {
        let threads = Latest::new("chart picture", Threads::EachAsk, |(width, height, pixels): (u32, u32, Vec<u32>), _: &dyn Fn() -> bool| {
            Some(Made::new(width, height, pixels))
        });
        PictureJob { threads, copies: 0 }
    }
}

/// A chart's picture, and the same as a PNG.
struct Made {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    png: Vec<u8>,
}

impl Made {
    /// The picture of `width` by `height` `pixels`, made into a PNG.
    fn new(width: u32, height: u32, pixels: Vec<u32>) -> Made {
        let png = png::encode(width, height, &pixels);
        Made { width, height, pixels, png }
    }
}

/// The name of the figure the legend of `w` shows, as its menu says it.
fn figure_name(w: &kvero_ui::widgets::chart::Chart) -> &'static str {
    let f = w.figure();
    w.figures().into_iter().find(|(o, _)| *o == f).map_or(f.label(), |(_, name)| name)
}

/// Whether a chart (`drawn`) can be saved as `format`: an SVG is made from the chart's data, a
/// PNG from the `picture` last drawn on screen.
fn saveable(format: PictureFormat, drawn: bool, picture: bool) -> bool {
    drawn && (format == PictureFormat::Svg || picture)
}

/// A number as typed for a reference line: spaces and `_` between digits left out, and a
/// decimal comma where there is no point. None for anything else, or a number not finite.
fn parse_value(typed: &str) -> Option<f64> {
    let t: String = typed.trim().chars().filter(|c| !c.is_whitespace() && *c != '_').collect();
    let t = if t.contains('.') { t } else { t.replacen(',', ".", 1) };
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// The columns a chart draws, as the strip's Setup pill names them: "n by ts · host", the
/// values combined as "sum(n)", a running total as "Σ n".
fn fields(c: &kvero_core::result::chart::Chart, columns: &[kvero_core::driver::Column]) -> String {
    let name = |i: &usize| columns.get(*i).map_or("", |c| c.name.as_str());
    let mut ys = c.y_columns.iter().map(name).collect::<Vec<_>>().join(", ");
    if let Some(how) = c.combine.filter(|_| c.x_repeats) {
        ys = format!("{}({ys})", how.key());
    }
    if c.accumulate {
        ys = format!("Σ {ys}");
    }
    let mut out = if ys.is_empty() { c.x_name.clone() } else { format!("{ys} by {}", c.x_name) };
    if !c.series_columns.is_empty() {
        out.push_str(" · ");
        out.push_str(&c.series_columns.iter().map(name).collect::<Vec<_>>().join(", "));
    }
    out
}

impl AppState {
    /// F4: the result that shows becomes a chart, or its grid again, and the tab's results to
    /// come open the same way. A chart of a paused result asks to load the rest, as a sort does.
    pub(super) fn toggle_chart(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active_mut();
        let set = match t.current_index() {
            Ok(set) => set,
            Err(n) => return self.note(n.note("chart", "No result to chart: F4 charts the result that shows"), false, now),
        };
        // The chart comes as the tab last showed one: alone, or over the grid.
        let pane = match (t.results()[set].chart.shown(), t.chart.split) {
            (true, _) => ChartPane::None,
            (false, false) => ChartPane::Alone,
            (false, true) => ChartPane::Split,
        };
        if t.show_chart(set, pane) {
            self.chart_opened(host, set);
        }
    }

    /// The result strip's switch: the result that shows as its grid, its chart, or its chart
    /// over its grid (`pane`), and the tab's results to come the same way. The results take
    /// the keyboard, the chart's part of them where it comes.
    pub(super) fn show_pane(&mut self, host: &mut dyn Host, pane: ChartPane, now: Instant) {
        let t = self.tabs.active_mut();
        let set = match t.current_index() {
            Ok(set) => set,
            Err(NoResult::Stale) => return self.note(stale_note("chart"), false, now),
            Err(NoResult::None) => return,
        };
        let opened = t.show_chart(set, pane);
        if self.focus != Focus::Results {
            self.set_focus(host, Focus::Results);
        }
        if opened {
            self.chart_opened(host, set);
        }
    }

    /// The strip's Maximize: the results pane takes the editor's room, or gives it back. The
    /// results take the keyboard as they grow.
    pub(super) fn toggle_maximized(&mut self, host: &mut dyn Host) {
        self.panes.maximized = !self.panes.maximized;
        if self.panes.maximized && matches!(self.focus, Focus::Editor | Focus::Find) {
            self.set_focus(host, Focus::Results);
        }
    }

    /// Whether the results pane is maximized, for tests.
    pub fn results_maximized(&self) -> bool {
        self.panes.maximized
    }

    /// The tooltip that shows, for tests.
    pub fn tooltip(&self) -> Option<&str> {
        self.tip.text()
    }

    /// Esc on the chart: the grid shows again, and the tab's results to come open as grids.
    pub(super) fn leave_chart(&mut self) {
        let t = self.tabs.active_mut();
        if let Ok(set) = t.current_index() {
            t.show_chart(set, ChartPane::None);
        }
    }

    /// The chart of result `set` of the active tab began to show: a paused result says it waits
    /// for every row, and asks once to load them.
    fn chart_opened(&mut self, host: &mut dyn Host, set: usize) {
        let t = self.tabs.active();
        let Some(r) = t.results().get(set) else { return };
        if r.set.state() == ResultState::Paused && !t.loading_rest() {
            let (tab, key) = (t.id(), r.key());
            self.ask_load_rest(host, tab, key, "A chart");
        }
    }

    /// Input for the result's body while its chart shows: the chart's alone, or over the grid
    /// (the split view) the part's that has the keys, or under the pointer. A press gives the
    /// part it lands on the keys; a press on a button of the chart's pane does what it says. In
    /// the split view the grid's cursor follows the chart's crosshair, so the row of the point
    /// picked shows under it. Whether a new frame is wanted.
    pub(super) fn chart_body_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let Some(r) = self.tabs.active_mut().current_result_mut() else { return false };
        let split = r.chart.pane() == ChartPane::Split;
        let mut redraw = false;
        if let Input::PointerMove { x, y } = *input {
            redraw |= r.chart.pane_pointer(x, y);
        } else if matches!(input, Input::PointerLeft) {
            redraw |= r.chart.pane_pointer(-1.0, -1.0);
        }
        if let Input::Press { x, y, button: kvero_ui::window::MouseButton::Left, .. } = *input
            && let Some(hit) = r.chart.pane_hit(x, y)
        {
            r.chart.give_keys_to_grid(false);
            self.pane_pressed(host, hit, now);
            return true;
        }
        if !split {
            return self.chart_input(host, input, now) || redraw;
        }
        let to_chart = match *input {
            Input::Key(_) | Input::Ime(_) => r.chart.has_keys(),
            Input::Press { x, y, .. } => {
                let chart = r.over_chart(x, y);
                redraw |= r.chart.give_keys_to_grid(!chart);
                chart
            }
            Input::WheelLines { .. } | Input::WheelPixels { .. } => {
                let (x, y) = self.panes.pointer;
                r.over_chart(x, y)
            }
            Input::Release { .. } => r.chart.widget().dragging(),
            // Both light what is under the pointer, or stop lighting it.
            _ => {
                redraw |= self.chart_input(host, input, now);
                return self.table_input(host, input, now) || redraw;
            }
        };
        if !to_chart {
            redraw |= self.table_input(host, input, now);
            // The grid's cursor moves the chart's crosshair to its row's point.
            if matches!(input, Input::Key(_) | Input::Press { .. })
                && let Some(r) = self.tabs.active_mut().current_result_mut()
            {
                redraw |= r.chart_follows_grid();
            }
            return redraw;
        }
        redraw |= self.chart_input(host, input, now);
        if matches!(input, Input::Key(_) | Input::Press { .. })
            && let Some(r) = self.tabs.active_mut().current_result_mut()
        {
            redraw |= r.grid_follows_chart();
        }
        redraw
    }

    /// A button of the chart's pane: Open row (what Enter does), Show alone or every series
    /// again (Alt+S), Load all rows of a paused result (asked for here, so not asked again),
    /// the grid (F4), the chart's setup, a kind that fits, filtering by the point picked and
    /// clearing the filter.
    pub(super) fn pane_pressed(&mut self, host: &mut dyn Host, hit: PaneHit, now: Instant) {
        let t = self.tabs.active_mut();
        let tab = t.id();
        let Some(r) = t.current_result_mut() else { return };
        match hit {
            PaneHit::OpenRow => self.chart_enter(host),
            PaneHit::Alone => {
                let w = r.chart.widget_mut();
                match (w.focus_item(), w.alone_item()) {
                    (Some(i), alone) if alone != Some(i) => w.alone(i),
                    _ => w.show_all(),
                };
            }
            PaneHit::LoadRest => self.load_rest(tab, now),
            PaneHit::Grid => self.show_pane(host, ChartPane::None, now),
            PaneHit::Setup => {
                let p = r.chart.pane_button(PaneHit::Setup).unwrap_or_default();
                let gap = (MENU_GAP * self.scale).round() as i32;
                self.open_setup(Some((p.x, p.bottom() + gap)), now);
            }
            PaneHit::ClearFilter => r.clear_filter(),
            PaneHit::Kind(k) => self.chart_command(host, ChartCmd::Kind(k), now),
            PaneHit::Filter => {
                let p = r.chart.widget().cursor_point();
                self.filter_by_chart(None, p, now);
            }
        }
    }

    /// A press on a control of the result strip.
    pub(super) fn strip_pressed(&mut self, host: &mut dyn Host, hit: StripHit, now: Instant) {
        let t = self.tabs.active();
        let at = t.result_tabs().controls.rect(hit).unwrap_or_default();
        match hit {
            StripHit::View(pane) => self.show_pane(host, pane, now),
            StripHit::Kind => self.kind_menu(Some(at), now),
            StripHit::Stacking => self.stacking_menu(at),
            StripHit::LogY => {
                let has_y = t.current_result().and_then(|r| r.chart.drawn()).is_some_and(|(k, _)| k != Kind::Pie);
                if has_y {
                    self.chart_command(host, ChartCmd::LogY, now);
                }
            }
            StripHit::Panels => self.chart_command(host, ChartCmd::Panels, now),
            StripHit::Setup => {
                let gap = (MENU_GAP * self.scale).round() as i32;
                self.open_setup(Some((at.x, at.bottom() + gap)), now);
            }
            StripHit::Zoom => self.chart_command(host, ChartCmd::WholeRange, now),
            StripHit::RunZoomed => self.run_zoomed(host, now),
            StripHit::Picture => self.copy_chart_picture(host, now),
            StripHit::Maximize => self.toggle_maximized(host),
            StripHit::More => {
                let gap = (MENU_GAP * self.scale).round() as i32;
                self.chart_menu(Some((at.x, at.bottom() + gap)), None, now);
            }
        }
        if !matches!(hit, StripHit::Maximize | StripHit::View(_)) && self.focus != Focus::Results {
            self.set_focus(host, Focus::Results);
        }
    }

    /// What the result strip's controls show for the active tab's result.
    pub(super) fn strip_controls(&self) -> StripControls {
        let t = self.tabs.active();
        let maximized = self.panes.maximized;
        let Some(r) = t.current_result() else { return StripControls { pane: None, chart: None, maximized } };
        let chart = r.chart.shown().then(|| {
            let drawn = r.chart.drawn();
            let (kind, stacking) = match drawn {
                Some((k, s)) => (Some(k), Some(s)),
                None => (r.chart.choice().kind, r.chart.choice().stacking),
            };
            let w = r.chart.widget();
            ChartControls {
                kind,
                stacking: kind.filter(|k| k.stacks()).map(|_| stacking.unwrap_or_default()),
                log_y: drawn.filter(|(k, _)| *k != Kind::Pie).map(|_| w.y_log()),
                panels: (drawn.is_some() && r.chart.has_panels()).then(|| w.panels()),
                zoom: r.chart.zoom_label(),
                run_zoomed: t.time_range().is_some() && !t.is_mcp() && r.chart.zoomed_range().is_some(),
                picture: drawn.is_some() && w.picture().is_some(),
                fields: r.chart.drawn_chart().map(|c| fields(c, r.set.columns())),
            }
        });
        StripControls { pane: Some(r.chart.pane()), chart, maximized }
    }

    /// The menu of the kinds, under the strip's kind pill `at` (else, from the keyboard, under
    /// the pill or at the top left of the chart, its first item lit); ticked is the one drawn.
    /// The kinds the result can draw come first, under "Fit this result"; the others under "Do
    /// not fit", greyed, each saying why in a dim line. From the keyboard (Shift+F4), which has
    /// no strip to click, the stackings, the log scale and the chart's other menu follow.
    pub(super) fn kind_menu(&mut self, at: Option<Rect>, now: Instant) {
        let t = self.tabs.active();
        let tab = t.id();
        let r = match t.shown() {
            Ok(r) => r,
            Err(n) => return self.note(n.note("chart", "No result to chart: Shift+F4 picks the kind of the result's chart"), false, now),
        };
        let key = r.key();
        let shown = r.chart.shown();
        let (kind, stacking) = match r.chart.drawn() {
            Some(drawn) if shown => (Some(drawn.0), Some(drawn.1)),
            _ => (r.chart.choice().kind, r.chart.choice().stacking),
        };
        let cmd = MenuCmd::Chart;
        let mut tips = Vec::new();
        let (mut fit, mut unfit) = (Vec::new(), Vec::new());
        for (k, fits) in kvero_core::result::chart::fits(&r.set, r.chart.choice()) {
            let item = MenuItem::new(kind_label(k), "").checked(shown && kind == Some(k));
            match fits {
                Ok(()) => fit.push(Entry::Item(item, cmd(ChartCmd::Kind(k)))),
                Err(why) => {
                    tips.push((kind_label(k).to_string(), why.clone()));
                    unfit.push(Entry::Item(item.disabled().why(&why), cmd(ChartCmd::Kind(k))));
                }
            }
        }
        let mut entries = Vec::new();
        if !fit.is_empty() {
            entries.push(Entry::Title("Fit this result".into()));
            entries.extend(fit);
        }
        if !unfit.is_empty() {
            entries.push(Entry::Title("Do not fit".into()));
            entries.extend(unfit);
        }
        if at.is_none() {
            let drawn = shown && r.chart.drawn().is_some();
            if drawn && kind.is_some_and(Kind::stacks) {
                entries.push(Entry::Title("Stacking".into()));
                for s in [Stacking::Unstacked, Stacking::Stacked, Stacking::Stacked100] {
                    let item = MenuItem::new(stacking_label(s), "").checked(stacking.unwrap_or_default() == s);
                    entries.push(Entry::Item(item, cmd(ChartCmd::Stacking(s))));
                }
            }
            entries.push(Entry::Separator);
            if drawn && kind != Some(Kind::Pie) {
                entries.push(Entry::Item(MenuItem::new("Log scale for y", "").checked(r.chart.widget().y_log()), cmd(ChartCmd::LogY)));
            }
            entries.push(Entry::Item(MenuItem::new("More…", ""), cmd(ChartCmd::More)));
        }
        let entries = on_result(tab, key, entries);
        self.menu = Some(match at {
            Some(at) => self.strip_menu(entries, at),
            None => {
                // Under the strip's kind pill where it shows, else over the chart or the grid.
                let menu_at = match t.result_tabs().controls.rect(StripHit::Kind) {
                    Some(p) => (p.x, p.bottom() + (MENU_GAP * self.scale).round() as i32),
                    None => self.menu_corner(),
                };
                Menu::new(entries, menu_at).highlight_first()
            }
        });
        self.menu_tips = tips;
    }

    /// Where a menu opened from the keyboard goes: a little into the chart where it shows, else
    /// into the grid.
    fn menu_corner(&self) -> (i32, i32) {
        let g = if self.panes.layout.chart.is_empty() { self.panes.layout.grid } else { self.panes.layout.chart };
        let inset = (MENU_INSET * self.scale).round() as i32;
        (g.x + inset, g.y + inset)
    }

    /// The menu of the stackings, under the strip's stacking pill `at`.
    fn stacking_menu(&mut self, at: Rect) {
        let t = self.tabs.active();
        let tab = t.id();
        let Some(r) = t.current_result() else { return };
        let key = r.key();
        let stacking = r.chart.drawn().map(|d| d.1).or(r.chart.choice().stacking).unwrap_or_default();
        let entries = [Stacking::Unstacked, Stacking::Stacked, Stacking::Stacked100]
            .into_iter()
            .map(|s| Entry::Item(MenuItem::new(stacking_label(s), "").checked(stacking == s), MenuCmd::Chart(ChartCmd::Stacking(s))))
            .collect();
        self.menu = Some(self.strip_menu(on_result(tab, key, entries), at));
    }

    /// A menu under control `at` of the result strip, over it where there is no room below.
    fn strip_menu(&self, entries: Vec<Entry<Scoped>>, at: Rect) -> Menu<Scoped> {
        let gap = (MENU_GAP * self.scale).round() as i32;
        Menu::with_flip(entries, (at.x, at.bottom() + gap), (at.x, at.y - gap)).min_width(at.w)
    }

    /// Input for the chart of the result that shows: its keys and the pointer, which the widget
    /// takes, and Enter or a double click on a point, which put the grid's cursor on the point's
    /// row. A right click opens the chart's menu; Alt+Enter runs the query again over the times
    /// zoomed into, Ctrl+Alt+C copies the chart as a picture. Whether a new frame is wanted.
    pub(super) fn chart_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        if let Input::Key(k) = input {
            let (ctrl, alt) = (k.mods.control_key(), k.mods.alt_key());
            match &k.key {
                Key::Named(NamedKey::Enter) if !ctrl && !alt => self.chart_enter(host),
                Key::Named(NamedKey::Enter) if alt && !ctrl => self.run_zoomed(host, now),
                // Held down, the key repeats: the picture is made for the press alone.
                Key::Character(c) if ctrl && alt && c.eq_ignore_ascii_case("c") => {
                    if !k.repeat {
                        self.copy_chart_picture(host, now);
                    }
                }
                Key::Character(c)
                    if alt
                        && !ctrl
                        && c.eq_ignore_ascii_case("s")
                        && self.tabs.active().current_result().is_some_and(|r| r.chart.widget().focus_item().is_none()) =>
                {
                    self.note("Alt+S shows the series under the crosshair alone: the arrows put it on one", false, now)
                }
                _ => return self.chart_widget_input(host, input, now),
            }
            return true;
        }
        self.chart_widget_input(host, input, now)
    }

    /// Input the chart widget takes, and what it asks for.
    fn chart_widget_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let Some(r) = self.tabs.active_mut().current_result_mut() else { return false };
        match r.chart.handle(&mut ui, host, input) {
            Reply::Action(ChartAction::Activate(_)) => self.chart_enter(host),
            Reply::Action(ChartAction::Menu { at, item }) => self.chart_menu(Some(at), item, now),
            Reply::Action(ChartAction::Filter { item, point }) => self.filter_by_chart(item, point, now),
            Reply::Action(ChartAction::AxisTitle { at, x }) => self.axis_menu(at, x, now),
            Reply::Action(ChartAction::FigureMenu { at }) => self.figure_menu(at),
            reply => return reply.redraw(),
        }
        true
    }

    /// Ctrl+click on a legend row (`item`) or on a bar or a slice (`point`), or the selection
    /// strip's Filter: the result's filter looks for its series' name or its category. The
    /// filter finds rows where any cell holds the text, so the status bar says so.
    pub(super) fn filter_by_chart(&mut self, item: Option<usize>, point: Option<PointRef>, now: Instant) {
        let Some(r) = self.tabs.active_mut().current_result_mut() else { return };
        let Some(text) = r.chart.filter_text(item, point) else {
            return self.note("Only a category or a series named by a column filters the result: Other, numbers and times do not", false, now);
        };
        r.filter.set_text(&text);
        r.filter_changed(now);
        self.note(format!("Filtered to the rows with \"{text}\" in any column: Esc in the filter clears it"), false, now);
    }

    /// A press on an axis's title: over times on x, UTC or local time and the chart setup;
    /// otherwise the chart setup.
    fn axis_menu(&mut self, at: (i32, i32), x: bool, now: Instant) {
        let t = self.tabs.active();
        let tab = t.id();
        let Some(r) = t.current_result() else { return };
        let key = r.key();
        let time = x && r.chart.drawn_chart().is_some_and(|c| c.x_kind == XKind::Time);
        if !time {
            return self.open_setup(Some(at), now);
        }
        let local = r.chart.widget().local_time();
        let cmd = MenuCmd::Chart;
        let entries = vec![
            Entry::Item(MenuItem::new("UTC", "").checked(!local), cmd(ChartCmd::LocalTime(false))),
            Entry::Item(MenuItem::new("Local time", "").checked(local), cmd(ChartCmd::LocalTime(true))),
            Entry::Separator,
            Entry::Item(MenuItem::new("Chart setup…", ""), cmd(ChartCmd::Setup(Some(at)))),
        ];
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
    }

    /// A press on the legend's figure: the figures it can show, ticked the one it does.
    fn figure_menu(&mut self, at: (i32, i32)) {
        let t = self.tabs.active();
        let tab = t.id();
        let Some(r) = t.current_result() else { return };
        let key = r.key();
        let w = r.chart.widget();
        let now_shown = w.figure();
        // Only the figures this chart offers, by the names it gives them (Share on 100 %).
        let entries = w
            .figures()
            .into_iter()
            .map(|(f, name)| Entry::Item(MenuItem::new(name, "").checked(f == now_shown), MenuCmd::Chart(ChartCmd::Figure(f))))
            .collect();
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
    }

    /// Enter on the chart: the grid shows with its cursor on the row of the point under the
    /// crosshair. On a paused result, which has no chart yet, it asks to load the rest.
    fn chart_enter(&mut self, host: &mut dyn Host) {
        let t = self.tabs.active_mut();
        let Ok(set) = t.current_index() else { return };
        let loading_rest = t.loading_rest();
        let Some(r) = t.result_mut(set) else { return };
        if r.set.state() == ResultState::Paused && !loading_rest {
            let key = r.key();
            let tab = t.id();
            return self.ask_load_rest(host, tab, key, "A chart");
        }
        // Over the grid the chart stays: the grid takes the keys, on the point's row.
        let split = r.chart.pane() == ChartPane::Split;
        r.chart_to_grid();
        if !split {
            t.chart_chosen(set);
        }
    }

    /// The chart's menu (the strip's ⋯, a right click), at `at`, or from the keyboard at the
    /// top left of the chart with its first item lit. It holds what the strip does not show:
    /// the setup, the legend's figure, the times' zone, the categories' order, a reference
    /// line, the run before, writing the chart into the query, copying and saving, the zoom's
    /// steps while zoomed, and the grid. A right click on legend item `item` opens the menu
    /// of that series instead ([`AppState::series_menu`]).
    pub(super) fn chart_menu(&mut self, at: Option<(i32, i32)>, item: Option<usize>, now: Instant) {
        if let (Some(at), Some(item)) = (at, item) {
            return self.series_menu(at, item);
        }
        let t = self.tabs.active();
        let tab = t.id();
        let r = match t.shown() {
            Ok(r) => r,
            Err(n) => return self.note(n.note("chart", "No result to chart: F4 shows the result as one"), false, now),
        };
        let key = r.key();
        let shown = r.chart.shown();
        let cmd = MenuCmd::Chart;
        let drawn = shown && r.chart.drawn().is_some();
        let w = r.chart.widget();
        let enabled = |item: MenuItem, on: bool| if on { item } else { item.disabled() };
        let mut entries: Vec<Entry<MenuCmd>> = Vec::new();
        entries.push(Entry::Item(enabled(MenuItem::new("Chart setup…", ""), shown), cmd(ChartCmd::Setup(None))));
        if drawn {
            let label = format!("Legend shows {}…", figure_name(w).to_lowercase());
            entries.push(Entry::Item(MenuItem::new(&label, ""), cmd(ChartCmd::FigureMenu(at))));
        }
        let built = r.chart.drawn_chart().filter(|_| drawn);
        if built.is_some_and(|c| c.x_kind == XKind::Time) {
            let local = w.local_time();
            entries.push(Entry::Item(MenuItem::new("Times in UTC", "").checked(!local), cmd(ChartCmd::LocalTime(false))));
            entries.push(Entry::Item(MenuItem::new("Times in local time", "").checked(local), cmd(ChartCmd::LocalTime(true))));
        }
        // What the chart drawn offers: its categories' order and how many show, a reference
        // line, the run before.
        entries.push(Entry::Separator);
        if let Some(c) = built.filter(|c| c.x_kind == XKind::Text || c.kind == Kind::Pie) {
            for (o, label) in [(Order::ValueDesc, "Largest first"), (Order::ValueAsc, "Smallest first"), (Order::Query, "In the query's order")] {
                entries.push(Entry::Item(MenuItem::new(label, "").checked(c.order == o), cmd(ChartCmd::Order(o))));
            }
            if c.other > 0 || r.chart.every_category() {
                entries.push(Entry::Item(MenuItem::new("Show every category", "").checked(r.chart.every_category()), cmd(ChartCmd::EveryCategory)));
            }
            entries.push(Entry::Separator);
        }
        if built.is_some_and(|c| c.kind != Kind::Pie) {
            let now_ref = w.reference();
            for (rf, label) in
                [(Some(Reference::P95), "Line at P95"), (Some(Reference::Mean), "Line at the mean"), (Some(Reference::Median), "Line at the median")]
            {
                entries.push(Entry::Item(MenuItem::new(label, "").checked(now_ref == rf), cmd(ChartCmd::Reference(rf))));
            }
            entries.push(Entry::Item(MenuItem::new("Line at a value…", ""), cmd(ChartCmd::ReferenceValue)));
            if now_ref.is_some() {
                entries.push(Entry::Item(MenuItem::new("No reference line", ""), cmd(ChartCmd::Reference(None))));
            }
        }
        if (drawn && r.chart.can_compare()) || r.chart.comparing() {
            entries.push(Entry::Item(MenuItem::new("Compare with the run before", "").checked(r.chart.comparing()), cmd(ChartCmd::Compare)));
        }
        // The block over its range a day or a week before: for a chart over time whose run sent
        // a range (not "Set in query", whose times the query sets), from where the profile
        // connects now.
        let running = t.comparing().filter(|(k, _)| *k == key).map(|(_, s)| s);
        let sent = r.range.is_some_and(|x| x.sent.is_some()) && !t.is_mcp() && !r.profile.changed();
        if (sent && built.is_some_and(|c| c.x_kind == XKind::Time)) || r.chart.shifted().is_some() || running.is_some() {
            for shift in Shift::ALL {
                let on = r.chart.shifted() == Some(shift) || running == Some(shift);
                entries.push(Entry::Item(MenuItem::new(shift.label(), "").checked(on), cmd(ChartCmd::CompareShifted(shift))));
            }
        }
        entries.push(Entry::Separator);
        // The zoom's steps, while zoomed: the strip's pill resets it.
        if drawn && w.zoom().is_some() {
            entries.push(Entry::Item(MenuItem::new("Zoom out", "Alt+Left"), cmd(ChartCmd::ZoomOut)));
            if t.time_range().is_some() && !t.is_mcp() && r.chart.zoomed_range().is_some() {
                entries.push(Entry::Item(MenuItem::new("Run query for this range", "Alt+Enter"), cmd(ChartCmd::RunZoomed)));
            }
        }
        if let Some(alone) = w.alone_item().filter(|_| drawn) {
            let keys = if w.focus_item() == Some(alone) { "Alt+S" } else { "" };
            entries.push(Entry::Item(MenuItem::new("Show every series", keys), cmd(ChartCmd::ShowAll)));
        }
        entries.push(Entry::Separator);
        let sql = t.engine().language() == kvero_core::driver::Language::Sql && !t.is_mcp() && r.source.is_some();
        if sql {
            entries.push(Entry::Item(enabled(MenuItem::new("Write the chart into the query", ""), drawn), cmd(ChartCmd::WriteHint)));
        }
        entries.push(Entry::Item(enabled(MenuItem::new("Copy the data", "Ctrl+C"), drawn), cmd(ChartCmd::Copy)));
        let picture = drawn && w.picture().is_some();
        entries.push(Entry::Item(enabled(MenuItem::new("Copy the picture", "Ctrl+Alt+C"), picture), cmd(ChartCmd::CopyPicture)));
        let has_picture = w.picture().is_some();
        for (label, format) in [("Save the picture…", PictureFormat::Png), ("Save the picture as SVG…", PictureFormat::Svg)] {
            entries.push(Entry::Item(enabled(MenuItem::new(label, ""), saveable(format, drawn, has_picture)), cmd(ChartCmd::SavePicture(format))));
        }
        entries.push(Entry::Separator);
        entries.push(Entry::Item(MenuItem::new(if shown { "Show the grid" } else { "Show as a chart" }, "F4"), cmd(ChartCmd::Toggle)));
        // No separator first, or twice.
        let mut tidy: Vec<Entry<MenuCmd>> = Vec::new();
        for e in entries {
            if matches!(e, Entry::Separator) && matches!(tidy.last(), None | Some(Entry::Separator)) {
                continue;
            }
            tidy.push(e);
        }
        let tidy = on_result(tab, key, tidy);
        self.menu = Some(match at {
            Some(at) => Menu::new(tidy, at),
            None => Menu::new(tidy, self.menu_corner()).highlight_first(),
        });
        self.menu_tips.clear();
    }

    /// A right click on legend item `item`: what to do with that series (or slice), briefly:
    /// show it alone (or every series again), hide or show it, filter the result by it, and
    /// the legend's figure.
    fn series_menu(&mut self, at: (i32, i32), item: usize) {
        let t = self.tabs.active();
        let tab = t.id();
        let Some(r) = t.current_result() else { return };
        let key = r.key();
        let w = r.chart.widget();
        let name = w.item_name(item);
        let cmd = MenuCmd::Chart;
        let mut entries = Vec::new();
        if w.alone_item() == Some(item) {
            entries.push(Entry::Item(MenuItem::new("Show every series", ""), cmd(ChartCmd::ShowAll)));
        } else if w.items() > 1 {
            entries.push(Entry::Item(MenuItem::new(&format!("Show {name} alone"), ""), cmd(ChartCmd::Alone(item))));
        }
        let hide = if w.is_hidden(item) { format!("Show {name}") } else { format!("Hide {name}") };
        entries.push(Entry::Item(MenuItem::new(&hide, ""), cmd(ChartCmd::Hide(item))));
        if let Some(f) = r.chart.filter_target(Some(item), None) {
            entries.push(Entry::Item(MenuItem::new(&format!("Filter {} = {}", f.column, f.value), "Ctrl+click"), cmd(ChartCmd::FilterItem(item))));
        }
        entries.push(Entry::Separator);
        let label = format!("Legend shows {}…", figure_name(w).to_lowercase());
        entries.push(Entry::Item(MenuItem::new(&label, ""), cmd(ChartCmd::FigureMenu(Some(at)))));
        self.menu = Some(Menu::new(on_result(tab, key, entries), at));
        self.menu_tips.clear();
    }

    /// An item of the chart's menu (or the grid's "Show as a chart", or a control of the
    /// strip), for the result that shows. A kind picked is the tab's from then on, which the
    /// session keeps.
    pub(super) fn chart_command(&mut self, host: &mut dyn Host, cmd: ChartCmd, now: Instant) {
        let t = self.tabs.active_mut();
        let set = match t.current_index() {
            Ok(set) => set,
            // A menu opened on a result that a run has since made stale gets here too.
            Err(NoResult::Stale) => return self.note(stale_note("chart"), false, now),
            Err(NoResult::None) => return,
        };
        match cmd {
            ChartCmd::Toggle => self.toggle_chart(host, now),
            ChartCmd::Copy => self.copy_chart(host, false, now),
            ChartCmd::CopyPicture => self.copy_chart_picture(host, now),
            ChartCmd::SavePicture(format) => self.save_picture_prompt(host, format, now),
            ChartCmd::RunZoomed => self.run_zoomed(host, now),
            ChartCmd::CompareShifted(shift) => self.compare_shifted(shift, now),
            ChartCmd::Setup(at) => {
                let at = at.or_else(|| {
                    let p = self.tabs.active().result_tabs().controls.rect(StripHit::Setup)?;
                    Some((p.x, p.bottom() + (MENU_GAP * self.scale).round() as i32))
                });
                self.open_setup(at, now);
            }
            ChartCmd::WriteHint => self.write_hint(now),
            ChartCmd::More => self.chart_menu(None, None, now),
            ChartCmd::FigureMenu(at) => {
                let at = at.unwrap_or_else(|| self.menu_corner());
                self.figure_menu(at);
            }
            ChartCmd::FilterItem(item) => self.filter_by_chart(Some(item), None, now),
            ChartCmd::Hide(item) => {
                if let Some(r) = t.result_mut(set) {
                    r.chart.widget_mut().toggle(item);
                }
            }
            ChartCmd::ReferenceValue => self.ask_reference_value(host),
            ChartCmd::Figure(_) | ChartCmd::LocalTime(_) | ChartCmd::Reference(_) | ChartCmd::Compare | ChartCmd::Panels => {
                let Some(r) = t.result_mut(set) else { return };
                match cmd {
                    ChartCmd::Figure(f) => r.chart.widget_mut().set_figure(Some(f)),
                    // One choice for the result's chart and its grid.
                    ChartCmd::LocalTime(on) => {
                        r.set_local_time(on);
                        if r.has_times() {
                            let what = if on {
                                "Times show in local time in the grid: copy, export, filters and row details keep them as sent"
                            } else {
                                "Times show as sent"
                            };
                            self.note(what, false, now);
                        }
                    }
                    ChartCmd::Reference(rf) => r.chart.widget_mut().set_reference(rf),
                    ChartCmd::Compare => {
                        if !r.chart.toggle_compare() && !r.chart.can_compare() {
                            self.note("No run before of this statement to compare with: run it again first", false, now);
                        }
                    }
                    _ => {
                        r.chart.toggle_panels();
                    }
                }
            }
            ChartCmd::Order(o) => {
                let Some(r) = t.result_mut(set) else { return };
                r.chart.edit_choice(|c| c.order = Some(o));
                t.chart_chosen(set);
            }
            ChartCmd::EveryCategory => {
                let Some(r) = t.result_mut(set) else { return };
                let on = !r.chart.every_category();
                r.chart.show_every_category(on);
            }
            ChartCmd::LogY => {
                if let Some(r) = t.result_mut(set) {
                    r.chart.toggle_log_y();
                }
            }
            ChartCmd::ZoomOut | ChartCmd::WholeRange | ChartCmd::Alone(_) | ChartCmd::ShowAll => {
                let Some(w) = t.result_mut(set).map(|r| r.chart.widget_mut()) else { return };
                match cmd {
                    ChartCmd::ZoomOut => w.zoom_out(),
                    ChartCmd::WholeRange => w.zoom_reset(),
                    ChartCmd::Alone(item) => w.alone(item),
                    _ => w.show_all(),
                };
            }
            ChartCmd::Kind(_) | ChartCmd::Stacking(_) => {
                let Some(r) = t.result_mut(set) else { return };
                let was = r.chart.shown();
                match cmd {
                    ChartCmd::Kind(kind) => {
                        r.chart.pick_kind(kind);
                        t.chart.kind = Some(kind);
                        self.touched();
                    }
                    ChartCmd::Stacking(s) => r.chart.pick_stacking(s),
                    _ => {}
                }
                self.tabs.active_mut().chart_chosen(set);
                if !was {
                    self.chart_opened(host, set);
                }
            }
        }
    }

    /// "Line at a value…": a small dialog asks for the value of y the reference line of the
    /// result that shows is drawn at, starting with the one drawn now.
    fn ask_reference_value(&mut self, host: &mut dyn Host) {
        let t = self.tabs.active();
        let Some(r) = t.current_result() else { return };
        let (tab, result) = (t.id(), r.key());
        let now_at = match r.chart.widget().reference() {
            Some(Reference::Value(v)) => Some(v.to_string()),
            _ => None,
        };
        let mut form = Form::new();
        form.add_text("Value", now_at.as_deref().unwrap_or(""));
        form.add_button("Cancel", ButtonKind::Normal, Choice::Cancel);
        let go = form.add_button("Draw the line", ButtonKind::Primary, Choice::Go);
        form.set_default(go);
        let dialog = FormDialog::new("Reference line", "A dashed line across the chart at this value of y.", form);
        self.ask(host, dialog, Confirm::ReferenceValue { tab, result, typed: String::new() });
    }

    /// The value typed for a reference line of result `result` of tab `tab`: the line is
    /// drawn there, or the status bar says why not (the value, or the result gone or stale).
    pub(super) fn reference_value_typed(&mut self, tab: TabId, result: ResultKey, typed: &str, now: Instant) {
        let Some(v) = parse_value(typed) else {
            return self.note(format!("Not a number: \"{}\"", typed.trim()), true, now);
        };
        let i = match self.result_of(tab, result) {
            Ok(ResultAt::Live(i)) => i,
            Ok(ResultAt::Stale) => return self.note(stale_note("draw a line on"), false, now),
            Err(why) => return self.note(why, false, now),
        };
        if let Some(r) = self.tabs.get_mut(tab).and_then(|t| t.result_mut(i)) {
            r.chart.widget_mut().set_reference(Some(Reference::Value(v)));
        }
    }

    /// Ctrl+C on the chart: its data as TSV, x then a column per series (with `headers`, their
    /// names first), saying what was copied; past [`TSV_CELLS`] nothing, saying how large it is.
    pub(super) fn copy_chart(&mut self, host: &mut dyn Host, headers: bool, now: Instant) {
        let Some(tsv) = self.tabs.active().current_result().and_then(|r| r.chart.tsv(headers)) else {
            return self.note("No chart to copy: it draws once every row is here", false, now);
        };
        let (text, lines) = match tsv {
            Ok(t) => t,
            Err(TooLarge { lines, columns }) => {
                let why = format!(
                    "The chart's data is too large to copy: {} lines of {} columns, more than {} cells. F4 shows the grid, whose rows copy and export as they are",
                    thousands(lines),
                    thousands(columns),
                    thousands(TSV_CELLS)
                );
                return self.note(why, true, now);
            }
        };
        let what = format!(
            "Copied the chart's data: {} line{} as TSV{}",
            thousands(lines as u64),
            if lines == 1 { "" } else { "s" },
            if headers { " with the names" } else { "" }
        );
        match host.copy_text(&text) {
            Ok(()) => self.note(what, false, now),
            Err(e) => self.note(format!("Could not copy: {e}"), true, now),
        }
    }

    /// Ctrl+Alt+C on the chart: the chart as drawn, without the crosshair, onto the clipboard
    /// as a picture (PNG, and a bitmap where the system takes one), saying how large. The PNG is
    /// made on a thread of its own ([`PictureJob`]); the copy is done, and said, when it is
    /// ready, unless `host` copied something else first.
    pub(super) fn copy_chart_picture(&mut self, host: &mut dyn Host, now: Instant) {
        let picture = || {
            let r = self.tabs.active().current_result().filter(|r| r.chart.shown())?;
            r.chart.widget().picture().map(|(w, h, p)| (w as u32, h as u32, p.to_vec()))
        };
        let Some(job) = picture() else {
            return self.note("No chart to copy: F4 shows the result as one, and it draws once every row is here", false, now);
        };
        if self.picture.threads.ask(job) {
            self.picture.copies = host.copies();
            return;
        }
        // Without a thread the PNG is made here, the window waiting for it.
        if let Some((width, height, pixels)) = picture() {
            self.put_picture(host, Ok(Made::new(width, height, pixels)), now);
        }
    }

    /// Save the picture: the path prompt for a PNG (or an SVG) file, starting with the result's
    /// name in the folder of the last file opened or saved.
    pub(super) fn save_picture_prompt(&mut self, host: &mut dyn Host, format: PictureFormat, now: Instant) {
        let t = self.tabs.active();
        let ok = |r: &crate::results::ResultView| saveable(format, r.chart.shown() && r.chart.drawn().is_some(), r.chart.widget().picture().is_some());
        let Some(r) = t.current_result().filter(|r| ok(r)) else {
            return self.note("No chart to save: F4 shows the result as one, and it draws once every row is here", false, now);
        };
        let name: String = r.name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let name = if name.trim_matches('_').is_empty() { "chart".to_string() } else { name };
        let start = format!("{}/{name}.{}", crate::files::display(&self.base_dir).trim_end_matches('/'), format.extension());
        let p = PathPrompt::new(PathPurpose::Picture(t.id(), r.key(), format), &start, t.engine().language());
        self.open_path_prompt(host, p);
    }

    /// Writes the picture of the chart of result `result` of tab `tab`, the one the prompt was
    /// opened on, to `path` as a PNG or an SVG (whole, or not at all), saying so; an error is a
    /// notice, and returned for the path prompt to show too. The picture is the chart as drawn,
    /// at the window's size: it is encoded here, as the prompt waits for the answer. A result
    /// that took the place of that one is not saved under its name.
    pub(super) fn write_picture(&mut self, tab: TabId, result: ResultKey, format: PictureFormat, path: &std::path::Path, now: Instant) -> Result<(), String> {
        let at = match self.result_of(tab, result) {
            Ok(at) => at,
            Err(why) => {
                self.note(why, true, now);
                return Err(why.to_string());
            }
        };
        let i = match at {
            ResultAt::Live(i) => i,
            // F4 cannot show a stale result's chart again: the run under way replaces it.
            ResultAt::Stale => {
                let why = stale_note("save a picture of");
                self.note(why.clone(), true, now);
                return Err(why);
            }
        };
        let theme = &self.theme;
        let r = self.tabs.get(tab).and_then(|t| t.results().get(i)).filter(|r| r.chart.shown());
        let made = match format {
            PictureFormat::Png => {
                r.and_then(|r| r.chart.widget().picture()).map(|(w, h, pixels)| (png::encode(w as u32, h as u32, pixels), format!("{w}×{h} PNG")))
            }
            PictureFormat::Svg => r.and_then(|r| r.chart.widget().svg(&mut self.text, theme)).map(|svg| (svg.into_bytes(), "SVG".to_string())),
        };
        let Some((bytes, what)) = made else {
            let why = "The chart is no longer drawn: F4 shows it again".to_string();
            self.note(why.clone(), true, now);
            return Err(why);
        };
        match kvero_platform::paths::replace(path, &bytes, kvero_platform::paths::NewFile::LikeExisting) {
            Ok(()) => {
                if let Some(d) = path.parent() {
                    self.base_dir = d.to_path_buf();
                }
                self.note(format!("Saved the chart as {} ({what})", crate::files::display(path)), false, now);
                Ok(())
            }
            Err(e) => {
                let why = format!("{}: {e}", crate::files::display(path));
                self.note(why.clone(), true, now);
                Err(why)
            }
        }
    }

    /// Whether a chart's picture is being made for the clipboard (Ctrl+Alt+C), for tests.
    pub fn picture_pending(&self) -> bool {
        self.picture.threads.waiting()
    }

    /// Puts the chart's picture on the clipboard once its PNG is made (see
    /// [`AppState::copy_chart_picture`]), and says how large or why it could not: no clipboard
    /// tool, or one that did not take it in time. A copy through `host` since it was asked for
    /// (Ctrl+C on the chart, the grid, the editor) drops it unsaid: that copy is the newer, and
    /// the status bar says so already. Whether there was something to say.
    pub(super) fn poll_picture(&mut self, host: &mut dyn Host, now: Instant) -> bool {
        let job = &mut self.picture;
        if !job.threads.waiting() {
            return false;
        }
        if host.copies() != job.copies {
            job.threads.forget();
            return false;
        }
        let made = match job.threads.take() {
            Some(made) => Ok(made),
            None if job.threads.waiting() => return false,
            // The job ended without a PNG: the encoder failed.
            None => Err("the PNG could not be made".to_string()),
        };
        self.put_picture(host, made, now);
        true
    }

    /// Puts the chart's picture `made` on the clipboard, and says how large, or why it could not.
    fn put_picture(&mut self, host: &mut dyn Host, made: Result<Made, String>, now: Instant) {
        let copied =
            made.and_then(|m| host.copy_image(&Picture { width: m.width, height: m.height, pixels: &m.pixels, png: &m.png }).map(|()| (m.width, m.height)));
        match copied {
            Ok((w, h)) => self.note(format!("Copied the chart as a picture: {w}×{h} PNG"), false, now),
            Err(e) => self.note(format!("Could not copy the picture: {e}"), true, now),
        }
    }

    /// Alt+Enter on a chart over time zoomed in, on a tab with a time range (Azure Monitor
    /// Logs): the times zoomed into, in whole seconds, become the tab's time range, and the
    /// block that made the result runs again over them: that block alone, whatever else the
    /// run that made it ran (Run all). Its new result shows, as the chart this one was.
    pub(super) fn run_zoomed(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        if t.time_range().is_none() || t.is_mcp() {
            return self.note("Only a tab with a time range (Azure Monitor Logs) runs again over a chart's zoom", false, now);
        }
        let Ok(set) = t.current_index() else { return };
        let r = &t.results()[set];
        let Some(range) = r.chart.zoomed_range().filter(|_| r.chart.shown()) else {
            return self.note("Zoom into a range of times first: drag across the chart's x axis", false, now);
        };
        if t.activity().running() {
            return self.note("A query is running in this tab: Esc cancels it", true, now);
        }
        if r.sql.trim().is_empty() {
            return self.note("Nothing to run again here", false, now);
        }
        // The block's text as it stood in the editor, sent whole, as the run that made it sent
        // it; and which of the block's results this is (a block of several statements gives
        // several), the one to show of the new run.
        let (offset, version) = r.source.as_ref().map_or((0, None), |(at, version)| (at.start, Some(*version)));
        // The zoom is given for this run: it goes with it even where the block filters on its
        // own time, which would set aside the tab's range ([`RunText::range`]).
        let run = RunText { sql: r.sql.clone(), offset, version, split: Split::whole(&r.sql), range: Some(TimeRange::Between(range)) };
        let nth = t.results()[..set].iter().filter(|o| o.source == r.source && o.sql == r.sql).count();
        let seed = r.chart.seed();
        let tab = t.id();
        self.tabs.active_mut().set_time_range(TimeRange::Between(range));
        self.touched();
        self.note(format!("Time range: {}", range.label()), false, now);
        if let Some(id) = self.run_now(host, run, now)
            && let Some(t) = self.tabs.get_mut(tab)
        {
            t.show_when_run(id, nth, seed);
        }
    }

    /// The chart of the result that shows in the active tab, made ready for the next frame (see
    /// [`crate::results::ResultView::sync_chart`]). A zoom is dragged only over the chart that
    /// shows: one being dragged over any other (its tab or its result left, by a key or a run)
    /// ends, as its release will not reach it.
    pub(super) fn sync_chart(&mut self) {
        let active = self.tabs.active_index();
        for (i, t) in self.tabs.iter_mut().enumerate() {
            let shows = if i == active { t.view() } else { View::Messages };
            for (k, r) in t.results_mut().enumerate() {
                if shows != View::Result(k) || !r.chart.shown() {
                    r.chart.widget_mut().cancel_drag();
                }
            }
        }
        let t = self.tabs.active_mut();
        let (tab, loading_rest) = (t.chart.clone(), t.loading_rest());
        if let Some(r) = t.current_result_mut() {
            r.sync_chart(tab, loading_rest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PictureFormat, parse_value, saveable};

    /// An SVG is made from the chart's data, so it needs no picture drawn on screen; a PNG does.
    #[test]
    fn an_svg_needs_no_picture_on_screen() {
        assert!(saveable(PictureFormat::Svg, true, false));
        assert!(!saveable(PictureFormat::Png, true, false));
        assert!(saveable(PictureFormat::Png, true, true));
        assert!(!saveable(PictureFormat::Svg, false, true), "nothing drawn");
    }

    /// A reference line's value: a plain number, with spaces or a decimal comma; nothing else.
    #[test]
    fn a_typed_value_is_read_as_a_number() {
        assert_eq!(parse_value(" 120 "), Some(120.0));
        assert_eq!(parse_value("1 250.5"), Some(1250.5));
        assert_eq!(parse_value("-0,25"), Some(-0.25));
        assert_eq!(parse_value("1e3"), Some(1000.0));
        assert_eq!(parse_value("abc"), None);
        assert_eq!(parse_value(""), None);
        assert_eq!(parse_value("inf"), None);
    }
}

//! The chart setup and the chart's hint comment (charts plan 2.1 and 2.2): the panel that picks
//! the chart's columns for the result that shows ([`crate::results::chart::setup`]), what it
//! shows worked out from the result and its chart, its picks applied to the result's choice
//! (and kept by the tab for its results to come, and in the session); and writing the chart
//! into the statement as a `-- render …` comment, which the statement's next run reads back.

use std::time::Instant;

use kvero_core::driver::{Column, Language};
use kvero_core::query;
use kvero_core::result::ResultState;
use kvero_core::result::chart::{self as core_chart, Choice, Kind, Render, Roles};
use kvero_engine::TabId;
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::widgets::menu::Entry;
use kvero_ui::widgets::{Input, Ui};
use kvero_ui::window::{Key, MouseButton, NamedKey};

use crate::results::ResultKey;
use crate::results::chart::setup::{Setup, SetupHit, SetupModel, Step};
use crate::tab::ResultAt;

use super::AppState;
use super::pointer::Region;
use super::tabs::TabSet;

/// The chart setup while it is open: for which result (by its key, which no result put in its
/// place answers to), and its panel.
pub(super) struct SetupState {
    tab: TabId,
    result: ResultKey,
    panel: Setup,
    roles: RolesCache,
}

impl SetupState {
    /// Draws the panel over everything but menus, as its result is now. False once that result
    /// is gone or no longer shows: the setup is to close.
    pub(super) fn draw(&mut self, tabs: &TabSet, c: &mut Canvas, ui: &mut Ui, window: Rect) -> bool {
        let Some(m) = model(tabs, self.tab, self.result, &mut self.roles) else { return false };
        self.panel.draw(c, ui, window, &m);
        true
    }
}

/// What the columns of the result can be, worked out once per result and kind: core's
/// [`core_chart::roles`] looks at every row of a column it cannot tell by its type, too much for
/// every frame the setup draws.
#[derive(Default)]
pub(super) struct RolesCache(Option<(RolesKey, Roles)>);

/// What the roles depend on: the kind, the result's columns and its rows so far.
#[derive(Clone, Debug, PartialEq)]
struct RolesKey {
    kind: Kind,
    rows: u64,
    state: ResultState,
    columns: Vec<Column>,
}

impl RolesCache {
    /// The roles for `key`, made by `make` only when the key differs from the last.
    fn get(&mut self, key: RolesKey, make: impl FnOnce() -> Roles) -> &Roles {
        if self.0.as_ref().is_none_or(|(k, _)| *k != key) {
            self.0 = Some((key, make()));
        }
        &self.0.as_ref().expect("filled just now").1
    }
}

/// Where result `key` of tab `tab` is among its results while it is the one that shows, live,
/// in the tab that shows: the setup is over it then. Gone, stale or hidden, or its tab no longer
/// the active one (a COMMIT that closing or switching a tab waited for ends under the setup and
/// shows another), the setup closes: what it edits and writes is that tab's.
fn shown(tabs: &TabSet, tab: TabId, key: ResultKey) -> Option<usize> {
    let t = tabs.active();
    if t.id() != tab {
        return None;
    }
    match t.find_result(key)? {
        ResultAt::Live(i) if t.current_index() == Ok(i) => Some(i),
        _ => None,
    }
}

/// What the setup shows for result `key` of tab `tab`: its columns, which take which role in
/// the chart drawn (else as the choice names them), and which cannot, saying why. None once the
/// result is gone or no longer shows.
fn model(tabs: &TabSet, tab: TabId, key: ResultKey, cache: &mut RolesCache) -> Option<SetupModel> {
    let t = tabs.active();
    let r = t.results().get(shown(tabs, tab, key)?)?;
    let columns: Vec<String> = r.set.columns().iter().map(|c| c.name.clone()).collect();
    let kind = r.chart.drawn().map(|d| d.0).or(r.chart.choice().kind).unwrap_or(Kind::Column);
    let key = RolesKey { kind, rows: r.set.rows(), state: r.set.state(), columns: r.set.columns().to_vec() };
    let roles = cache.get(key, || core_chart::roles(&r.set, kind));
    let why = |v: &[Result<(), String>]| v.iter().map(|x| x.clone().err()).collect::<Vec<_>>();
    let choice = r.chart.choice();
    let index = |n: &String| columns.iter().position(|c| c == n);
    let (x, ys, series, shown, combine, accumulate) = match r.chart.drawn_chart() {
        Some(c) => (Some(c.x_column), c.y_columns.clone(), c.series_columns.clone(), c.x_repeats || c.combine.is_some(), c.combine, c.accumulate),
        None => (
            choice.x_column.as_ref().and_then(index),
            choice.y_columns.iter().flatten().filter_map(index).collect(),
            choice.series.iter().flatten().filter_map(index).collect(),
            choice.combine.is_some(),
            choice.combine,
            choice.accumulate.unwrap_or(false),
        ),
    };
    let note = match combine {
        Some(c) => format!("The points at one x are combined: {} of them, as GROUP BY would.", c.key()),
        None if shown => "x repeats within a series: combining gives one point per x, as GROUP BY would.".to_string(),
        None => String::new(),
    };
    Some(SetupModel {
        x_ok: why(&roles.x),
        y_ok: why(&roles.y),
        series_ok: why(&roles.series),
        columns,
        x,
        ys,
        one_value: kind == Kind::Pie,
        series,
        combine_shown: shown && kind != Kind::Pie,
        combine,
        accumulate,
        note,
        // Only a SQL statement of the user's, in the editor, takes the chart as a comment.
        can_write: t.engine().language() == Language::Sql && !t.is_mcp() && r.source.is_some(),
    })
}

/// Why a KQL query's chart is not written into it.
const KQL_RENDER: &str = "A KQL query asks for its chart with `| render` in its last line";

/// Why a chart is not written where its comment would change what runs: the line after the
/// statement would put what follows it on its line at a line's start, where the client reads it
/// as its own (`GO`, `source f`), or the text ends inside a string or a comment.
const CHANGES_WHAT_RUNS: &str = "The chart's comment would change what runs here: put what follows the statement on its line on a line of its own (or close the string or comment the text ends in)";

impl AppState {
    /// Opens the chart setup for the result that shows, at `at` (under the strip's Setup
    /// pill, else at the top left of the chart or the grid). The chart shows, if it did not.
    pub(super) fn open_setup(&mut self, at: Option<(i32, i32)>, now: Instant) {
        let t = self.tabs.active();
        let Ok(set) = t.current_index() else {
            return self.note("No result to set a chart up for", false, now);
        };
        let r = &t.results()[set];
        let g = if self.panes.layout.chart.is_empty() { self.panes.layout.grid } else { self.panes.layout.chart };
        let at = at.unwrap_or((g.x, g.y));
        self.setup = Some(SetupState { tab: t.id(), result: r.key(), panel: Setup::new(at), roles: RolesCache::default() });
        self.menu = None;
        let t = self.tabs.active_mut();
        if let Some(r) = t.result_mut(set)
            && !r.chart.shown()
        {
            r.chart.show(true);
            t.chart_chosen(set);
        }
    }

    /// Whether the chart setup is open, for tests.
    pub fn setup_open(&self) -> bool {
        self.setup.is_some()
    }

    /// Where the chart setup drew `hit`, for tests.
    pub fn setup_rect(&self, hit: SetupHit) -> Option<Rect> {
        self.setup.as_ref()?.panel.rect_of(hit)
    }

    /// What the chart setup shows, for tests.
    pub fn setup_model(&self) -> Option<SetupModel> {
        let s = self.setup.as_ref()?;
        model(&self.tabs, s.tab, s.result, &mut RolesCache::default())
    }

    /// The chip or button of the chart setup with the keyboard's focus ring, for tests.
    pub fn setup_focus(&self) -> Option<SetupHit> {
        self.setup.as_ref()?.panel.focus()
    }

    /// Input while the setup is open: it takes it all. A chip picks; Done, Esc or a press
    /// outside closes. Tab and the arrows move the focus ring, Space or Enter presses what has
    /// it, Enter with no ring closes. Whether a new frame is wanted.
    pub(super) fn setup_input(&mut self, input: &Input, now: Instant) -> bool {
        let Some(s) = &mut self.setup else { return false };
        match *input {
            Input::PointerMove { x, y } => {
                let moved = s.panel.pointer_move(x, y);
                let tip = if s.panel.tip(x, y).is_some() { self.tip.pointer_moved(x, y, now) } else { self.tip.hide() };
                moved || tip
            }
            Input::Press { x, y, button, .. } => {
                if !s.panel.rect().contains(x, y) {
                    self.setup = None;
                } else if button == MouseButton::Left
                    && let Some(hit) = s.panel.hit(x, y)
                {
                    self.setup_pressed(hit, now);
                }
                true
            }
            Input::Key(ref k) => {
                let shift = k.mods.shift_key();
                let step = match k.key {
                    Key::Named(NamedKey::Tab) if shift => Some(Step::Back),
                    Key::Named(NamedKey::Tab | NamedKey::ArrowRight) => Some(Step::Next),
                    Key::Named(NamedKey::ArrowLeft) => Some(Step::Back),
                    Key::Named(NamedKey::ArrowDown) => Some(Step::Down),
                    Key::Named(NamedKey::ArrowUp) => Some(Step::Up),
                    _ => None,
                };
                if let Some(step) = step {
                    s.panel.step(step);
                    return true;
                }
                match (&k.key, s.panel.focus()) {
                    (Key::Named(NamedKey::Escape), _) | (Key::Named(NamedKey::Enter), None) => self.setup = None,
                    // Held down, the key repeats: a chip toggles once per press.
                    (Key::Named(NamedKey::Enter | NamedKey::Space), Some(hit)) if !k.repeat => self.setup_pressed(hit, now),
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    /// A chip or a button of the setup: the pick changes the result's chart, which draws again
    /// at once, and the tab keeps it for its results to come. Once that result no longer shows
    /// (a run's result took its place since the last frame, or another tab shows), the setup
    /// closes instead, rather than change the chart of another result or write into another
    /// tab's editor; one gone, or whose tab no longer shows, says so.
    pub fn setup_pressed(&mut self, hit: SetupHit, now: Instant) {
        let Some(s) = &self.setup else { return };
        let (tab, result) = (s.tab, s.result);
        if hit == SetupHit::Done {
            self.setup = None;
            return;
        }
        let Some(set) = shown(&self.tabs, tab, result) else {
            self.setup = None;
            let why = match self.result_of(tab, result) {
                Err(why) => Some(why),
                Ok(_) if self.tabs.active().id() != tab => Some("That tab no longer shows: nothing was done"),
                Ok(_) => None,
            };
            if let Some(why) = why {
                self.note(why, false, now);
            }
            return;
        };
        if hit == SetupHit::Write {
            return self.write_hint(now);
        }
        let Some(m) = self.setup.as_mut().and_then(|s| model(&self.tabs, tab, result, &mut s.roles)) else { return };
        let names = |v: &[usize]| v.iter().filter_map(|i| m.columns.get(*i).cloned()).collect::<Vec<_>>();
        let toggled = |v: &[usize], i: usize| -> Vec<usize> {
            if v.contains(&i) { v.iter().copied().filter(|c| *c != i).collect() } else { v.iter().copied().chain([i]).collect() }
        };
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let Some(r) = t.result_mut(set) else { return };
        r.chart.edit_choice(|c| match hit {
            SetupHit::X(i) => {
                c.x_column = m.columns.get(i).cloned();
                // A column is x, a value or names series: one at a time.
                let ys: Vec<usize> = m.ys.iter().copied().filter(|y| *y != i).collect();
                c.y_columns = (!ys.is_empty()).then(|| names(&ys));
                if m.series.contains(&i) {
                    c.series = Some(names(&toggled(&m.series, i)));
                }
            }
            SetupHit::Y(i) => {
                // A pie chart draws only the first value column: one added after it would be
                // left out, so the chip picks the pie's column instead.
                let ys = if m.one_value { vec![i] } else { toggled(&m.ys, i) };
                // The last value column stays: a chart needs one.
                if !ys.is_empty() {
                    c.y_columns = Some(names(&ys));
                    // A column holds values or names series, not both: as a value it names
                    // series no longer.
                    if m.series.contains(&i) && ys.contains(&i) {
                        c.series = Some(names(&toggled(&m.series, i)));
                    }
                }
            }
            SetupHit::Series(i) => c.series = Some(names(&toggled(&m.series, i))),
            SetupHit::NoSeries => c.series = Some(Vec::new()),
            SetupHit::Combine(how) => c.combine = how,
            SetupHit::Accumulate => c.accumulate = Some(!m.accumulate),
            SetupHit::Write | SetupHit::Done => {}
        });
        let picked = r.chart.choice().clone();
        t.chart.columns = Choice { kind: None, stacking: None, order: None, ..picked };
        t.chart_chosen(set);
        self.touched();
    }

    /// "Write the chart into the query": the chart drawn, as a `-- render …` comment, goes into
    /// the statement in the editor: in the place of the hint comment it has, else on a line of
    /// its own after it, as one edit to undo. Its next run draws the same chart, wherever it
    /// runs from (the history too). The statement is where the result came from, or, if the
    /// text moved since the run, where the text's own statements have it now: never its text
    /// inside a string or a comment.
    pub(super) fn write_hint(&mut self, now: Instant) {
        let t = self.tabs.active_mut();
        if t.is_mcp() {
            return self.note("An MCP tab's query is the agent's: its chart is not written into it", false, now);
        }
        if t.engine().language() != Language::Sql {
            return self.note(KQL_RENDER, false, now);
        }
        let engine = t.engine();
        let Some(r) = t.current_result() else { return self.note("No result to write the chart of", false, now) };
        let Some(c) = r.chart.drawn_chart().filter(|_| r.chart.shown()) else {
            return self.note("No chart to write: it draws once every row is here", false, now);
        };
        let Some((at, version)) = r.source.clone() else {
            return self.note("This result's statement is not in the editor", false, now);
        };
        let render = Render::of(c, r.chart.choice(), r.chart.widget().y_log(), r.chart.widget().panels());
        let text = t.editor.text();
        // The text the result ran from is where it ran (a selection's too); one that changed
        // since has it among its own statements, if anywhere.
        let found = if version == t.editor.field().version() { Some(at) } else { query::find_statement(engine, &text, &r.sql, Some(at)) };
        let Some(at) = found else {
            return self.note("The statement changed in the editor since it ran: run it again to write its chart", false, now);
        };
        let Some((place, insert)) = render.write_into(engine, &text, at) else { return self.note(CHANGES_WHAT_RUNS, false, now) };
        let f = t.editor.field_mut();
        let (a, b) = (f.pos_of(place.start), f.pos_of(place.end));
        f.replace(a, b, &insert);
        self.note("Wrote the chart into the query as a comment: its next run draws it so. Ctrl+Z takes it out", false, now);
    }

    /// The tooltip for (x, y), where the pointer rests: a greyed chip of the setup, a greyed
    /// item of a menu or one whose label does not say it all, a tab or the "+" after them, a row
    /// of the sidebar, a table or column of the schema tree, a part of the status bar that does
    /// something, the band of a running query, a control of the result strip, a column's header the grid cuts.
    pub(super) fn tip_at(&mut self, x: f64, y: f64) -> Option<String> {
        if let Some(menu) = &self.menu {
            let line = menu.line_at(x, y)?;
            let Entry::Item(item, _) = menu.entries().get(line)? else { return None };
            return self.menu_tips.iter().find(|(label, _)| *label == item.label).map(|(_, tip)| tip.clone());
        }
        if let Some(s) = &self.setup {
            return s.panel.tip(x, y);
        }
        if let Some(i) = self.strip.tab_at(x, y) {
            return self.tab_tip(i);
        }
        if self.strip.over_new(x, y) {
            return Some("New tab on this connection (Ctrl+T)".to_string());
        }
        if let Some(cmd) = self.status.action_at(x, y) {
            return Some(cmd.tip().to_string());
        }
        if self.region_at(x, y) == Region::Band {
            return Some("Cancel the query (Esc)".to_string());
        }
        if let Some(tip) = self.activity.tip(x, y) {
            return Some(tip);
        }
        if let Some(tip) = self.side_tip(x, y) {
            return Some(tip);
        }
        self.schema_tip(x, y).or_else(|| self.page_tip(x, y)).or_else(|| self.tabs.active().result_tabs().controls.tip(x, y)).or_else(|| self.header_tip(x, y))
    }

    /// The name and type of the column whose header is at (x, y), where the grid that shows has
    /// no room for them.
    pub(super) fn header_tip(&self, x: f64, y: f64) -> Option<String> {
        if self.region_at(x, y) != Region::Grid {
            return None;
        }
        self.tabs.active().current_result()?.header_tip(x, y)
    }

    /// The pointer moved while a menu is open: a greyed item says why once it rests there.
    pub(super) fn menu_tip_moved(&mut self, input: &Input, now: Instant) -> bool {
        let Input::PointerMove { x, y } = *input else { return false };
        if self.tip_at(x, y).is_some() { self.tip.pointer_moved(x, y, now) } else { self.tip.hide() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(kind: Kind, rows: u64) -> RolesKey {
        RolesKey { kind, rows, state: ResultState::Complete, columns: Vec::new() }
    }

    fn roles(n: usize) -> Roles {
        Roles { x: vec![Ok(()); n], y: Vec::new(), series: Vec::new() }
    }

    /// The setup draws every frame, but works out the columns' roles only when the result or
    /// the kind changed since the last frame.
    #[test]
    fn the_roles_are_worked_out_once_per_result_and_kind() {
        let mut cache = RolesCache::default();
        let mut made = 0;
        for _ in 0..3 {
            cache.get(key(Kind::Time, 6), || {
                made += 1;
                roles(1)
            });
        }
        assert_eq!(made, 1);
        assert_eq!(cache.get(key(Kind::Pie, 6), || roles(2)).x.len(), 2, "a kind of its own");
        assert_eq!(cache.get(key(Kind::Pie, 7), || roles(3)).x.len(), 3, "more rows");
        assert_eq!(cache.get(key(Kind::Pie, 7), || roles(4)).x.len(), 3, "the same again");
    }
}

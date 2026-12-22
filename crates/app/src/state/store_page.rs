//! The Query Store's page in the window (PLAN-QUERY-STORE.md section 15, [`crate::store_page`]):
//! opened from the tree's line under the store's state or first in the list of Ctrl+Shift+Q, one
//! per database of a connection; its statements sent one at a time on its tab's session, and
//! their events taken in apart from the tab's results; what the pointer and the keys do on it;
//! its menus, and "Open as query", which opens a part's statement in a tab beside as a preset
//! opens. The page asks when it first shows, so that pages restored from the session do not ask
//! their servers before anybody looks.

use std::time::Instant;

use kvero_core::query_store::page::Measure;
use kvero_core::query_store::{OFFERED, Script, Server, Span, Status};
use kvero_core::schema::SchemaRequest;
use kvero_engine::{Command, Delivery, Refusal, RunEvent, RunId, Split, TabEvent, TabId};
use kvero_ui::widgets::chart::ChartAction;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};
use kvero_ui::window::{Key, MouseButton, NamedKey};

use crate::keymap::{self, Action, Focus};
use crate::store_page::{Escaped, PageHit, PageOf, PagePart, PageTable, Pane, PartKind, StorePage, WhoAsk, who_question, who_refused};
use crate::tab::TabKind;
use crate::viewer::ViewerAction;

use super::AppState;
use super::menu::{MenuCmd, Scope, on_tab, scoped};
use super::query_store::{Ask, StoreOf};
use super::tabs::Place;

/// What the page's menus offer: what a part's ⋯ has, and the choices the keys reach there.
#[derive(Clone, Debug, PartialEq)]
pub enum PageCmd {
    /// A part as a query in a tab of its own.
    OpenAsQuery(PartKind),
    /// One part asks its statement again.
    AskAgain(PartKind),
    Range(Span),
    Measure(Measure),
    /// A table sorted by the column of this key; by the one it is sorted by, the other way.
    Sort(PageTable, String),
    /// The load folded to its line, or shown again.
    Fold,
    /// A chart that was zoomed into shows its whole range.
    WholeChart(PartKind),
    /// The hours picked let go.
    AllHours,
    /// The script the menu offered, which the plans that came since may offer no more.
    Force(Script),
    OpenText,
    CopyText,
}

/// What a part's ⋯ calls "Open as query", and the menu on a row of the list, which has it for
/// the list.
const OPEN_AS_QUERY: &str = "Open as query";
const OPEN_LIST: &str = "Open the list as a query";
/// How far Who's answer moves sideways with a line of the wheel and with an arrow key, logical
/// pixels.
const SLIDE: f32 = 60.0;

/// Whether `action` is the editor's or the results', which a page has none of.
pub(super) fn not_on_a_page(action: Action) -> bool {
    matches!(
        action,
        Action::Completion
            | Action::EditorMenu
            | Action::Find
            | Action::SaveFile { .. }
            | Action::CellViewer
            | Action::Chart
            | Action::ChartMenu
            | Action::Copy { .. }
            | Action::Export
            | Action::Pin
            | Action::Upload
    )
}

impl AppState {
    /// Opens the page of the store `of`, whose state is known, beside the tab that shows; or
    /// shows the one there is of that database.
    pub(super) fn open_store_page(&mut self, host: &mut dyn Host, of: StoreOf, now: Instant) {
        let Some(status) = self.store_status(&of).cloned() else { return };
        let name = status.database.clone();
        let there = self.tabs.iter().find(|t| t.page().is_some_and(|p| p.of().connection == of.connection && p.of().name.eq_ignore_ascii_case(&name)));
        if let Some(tab) = there.map(|t| t.id()) {
            self.show_editor(host, tab);
            return self.note(format!("The page of {name} is open"), false, now);
        }
        let Some(conn) = self.store_connection(&of.connection) else {
            return self.note("That connection is gone: nothing was opened", false, now);
        };
        let page = StorePage::new(PageOf { connection: of.connection.clone(), database: of.database.clone(), name }, Some(&status));
        let t = self.open_tab(TabKind::User { proposed: false }, conn, Place::Beside);
        t.set_page(page);
        let tab = t.id();
        self.show_editor(host, tab);
        self.touched();
    }

    /// The store of the page tab `t` shows, as the store's code names it.
    pub(super) fn page_store(&self) -> Option<StoreOf> {
        let p = self.tabs.active().page()?;
        Some(StoreOf::new(p.of().connection.clone(), p.of().database.clone(), p.of().name.clone()))
    }

    /// The page that shows asks once it first shows (or waits for its store's state, which is
    /// asked for), and every page sends what waits: Cancel for a statement superseded, the next
    /// page of a paused answer, and its next statement once none runs.
    pub(super) fn maintain_pages(&mut self) {
        let wall = self.wall();
        if let Some(of) = self.page_store()
            && self.tabs.active().page().is_some_and(StorePage::unasked)
        {
            let status = self.store_status(&of).cloned();
            let p = self.tabs.active_mut().page_mut().expect("a page");
            if let Some(s) = &status
                && p.server().is_none()
            {
                p.set_status(s);
            }
            if !p.first_show(wall) && p.wants_state() {
                self.ask_store(&of);
            }
        }
        let pages: Vec<TabId> = self.tabs.iter().filter(|t| t.page().is_some()).map(|t| t.id()).collect();
        for tab in pages {
            let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.page_mut()) else { continue };
            let (cancel, fetch) = (p.take_cancel(), p.take_fetch());
            if cancel {
                self.send(Command::Cancel { tab });
            }
            if fetch {
                self.send(Command::FetchMore { tab });
            }
            let run = self.new_id();
            let Some(p) = self.tabs.get_mut(tab).and_then(|t| t.page_mut()) else { continue };
            if let Some((run, sql)) = p.send_next(|| run, Instant::now()) {
                let split = Split::whole(&sql);
                self.send(Command::Run { tab, run, sql, delivery: Delivery::Grid, split, range: None, history: false });
            }
        }
    }

    /// An event of tab `tab`'s page's run: the page takes it in, and once it ended, the session
    /// is free for what waited and the page sends its next. Whether a new frame is wanted.
    pub(super) fn page_event(&mut self, host: &mut dyn Host, tab: TabId, ev: &TabEvent, now: Instant) -> bool {
        let wall = self.wall();
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let engine = t.engine();
        let TabEvent::Run { event, .. } = ev else { return false };
        let changed = t.page_mut().is_some_and(|p| p.event(event, engine, wall));
        if let RunEvent::Done { summary, .. } = event {
            self.session_freed(host, tab, now);
            if let Some(e) = &summary.error {
                self.hard_error(host, e);
            }
        }
        self.maintain_pages();
        changed && self.tabs.active().id() == tab
    }

    /// The engine did not start run `run` of tab `tab`, for `why`. Whether it was the page's,
    /// whose part says why.
    pub(super) fn page_refused(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, why: &Refusal, now: Instant) -> bool {
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let text = why.error().describe(t.engine());
        if !t.page_mut().is_some_and(|p| p.refused(run, text)) {
            return false;
        }
        self.session_freed(host, tab, now);
        self.maintain_pages();
        true
    }

    /// A store's state came for `request` of `connection`, or could not be read (`failed`): the
    /// pages of that store take it, and one that waited for it asks. Where it cannot be read,
    /// the page asks as SQL Server 2016 takes its statements, as the presets do, and its parts say
    /// themselves what is wrong.
    pub(super) fn pages_store_answered(&mut self, connection: &str, request: &SchemaRequest, failed: bool) {
        let SchemaRequest::QueryStore { database } = request else { return };
        let status = self.store_status(&StoreOf::new(connection.to_string(), database.clone(), String::new())).cloned();
        let wall = self.wall();
        for t in self.tabs.iter_mut() {
            // While a change of the profile waits for the tab's session, the state is of where
            // the profile goes now, and the page still of where the session is.
            if t.pending_profile().is_some() {
                continue;
            }
            let Some(p) = t.page_mut().filter(|p| p.of().connection == connection && p.of().database == *database) else { continue };
            match &status {
                Some(s) => p.set_status(s),
                None if failed && p.server().is_none() => p.set_server(Server::unknown()),
                None => continue,
            }
            if p.wants_state() {
                p.first_show(wall);
            }
        }
        self.maintain_pages();
    }

    /// A choice of query that rested asks for its parts. Whether one did.
    pub(super) fn page_tick(&mut self, now: Instant) -> bool {
        let mut any = false;
        for t in self.tabs.iter_mut() {
            if let Some(p) = t.page_mut() {
                any |= p.tick(now);
            }
        }
        if any {
            self.maintain_pages();
        }
        any
    }

    /// When the next choice of query has rested.
    pub(super) fn page_deadline(&self) -> Option<Instant> {
        self.tabs.iter().filter_map(|t| t.page()?.due()).min()
    }

    // The pointer ---------------------------------------------------------------------------

    /// Input of the pointer on the page that shows: a move lights what is under it, a press
    /// does what is there, a drag on the load picks hours. Whether a new frame is wanted.
    pub(super) fn page_pointer(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let (x, y) = self.panes.pointer;
        let mut ui = ui!(self, now);
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        match input {
            Input::PointerMove { .. } | Input::PointerLeft | Input::Release { .. } => {
                let mut redraw = false;
                let released = matches!(input, Input::Release { button: MouseButton::Left, .. });
                for k in [PartKind::Load, PartKind::History] {
                    let reply = match &mut p.part_mut(k).answer {
                        Some(a) => a.view.chart.handle(&mut ui, host, input),
                        None => continue,
                    };
                    match reply {
                        Reply::Action(ChartAction::Picked { from, to }) if k == PartKind::Load => {
                            p.pick(from, to);
                            redraw = true;
                        }
                        Reply::Action(ChartAction::Chosen { item }) if k == PartKind::Load => {
                            choose_series(p, item, now);
                            redraw = true;
                        }
                        r => redraw |= r.redraw(),
                    }
                }
                // A click on a part of a column (a press let go where it was) chooses its query.
                let pressed = if released { p.load_press.take() } else { None };
                if let Some((px, py, q)) = pressed
                    && (px - x).abs().max((py - y).abs()) < f64::from(ui.px(4.0))
                {
                    p.choose_on_load(q, now);
                    redraw = true;
                }
                let row_h = crate::store_page::row_h(&ui);
                for t in [PageTable::List, PageTable::Plans, PageTable::Who] {
                    let (under, side) = (p.table_hits(t).bar, p.table_hits(t).rows_bar);
                    let table = p.table_state(t);
                    redraw |= table.drag_bar(under.as_ref(), x, y);
                    redraw |= table.drag_rows_bar(side.as_ref(), x, y, row_h);
                    if released {
                        redraw |= table.grab.take().is_some() | table.grab_rows.take().is_some();
                    }
                }
                if let (Some(grab), Some(bar)) = (p.waits_grab, p.layout.waits_bar) {
                    let to = bar.drag_to(x, y, grab) as i32;
                    redraw |= std::mem::replace(&mut p.waits_at, to) != to;
                }
                if released {
                    redraw |= p.waits_grab.take().is_some();
                }
                // A selection in the plan's steps or the text goes on where the pointer leaves it.
                if p.viewer_drag || p.layout.viewer.contains(x, y) {
                    redraw |= p.shown_viewer_mut().is_some_and(|v| v.handle(&mut ui, host, input).redraw());
                }
                if released {
                    p.viewer_drag = false;
                }
                let hit = p.layout.hit(x, y, p.pane());
                for t in [PageTable::List, PageTable::Plans] {
                    let key = match (t, hit) {
                        (PageTable::List, Some(PageHit::ListRow(q))) => Some(q),
                        (PageTable::Plans, Some(PageHit::PlanRow(row))) => Some(row),
                        _ => None,
                    };
                    // By its place in the rows as they came, whatever the sort.
                    let hover = key.and_then(|key| p.table(t).0.rows.iter().position(|r| r.key == key));
                    redraw |= std::mem::replace(&mut p.table_state(t).hover, hover) != hover;
                }
                redraw
            }
            Input::Press { button, clicks, .. } => {
                let (button, clicks) = (*button, *clicks);
                let Some(hit) = p.layout.hit(x, y, p.pane()) else { return false };
                self.page_press(host, hit, input, button, clicks, now)
            }
            Input::WheelLines { .. } | Input::WheelPixels { .. } => {
                // In rows, down more: three a line of the wheel, a row's height of a touchpad's
                // pixels, what is short of a row kept for the next.
                let rows = match input {
                    Input::WheelLines { y, .. } => -f64::from(*y) * 3.0,
                    Input::WheelPixels { y, .. } => -*y / f64::from(crate::store_page::row_h(&ui).max(1)),
                    _ => 0.0,
                };
                // Sideways, right more: what turns that way itself, and the wheel with Shift.
                let slide = f64::from(ui.px(SLIDE));
                let (rows, right) = match input {
                    Input::WheelLines { x, y, mods } if mods.shift_key() && *x == 0.0 => (0.0, -f64::from(*y) * slide),
                    Input::WheelLines { x, .. } => (rows, -f64::from(*x) * slide),
                    Input::WheelPixels { x, .. } => (rows, -*x),
                    _ => (rows, 0.0),
                };
                let table = match p.layout.hit(x, y, p.pane()) {
                    Some(PageHit::ListRow(_) | PageHit::List) => PageTable::List,
                    Some(PageHit::PlanRow(_)) => PageTable::Plans,
                    Some(PageHit::WhoRow) => PageTable::Who,
                    Some(PageHit::Head(t, _) | PageHit::Bar(t, _)) => t,
                    Some(PageHit::Waits | PageHit::WaitsBar) => return p.scroll_waits((rows * f64::from(crate::store_page::row_h(&ui))).round() as i32),
                    Some(PageHit::Viewer | PageHit::Text) => return p.shown_viewer_mut().is_some_and(|v| v.handle(&mut ui, host, input).redraw()),
                    Some(PageHit::Chart(k)) => return p.part_mut(k).answer.as_mut().is_some_and(|a| a.view.chart.handle(&mut ui, host, input).redraw()),
                    _ => return false,
                };
                let table = p.table_state(table);
                table.wheel(rows);
                table.slide(right.round() as i32);
                true
            }
            _ => false,
        }
    }

    /// A press on `hit` of the page.
    fn page_press(&mut self, host: &mut dyn Host, hit: PageHit, input: &Input, button: MouseButton, clicks: u8, now: Instant) -> bool {
        let (x, y) = self.panes.pointer;
        let at = (x as i32, y as i32);
        let tab = self.tabs.active().id();
        let wall = self.wall();
        let mut ui = ui!(self, now);
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        let right = button == MouseButton::Right;
        match hit {
            PageHit::Chart(k) => {
                p.part_focus = if k == PartKind::Load { PagePart::Chart } else { PagePart::Query };
                // The query pressed on: the legend, the axes and an empty place are none.
                let load = p.part(PartKind::Load).answer.as_ref().filter(|_| k == PartKind::Load && button == MouseButton::Left && clicks == 1);
                let point = load.and_then(|a| a.view.chart.widget().point_at(x, y));
                p.load_press = point.and_then(|pt| load_query(p, pt.series)).map(|q| (x, y, q));
                let Some(a) = &mut p.part_mut(k).answer else { return true };
                match a.view.chart.handle(&mut ui, host, input) {
                    Reply::Action(ChartAction::Menu { .. }) => self.page_part_menu(tab, k, at),
                    Reply::Action(ChartAction::Chosen { item }) if k == PartKind::Load => choose_series(p, item, now),
                    Reply::Action(ChartAction::Activate(point)) if k == PartKind::Load => {
                        if let Some(q) = load_query(p, point.series) {
                            p.choose(q, now);
                            p.show_chosen();
                        }
                    }
                    _ => {}
                }
                if self.panes.capture.is_none() && button == MouseButton::Left {
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            _ if button == MouseButton::Middle => return false,
            PageHit::Title | PageHit::Trouble => {}
            PageHit::RangeBox => self.page_range_menu(tab, None),
            PageHit::Refresh => self.page_ask_again(now),
            PageHit::Fix => self.page_fix(host, now),
            PageHit::Measure(m) => match p.server().and_then(|s| m.refused(s)) {
                Some(why) => self.note(format!("{}: {why}", m.label()), false, now),
                None => p.set_measure(m, wall),
            },
            PageHit::ChipClose => p.set_window(None),
            PageHit::Chip => {}
            PageHit::Fold => p.folded = !p.folded,
            PageHit::More(k) => self.page_part_menu(tab, k, at),
            PageHit::TextMore => self.page_text_menu(tab, at),
            PageHit::Head(t, col) => {
                p.part_focus = part_of(t);
                p.sort(t, col);
            }
            PageHit::Bar(t, rows) => {
                p.part_focus = part_of(t);
                let hits = p.table_hits(t);
                let (bar, fit) = (if rows { hits.rows_bar } else { hits.bar }, hits.fit);
                if let Some(bar) = bar.filter(|_| button == MouseButton::Left) {
                    let table = p.table_state(t);
                    if rows {
                        table.press_rows_bar(&bar, x, y, fit)
                    } else {
                        table.press_bar(&bar, x, y)
                    }
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            PageHit::ListRow(q) => {
                p.part_focus = if clicks >= 2 { PagePart::Query } else { PagePart::List };
                p.choose(q, now);
                if right {
                    self.page_row_menu(tab, q, at);
                }
            }
            PageHit::List => p.part_focus = PagePart::List,
            PageHit::QueryText => {
                p.part_focus = PagePart::Query;
                p.show_pane(Pane::Text);
            }
            PageHit::OpenText => self.page_open_text(host, now),
            PageHit::Pane(pane) => {
                p.part_focus = PagePart::Query;
                if let Some(why) = p.pane_refused(pane) {
                    self.note(format!("{}: {why}", pane.label()), false, now);
                    return true;
                }
                p.show_pane(pane);
            }
            PageHit::PlanChange => {
                p.part_focus = PagePart::Query;
                p.show_pane(Pane::Plans);
            }
            // A plan's row by its row of the answer: replicas of one plan are rows of their own.
            PageHit::PlanRow(row) => {
                p.part_focus = PagePart::Query;
                p.choose_plan(row as u64);
            }
            PageHit::Viewer | PageHit::Text => {
                p.part_focus = PagePart::Query;
                let Some(viewer) = p.shown_viewer_mut() else { return true };
                if let Reply::Action(ViewerAction::Switched) = viewer.handle(&mut ui, host, input) {
                    viewer.show(None, None);
                }
                if button == MouseButton::Left {
                    p.viewer_drag = true;
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            PageHit::Force => self.page_force(host, None, now),
            PageHit::Who(w) => {
                p.part_focus = PagePart::Query;
                p.who_at = w;
                self.page_who(host, w, now);
            }
            PageHit::Waits => p.part_focus = PagePart::Query,
            PageHit::WaitsBar => {
                p.part_focus = PagePart::Query;
                if let Some(bar) = p.layout.waits_bar.filter(|_| button == MouseButton::Left) {
                    if bar.on_thumb(x, y) {
                        p.waits_grab = Some(bar.grab(x, y));
                    } else {
                        p.scroll_waits(bar.page_dir(x, y) as i32 * bar.track.h);
                    }
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            PageHit::WhoRow => p.part_focus = PagePart::Query,
        }
        true
    }

    /// The menu of a part (its ⋯, a right click on its chart, Alt+Enter): "Open as query", the
    /// part asked again, what its chart or its plan offers, and what its table can be sorted by.
    fn page_part_menu(&mut self, tab: TabId, k: PartKind, at: (i32, i32)) {
        let Some(p) = self.tabs.active().page() else { return };
        let has = p.part_text(k).is_some();
        let one = |label: &str, cmd: PageCmd| Entry::Item(MenuItem::new(label, ""), MenuCmd::Page(cmd));
        let asks = |label: &str, cmd: PageCmd| {
            let item = MenuItem::new(label, "");
            Entry::Item(if has { item } else { item.disabled() }, MenuCmd::Page(cmd))
        };
        let mut entries = vec![asks(OPEN_AS_QUERY, PageCmd::OpenAsQuery(k)), asks("Ask again", PageCmd::AskAgain(k))];
        let mut more = Vec::new();
        if p.chart_zoomed(k) {
            more.push(one("Show the whole chart", PageCmd::WholeChart(k)));
        }
        if k == PartKind::Load {
            if p.ask().window.is_some() {
                more.push(one("All of the range again", PageCmd::AllHours));
            }
            more.push(one(if p.folded { "Show the chart" } else { "Fold the chart" }, PageCmd::Fold));
        }
        if k == PartKind::Plans
            && let Some(offer) = p.force_offer()
        {
            more.push(one(&offer.label(), PageCmd::Force(p.force_script(&offer))));
        }
        if !more.is_empty() {
            entries.push(Entry::Separator);
            entries.extend(more);
        }
        let table = match k {
            PartKind::List => Some(PageTable::List),
            PartKind::Plans => Some(PageTable::Plans),
            PartKind::Who => Some(PageTable::Who),
            _ => None,
        };
        let sorts = table.map(|t| sort_entries(p, t)).unwrap_or_default();
        if !sorts.is_empty() {
            entries.push(Entry::Separator);
            entries.extend(sorts);
        }
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// The menu of the query's text: it is opened in a tab, or copied.
    fn page_text_menu(&mut self, tab: TabId, at: (i32, i32)) {
        let has = self.tabs.active().page().and_then(StorePage::chosen_text).is_some();
        let one = |label: &str, cmd: PageCmd| {
            let item = MenuItem::new(label, "");
            Entry::Item(if has { item } else { item.disabled() }, MenuCmd::Page(cmd))
        };
        let entries = vec![one("Open its text in a tab", PageCmd::OpenText), one("Copy its text", PageCmd::CopyText)];
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// Alt+S: what the table of the part with the keyboard can be sorted by.
    fn page_sort_menu(&mut self, tab: TabId, now: Instant) {
        let Some(p) = self.tabs.active().page() else { return };
        let Some(t) = p.focused_table() else {
            let key = if p.part_focus == PagePart::Chart { "F6" } else { "Shift+F6" };
            return self.note(format!("Nothing to sort here: {key} goes to the list"), false, now);
        };
        let (entries, r) = (sort_entries(p, t), p.table_hits(t).rect);
        self.menu = Some(Menu::new(on_tab(tab, entries), (r.x, r.y)).highlight_first());
    }

    /// Alt+M: what the queries are compared by.
    fn page_measure_menu(&mut self, tab: TabId) {
        let Some(p) = self.tabs.active().page() else { return };
        let (at, server) = (p.ask().measure, p.server());
        let mut tips = Vec::new();
        let entries = Measure::ALL
            .into_iter()
            .map(|m| {
                let item = MenuItem::new(m.label(), "").checked(m == at);
                let refused = server.and_then(|s| m.refused(s));
                tips.extend(refused.map(|why| (m.label().to_string(), why.to_string())));
                Entry::Item(if refused.is_some() { item.disabled() } else { item }, MenuCmd::Page(PageCmd::Measure(m)))
            })
            .collect();
        let r = p.layout.measures.first().map(|(r, _)| *r).unwrap_or_default();
        self.menu = Some(Menu::new(on_tab(tab, entries), (r.x, r.bottom())).highlight_first());
        self.menu_tips = tips;
    }

    /// Alt+Enter: the menu of what has the keyboard, the chosen query's row in the list, else
    /// the part's ⋯.
    fn page_menu_from_keys(&mut self, tab: TabId) {
        let Some(p) = self.tabs.active().page() else { return };
        let l = &p.layout;
        let under = |r: kvero_ui::canvas::Rect| (r.x, r.bottom());
        let row = p.chosen().and_then(|q| l.list.rows.iter().find(|(_, k)| *k == q).map(|(r, _)| (q, (r.x, r.bottom()))));
        match (p.part_focus, p.pane().part(), row) {
            (PagePart::List, _, Some((q, at))) => self.page_row_menu(tab, q, at),
            (PagePart::List, _, None) => self.page_part_menu(tab, PartKind::List, under(l.list_more)),
            (PagePart::Chart, ..) => self.page_part_menu(tab, PartKind::Load, under(l.load_more)),
            (PagePart::Query, Some(k), _) => self.page_part_menu(tab, k, under(l.pane_more)),
            (PagePart::Query, None, _) => self.page_text_menu(tab, under(l.pane_more)),
        }
        self.menu = self.menu.take().map(Menu::highlight_first);
    }

    /// The list's menu on the row of query `q`: what can be asked about that query, as the
    /// grid's menu on a row of a Query Store's result has it, then the list as a query.
    fn page_row_menu(&mut self, tab: TabId, q: i64, at: (i32, i32)) {
        let session = self.tabs.active().session();
        let Some(p) = self.tabs.active().page() else { return };
        let mut entries = Vec::new();
        let mut tips = Vec::new();
        if let Some(a) = &p.part(PartKind::List).answer
            && let Some(row) = p.chosen_row().filter(|_| p.chosen() == Some(q))
        {
            // In the grid's menu they come after its own items, from which a line parts them.
            entries.extend(self.store_entries_of(&a.view, row, &mut tips).into_iter().skip_while(|e| matches!(e, Entry::Separator)));
            entries.push(Entry::Separator);
        }
        entries.push(Entry::Item(MenuItem::new(OPEN_LIST, ""), MenuCmd::Page(PageCmd::OpenAsQuery(PartKind::List))));
        self.menu = Some(Menu::new(scoped(entries, |_| Scope::Session(tab, session)), at));
        self.menu_tips = tips;
    }

    /// The list of ranges, under the range box (or where `at` says).
    pub(super) fn page_range_menu(&mut self, tab: TabId, at: Option<(i32, i32)>) {
        let Some(p) = self.tabs.active().page() else { return };
        let span = p.ask().span;
        let r = p.layout.range_box;
        let at = at.unwrap_or((r.x, r.bottom()));
        let entries = OFFERED.into_iter().map(|s| Entry::Item(MenuItem::new(&s.label(), "").checked(s == span), MenuCmd::Page(PageCmd::Range(s)))).collect();
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// An item of the page's menus.
    pub(super) fn page_command(&mut self, host: &mut dyn Host, cmd: PageCmd, now: Instant) {
        let wall = self.wall();
        let Some(p) = self.tabs.active_mut().page_mut() else { return };
        match cmd {
            PageCmd::OpenAsQuery(k) => self.page_open_as_query(host, k, now),
            PageCmd::AskAgain(k) => p.ask_part(k),
            PageCmd::Range(span) => p.set_span(span, wall),
            PageCmd::Measure(m) => p.set_measure(m, wall),
            PageCmd::Sort(t, key) => {
                if let Some(col) = p.table(t).0.cols.iter().position(|c| c.key == key) {
                    p.sort(t, col);
                }
            }
            PageCmd::Fold => p.folded = !p.folded,
            PageCmd::WholeChart(k) => {
                p.zoom_reset(k);
            }
            PageCmd::AllHours => p.set_window(None),
            PageCmd::Force(script) => self.page_force(host, Some(script), now),
            PageCmd::OpenText => self.page_open_text(host, now),
            PageCmd::CopyText => {
                if let Some(text) = p.chosen_text() {
                    self.copy_and_note(host, &text, "Copied the query's text", now);
                }
            }
        }
    }

    /// Ctrl+Enter and the refresh button: everything that shows, again, and the store's state
    /// where it can be otherwise by now.
    fn page_ask_again(&mut self, now: Instant) {
        let wall = self.wall();
        let Some(p) = self.tabs.active_mut().page_mut() else { return };
        let dropped = p.ask_again(wall);
        if p.status().is_some_and(Status::may_change)
            && let Some(of) = self.page_store()
        {
            self.ask_store(&of);
        }
        if dropped {
            self.note("The hours picked are no longer in the range: all of it again", false, now);
        }
    }

    /// The link of the band about a store that does not record: the script that helps, written
    /// into a tab for the user to run.
    fn page_fix(&mut self, host: &mut dyn Host, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        let fix = self.tabs.active().page().and_then(|p| p.trouble()?.fix());
        if let (Some(fix), Some(of)) = (fix, self.page_store()) {
            self.ask_of_store(host, of, Ask::Write(fix.script), now);
        }
    }

    /// What the tooltip at (x, y) says of the page: what a button does, what a column's head
    /// means, and the text that a cell cuts.
    pub(super) fn page_tip(&self, x: f64, y: f64) -> Option<String> {
        const SCRIPT: &str = "Writes the script into a tab: you look at it and run it";
        let p = self.tabs.active().page()?;
        let l = &p.layout;
        let said = match l.hit(x, y, p.pane())? {
            PageHit::Title => {
                let lines = [Some(format!("Query Store of {}", p.of().name)), p.state_line(), p.status().and_then(Status::more)];
                return Some(lines.into_iter().flatten().collect::<Vec<_>>().join("\n"));
            }
            PageHit::RangeBox => "How far back the page looks",
            PageHit::Measure(m) => {
                if let Some(why) = p.server().and_then(|s| m.refused(s)) {
                    return Some(format!("{}\n{why}", m.label()));
                }
                match m {
                    Measure::Duration => "Compares the queries by how long they ran (Alt+M)",
                    Measure::Cpu => "Compares the queries by the CPU time they used (Alt+M)",
                    Measure::Reads => "Compares the queries by the pages of 8 KB they read, in memory or from disk (Alt+M)",
                    Measure::Waits => "Compares the queries by how long they waited, all threads together (Alt+M)",
                }
            }
            PageHit::ChipClose => "All of the range again (Esc)",
            PageHit::Refresh => "Asks for everything again (Ctrl+Enter)",
            PageHit::Fix | PageHit::Force => SCRIPT,
            PageHit::More(_) | PageHit::TextMore => "What else there is to do with it (Alt+Enter)",
            PageHit::QueryText => "Shows all of its text (Alt+5)",
            PageHit::OpenText => "Opens its text in a tab of its own",
            PageHit::PlanChange => "Shows its plans (Alt+2)",
            PageHit::Head(t, col) => p.table(t).0.cols.get(col)?.tip,
            PageHit::ListRow(_) => return l.list.cut_at(x, y).map(str::to_string),
            PageHit::PlanRow(_) => return l.plans.cut_at(x, y).map(str::to_string),
            PageHit::WhoRow => return l.who_table.cut_at(x, y).map(str::to_string),
            PageHit::Who(w) => {
                let refused = p.status().and_then(|s| who_refused(s, w));
                return Some(refused.map_or_else(|| w.does().to_string(), |why| format!("{}\n{why}", w.label().trim_end_matches('…'))));
            }
            _ => return None,
        };
        (!said.is_empty()).then(|| said.to_string())
    }

    /// "Open as query": part `k`'s statement, with the hours picked in it as two times, in a new
    /// tab beside the page, run as a preset is. Its range box says "Set in query" then.
    pub(super) fn page_open_as_query(&mut self, host: &mut dyn Host, k: PartKind, now: Instant) {
        let Some(p) = self.tabs.active().page() else { return };
        let Some(text) = p.part_text(k) else {
            return self.note("Nothing to open yet: the page has not asked for it", false, now);
        };
        let (name, connection) = (p.part_name(k), p.of().connection.clone());
        self.open_store_text(host, &connection, &name, &text, true, now);
    }

    /// "Open its text": the chosen query's recorded statement in a tab of its own.
    fn page_open_text(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(of) = self.page_store() else { return };
        let Some(p) = self.tabs.active().page() else { return };
        let (Some(q), Some(text)) = (p.chosen(), p.chosen_text()) else { return };
        self.open_recorded_text(host, &of, q, &text, now);
    }

    /// "Force plan 7…" or "Stop forcing plan 7…": its script, written into a tab for the user to
    /// run, as from the grid's menu. `offered` is what a menu said it would be: a menu stays open
    /// while another answer comes.
    fn page_force(&mut self, host: &mut dyn Host, offered: Option<Script>, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        let Some(of) = self.page_store() else { return };
        let Some(p) = self.tabs.active().page() else { return };
        let offer = p.force_offer();
        let script = offer.as_ref().map(|o| p.force_script(o));
        if offered.is_some() && offered != script {
            return self.note("The plans have changed since the menu opened: nothing was written", false, now);
        }
        let (Some(offer), Some(script)) = (offer, script) else { return };
        if offer.query <= 0 || offer.plan <= 0 {
            return self.note("Wait for the primary to assign positive query and plan IDs, then ask again.", false, now);
        }
        self.ask_of_store(host, of, Ask::Write(script), now);
    }

    /// One of Who's buttons: its question on the page, or the watch and the catch as from the
    /// grid's menu.
    fn page_who(&mut self, host: &mut dyn Host, w: WhoAsk, now: Instant) {
        let Some(of) = self.page_store() else { return };
        let Some(p) = self.tabs.active_mut().page_mut() else { return };
        let Some(q) = p.chosen() else { return };
        if let Some(why) = p.status().and_then(|s| who_refused(s, w)) {
            return self.note(format!("{}: {why}", w.label().trim_end_matches('…')), false, now);
        }
        if let Some(question) = who_question(w) {
            return p.ask_who(question);
        }
        // The other two go to where the profile connects now, with this query's number.
        if self.store_row_is_old(now) {
            return;
        }
        match w {
            WhoAsk::Watch => self.ask_of_store(host, of, Ask::Watch(Some(q)), now),
            _ => self.ask_of_store(host, of, Ask::Catch(q), now),
        }
    }

    // The keys ------------------------------------------------------------------------------

    /// A key on the page that shows, while it has the keyboard: whether the page took it. What
    /// it does not take goes on as on any tab (the tabs, the sidebar, the fonts); what is the
    /// editor's or the results' does nothing here.
    pub(super) fn page_key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> bool {
        let tab = self.tabs.active().id();
        let (ctrl, alt) = (k.mods.control_key(), k.mods.alt_key());
        // Alt+1 … Alt+5: the query's tabs.
        if alt
            && !ctrl
            && let Key::Character(c) = &k.key
            && let Some(i) = c.chars().next().and_then(|c| c.to_digit(10)).filter(|d| (1..=Pane::ALL.len() as u32).contains(d))
        {
            let pane = Pane::ALL[i as usize - 1];
            let Some(p) = self.tabs.active_mut().page_mut() else { return true };
            p.part_focus = PagePart::Query;
            if let Some(why) = p.pane_refused(pane) {
                self.note(format!("{}: {why}", pane.label()), false, now);
            } else {
                p.show_pane(pane);
            }
            return true;
        }
        // Alt+M, Alt+S and Alt+Enter: what else only the pointer reaches. Alt+Left: out of a zoom.
        if alt && !ctrl && !k.mods.shift_key() {
            match &k.key {
                Key::Character(c) if c.eq_ignore_ascii_case("m") => self.page_measure_menu(tab),
                Key::Character(c) if c.eq_ignore_ascii_case("s") => self.page_sort_menu(tab, now),
                Key::Named(NamedKey::Enter) => self.page_menu_from_keys(tab),
                Key::Named(NamedKey::ArrowLeft) => {
                    if let Some(p) = self.tabs.active_mut().page_mut()
                        && let Some(k) = p.zoomed()
                    {
                        p.zoom_out(k);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if !ctrl && !alt && self.page_part_key(host, k, now) {
            return true;
        }
        if !alt && self.page_viewer_key(host, k, now) {
            return true;
        }
        keymap::action(k, Focus::Results).is_some_and(|action| self.page_action(host, action, now))
    }

    /// `action` as the page that shows does it, where it does it its own way. Whether it does.
    pub(super) fn page_action(&mut self, host: &mut dyn Host, action: Action, now: Instant) -> bool {
        let tab = self.tabs.active().id();
        match action {
            Action::RunCurrent | Action::RunAll => self.page_ask_again(now),
            Action::Escape => self.escape(host, now),
            Action::Focus { back } => {
                let next = self.tabs.active().page().and_then(|p| p.part_focus.next(back));
                match next {
                    Some(part) => {
                        if let Some(p) = self.tabs.active_mut().page_mut() {
                            p.part_focus = part;
                        }
                    }
                    None if self.panes.side_folded => {
                        if let Some(p) = self.tabs.active_mut().page_mut() {
                            p.part_focus = if back { PagePart::Query } else { PagePart::Chart };
                        }
                    }
                    None => self.set_focus(host, Focus::Sidebar),
                }
            }
            Action::TimeRange => self.page_range_menu(tab, None),
            _ => return false,
        }
        true
    }

    /// Whether a page shows and `action` is the editor's or the results', which it has none of:
    /// it does nothing then, whatever has the keyboard, as it would act on the empty editor behind
    /// the page. What one may look for on the page, the status bar says where to find.
    pub(super) fn page_refuses(&mut self, action: Action, now: Instant) -> bool {
        if self.tabs.active().page().is_none() || !not_on_a_page(action) {
            return false;
        }
        match action {
            Action::SaveFile { .. } => self.note("A page has no text to save: a part's ⋯ opens it as a query, which can be saved", false, now),
            Action::Export | Action::Pin | Action::Copy { .. } => {
                self.note(
                    "On the page, a part's ⋯ opens it as a query, to export, pin or copy; a plan's steps and the query's text copy with Ctrl+C",
                    false,
                    now,
                );
            }
            _ => {}
        }
        true
    }

    /// The keys of the part with the keyboard: the list's arrows choose, Enter goes to the
    /// query; the chart's arrows move its crosshair, Space picks the hour under it and Shift with
    /// the arrows more of them, Enter chooses the query under it. In the query's part they are
    /// the tab's: History's crosshair, a plan and its script, the waits, or Who's buttons.
    fn page_part_key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> bool {
        // Space comes as a name or as the character it types.
        let named = match &k.key {
            Key::Named(n) => *n,
            Key::Character(c) if c.as_str() == " " => NamedKey::Space,
            _ => return false,
        };
        let shift = k.mods.shift_key();
        let mut ui = ui!(self, now);
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        match p.part_focus {
            PagePart::List => {
                let order = p.list_order();
                let at = p.chosen().and_then(|q| order.iter().position(|&o| o == q));
                let fit = p.layout.list.fit.max(1);
                let to = match named {
                    NamedKey::ArrowDown => at.map_or(0, |i| (i + 1).min(order.len().saturating_sub(1))),
                    NamedKey::ArrowUp => at.map_or(0, |i| i.saturating_sub(1)),
                    NamedKey::PageDown => at.map_or(0, |i| (i + fit).min(order.len().saturating_sub(1))),
                    NamedKey::PageUp => at.map_or(0, |i| i.saturating_sub(fit)),
                    NamedKey::Home => 0,
                    NamedKey::End => order.len().saturating_sub(1),
                    NamedKey::Enter => {
                        p.part_focus = PagePart::Query;
                        return true;
                    }
                    _ => return false,
                };
                if let Some(&q) = order.get(to) {
                    p.choose(q, now);
                    p.show_chosen();
                }
                true
            }
            // Folded there is no chart to move on: Enter or Space shows it.
            PagePart::Chart if p.folded => {
                if !matches!(named, NamedKey::Enter | NamedKey::Space) || shift {
                    return false;
                }
                p.folded = false;
                true
            }
            PagePart::Chart => {
                // A chart whose statement failed since does not show.
                if p.part(PartKind::Load).error.is_some() {
                    return false;
                }
                let Some(a) = &mut p.part_mut(PartKind::Load).answer else { return false };
                if named == NamedKey::Enter {
                    let point = a.view.chart.widget().cursor_point();
                    if let Some(q) = point.and_then(|pt| load_query(p, pt.series)) {
                        p.choose_on_load(q, now);
                    }
                    return true;
                }
                if !on_chart(named) && named != NamedKey::Space {
                    return false;
                }
                if let Reply::Action(ChartAction::Picked { from, to }) = a.view.chart.handle(&mut ui, host, &Input::Key(k.clone())) {
                    p.pick_resting(from, to, now);
                }
                true
            }
            PagePart::Query if p.pane() == Pane::History => {
                if shift || !on_chart(named) {
                    return false;
                }
                let Some(a) = &mut p.part_mut(PartKind::History).answer else { return false };
                a.view.chart.handle(&mut ui, host, &Input::Key(k.clone()));
                true
            }
            // Through the plans where there are several: with one, the arrows are its steps'.
            PagePart::Query if p.pane() == Pane::Plans => match named {
                NamedKey::ArrowDown if !shift => p.step_plan(1),
                NamedKey::ArrowUp if !shift => p.step_plan(-1),
                NamedKey::Enter if p.force_offer().is_some() => {
                    self.page_force(host, None, now);
                    true
                }
                _ => false,
            },
            PagePart::Query if p.pane() == Pane::Waits => {
                let (row, page) = (crate::store_page::row_h(&ui), p.layout.body.h * 3 / 4);
                match named {
                    NamedKey::ArrowDown => p.scroll_waits(row),
                    NamedKey::ArrowUp => p.scroll_waits(-row),
                    NamedKey::PageDown => p.scroll_waits(page),
                    NamedKey::PageUp => p.scroll_waits(-page),
                    NamedKey::Home => p.scroll_waits(i32::MIN),
                    NamedKey::End => p.scroll_waits(i32::MAX),
                    _ => return false,
                };
                true
            }
            // Among its buttons, and Enter presses the one marked. An answer wider than the page
            // moves sideways.
            PagePart::Query if p.pane() == Pane::Who => {
                let (wide, step) = (p.layout.who_table.bar.is_some(), ui.px(SLIDE));
                let fit = p.layout.who_table.fit.saturating_sub(1).max(1) as f64;
                match named {
                    NamedKey::ArrowLeft if wide => p.who.slide(-step),
                    NamedKey::ArrowRight if wide => p.who.slide(step),
                    NamedKey::ArrowDown | NamedKey::ArrowRight => p.who_at = p.who_at.next(1),
                    NamedKey::ArrowUp | NamedKey::ArrowLeft => p.who_at = p.who_at.next(-1),
                    NamedKey::PageDown => p.who.wheel(fit),
                    NamedKey::PageUp => p.who.wheel(-fit),
                    NamedKey::Enter => {
                        let w = p.who_at;
                        self.page_who(host, w, now);
                    }
                    _ => return false,
                }
                true
            }
            PagePart::Query => false,
        }
    }

    /// A key for the plan's steps or the query's text, where they show and the query's part has
    /// the keyboard: Ctrl+C copies what is selected there, else all of it, Ctrl+A selects all of
    /// it, and the arrows, Page Up and Down, Home and End scroll it. Whether it took the key;
    /// the others (Tab, F6, Esc, Ctrl+Enter) go on as on the page.
    fn page_viewer_key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> bool {
        // The application's keys go first, as in the cell viewer: the viewer takes Ctrl+Shift+A
        // for Ctrl+A.
        if keymap::action(k, Focus::Viewer).is_some() {
            return false;
        }
        let mut ui = ui!(self, now);
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        // Without a plan on the page (another query's are still asked for) there is nothing to
        // copy.
        if p.part_focus != PagePart::Query || p.layout.viewer.is_empty() {
            return false;
        }
        let what = if p.pane() == Pane::Text { "Copied the query's text" } else { "Copied the plan" };
        let Some(viewer) = p.shown_viewer_mut().filter(|v| v.shown().is_some()) else { return false };
        let selected = viewer.selected_text().is_some();
        let reply = match viewer.handle(&mut ui, host, &Input::Key(k.clone())) {
            Reply::Action(ViewerAction::Text(a)) => Reply::Action(a),
            Reply::Ignored => return false,
            r => r.forget(),
        };
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { what }, now);
        true
    }

    /// Esc on the page: what runs is cancelled, then a chart shows its whole range again, then
    /// the hours picked go. Whether it did any of it.
    pub(super) fn page_escape(&mut self, now: Instant) -> bool {
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        match p.escape() {
            Escaped::Window => self.note("All of the range again", false, now),
            Escaped::Cancelled => self.note("Cancelling…", false, now),
            Escaped::Zoom => {}
            Escaped::Nothing => return false,
        }
        self.maintain_pages();
        true
    }
}

/// The query of series `series` of the page's load ("query 1187"); none for "all others".
fn load_query(p: &StorePage, series: usize) -> Option<i64> {
    let a = p.part(PartKind::Load).answer.as_ref()?;
    a.view.chart.widget().data().series.get(series)?.label.strip_prefix("query ")?.parse().ok()
}

/// Item `item` of the load's legend clicked: its query, as a click on its columns chooses it.
fn choose_series(p: &mut StorePage, item: usize, now: Instant) {
    if let Some(q) = load_query(p, item) {
        p.choose_on_load(q, now);
    }
}

/// Whether a chart moves its crosshair with `key`.
fn on_chart(key: NamedKey) -> bool {
    matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::Home | NamedKey::End)
}

/// The part of the page that table `t` is in.
fn part_of(t: PageTable) -> PagePart {
    if t == PageTable::List { PagePart::List } else { PagePart::Query }
}

/// What table `t` can be sorted by, under a title, the column it is sorted by marked. Choosing
/// that one turns the order around.
fn sort_entries(p: &StorePage, t: PageTable) -> Vec<Entry<MenuCmd>> {
    let (rows, state) = p.table(t);
    if rows.rows.is_empty() {
        return Vec::new();
    }
    let at = state.sorted(&rows).map(|(i, _)| i);
    let one = |(i, c): (usize, &crate::store_page::Col)| {
        Entry::Item(MenuItem::new(&c.title, "").checked(at == Some(i)), MenuCmd::Page(PageCmd::Sort(t, c.key.clone())))
    };
    std::iter::once(Entry::Title("Sort by".to_string())).chain(rows.cols.iter().enumerate().map(one)).collect()
}

//! The Query Store's page in the window (PLAN-QUERY-STORE.md section 15, [`crate::store_page`]):
//! opened from the tree's line under the store's state or first in the list of Ctrl+Shift+Q, one
//! per database of a connection; its statements sent one at a time on its tab's session, and
//! their events taken in apart from the tab's results; what the pointer and the keys do on it;
//! its menus, and "Open as query", which opens a part's statement in a tab beside as a preset
//! opens. The page asks when it first shows, so that pages restored from the session do not ask
//! their servers before anybody looks.

use std::time::Instant;

use kvero_core::query_store::{OFFERED, Script, Server, Span};
use kvero_core::schema::SchemaRequest;
use kvero_engine::{Command, Delivery, Refusal, RunEvent, RunId, Split, TabEvent, TabId};
use kvero_ui::widgets::chart::ChartAction;
use kvero_ui::widgets::menu::{Entry, Menu, MenuItem};
use kvero_ui::widgets::{Host, Input, KeyInput, Reply, Ui};
use kvero_ui::window::{Key, MouseButton, NamedKey};

use crate::keymap::{self, Action, Focus};
use crate::store_page::{Escaped, PageHit, PageOf, PagePart, Pane, PartKind, StorePage, WhoAsk, who_question, who_refused};
use crate::tab::TabKind;
use crate::viewer::ViewerAction;

use super::AppState;
use super::menu::{MenuCmd, Scope, on_tab, scoped};
use super::query_store::{Ask, StoreOf};
use super::tabs::Place;

/// What the list's menu and its ⋯ call "Open as query".
const OPEN_AS_QUERY: &str = "Open as query";
/// How far Who's answer moves sideways with a line of the wheel and with an arrow key, logical
/// pixels.
const SLIDE: f32 = 60.0;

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
                for k in [PartKind::Load, PartKind::History, PartKind::Waits] {
                    let reply = match &mut p.part_mut(k).answer {
                        Some(a) => a.view.chart.handle(&mut ui, host, input),
                        None => continue,
                    };
                    match reply {
                        Reply::Action(ChartAction::Picked { from, to }) if k == PartKind::Load => {
                            p.pick(from, to);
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
                    p.choose(q, now);
                    p.show_chosen();
                    redraw = true;
                }
                let bar = p.layout.who_table.bar;
                redraw |= p.who.drag_bar(bar.as_ref(), x, y);
                if released {
                    redraw |= p.who.grab.take().is_some();
                }
                // A selection in the plan's viewer goes on where the pointer leaves it.
                if p.viewer_drag || (p.pane() == Pane::Plans && p.layout.viewer.contains(x, y)) {
                    redraw |= p.viewer.handle(&mut ui, host, input).redraw();
                }
                if released {
                    p.viewer_drag = false;
                }
                let hover = match p.layout.hit(x, y, p.pane()) {
                    Some(PageHit::ListRow(q)) => p.list_rows(p.layout.narrow).rows.iter().position(|r| r.key == q),
                    _ => None,
                };
                if hover != p.list.hover {
                    p.list.hover = hover;
                    redraw = true;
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
                match p.layout.hit(x, y, p.pane()) {
                    Some(PageHit::ListRow(_) | PageHit::List | PageHit::ListHead(_)) => p.list.wheel(rows),
                    Some(PageHit::PlanRow(_) | PageHit::PlansHead(_)) => p.plans.wheel(rows),
                    Some(PageHit::WhoRow | PageHit::WhoHead(_) | PageHit::WhoBar) => {
                        p.who.wheel(rows);
                        p.who.slide(right.round() as i32);
                    }
                    Some(PageHit::Viewer) => return p.viewer.handle(&mut ui, host, input).redraw(),
                    Some(PageHit::Chart(k)) => return p.part_mut(k).answer.as_mut().is_some_and(|a| a.view.chart.handle(&mut ui, host, input).redraw()),
                    _ => return false,
                }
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
            PageHit::RangeBox => self.page_range_menu(tab, None),
            PageHit::Measure(m) => match p.server().and_then(|s| m.refused(s)) {
                Some(why) => self.note(format!("{}: {why}", m.label()), false, now),
                None => p.set_measure(m),
            },
            PageHit::ChipClose => p.set_window(None),
            PageHit::Chip => {}
            PageHit::Fold => p.folded = !p.folded,
            PageHit::More(k) => self.page_part_menu(tab, k, at),
            PageHit::ListHead(col) => {
                p.part_focus = PagePart::List;
                p.sort_list(col);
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
                p.text_open = !p.text_open;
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
            PageHit::PlansHead(col) => p.sort_plans(col),
            // A plan's row by its row of the answer: replicas of one plan are rows of their own.
            PageHit::PlanRow(row) => {
                p.part_focus = PagePart::Query;
                p.choose_plan(row as u64);
            }
            PageHit::Viewer => {
                p.part_focus = PagePart::Query;
                if let Reply::Action(ViewerAction::Switched) = p.viewer.handle(&mut ui, host, input) {
                    p.viewer.show(None, None);
                }
                if button == MouseButton::Left {
                    p.viewer_drag = true;
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            PageHit::Force => self.page_force(host, now),
            PageHit::Who(w) => self.page_who(host, w, now),
            PageHit::WhoHead(col) => p.sort_who(col),
            PageHit::WhoBar => {
                p.part_focus = PagePart::Query;
                let bar = p.layout.who_table.bar.filter(|_| button == MouseButton::Left);
                if let Some(bar) = bar {
                    p.who.press_bar(&bar, x, y);
                    self.panes.capture = Some(super::pointer::Capture::Page);
                }
            }
            PageHit::WhoRow => p.part_focus = PagePart::Query,
        }
        true
    }

    /// The menu of a part (its ⋯, a right click on its chart): "Open as query".
    fn page_part_menu(&mut self, tab: TabId, k: PartKind, at: (i32, i32)) {
        let has = self.tabs.active().page().and_then(|p| p.part_text(k)).is_some();
        let item = MenuItem::new(OPEN_AS_QUERY, "");
        let entries = vec![Entry::Item(if has { item } else { item.disabled() }, MenuCmd::PageOpenAsQuery(k))];
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// The list's menu on the row of query `q`: "Open as query", then what can be asked about
    /// that query, as the grid's menu on a row of a Query Store's result has it.
    fn page_row_menu(&mut self, tab: TabId, q: i64, at: (i32, i32)) {
        let session = self.tabs.active().session();
        let Some(p) = self.tabs.active().page() else { return };
        let mut entries = vec![Entry::Item(MenuItem::new(OPEN_AS_QUERY, ""), MenuCmd::PageOpenAsQuery(PartKind::List))];
        let mut tips = Vec::new();
        if let Some(a) = &p.part(PartKind::List).answer
            && let Some(row) = p.chosen_row().filter(|_| p.chosen() == Some(q))
        {
            entries.extend(self.store_entries_of(&a.view, row, &mut tips));
        }
        self.menu = Some(Menu::new(scoped(entries, |_| Scope::Session(tab, session)), at));
        self.menu_tips = tips;
    }

    /// The list of ranges, under the range box (or where `at` says).
    pub(super) fn page_range_menu(&mut self, tab: TabId, at: Option<(i32, i32)>) {
        let Some(p) = self.tabs.active().page() else { return };
        let span = p.ask().span;
        let r = p.layout.range_box;
        let at = at.unwrap_or((r.x, r.bottom()));
        let entries = OFFERED.into_iter().map(|s| Entry::Item(MenuItem::new(&s.label(), "").checked(s == span), MenuCmd::PageRange(s))).collect();
        self.menu = Some(Menu::new(on_tab(tab, entries), at));
    }

    /// A range picked from that list.
    pub(super) fn pick_page_range(&mut self, span: Span) {
        let wall = self.wall();
        if let Some(p) = self.tabs.active_mut().page_mut() {
            p.set_span(span, wall);
        }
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

    /// "Force plan 9…" or "Stop forcing plan 9…": its script, written into a tab for the user to
    /// run, as from the grid's menu.
    fn page_force(&mut self, host: &mut dyn Host, now: Instant) {
        if self.store_row_is_old(now) {
            return;
        }
        let Some(of) = self.page_store() else { return };
        let Some(p) = self.tabs.active().page() else { return };
        let (Some(query), Some((plan, row))) = (p.chosen(), p.shown_plan()) else { return };
        let replica = p.plan_replica(row);
        let script = if p.plan_forced(row) { Script::StopForcing { query, plan, replica } } else { Script::Force { query, plan, replica } };
        if query <= 0 || plan <= 0 {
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
        // Alt+1 … Alt+4: the query's tabs.
        if alt
            && !ctrl
            && let Key::Character(c) = &k.key
            && let Some(i) = c.chars().next().and_then(|c| c.to_digit(10)).filter(|d| (1..=4).contains(d))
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
        if !alt && self.page_viewer_key(host, k, now) {
            return true;
        }
        if !ctrl && !alt && self.page_part_key(host, k, now) {
            return true;
        }
        let Some(action) = keymap::action(k, Focus::Results) else { return false };
        match action {
            Action::RunCurrent | Action::RunAll => {
                let wall = self.wall();
                if self.tabs.active_mut().page_mut().is_some_and(|p| p.ask_again(wall)) {
                    self.note("The hours picked are no longer in the range: all of it again", false, now);
                }
            }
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
        if self.tabs.active().page().is_none() {
            return false;
        }
        match action {
            Action::Completion | Action::CellViewer | Action::Chart | Action::ChartMenu | Action::Find | Action::Upload => {}
            Action::SaveFile { .. } => self.note("A page has no text to save: a part's ⋯ opens it as a query, which can be saved", false, now),
            Action::Export | Action::Pin | Action::Copy { .. } => {
                self.note("On the page, a part's ⋯ opens it as a query, to export, pin or copy; a plan's steps copy with Ctrl+C", false, now);
            }
            _ => return false,
        }
        true
    }

    /// The keys of the part with the keyboard: the list's arrows choose, Enter goes to the
    /// query; the chart's arrows move its crosshair, Enter chooses the query under it.
    fn page_part_key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> bool {
        let Key::Named(named) = k.key else { return false };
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
            PagePart::Chart => {
                let Some(a) = &mut p.part_mut(PartKind::Load).answer else { return false };
                if named == NamedKey::Enter {
                    let point = a.view.chart.widget().cursor_point();
                    if let Some(q) = point.and_then(|pt| load_query(p, pt.series)) {
                        p.choose(q, now);
                        p.show_chosen();
                    }
                    return true;
                }
                if !matches!(named, NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::ArrowUp | NamedKey::ArrowDown | NamedKey::Home | NamedKey::End) {
                    return false;
                }
                a.view.chart.handle(&mut ui, host, &Input::Key(k.clone()));
                true
            }
            // Who's answer is wider than the page: the arrows move it sideways.
            PagePart::Query if p.pane() == Pane::Who && p.layout.who_table.bar.is_some() => {
                let step = ui.px(SLIDE);
                match named {
                    NamedKey::ArrowLeft => p.who.slide(-step),
                    NamedKey::ArrowRight => p.who.slide(step),
                    _ => return false,
                }
                true
            }
            PagePart::Query => false,
        }
    }

    /// A key for the plan's viewer, where Plans shows and the query's part has the keyboard:
    /// Ctrl+C copies what is selected there, else all of the plan, Ctrl+A selects all of it, and
    /// the arrows, Page Up and Down, Home and End scroll it. Whether it took the key; the
    /// others (Tab, F6, Esc, Ctrl+Enter) go on as on the page.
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
        if p.part_focus != PagePart::Query || p.pane() != Pane::Plans || p.viewer.cell_key().is_none() || p.layout.viewer.is_empty() {
            return false;
        }
        let selected = p.viewer.selected_text().is_some();
        let reply = match p.viewer.handle(&mut ui, host, &Input::Key(k.clone())) {
            Reply::Action(ViewerAction::Text(a)) => Reply::Action(a),
            Reply::Ignored => return false,
            r => r.forget(),
        };
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { "Copied the plan" }, now);
        true
    }

    /// Esc on the page: the hours picked go, then what runs is cancelled. Whether it did either.
    pub(super) fn page_escape(&mut self, now: Instant) -> bool {
        let Some(p) = self.tabs.active_mut().page_mut() else { return false };
        match p.escape() {
            Escaped::Window => self.note("All of the range again", false, now),
            Escaped::Cancelled => self.note("Cancelling…", false, now),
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

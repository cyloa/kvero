//! Running queries and what comes of them: the run and its cancel, the tab's session
//! events, the input of the grid, the messages and the cell viewer, copying, sorting and
//! filtering. The chart in the grid's place is `chart`'s.

use std::time::Instant;

use kvero_core::config::Env;
use kvero_core::driver::DbError;
use kvero_core::export::RowFormat;
use kvero_core::query::{changes_schema, is_plain_read, outline};
use kvero_core::result::ResultState;
use kvero_engine::{Command, Delivery, Refusal, RunEvent, RunId, SessionId, TabEvent, TabId, TabState, TxState};
use kvero_ui::widgets::card::Card;
use kvero_ui::widgets::grid::GridAction;
use kvero_ui::widgets::textview::{TextAction, is_copy};
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::fmt::thousands;
use crate::keymap::Focus;
use crate::prompts::{env_strip, verdict};
use crate::results::{Asked, ResultKey, View, stale_note};
use crate::tab::{Activity, QueryTab, ResultAt, RunText};
use crate::viewer::{ViewerAction, ViewerKey};

use super::modal::{Choice, confirmation};
use super::{About, AppState, Confirm, Modal};

impl AppState {
    pub(super) fn run(&mut self, host: &mut dyn Host, all: bool, now: Instant) {
        let t = self.tabs.active();
        if t.is_mcp() {
            return self.mcp_run_edited(host, now);
        }
        // A paused result keeps the session busy until something else runs: the engine
        // cancels it then (PLAN section 6, "Result store").
        if t.activity().running() {
            return self.note("A query is running in this tab: Esc cancels it", true, now);
        }
        let Some(run) = t.run_text(all) else {
            return self.note("Nothing to run here", false, now);
        };
        self.run_now(host, run, now);
    }

    /// Runs `run` in the active tab, which runs nothing now; on a protected connection SQL that
    /// writes asks first. The run's number, when it was sent now.
    pub(super) fn run_now(&mut self, host: &mut dyn Host, run: RunText, now: Instant) -> Option<RunId> {
        let t = self.tabs.active();
        if t.is_protected() && !is_plain_read(t.engine(), &run.sql) {
            // A safety question, drawn as the request card: where it runs, what it writes, the
            // SQL itself. Cancel has the focus, so a stray Enter runs nothing. The run button
            // waits until the question has been up a moment, as the request card's buttons
            // wait, so a key or a click meant for what was under it does not run the write:
            // Enter, Space, a click and the run key alike. It is drawn as waiting until then,
            // and waits again when the window comes back to the front. Only SQL asks: KQL only
            // ever reads ([`is_plain_read`]).
            let engine = t.engine();
            let name = t.connection().name.clone();
            let outline = outline(engine, &run.sql);
            let writes = outline.writes;
            let mut dialog = Card::new(&format!("Run {writes} write{} on {name}?", if writes == 1 { "" } else { "s" }), now);
            dialog.subtitle = "from the editor".into();
            dialog.env = Some(env_strip(&self.theme, t.connection(), Some(Env::Prod)));
            dialog.verdict = Some(verdict(engine, &outline, true, true));
            dialog.code = crate::highlight::card_lines(engine, &run.sql, &outline.ranges);
            dialog.keys = vec![("Esc".into(), "cancels".into()), ("Ctrl+Enter".into(), "runs".into())];
            dialog.add_button("Cancel", ButtonKind::Normal, false, Choice::Cancel);
            dialog.add_button(&format!("Run on {name}"), ButtonKind::Primary, true, Choice::Go);
            dialog.arm(now + super::mcp::ARM_DELAY);
            let tab = t.id();
            self.push_modal(host, Modal::Safety { card: Box::new(dialog), what: Confirm::Run { tab, run } });
            return None;
        }
        let tab = t.id();
        self.send_run(tab, run)
    }

    /// Sends `text` to run in tab `tab`; the run's number.
    pub(super) fn send_run(&mut self, tab: TabId, text: RunText) -> Option<RunId> {
        self.tabs.get(tab)?;
        self.clear_loading_note(tab);
        let run = self.new_id();
        let range = self.tabs.get(tab)?.time_range();
        self.send(Command::Run { tab, run, sql: text.sql.clone(), delivery: Delivery::Grid, split: text.split.clone(), range });
        self.tabs.get_mut(tab)?.sent(run, text);
        Some(run)
    }

    pub(super) fn cancel(&mut self, now: Instant) {
        let t = self.tabs.active();
        if t.busy() || t.activity() == Activity::Connecting {
            let id = t.id();
            self.send(Command::Cancel { tab: id });
            self.note("Cancelling…", false, now);
        }
    }

    /// An event of session `session` of tab `tab`. Whether a new frame is wanted.
    pub(super) fn tab_event(&mut self, host: &mut dyn Host, tab: TabId, session: SessionId, ev: &TabEvent, now: Instant) -> bool {
        // A session the tab no longer has (the tab switched, or a profile change gave it a new
        // one) still reports its end. That is not about the tab now, as nothing of a closed tab
        // is: both find no tab here.
        let Some(t) = self.tabs.get(tab).filter(|t| t.session() == session) else { return false };
        let (started, ended) = match ev {
            TabEvent::Run { event: RunEvent::Started, .. } => (true, None),
            TabEvent::Run { run, event: RunEvent::Done { summary, .. } } => (false, Some((*run, summary))),
            _ => (false, None),
        };
        match ev {
            TabEvent::Connected(_) => {
                // The tab is in use: its connection's schema tree loads its top level, and a
                // schema that could not connect before tries again now.
                let conn = t.connection();
                let cs = Self::schema_of(&mut self.schemas, conn);
                cs.connected();
                let req = cs.load_roots();
                self.send_schema(&conn.id, req);
            }
            TabEvent::State(TabState::Disconnected) => {
                for w in self.commits.iter_mut().filter(|w| w.tab == tab) {
                    w.lost = true;
                }
            }
            TabEvent::OpenFailed(e) => {
                let text = e.describe(t.engine());
                self.note(text, true, now);
            }
            TabEvent::Temporary(kvero_engine::TemporaryEvent::Dropped { name, result: Err(e) }) => {
                self.note(format!("Could not drop {name}: {}", e.message), true, now);
            }
            TabEvent::Temporary(kvero_engine::TemporaryEvent::Dropped { name, result: Ok(()) }) => {
                let table = t.temporary().iter().find(|x| x.name == *name).map_or_else(|| name.clone(), |x| x.table.clone());
                self.note(format!("Dropped {table}"), false, now);
            }
            _ => {}
        }
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        let changed = t.apply(ev, now);
        if started {
            self.clear_loading_note(tab);
        }
        if let Some((run, summary)) = ended {
            self.commit_run_ended(host, tab, run, summary.error.as_ref(), now);
        }
        // A COMMIT that ended its transaction may have closed the tab.
        if self.tabs.get(tab).is_none() {
            return true;
        }
        // Once the run or transaction ended, a change of the profile that waited for it applies.
        if (ended.is_some() || matches!(ev, TabEvent::Transaction(TxState::Idle) | TabEvent::State(TabState::Disconnected)))
            && self.apply_pending_profile(tab)
            && self.tabs.get(tab).is_some_and(QueryTab::is_mcp)
        {
            // A new session as the profile is now: one opened on prod no longer keeps the
            // grants away, so an open card is made again.
            self.refresh_card(host, now);
        }
        if ended.is_some() || matches!(ev, TabEvent::Run { event: RunEvent::ResultState { .. }, .. }) {
            self.settle_pending(tab, now);
        }
        let shows = self.tabs.active().id() == tab;
        if ended.is_some() {
            // A DROP or DISCARD may have taken a temporary table of the tab's: the session is
            // asked which are still there.
            self.temporary_after_run(tab);
        }
        if let Some((run, summary)) = ended {
            // A run that may have changed what tables there are: its connection's schema loads
            // again, now that it ran.
            if let Some(t) = self.tabs.get(tab)
                && t.run_id() == Some(run)
                && t.run_sql().is_some_and(|sql| changes_schema(t.engine(), sql))
            {
                let connection = t.connection().id.clone();
                self.schema_changed(&connection);
            }
            if let Some(e) = &summary.error {
                self.hard_error(host, e);
            }
        }
        matches!(ev, TabEvent::OpenFailed(_)) || (changed && (shows || started || ended.is_some()))
    }

    /// The engine did not start run `run` of tab `tab`. Whether a new frame is wanted.
    pub(super) fn run_refused(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, why: Refusal, now: Instant) -> bool {
        // On an MCP tab the hub hears it first, also of a session the tab no longer has: a run
        // refused as busy goes again once the tab is free, and only the hub knows of it.
        let the_hubs = self.mcp.run_refused(tab, run, why);
        // Its text goes, or the next run's results would carry it. A run sent to a session the
        // tab no longer has is nothing of the tab's now.
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        if !t.refused(run) || the_hubs {
            return false;
        }
        let error = why.error();
        let text = error.describe(t.engine());
        if let Some(at) = self.commits.iter().position(|w| w.run == run) {
            self.commit_ended(host, at, Some(text.clone()), now);
        }
        if let Some(t) = self.tabs.get_mut(tab) {
            t.command_failed(&error);
            // The run never starts, so it keeps the session no longer: a change of the profile
            // that waited for it applies now, as once a run ends.
            if self.apply_pending_profile(tab) && self.tabs.get(tab).is_some_and(QueryTab::is_mcp) {
                self.refresh_card(host, now);
            }
        }
        self.note(text, true, now);
        true
    }

    /// A changed (or revoked) SSH host key is shown as the hard failure it is, with no way to
    /// connect anyway.
    pub(super) fn hard_error(&mut self, host: &mut dyn Host, e: &DbError) {
        if let Some(dialog) = crate::prompts::host_key_failure(e) {
            self.push_modal(host, Modal::Info(Box::new(dialog)));
        }
    }

    /// Copies the grid's selection in `format`, saying what was copied; where a chart shows,
    /// its data.
    pub(super) fn copy_cells(&mut self, host: &mut dyn Host, format: RowFormat, now: Instant) {
        if let RowFormat::SpreadsheetTsv { header } = format
            && self.tabs.active().current_result().is_some_and(|r| r.chart.has_keys())
        {
            return self.copy_chart(host, header, now);
        }
        let t = self.tabs.active();
        let Some(r) = t.current_result() else {
            if t.view() == View::Stale {
                return self.note(stale_note("copy"), false, now);
            }
            return self.note("Nothing selected to copy", false, now);
        };
        let Some((rows, _)) = r.selected_rows() else { return self.note("Nothing selected to copy", false, now) };
        let n = rows.len() as u64;
        let what = |f: &str| format!("Copied {} row{} as {f}", thousands(n), if n == 1 { "" } else { "s" });
        let note = match &format {
            RowFormat::SqlList(_) | RowFormat::KqlList => {
                let col = r.set.columns().get(r.grid.cursor().col).map(|c| c.name.clone()).unwrap_or_default();
                let kind = if matches!(format, RowFormat::KqlList) { "KQL" } else { "SQL" };
                format!("Copied {col} of {} row{} as a {kind} list", thousands(n), if n == 1 { "" } else { "s" })
            }
            RowFormat::SpreadsheetTsv { header: false } | RowFormat::Tsv(_) => what("TSV"),
            RowFormat::SpreadsheetTsv { header: true } => what("TSV with the column names"),
            RowFormat::Csv(_) => what("CSV"),
            RowFormat::JsonArray => what("JSON"),
            RowFormat::JsonLines => what("JSON lines"),
            RowFormat::ValuesTable(_) => String::new(),
        };
        let (text, note) = match r.try_copy_as(&format) {
            // A VALUES table of one cell is of every loaded row ([`ResultView::try_copy_as`]).
            Some(Ok((text, n))) if matches!(format, RowFormat::ValuesTable(_)) => {
                (Some(text), format!("Copied {} row{} as a VALUES table", thousands(n), if n == 1 { "" } else { "s" }))
            }
            Some(Ok((text, _))) => (Some(text), note),
            Some(Err(why)) => return self.note(format!("Could not copy as a VALUES table: {why}"), true, now),
            None => (None, note),
        };
        match text.map(|text| host.copy_text(&text)) {
            Some(Ok(())) => self.note(note, false, now),
            Some(Err(e)) => self.note(format!("Could not copy: {e}"), true, now),
            None => self.note("Nothing selected to copy", false, now),
        }
    }

    /// Input for the grid of the result that shows: a click on a header sorts by its column,
    /// a right click opens the grid's menu. Where the result shows as a chart, the chart takes
    /// it. Whether a new frame is wanted.
    pub(super) fn grid_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        if self.tabs.active().current_result().is_some_and(|r| r.chart.shown()) {
            return self.chart_body_input(host, input, now);
        }
        self.table_input(host, input, now)
    }

    /// Input for the grid of the result that shows, whether or not its chart shows over it.
    /// Whether a new frame is wanted.
    pub(super) fn table_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let Some(r) = self.tabs.active_mut().current_result_mut() else { return false };
        let (grid, src) = r.grid_and_source();
        match grid.handle(&mut ui, host, input, &src) {
            Reply::Action(GridAction::Sort(col)) => self.sort_by(host, col, now),
            Reply::Action(GridAction::Menu(at)) => self.grid_menu(at),
            r => return r.redraw(),
        }
        true
    }

    /// Input for the messages of the active tab. Ctrl+C copies the selected text, else all the
    /// messages, and the status bar says what was copied. Whether a new frame is wanted.
    pub(super) fn messages_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let m = &mut self.tabs.active_mut().output.messages;
        let selected = m.selected_text().is_some();
        let reply = m.handle(&mut ui, host, input);
        let copy = matches!(input, Input::Key(k) if k.mods.control_key() && is_copy(&k.key));
        if copy && reply == Reply::Handled {
            self.note("No messages to copy", false, now);
            return true;
        }
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { "Copied the messages" }, now)
    }

    /// Input for the cell viewer. Ctrl+C copies the selected text, else the value, and the
    /// status bar says what was copied. Whether a new frame is wanted.
    pub(super) fn viewer_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let selected = self.viewer.selected_text().is_some();
        let reply = match self.viewer.handle(&mut ui, host, input) {
            // Its close button does what F3 does.
            Reply::Action(ViewerAction::Close) => {
                self.toggle_viewer(host);
                return true;
            }
            Reply::Action(ViewerAction::Text(a)) => Reply::Action(a),
            r => r.forget(),
        };
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { "Copied the value" }, now)
    }

    /// What a text pane's reply asks for: a copy says that `what` was copied, or why it could
    /// not be. Whether a new frame is wanted.
    fn text_pane_copied(&mut self, reply: Reply<TextAction>, what: &str, now: Instant) -> bool {
        match reply {
            Reply::Action(TextAction::Copied(Ok(()))) => self.note(what, false, now),
            Reply::Action(TextAction::Copied(Err(e))) => self.note(format!("Could not copy: {e}"), true, now),
            r => return r.redraw(),
        }
        true
    }

    /// F3: the cell viewer opens beside the results, or closes.
    pub(super) fn toggle_viewer(&mut self, host: &mut dyn Host) {
        self.viewer_open = !self.viewer_open;
        if !self.viewer_open && self.focus == Focus::Viewer {
            self.set_focus(host, Focus::Results);
        }
        self.viewer.show(None, None);
    }

    /// Shows the cell under the active grid's cursor in the viewer, if it moved or changed;
    /// where a chart shows, the cell of the point under its crosshair.
    pub(super) fn follow_cell(&mut self) {
        let t = self.tabs.active();
        let View::Result(set) = t.output.view else {
            if self.viewer.cell_key().is_some() || self.viewer.shown().is_none() {
                self.viewer.show(None, None);
            }
            return;
        };
        let Some(r) = t.output.results.get(set) else { return };
        let cell = if r.chart.has_keys() {
            r.chart.selected_cell()
        } else {
            let cur = r.grid.cursor();
            r.row_at(cur.row).map(|row| (row, cur.col))
        };
        let Some((row, col)) = cell else {
            if self.viewer.cell_key().is_some() {
                self.viewer.show(None, None);
            }
            return;
        };
        let key = ViewerKey { tab: t.id(), run: t.run_id(), set, row, col, rows: r.set.rows() };
        if self.viewer.cell_key() == Some(key) {
            return;
        }
        // Rows arriving below do not change the cell: only show again when it is another one.
        if self.viewer.cell_key().is_some_and(|k| ViewerKey { rows: key.rows, ..k } == key) {
            return;
        }
        self.viewer.show_cell(key, &r.set, row, col, self.settings.cell_viewer_bytes());
    }

    /// A click on a column header: sorted by it, the other way, or no longer. On a result that
    /// is not all here, the rest can load first.
    pub(super) fn sort_by(&mut self, host: &mut dyn Host, col: usize, now: Instant) {
        let t = self.tabs.active_mut();
        let View::Result(set) = t.output.view else { return };
        let tab = t.id();
        let Some(r) = t.output.results.get_mut(set) else { return };
        let key = r.key();
        match r.cycle_sort(col) {
            Asked::Now => {
                let name = r.set.columns().get(col).map(|c| c.name.clone()).unwrap_or_default();
                let what = match r.sort() {
                    Some((_, false)) => format!("Sorted by {name}, ascending"),
                    Some((_, true)) => format!("Sorted by {name}, descending"),
                    None => "In the order the server sent".to_string(),
                };
                self.note(what, false, now);
            }
            Asked::Waits { .. } => {
                self.ask_load_rest(host, tab, key, "Sorting");
            }
        }
    }

    /// Where result `key` of tab `tab` is now, live or stale, or why it is not there any more:
    /// the tab closed, or a run since replaced the result. What a dialog or the chart setup was
    /// opened for is found again by this, never by its index among the tab's results.
    pub(super) fn result_of(&self, tab: TabId, key: ResultKey) -> Result<ResultAt, &'static str> {
        let t = self.tabs.get(tab).ok_or("That tab was closed")?;
        t.find_result(key).ok_or("That result is gone: a run since replaced it")
    }

    /// Sorting or filtering result `key` of tab `tab`, which is not all here (or showing its
    /// chart): says so and offers to load the rest.
    pub(super) fn ask_load_rest(&mut self, host: &mut dyn Host, tab: TabId, key: ResultKey, what: &str) {
        let Some(t) = self.tabs.get(tab) else { return };
        let rows = match t.find_result(key) {
            Some(ResultAt::Live(i)) => t.results()[i].set.rows(),
            _ => 0,
        };
        let budget = self.settings.memory_budget_bytes() / (1024 * 1024);
        let dialog = confirmation(
            "Load the rest of the result?",
            &format!(
                "{what} needs every row, and only the first {} are loaded: the result is paused. The rest load as fast as the server sends them, up to the memory budget of {budget} MB; Esc cancels.",
                thousands(rows)
            ),
            "Load the rest",
            ButtonKind::Primary,
        );
        self.ask(host, dialog, Confirm::LoadRest { tab, result: key });
    }

    /// "Load the rest" asked of result `key` of tab `tab`: every page is fetched, while that
    /// result is still the one the tab's run pages. Once it is gone, of a run that ended (a
    /// stale result's has; an MCP tab keeps the results of the runs before), or no longer
    /// paused, nothing loads, which the status bar says: the tab loads the rest of whatever its
    /// run pauses on, and another run's rows are not what was asked for.
    pub(super) fn load_rest_of(&mut self, tab: TabId, key: ResultKey, now: Instant) {
        const ENDED: &str = "The run of that result has ended: the rest of it can no longer load";
        let i = match self.result_of(tab, key) {
            Ok(ResultAt::Live(i)) => i,
            Ok(ResultAt::Stale) => return self.note(ENDED, false, now),
            Err(why) => return self.note(why, false, now),
        };
        let Some(t) = self.tabs.get(tab) else { return };
        let r = &t.results()[i];
        if t.run_id().is_none_or(|run| r.origin.is_none_or(|(of, _)| of != run)) {
            return self.note(ENDED, false, now);
        }
        if !matches!(r.set.state(), ResultState::Paused | ResultState::Loading) {
            return self.note("That result is no longer paused: nothing was done", false, now);
        }
        self.load_rest(tab, now);
    }

    /// "Load the rest": every page is fetched; what waited is done when the last arrives.
    pub(super) fn load_rest(&mut self, tab: TabId, now: Instant) {
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let run = t.run_id();
        t.load_rest();
        match run {
            Some(run) => self.note_about("Loading the rest of the result…", About::LoadingRest(tab, run), now),
            None => self.note("Loading the rest of the result…", false, now),
        }
    }

    /// A result that is all here now does what waited for it (a sort, a filter), and says so.
    /// The rest loaded for a chart (or the status bar's question) has nothing waiting in the
    /// result: the status bar's "Loading the rest" of this tab and run is replaced all the same,
    /// while it still shows, once no result of the tab is paused or loading any longer.
    fn settle_pending(&mut self, tab: TabId, now: Instant) {
        let run = self.tabs.get(tab).and_then(QueryTab::run_id);
        let loading_said = run.is_some_and(|r| self.noted(About::LoadingRest(tab, r)));
        let Some(t) = self.tabs.get_mut(tab) else { return };
        let mut done = None;
        for r in &mut t.output.results {
            if r.settle() {
                done = Some(r.set.rows());
            }
        }
        if done.is_none()
            && loading_said
            && t.output.results.iter().all(|r| r.set.is_settled())
            && let Some(r) = t.shown_or_last_result()
        {
            done = Some(r.set.rows());
        }
        if let Some(rows) = done {
            self.note(format!("All {} rows are loaded", thousands(rows)), false, now);
        }
    }

    /// Text typed (or deleted) in the results goes to the filter. Whether it was the filter's.
    pub(super) fn filter_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> Option<bool> {
        let typing = match input {
            Input::Key(k) => {
                let ctrl = k.mods.control_key() || k.mods.alt_key();
                let text = k.text.as_deref().is_some_and(|t| !t.chars().any(char::is_control) && !t.is_empty());
                let editing = matches!(k.key, kvero_ui::window::Key::Named(kvero_ui::window::NamedKey::Backspace | kvero_ui::window::NamedKey::Delete));
                let r = self.tabs.active().current_result()?;
                // Space belongs to the grid (Shift+Space selects rows) until a filter is typed.
                let space = matches!(k.key, kvero_ui::window::Key::Named(kvero_ui::window::NamedKey::Space));
                (!ctrl && text && (!space || !r.filter.is_empty()))
                    || (!ctrl && editing && !r.filter.is_empty())
                    || (ctrl
                        && r.filter.focused()
                        && matches!(&k.key, kvero_ui::window::Key::Character(c) if c.eq_ignore_ascii_case("v") || c.eq_ignore_ascii_case("z")))
            }
            Input::Ime(_) => self.tabs.active().current_result().is_some_and(|r| r.filter.focused()),
            _ => false,
        };
        if !typing {
            return None;
        }
        let mut ui = ui!(self, now);
        let t = self.tabs.active_mut();
        let tab = t.id();
        let View::Result(set) = t.output.view else { return None };
        let r = t.output.results.get_mut(set)?;
        let key = r.key();
        if !r.filter.focused() {
            r.filter.set_focused(host, true);
        }
        let reply = r.filter.handle(&mut ui, host, input);
        if !matches!(reply, Reply::Action(kvero_ui::widgets::textfield::FieldAction::Changed)) {
            return Some(reply.redraw());
        }
        // Emptied, the filter gives the keyboard back to the grid ([`AppState::focus_target`]).
        if r.filter_changed(now) == (Asked::Waits { first: true }) && !self.tabs.active().loading_rest() {
            self.ask_load_rest(host, tab, key, "Filtering");
        }
        Some(true)
    }
}

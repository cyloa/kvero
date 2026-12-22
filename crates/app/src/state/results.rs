//! Running queries and what comes of them: the run and its cancel, the tab's session
//! events, the input of the grid, the messages and the cell viewer, copying, sorting and
//! filtering. The chart in the grid's place is `chart`'s.

use std::time::Instant;

use kvero_core::config::Env;
use kvero_core::driver::{DbError, Summary};
use kvero_core::export::RowFormat;
use kvero_core::query::{self, begins_or_rolls_back, changes_schema, is_plain_read, outline};
use kvero_core::result::ResultState;
use kvero_engine::{Command, Delivery, Refusal, RunEvent, RunId, SessionId, TabEvent, TabId, TabState, TxState};
use kvero_ui::widgets::grid::GridAction;
use kvero_ui::widgets::textview::{TextAction, is_copy};
use kvero_ui::widgets::{ButtonKind, Host, Input, Reply, Ui};

use crate::card::Card;
use crate::fmt::thousands;
use crate::keymap::Focus;
use crate::results::{Asked, ResultKey};
use crate::safety::{env_strip, mark_slips, no_where, verdict};
use crate::tab::{Activity, QueryTab, ResultAt, Rewritten, RunText, target_words};
use crate::viewer::{ViewerAction, ViewerKey};

use super::modal::{Choice, confirmation_of};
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

    /// "Add | where …" and its kin, chosen on the result that shows: the statement it came from,
    /// `from`, becomes `to` in the editor, as one edit that Ctrl+Z takes back, and runs as
    /// Ctrl+Enter runs it (PLAN.md section 5, "Results grid"). The statement is where the
    /// result came from, or, if the text moved since the run, where the text's own statements
    /// have it now, never its text inside a string or a comment; one that changed is left
    /// alone.
    pub(super) fn refine_query(&mut self, host: &mut dyn Host, from: &str, to: &str, written: &str, now: Instant) {
        let t = self.tabs.active_mut();
        if t.is_mcp() {
            return self.note("An MCP tab's query is the agent's: it was not changed", false, now);
        }
        if t.activity().running() {
            return self.note("A query is running in this tab: Esc cancels it", true, now);
        }
        let engine = t.engine();
        let Some(r) = t.current_result().filter(|r| r.sql == from) else {
            return self.note("That result no longer shows: nothing was done", false, now);
        };
        let Some((at, version)) = r.source.clone() else {
            return self.note("This result's statement is not in the editor", false, now);
        };
        let text = t.editor.text();
        let found = if version == t.editor.field().version() { Some(at) } else { query::find_statement(engine, &text, from, Some(at)) };
        let Some(at) = found.filter(|a| text.get(a.clone()) == Some(from)) else {
            return self.note("The statement changed in the editor since it ran: run it again to filter it", false, now);
        };
        replace_statement(t, at.start, from, to);
        self.run(host, false, now);
        self.note(format!("Added {written}: Ctrl+Z takes it out"), false, now);
    }

    /// Runs `run` in the active tab, which runs nothing now, unless it asks first
    /// ([`AppState::safety_question`]). The run's number, when it was sent now.
    pub(super) fn run_now(&mut self, host: &mut dyn Host, run: RunText, now: Instant) -> Option<RunId> {
        let t = self.tabs.active();
        let tab = t.id();
        if let Some(card) = self.safety_question(t, &run.sql, None, now) {
            self.push_modal(host, Modal::Safety { card: Box::new(card), what: Confirm::Run { tab, run } });
            return None;
        }
        self.send_run(tab, run)
    }

    /// What is asked before `sql` runs in `t`, or `None` when it runs without a question. On
    /// every connection, Local too, a `DELETE` or `UPDATE` without a `WHERE` asks
    /// ([`query::unfiltered`]). On a protected one so does everything that does more than read,
    /// but for the steps around a careful change, which change nothing (`BEGIN`, `SAVEPOINT`,
    /// `ROLLBACK`: [`begins_or_rolls_back`]); the change and its `COMMIT` ask. Only SQL asks: KQL
    /// only ever reads. `first`: what comes before the run when the question is about both, as the
    /// words of its title and its button ("Refresh the pins", "Refresh").
    ///
    /// It is drawn as the request card: where it runs, what it writes, the SQL itself. Cancel has
    /// the focus, so a stray Enter runs nothing. The run button waits until the question has been
    /// up a moment, as the request card's buttons wait, so a key or a click meant for what was
    /// under it does not run the write: Enter, Space, a click and the run key alike. It is drawn
    /// as waiting until then, and waits again when the window comes back to the front.
    pub(super) fn safety_question(&self, t: &QueryTab, sql: &str, first: Option<(&str, &str)>, now: Instant) -> Option<Card<Choice>> {
        let engine = t.engine();
        let slips = query::unfiltered(engine, sql);
        let protected = t.is_protected();
        if slips.is_empty() && !(protected && !is_plain_read(engine, sql) && !begins_or_rolls_back(engine, sql, t.may_have_transaction())) {
            return None;
        }
        let name = &t.connection().name;
        let outline = outline(engine, sql);
        let writes = format!("{} write{}", outline.writes, if outline.writes == 1 { "" } else { "s" });
        let title = match first {
            Some((first, _)) => format!("{first}, then run {writes} on {name}?"),
            None => format!("Run {writes} on {name}?"),
        };
        let mut card = Card::new(&title, now);
        card.subtitle = "from the editor".into();
        // Production as it was when the tab's session opened, whatever the profile says now.
        card.env = Some(env_strip(&self.theme, t.connection(), if protected { Some(Env::Prod) } else { t.connection().env }));
        card.verdict = Some(verdict(engine, &outline, true, protected));
        card.warnings = no_where(&slips, &outline.ranges);
        card.code = crate::highlight::card_lines(engine, sql, &outline.ranges);
        // Of several statements, which.
        if outline.count > 1 {
            mark_slips(&mut card.code, &slips);
        }
        // A `BEGIN` asks only here: why.
        if t.tx() != TxState::Idle && begins_or_rolls_back(engine, sql, false) {
            card.hint = Some(format!("A transaction is open, and {} commits it when another begins.", engine.label()));
        }
        card.keys = vec![("Esc".into(), "cancels".into()), ("Ctrl+Enter".into(), "runs".into())];
        card.add_button("Cancel", ButtonKind::Normal, false, Choice::Cancel);
        let go = match first {
            Some((_, first)) => format!("{first} and run"),
            None => format!("Run on {name}"),
        };
        card.add_button(&go, ButtonKind::Primary, true, Choice::Go);
        card.arm(now + super::mcp::ARM_DELAY);
        Some(card)
    }

    /// Sends `text` to run in tab `tab`; the run's number.
    pub(super) fn send_run(&mut self, tab: TabId, text: RunText) -> Option<RunId> {
        self.tabs.get(tab)?;
        self.clear_loading_note(tab);
        let run = self.new_id();
        let range = self.tabs.get(tab)?.range_for_run(text.range);
        self.send(Command::Run { tab, run, sql: text.sql.clone(), delivery: Delivery::Grid, split: text.split.clone(), range, history: true });
        self.tabs.get_mut(tab)?.sent(run, text);
        Some(run)
    }

    /// Cancels what the tab that shows runs: on a Query Store page all that it asks, as the
    /// statements that wait would follow the one under way.
    pub(super) fn cancel(&mut self, now: Instant) {
        if let Some(p) = self.tabs.active_mut().page_mut().filter(|p| p.busy()) {
            p.cancel_all();
            self.maintain_pages();
            return self.note("Cancelling…", false, now);
        }
        let t = self.tabs.active();
        if t.busy() || t.activity() == Activity::Connecting {
            let id = t.id();
            self.send(Command::Cancel { tab: id });
            self.note("Cancelling…", false, now);
        }
    }

    /// An event of session `session` of tab `tab`: what it says first (a note, a schema to
    /// load), then the tab takes it in, then what follows from it once it has. Whether a new
    /// frame is wanted.
    pub(super) fn tab_event(&mut self, host: &mut dyn Host, tab: TabId, session: SessionId, ev: &TabEvent, now: Instant) -> bool {
        // A session the tab no longer has (the tab switched, or a profile change gave it a new
        // one) still reports its end. That is not about the tab now, as nothing of a closed tab
        // is: both find no tab here.
        let Some(t) = self.tabs.get(tab).filter(|t| t.session() == session) else { return false };
        match ev {
            TabEvent::Connected(_) => {
                // The tab is in use: its connection's schema tree loads its top level, and a
                // schema that could not connect before tries again now.
                let conn = t.connection();
                let cs = self.schemas.of(conn);
                cs.connected();
                let req = cs.load_roots();
                self.send_schema(&conn.id, req);
            }
            TabEvent::State(TabState::Disconnected) => {
                self.commits.session_lost(tab);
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
        // A chart's comparison is a run of its own: what follows the tab's runs does not follow
        // it.
        if let TabEvent::Run { run, .. } = ev
            && t.is_compare(*run)
        {
            return self.compare_event(host, tab, ev, now);
        }
        // So is a statement of a Query Store's page: its events go to the page's parts.
        if let TabEvent::Run { run, .. } = ev
            && t.is_page_run(*run)
        {
            return self.page_event(host, tab, ev, now);
        }
        let changed = t.apply(ev, now);
        let (started, ended) = match ev {
            TabEvent::Run { event: RunEvent::Started, .. } => {
                t.set_memory_budget_mb(self.settings.memory_budget_mb);
                self.clear_loading_note(tab);
                (true, false)
            }
            TabEvent::Run { run, event: RunEvent::Done { summary, .. } } => {
                if !self.run_ended(host, tab, *run, summary, now) {
                    return true;
                }
                // Ended where nobody looks: its tab in the strip says so until it shows. A
                // cancel is the user's own doing.
                if !summary.cancelled {
                    self.news_elsewhere(tab, summary.error.is_some());
                }
                (false, true)
            }
            TabEvent::Run { run, event: RunEvent::ResultState { set, state, .. } } => {
                self.settle_pending(tab, now);
                self.learn_keys(tab, *run, *set, *state);
                // A result paused for the user to scroll is as far as the run goes unseen: its
                // first rows are there to look at. Its later pauses are pages the user asked
                // for, seen or not.
                let first = *state == ResultState::Paused && self.tabs.get_mut(tab).is_some_and(|t| t.first_pause(*set));
                let news = first && self.news_elsewhere(tab, false);
                (false, news)
            }
            TabEvent::Transaction(TxState::Idle) | TabEvent::State(TabState::Disconnected) => {
                self.session_freed(host, tab, now);
                (false, false)
            }
            _ => (false, false),
        };
        let shows = self.tabs.active().id() == tab;
        matches!(ev, TabEvent::OpenFailed(_)) || (changed && (shows || started || ended))
    }

    /// Tab `tab`'s run ended, failed (`failed`) or paused while another tab showed: its tab
    /// in the strip says so until it shows. Whether it does now.
    fn news_elsewhere(&mut self, tab: TabId, failed: bool) -> bool {
        if self.tabs.active().id() == tab {
            return false;
        }
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        t.ran_unseen(failed);
        true
    }

    /// Run `run` of tab `tab` ended with `summary`, and the tab has taken that in. What waited
    /// for the end follows, in this order: the COMMITs waiting for the tab's transaction see
    /// whether it ended, the session is free for a change of the profile that waited, a sort,
    /// a filter or the status bar's "Loading the rest" that waited for the last rows is done,
    /// the session is asked which temporary tables are left, the connection's schema loads
    /// again after a run that may have changed it, and a host key failure shows. Whether the
    /// tab is still there: a COMMIT that ended its transaction may have closed it, and then
    /// nothing else follows.
    fn run_ended(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, summary: &Summary, now: Instant) -> bool {
        self.commit_run_ended(host, tab, run, summary.error.as_ref(), now);
        if self.tabs.get(tab).is_none() {
            return false;
        }
        self.session_freed(host, tab, now);
        self.settle_pending(tab, now);
        // A DROP or DISCARD may have taken a temporary table of the tab's.
        self.temporary_after_run(tab);
        // A run that may have changed what tables there are.
        if let Some(t) = self.tabs.get(tab)
            && t.run_id() == Some(run)
            && t.run_sql().is_some_and(|sql| changes_schema(t.engine(), sql))
        {
            let connection = t.connection().id.clone();
            self.schema_changed(&connection);
        }
        // A KQL error that names no place: the name it quotes is placed, and explained with
        // the schema.
        self.explain_unresolved(tab, now);
        if let Some(e) = &summary.error {
            self.explain_store_refusal(tab, e);
            self.hard_error(host, e);
        } else {
            self.explain_store_nobody(tab, now);
        }
        true
    }

    /// Tab `tab`'s session is free again: its run ended or never started, its transaction
    /// ended, or the session was lost. A change of the profile that waited for it applies now,
    /// with a new session as the profile is now. On an MCP tab an open card is made again: a
    /// session opened on prod kept the grants away, and the new one may not.
    pub(super) fn session_freed(&mut self, host: &mut dyn Host, tab: TabId, now: Instant) {
        if self.apply_pending_profile(tab) && self.tabs.get(tab).is_some_and(QueryTab::is_mcp) {
            self.refresh_card(host, now);
        }
    }

    /// The engine did not start run `run` of tab `tab`, for `why`. `retried` when the MCP hub
    /// sends it again once the tab is free (an MCP run refused as busy), which the user is not
    /// told of ([`AppState::event`] has the hub hear it first). Whether a new frame is wanted.
    pub(super) fn run_refused(&mut self, host: &mut dyn Host, tab: TabId, run: RunId, why: Refusal, retried: bool, now: Instant) -> bool {
        if self.compare_refused(host, tab, run, &why, now) || self.page_refused(host, tab, run, &why, now) {
            return true;
        }
        // Its text goes, or the next run's results would carry it. A run sent to a session the
        // tab no longer has is nothing of the tab's now.
        let Some(t) = self.tabs.get_mut(tab) else { return false };
        if !t.refused(run) || retried {
            return false;
        }
        let error = why.error();
        let text = error.describe(t.engine());
        if let Some(wait) = self.commits.refused(run) {
            self.commit_ended(host, wait, Some(text.clone()), now);
        }
        if let Some(t) = self.tabs.get_mut(tab) {
            t.command_failed(&error);
            // The run never starts, so it keeps the session no longer, as once a run ends.
            self.session_freed(host, tab, now);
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
        let r = match self.tabs.active().shown() {
            Ok(r) => r,
            Err(n) => return self.note(n.note("copy", "Nothing selected to copy"), false, now),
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
            Reply::Action(GridAction::DetailMenu { row, line, at }) => self.detail_menu(row, line, at),
            r => return r.redraw(),
        }
        true
    }

    /// Input for the messages of the active tab. Ctrl+C copies the selected text, else all the
    /// messages, and the status bar says what was copied. Whether a new frame is wanted.
    pub(super) fn messages_input(&mut self, host: &mut dyn Host, input: &Input, now: Instant) -> bool {
        let mut ui = ui!(self, now);
        let m = self.tabs.active_mut().messages_mut();
        let selected = m.selected_text().is_some();
        let reply = m.handle(&mut ui, host, input);
        let copy = matches!(input, Input::Key(k) if k.mods.control_key() && is_copy(&k.key));
        if copy && reply == Reply::Handled {
            self.note("No messages to copy", false, now);
            return true;
        }
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { "Copied the messages" }, now)
    }

    /// Rewrites the block whose KQL error named something in App Insights' other naming in the
    /// target's names ([`QueryTab::rewrite_names`]); the editor takes the keyboard, to run it.
    pub(super) fn rewrite_names(&mut self, host: &mut dyn Host, now: Instant) {
        match self.tabs.active_mut().rewrite_names() {
            Rewritten::Done(naming) => {
                self.touched();
                self.set_focus(host, Focus::Editor);
                let note = format!("Rewrote the block in this {}'s names: Ctrl+Z undoes it", target_words(naming));
                self.note(note, false, now);
            }
            Rewritten::Stale => self.note("The text changed since it ran: nothing was rewritten", false, now),
        }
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
            // The cell again, as its plan or its XML.
            Reply::Action(ViewerAction::Switched) => {
                self.viewer.show(None, None);
                self.follow_cell();
                return true;
            }
            Reply::Action(ViewerAction::Text(a)) => Reply::Action(a),
            r => r.forget(),
        };
        self.text_pane_copied(reply, if selected { "Copied the selected text" } else { "Copied the value" }, now)
    }

    /// What a text pane's reply asks for: a copy says that `what` was copied, or why it could
    /// not be. Whether a new frame is wanted.
    pub(super) fn text_pane_copied(&mut self, reply: Reply<TextAction>, what: &str, now: Instant) -> bool {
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
        let Ok(set) = t.current_index() else {
            if self.viewer.cell_key().is_some() || self.viewer.shown().is_none() {
                self.viewer.show(None, None);
            }
            return;
        };
        let r = &t.results()[set];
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
        let tab = t.id();
        let Some(r) = t.current_result_mut() else { return };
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
        let budget = t.memory_budget_mb();
        // Loading the rest is what was asked for, takes nothing away and stops with Esc: Enter
        // does it.
        let dialog = confirmation_of(
            "Load the rest of the result?",
            &format!(
                "{what} needs every row, and only the first {} are loaded: the result is paused. The rest load as fast as the server sends them, up to the memory budget of {budget} MB; Esc cancels.",
                thousands(rows)
            ),
            &[("Cancel", ButtonKind::Normal, Choice::Cancel), ("Load the rest", ButtonKind::Primary, Choice::Go)],
            1,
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
        if t.run_id() != Some(r.key().run) {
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
        for r in t.results_mut() {
            if r.settle() {
                done = Some(r.set.rows());
            }
        }
        if done.is_none()
            && loading_said
            && t.results().iter().all(|r| r.set.is_settled())
            && let Some(r) = t.shown_or_last_result()
        {
            done = Some(r.set.rows());
        }
        if let Some(rows) = done {
            self.note(format!("All {} rows are loaded", thousands(rows)), false, now);
        }
    }

    /// Ctrl+F in the results: the filter over the result that shows, as typing opens it, but
    /// empty; one with text in it has the text selected, so typing replaces it. Nothing where
    /// there is no result to filter (the messages).
    pub(super) fn open_filter(&mut self) {
        if let Some(r) = self.tabs.active_mut().current_result_mut() {
            r.filter_asked = true;
            r.filter.select_all();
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
                // Space belongs to the grid (Shift+Space selects rows) until a filter is open.
                let space = matches!(k.key, kvero_ui::window::Key::Named(kvero_ui::window::NamedKey::Space));
                (!ctrl && text && (!space || r.filter_open()))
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
        let r = t.current_result_mut()?;
        let key = r.key();
        if !r.filter.focused() {
            r.filter.set_focused(host, true);
        }
        let reply = r.filter.handle(&mut ui, host, input);
        if !matches!(reply, Reply::Action(kvero_ui::widgets::textfield::FieldAction::Changed)) {
            return Some(reply.redraw());
        }
        // Emptied, the filter gives the keyboard back to the grid ([`AppState::focus_target`]),
        // however it was opened.
        r.filter_asked = false;
        if r.filter_changed(now) == (Asked::Waits { first: true }) && !self.tabs.active().loading_rest() {
            self.ask_load_rest(host, tab, key, "Filtering");
        }
        Some(true)
    }
}

/// Puts the statement `to` in the place of `from`, which starts at byte `start` of tab `t`'s
/// text, as one edit that Ctrl+Z takes back, so that Ctrl+Enter runs it: only what differs is
/// replaced, and the caret goes to its end. A part of a statement (what was selected and run, a
/// KQL block's first lines) has its new text selected to run alone, as it ran before.
pub(super) fn replace_statement(t: &mut QueryTab, start: usize, from: &str, to: &str) {
    let engine = t.engine();
    let (p, q) = common_ends(from, to);
    let f = t.editor.field_mut();
    let (a, b) = (f.pos_of(start + p), f.pos_of(start + from.len() - q));
    f.replace(a, b, &to[p..to.len() - q]);
    let end = f.pos_of(start + to.len() - q);
    f.set_cursor(end);
    let new = start..start + to.len();
    if !query::run_at(engine, &f.text(), new.end - q).iter().any(|b| b.sql == new) {
        let (a, b) = (f.pos_of(new.start), f.pos_of(new.end));
        f.select(a, b);
    }
}

/// How many bytes `a` and `b` have in common at their start, and then at their end, at
/// characters' boundaries: what lies between in `b` is what differs.
fn common_ends(a: &str, b: &str) -> (usize, usize) {
    let mut p = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(p) || !b.is_char_boundary(p) {
        p -= 1;
    }
    let room = a.len().min(b.len()) - p;
    let mut q = a.bytes().rev().zip(b.bytes().rev()).take(room).take_while(|(x, y)| x == y).count();
    while !a.is_char_boundary(a.len() - q) || !b.is_char_boundary(b.len() - q) {
        q -= 1;
    }
    (p, q)
}

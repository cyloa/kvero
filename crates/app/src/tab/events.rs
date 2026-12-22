//! What the engine says of a tab's session and runs ([`QueryTab::apply`]): the session's state,
//! its transaction and temporary tables, and each run from its start to its end, which brings
//! the tab's results and messages. A result is made whole as its columns come, from the
//! statement it came from ([`RunState::origin_of`]), with the chart hint written for that
//! statement ([`RunState::hint`]); the results of a SQL Server batch take their own statements
//! once the batch is done ([`QueryTab::narrow_batch_results`]).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use kvero_core::driver::{DbError, Engine, Language, MessageLevel, Stage};
use kvero_core::query;
use kvero_core::result::chart::{Hints, Render};
use kvero_core::result::{ResultSet, ResultState};
use kvero_core::sql::Dialect;
use kvero_engine::{RunEvent, RunId, Split, TabEvent, TabState, TemporaryEvent, TxState};
use kvero_ui::widgets::editor::Editor;

use super::{ProfileMark, QueryTab, RunState, RunText, TabKind, advice, error_message, error_range, script_output};
use crate::fmt::duration;
use crate::results::{ResultKey, ResultOrigin, ResultView, View, result_name};

/// The results an MCP tab keeps: the last ten.
const MCP_RESULTS: usize = 10;

impl QueryTab {
    /// An engine event of this tab's session. Whether anything shows differently.
    pub fn apply(&mut self, ev: &TabEvent, now: Instant) -> bool {
        match ev {
            TabEvent::State(state) => {
                self.session.state = *state;
                if self.run.since.is_some() {
                    self.run.session_is(*state);
                }
                if *state == TabState::Disconnected {
                    self.session.tx = TxState::Idle;
                    // The next run opens a fresh session: what this one was given is gone.
                    self.session.changed = false;
                    self.session.tables_gone();
                }
            }
            TabEvent::SessionReplaced => self.session.tables_gone(),
            // Tables the user's own DROP or DISCARD took away go from the list; one dropped
            // from the list goes too. An error changes nothing here: the caller says it.
            TabEvent::Temporary(TemporaryEvent::Still { asked, there: Ok(there) }) => {
                let before = self.session.temporary.len();
                self.session.temporary.retain(|t| t.gone || !asked.contains(&t.name) || there.iter().any(|n| n.eq_ignore_ascii_case(&t.name)));
                return self.session.temporary.len() != before;
            }
            TabEvent::Temporary(TemporaryEvent::Dropped { name, result: Ok(()) }) => self.forget_temporary(name),
            // The session that held them is gone, and they with it.
            TabEvent::Temporary(TemporaryEvent::Still { asked, there: Err(e) }) if e.stage == Stage::Disconnected => {
                let mut changed = false;
                for t in self.session.temporary.iter_mut().filter(|t| !t.gone && asked.contains(&t.name)) {
                    t.gone = true;
                    changed = true;
                }
                return changed;
            }
            TabEvent::Temporary(_) => return false,
            TabEvent::Connected(info) => self.session.info = Some(info.clone()),
            TabEvent::Transaction(state) => self.session.tx = *state,
            TabEvent::OpenFailed(e) => self.command_failed(e),
            TabEvent::Run { run, event } => return self.apply_run(*run, event, now),
            // Also of an earlier run whose result an MCP tab still shows.
            TabEvent::FromSchema { run, set, columns } => {
                let key = ResultKey { run: *run, set: *set };
                let Some(r) = self.output.results.iter_mut().find(|r| r.key() == key) else { return false };
                return r.use_from_schema(columns);
            }
        }
        true
    }

    /// An event of run `run` of this tab's session. Whether anything shows differently.
    fn apply_run(&mut self, run: RunId, ev: &RunEvent, now: Instant) -> bool {
        // A chart's comparison is a run of its own, which changes none of the tab's results.
        if self.is_compare(run) {
            return self.compare_event(ev);
        }
        let engine = self.engine();
        let out = &mut self.output;
        match ev {
            RunEvent::Started => {
                let text = self.session.sent.remove(&run);
                self.show_run = self.show_run.take().filter(|s| s.0 == run);
                if self.kind == TabKind::Mcp {
                    // The user may still be reading what the client got the shape of: the
                    // results stay as they are, live, and none of them is stale.
                    let over = out.results.len().saturating_sub(MCP_RESULTS - 1);
                    out.results.drain(..over);
                    out.view = View::Messages;
                } else {
                    out.run_started();
                }
                self.run = RunState::start(run, text, out.results.len(), now);
                out.messages.start_over();
                self.editor.clear_error();
            }
            // An MCP tab's earlier result, stopped by the run after it, says so.
            RunEvent::ResultState { set, state, note } if self.kind == TabKind::Mcp && self.run.id != Some(run) => {
                let key = ResultKey { run, set: *set };
                let Some(r) = out.results.iter_mut().find(|r| r.key() == key) else { return false };
                r.set.set_state(*state);
                if note.is_some() {
                    r.note = note.clone();
                }
            }
            // Otherwise only the run that shows changes the tab.
            _ if self.run.id != Some(run) => return false,
            RunEvent::StatementStarted { range, .. } => {
                self.run.statement = Some(range.clone());
                self.run.batch_first_set = out.results.len();
            }
            RunEvent::Range(range) => self.run.range = Some(*range),
            RunEvent::Render { set, render } => {
                let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) else { return false };
                r.set.set_render(Some(render.clone()));
            }
            RunEvent::Statistics { sets, stats } => {
                for set in sets.clone() {
                    if let Some(r) = out.results.get_mut(self.run.set_base + set as usize) {
                        r.stats = Some(stats.clone());
                    }
                }
            }
            RunEvent::Columns { set, columns } => {
                if self.run.set_base + *set as usize == out.results.len() {
                    // The batch under way, else the whole text the run was sent with.
                    let statement = self.run.statement.clone().or_else(|| self.run.text.as_ref().map(|c| 0..c.sql.len()));
                    let mut rs = ResultSet::new(columns.to_vec());
                    rs.set_render(statement.clone().and_then(|r| self.run.hint(engine, &self.editor, r)));
                    // Run again, the batch gives its first result set: a later one is not what a
                    // re-run would give (unless StatementDone can tell which statement made it).
                    let first = out.results.len() == self.run.batch_first_set;
                    // The session still works where the profile pointed before it changed.
                    let profile = if self.session.deferred.is_some() { ProfileMark::Waiting } else { ProfileMark::Current };
                    let key = ResultKey { run, set: *set };
                    let mut origin = self.run.origin_of(engine, key, statement.unwrap_or_default(), first, &out.results, profile);
                    origin.database = self.session.info.as_ref().and_then(|i| i.database.clone());
                    let mut view = ResultView::new(rs, origin);
                    if let Some(i) = out.before.iter().position(|(s, _)| *s == view.sql) {
                        view.chart.set_before(out.before.remove(i).1);
                    }
                    out.results.push(view);
                    // The run has a result of its own: the one from the run before goes.
                    out.drop_stale();
                }
                let run = &self.run;
                if out.results.len() == run.set_base + 1 {
                    out.view = View::Result(run.set_base);
                }
                // The result a zoomed chart's block was run again for shows, as that chart.
                if let Some((id, nth, seed)) = self.show_run.clone()
                    && run.id == Some(id)
                    && out.results.len() == run.set_base + nth + 1
                    && let Some(r) = out.results.last_mut()
                {
                    r.chart.show_as(seed);
                    out.view = View::Result(run.set_base + nth);
                    self.show_run = None;
                }
            }
            RunEvent::Rows { set, chunk } => {
                if let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) {
                    r.set.push_shared(chunk.clone());
                }
            }
            RunEvent::ResultState { set, state, note } => {
                if let Some(r) = out.results.get_mut(self.run.set_base + *set as usize) {
                    r.set.set_state(*state);
                    if note.is_some() {
                        r.note = note.clone();
                    }
                }
                if *state != ResultState::Loading {
                    self.run.fetch_pending = false;
                }
            }
            RunEvent::Message(message) => out.messages.push(message.level, message.text.clone()),
            RunEvent::StatementDone { summary, .. } => self.narrow_batch_results(summary.result_sets),
            RunEvent::Done { summary, recorded } => {
                // Ended without a result set (an error, a cancel, a statement with no rows):
                // the result from the run before goes, and the messages say how it ended.
                out.drop_stale();
                out.before.clear();
                self.run.ended();
                if *recorded && let Some(c) = &self.run.text {
                    // Where the run was sent from in the text as it is now, if it is still the
                    // text it was sent from.
                    let version = self.editor.field().version();
                    self.kept.add(engine, &c.sql, (c.version == Some(version)).then_some((c.offset, version)));
                }
                let sql = self.run.text.as_ref().map_or("", |c| c.sql.as_str()).to_string();
                if let Some(e) = &summary.error {
                    let line = out.messages.next_line();
                    out.messages.push_line(error_message(e, &sql, engine));
                    out.messages.extend(advice(e, &self.connection));
                    out.messages.extend(script_output(e));
                    out.view = View::Messages;
                    self.mark_error(e);
                    self.keep_unresolved(e, line);
                } else if summary.cancelled {
                    out.messages.push(MessageLevel::Warning, "Cancelled.");
                } else {
                    let mut s = format!("Finished in {}", duration(summary.elapsed));
                    if summary.result_sets > 0 {
                        s.push_str(&format!(", {} result set{}", summary.result_sets, if summary.result_sets == 1 { "" } else { "s" }));
                    }
                    s.push('.');
                    out.messages.push(MessageLevel::Info, s);
                }
                self.output.summary = Some(summary.clone());
            }
            // The client's answer is built from these; the grid shows the plan's rows.
            RunEvent::Explained(_) | RunEvent::McpRefused(_) => return false,
        }
        true
    }

    /// An SQL Server batch holds several statements, and its result sets came from them. When
    /// every statement is a plain read and there are as many result sets as statements, each
    /// statement made one, so each result takes its own statement's SQL (what a pin or a full
    /// export runs again), name and place in the editor, and the chart hint written for it there
    /// ("Write the chart into the query" writes it for that statement). Otherwise the results
    /// keep the batch, which a re-run repeats whole, and its hint; only the batch's first result
    /// set is what a re-run gives. The statements are the script's, which in T-SQL need no `;`
    /// between them; elsewhere a batch is one statement, so its results always keep it.
    fn narrow_batch_results(&mut self, sets: u32) {
        let first = self.run.batch_first_set;
        let made = self.output.results.len().saturating_sub(first);
        if made < 2 || made != sets as usize {
            return;
        }
        let (Some(cur), Some(range)) = (&self.run.text, &self.run.statement) else { return };
        let Some(batch) = cur.sql.get(range.clone()) else { return };
        let engine = self.engine();
        // A KQL block's results keep the block: its statements need the `let`s before them.
        let Some(parts) = query::statements_if_all_read(engine, batch) else { return };
        if parts.len() != made {
            return;
        }
        let start = range.start;
        for (k, p) in parts.into_iter().enumerate() {
            let at = start + p.start..start + p.end;
            let (earlier, rest) = self.output.results.split_at_mut(first + k);
            let r = &mut rest[0];
            // Each statement gives the one result it made, so running it again gives it back.
            let origin = ResultOrigin { database: r.database.clone(), ..self.run.origin_of(engine, r.key(), at.clone(), true, earlier, r.profile) };
            r.narrow(origin);
            r.set_render(self.run.hint(engine, &self.editor, at));
        }
    }

    /// Marks the error in the editor, unless the text changed since the run was sent. An error
    /// of SQL without a place marks the statement it came from; one of KQL marks nothing here,
    /// since the server names no place for what it could not resolve (PLAN-APPINSIGHTS section
    /// 3): the name it quotes is marked once the state has read it ([`super::unresolved`]).
    fn mark_error(&mut self, e: &DbError) {
        let Some(cur) = &self.run.text else { return };
        if Some(self.editor.field().version()) != cur.version {
            return;
        }
        if e.position.is_none() && self.engine().language() == Language::Kql {
            return;
        }
        if let Some(r) = error_range(&cur.sql, e.position, self.run.statement.clone()) {
            let (a, b) = (cur.offset + r.start, cur.offset + r.end);
            self.editor.set_error(a..b, &e.message);
        }
    }

    /// A command for the tab failed (the session could not open, a run was refused).
    pub fn command_failed(&mut self, e: &DbError) {
        self.output.messages.push_line(error_message(e, "", self.engine()));
        self.output.messages.extend(advice(e, &self.connection));
        self.output.messages.extend(script_output(e));
        if self.output.results.is_empty() {
            self.output.view = View::Messages;
        }
    }

    /// Adds `text`, which the app says of the run that shows, to the run's messages.
    pub fn run_note(&mut self, text: String) {
        self.output.messages.push(MessageLevel::Info, text);
    }

    /// Adds `lines`, which are about no run, to the messages, where they stay through the next
    /// run: they show unless there is a result to look at.
    pub fn notes(&mut self, lines: impl IntoIterator<Item = crate::results::MessageLine>) {
        for l in lines {
            self.output.messages.note(l);
        }
        if self.output.results.is_empty() {
            self.output.view = View::Messages;
        }
    }
}

impl RunState {
    /// The chart hint of the statement at `range` of the run's text. A SQL statement asks for
    /// its chart in a comment, as KQL's `render` does: in its text, or on the comment lines
    /// right after it; those right after the statement before are that one's. At the first
    /// result the hints of every statement the run can give a result for are read in one pass
    /// ([`read_hints`]), and only they are kept; a range the run did not foresee is read on its
    /// own. None for KQL, whose `render` the service reads.
    pub(super) fn hint(&mut self, engine: Engine, editor: &Editor, range: Range<usize>) -> Option<Arc<Render>> {
        engine.sql_dialect()?;
        let c = self.text.as_ref()?;
        let kept = self.hints.get_or_insert_with(|| read_hints(engine, c, editor, foreseen(engine, c)));
        match kept.get(&(range.start, range.end)) {
            Some(hint) => hint.clone(),
            None => read_hints(engine, c, editor, [range.clone()]).remove(&(range.start, range.end)).flatten(),
        }
    }

    /// What result `key` of the run is ([`ResultOrigin`]), coming after `earlier` among the
    /// tab's results: it came from the statement at `at` of the run's text, and `first` says
    /// whether it is the first result that statement gives, which running the statement again
    /// gives back. `profile`: whether the tab's profile connects where the session does. Which
    /// database the session is in is the tab's to say.
    fn origin_of(&self, engine: Engine, key: ResultKey, at: Range<usize>, first: bool, earlier: &[ResultView], profile: ProfileMark) -> ResultOrigin {
        let text = self.text.as_ref();
        let sql = text.map_or_else(String::new, |c| c.sql.get(at.clone()).unwrap_or(&c.sql).trim().to_string());
        let source = text.and_then(|c| {
            // The statement's lines in the editor, without the blank ones around it.
            let version = c.version?;
            let s = c.sql.get(at.clone()).unwrap_or("");
            let start = at.start + (s.len() - s.trim_start().len());
            let end = (at.start + s.trim_end().len()).max(start);
            Some((c.offset + start..c.offset + end, version))
        });
        ResultOrigin {
            key,
            name: result_name(engine, &sql, earlier.len(), earlier),
            rerun: first.then(|| sql.clone()),
            sql,
            source,
            range: self.range,
            profile,
            database: None,
        }
    }
}

/// The chart hints of a run's statements, by where each is in the run's text (start, end).
pub(super) type RunHints = HashMap<(usize, usize), Option<Arc<Render>>>;

/// Where in run text `c` the statements stand that the run's results can come from, as the
/// engine runs it: each batch it sends (the statement Ctrl+Enter ran, or what "run all" or a
/// selection splits into), and each statement of a T-SQL batch that holds several plain reads,
/// which a result takes once the batch is done ([`QueryTab::narrow_batch_results`]). Elsewhere
/// a batch is one statement.
fn foreseen(engine: Engine, c: &RunText) -> Vec<Range<usize>> {
    let batches = match &c.split {
        Split::Single { batches } => batches.clone(),
        Split::Batches => query::batches(engine, &c.sql),
    };
    let several = engine.sql_dialect() == Some(Dialect::Mssql);
    let mut ranges = Vec::new();
    for b in batches {
        let text = c.sql.get(b.sql.clone()).filter(|_| several && b.command.is_none());
        if let Some(parts) = text.and_then(|t| query::statements_if_all_read(engine, t)).filter(|p| p.len() > 1) {
            ranges.extend(parts.into_iter().map(|p| b.sql.start + p.start..b.sql.start + p.end));
        }
        ranges.push(b.sql);
    }
    ranges
}

/// The chart hints of the statements at `ranges` of run text `c`, read where "Write the chart
/// into the query" writes them for its results: for the statement Ctrl+Enter ran, in the
/// editor's text around it while that is still the text the run was sent from (the comment
/// lines after the statement, which the run's text leaves out, are the statement's); else in
/// the run's own text, which "run all" and a selection send whole. The text is cut once for all
/// of them ([`Hints`]), and the cut, many times the text's size, is dropped on return.
fn read_hints(engine: Engine, c: &RunText, editor: &Editor, ranges: impl IntoIterator<Item = Range<usize>>) -> RunHints {
    let around = matches!(c.split, Split::Single { .. }) && c.version == Some(editor.field().version());
    let editor = around.then(|| editor.text()).filter(|t| t.get(c.offset..c.offset + c.sql.len()) == Some(c.sql.as_str()));
    let (text, offset) = match &editor {
        Some(t) => (t.as_str(), c.offset),
        None => (c.sql.as_str(), 0),
    };
    let Some(hints) = Hints::new(engine, text) else { return RunHints::new() };
    ranges.into_iter().map(|r| ((r.start, r.end), hints.read(offset + r.start..offset + r.end).map(Arc::new))).collect()
}

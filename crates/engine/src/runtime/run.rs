//! Runs: the user's ([`super::Command::Run`]) and the MCP client's ([`super::Command::McpRun`]),
//! carried out by one pipeline, [`Core::run_statements`].
//!
//! Both connect the tab's session if needed, run their statements in order through one
//! [`GridSink`], stop at the first error, a cancel or a session that ended, and record the run
//! ([`RunRecord`], which a full export keeps too). They differ in how a statement
//! runs ([`Kind`]): the user's batches go to the server as they are; each of the client's
//! statements is proven single by the server and runs in a read-only transaction of its own that
//! is rolled back, and a login that can write when the run starts runs none of them. The first
//! run on a new session says what the lost one took with it (in the user's tabs only, see
//! [`SeatState::lost_note`]).

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use kvero_core::assist::check::{self, Purpose};
use kvero_core::assist::refusal;
use kvero_core::config::{Connection, Env};
use kvero_core::driver::{DbError, Engine, Message, RangeAsk, RunRange, Sink, SqlPosition, Stage, Summary};
use kvero_core::sql::{Batch, ClientCommand};

use super::core::Core;
use super::grid::{GridLimits, GridSink, PageEnd};
use super::job::{Halt, Ticket};
use super::protocol::{Delivery, RunEvent, RunId, Split};
use super::tab::{Seat, Tab, Told};
use crate::driver::Rights;
use crate::history::{Ran, Recorder, Source};
use crate::session::DriverSession;

/// A user's run handed to the tab's task ([`super::Command::Run`]).
pub(super) struct UserRun {
    pub run: RunId,
    pub sql: String,
    pub delivery: Delivery,
    pub split: Split,
    /// The tab's time range as chosen, or one given for this run, made fixed when the run starts.
    pub range: Option<RangeAsk>,
    /// Whether the history keeps the run.
    pub history: bool,
}

/// A run of the MCP client's handed to the tab's task ([`super::Command::McpRun`]).
pub(super) struct McpRun {
    pub run: RunId,
    pub sql: String,
    pub purpose: Purpose,
    pub source: Source,
    /// The time range as the client named it or the tab has it (Azure Monitor Logs only).
    pub range: Option<RangeAsk>,
}

/// How long an MCP tab's result may wait paused on a production connection.
const MCP_PROD_PAUSE: Duration = Duration::from_secs(60);

/// How long the check of a login's rights before an MCP run may take ([`Driver::rights`]), unless
/// a test says otherwise. Asked for the first time, a server with 40 databases of 200 tables took
/// about 6 s, and a fifth of a second from then on; this leaves room for a server several times as
/// large, or a busy one. Each wait for a lock has its own, shorter limit.
///
/// [`Driver::rights`]: crate::driver::Driver::rights
pub(super) const RIGHTS_WITHIN: Duration = Duration::from_secs(30);

/// What [`Core::run_statements`] carries out.
pub(super) struct RunPlan {
    pub run: RunId,
    pub sql: String,
    /// The statements' places in `sql`, each run as often as it says (`GO n`). For the client's
    /// SQL, the reason the statement check refused it instead: then nothing reaches a server.
    pub statements: Result<Vec<Batch>, &'static str>,
    pub kind: Kind,
    /// Who the run is from, for the history.
    pub source: Source,
    /// The time range its queries are sent with (Azure Monitor Logs).
    pub range: Option<PlanRange>,
    /// Whether the history keeps the run: not a run the application makes on the side of the
    /// user's ([`super::Command::Run`]).
    pub history: bool,
}

/// The time range of a run's queries (Azure Monitor Logs): where it comes from, and the time
/// the run started, at which a relative range is made fixed for each of its blocks alike.
#[derive(Clone, Copy)]
pub(super) struct PlanRange {
    pub ask: RangeAsk,
    pub at: SystemTime,
}

impl PlanRange {
    /// The range for `ask` of a run that starts now.
    fn now(ask: RangeAsk) -> PlanRange {
        PlanRange { ask, at: SystemTime::now() }
    }

    /// What `block`, a query of the run, is sent with ([`RangeAsk::for_block`]).
    fn of(&self, block: &str) -> RunRange {
        self.ask.for_block(block, self.at)
    }
}

/// How a run's statements go to the server.
pub(super) enum Kind {
    /// The user's batches, as they are; `delivery` says who takes the rows.
    User { delivery: Delivery },
    /// The client's statements, each proven single and run in a read-only transaction that is
    /// rolled back; `explain` fetches each one's estimated plan instead of running it.
    Client { explain: bool },
}

/// Why a run ended before its statements.
enum Stop {
    /// The engine refused the client's SQL, before anything of it reached the server.
    Refused(&'static str),
    /// Cancelled before anything of the SQL reached the server.
    Cancelled,
    Failed(DbError),
}

/// A run of SQL as the history keeps it, from its start: where and what it ran, who for, and
/// its totals, which add up what its statements' summaries count.
pub(super) struct RunRecord<'a> {
    connection: String,
    dialect: Engine,
    sql: &'a str,
    source: Source,
    range: Option<RunRange>,
    started: Instant,
    started_at: SystemTime,
    pub total: Summary,
}

impl<'a> RunRecord<'a> {
    /// A run of `sql` on `connection` for `source`, starting now.
    pub(super) fn start(connection: &Connection, sql: &'a str, source: Source) -> RunRecord<'a> {
        RunRecord {
            connection: connection.id.clone(),
            dialect: connection.engine,
            sql,
            source,
            range: None,
            started: Instant::now(),
            started_at: SystemTime::now(),
            total: Summary::default(),
        }
    }

    /// The run's time range, which the history keeps beside its text.
    pub(super) fn with_range(mut self, range: Option<RunRange>) -> RunRecord<'a> {
        self.range = range;
        self
    }

    /// A block of the run was sent with `range`: where the run had sent none so far, it now
    /// has (a Run all whose first blocks filter on their own time), so the history says the
    /// range its queries went with. The range as chosen is the same for every block.
    fn sent_with(&mut self, range: RunRange) {
        match &mut self.range {
            Some(r) if r.sent.is_none() => r.sent = range.sent,
            Some(_) => {}
            None => self.range = Some(range),
        }
    }

    /// Adds a statement's counts to the run's.
    pub(super) fn add(&mut self, summary: &Summary) {
        add(&mut self.total, summary);
    }

    /// The run's end, timed from its start, without recording it (a run refused before it
    /// reached the server).
    pub(super) fn end(mut self) -> Summary {
        self.total.elapsed = self.started.elapsed();
        self.total
    }

    /// The run's end, timed from its start and kept in `history`; whether the history took it.
    pub(super) fn record(mut self, history: &RefCell<Recorder>) -> (Summary, bool) {
        self.total.elapsed = self.started.elapsed();
        let ran = Ran {
            connection: self.connection,
            dialect: self.dialect,
            sql: self.sql,
            time: self.started_at,
            summary: &self.total,
            source: self.source,
            range: self.range,
        };
        let recorded = history.borrow_mut().record(ran);
        (self.total, recorded)
    }
}

/// Adds the counts of a statement's `summary` to `total`, a run's: not its error, which ends
/// the run and is set by whoever stops there.
fn add(total: &mut Summary, summary: &Summary) {
    total.result_sets += summary.result_sets;
    total.rows += summary.rows;
    if let Some(n) = summary.rows_affected {
        total.rows_affected = Some(total.rows_affected.unwrap_or(0) + n);
    }
    total.cancelled |= summary.cancelled;
    if total.incomplete.is_none() {
        total.incomplete.clone_from(&summary.incomplete);
    }
}

/// One step of a run of SQL ([`steps`]).
pub(super) enum Step<'a> {
    /// A batch, sent as `text`.
    Send { batch: &'a Batch, text: Cow<'a, str> },
    /// A mysql client command that sends nothing: what the run says of it.
    Note(String),
}

/// What a run of `batches`, cut from `sql`, does, in order: each batch as often as it says (`GO
/// n`), and a mysql client command as the app carries it out ([`ClientCommand`]): one that
/// sends SQL (`\u db`'s `USE`) as a batch, one that sends nothing as a note that says so, and
/// `\q` as its note, after which nothing runs.
pub(super) fn steps<'a>(sql: &'a str, batches: &'a [Batch]) -> impl Iterator<Item = Step<'a>> {
    let quits = |b: &Batch| b.command.as_ref().is_some_and(ClientCommand::quits);
    let end = batches.iter().position(quits).map_or(batches.len(), |i| i + 1);
    batches[..end].iter().flat_map(|b| std::iter::repeat_n(b, b.repeat as usize)).filter_map(move |batch| match batch.sent(sql) {
        Some(text) => Some(Step::Send { batch, text }),
        None => batch.command.as_ref().and_then(ClientCommand::message).map(Step::Note),
    })
}

/// Runs `sql` again on `s` into `sink`, for what is made of its first result set: a pin, a full
/// export. It is cut into batches and run as a run of the user's is ([`steps`]), without the
/// notes, up to the first error or cancel, and no further than the batch whose result set
/// began: that one is what the re-run is for, and the batches after it do not run. The summary
/// is all its batches' together, with the error that stopped it, and cancelled when `ticket`
/// was cancelled before a batch.
pub(super) async fn rerun(s: &mut DriverSession, sql: &str, sink: &mut impl Sink, ticket: &Ticket) -> Summary {
    let batches = kvero_core::query::batches(s.engine(), sql);
    let mut total = Summary::default();
    for step in steps(sql, &batches) {
        let Step::Send { text, .. } = step else { continue };
        if ticket.cancelled() {
            total.cancelled = true;
            break;
        }
        let summary = s.run(&text, sink).await;
        add(&mut total, &summary);
        if summary.error.is_some() {
            total.error = summary.error;
            break;
        }
        if summary.cancelled || summary.result_sets > 0 {
            break;
        }
    }
    total
}

/// The tab a run works in and the run's ticket.
#[derive(Clone, Copy)]
pub(super) struct Ctx<'a> {
    pub tab: &'a Rc<Tab>,
    pub ticket: &'a Ticket,
}

impl Core {
    pub(super) async fn run_user(self: &Rc<Self>, tab: &Rc<Tab>, seat: &mut Seat, ticket: &Ticket, order: UserRun) {
        let ctx = Ctx { tab, ticket };
        if !start(ctx, order.run) {
            return;
        }
        let statements = match order.split {
            Split::Single { batches } => batches,
            Split::Batches => kvero_core::query::batches(tab.connection.borrow().engine, &order.sql),
        };
        // A relative range becomes fixed now, as the run starts, and the run's results keep it.
        let range = order.range.map(PlanRange::now);
        let kind = Kind::User { delivery: order.delivery };
        let plan = RunPlan { run: order.run, sql: order.sql, statements: Ok(statements), kind, source: Source::User, range, history: order.history };
        self.run_statements(ctx, seat, plan).await;
    }

    pub(super) async fn run_mcp(self: &Rc<Self>, tab: &Rc<Tab>, seat: &mut Seat, ticket: &Ticket, order: McpRun) {
        let ctx = Ctx { tab, ticket };
        if !start(ctx, order.run) {
            return;
        }
        // The statement check first: what it refuses never reaches a server.
        let dialect = tab.connection.borrow().engine;
        let statements = check::check_batches(dialect, &order.sql, order.purpose);
        // As for the user's runs: fixed now, and told, so the client learns what it ran with.
        // Only an engine with time ranges takes one, and only for what is to run.
        let range = order.range.filter(|_| dialect.has_time_range() && statements.is_ok()).map(PlanRange::now);
        let kind = Kind::Client { explain: order.purpose == Purpose::Explain };
        let plan = RunPlan { run: order.run, sql: order.sql, statements, kind, source: order.source, range, history: true };
        self.run_statements(ctx, seat, plan).await;
    }

    /// Carries out `plan` in the tab, from connecting its session to the run's end.
    pub(super) async fn run_statements(self: &Rc<Self>, ctx: Ctx<'_>, seat: &mut Seat, plan: RunPlan) {
        let Ctx { tab, ticket } = ctx;
        // The history keeps the range of the run's text as a whole until its blocks are sent,
        // so a run that fails to connect keeps one too.
        let whole = plan.range.map(|r| r.of(&plan.sql));
        let mut record = RunRecord::start(&tab.connection.borrow(), &plan.sql, plan.source).with_range(whole);
        // Told before connecting, so a run that fails to connect, or is cancelled meanwhile,
        // still says what it would have been sent with; each block tells its own if it differs.
        if let Some(r) = whole {
            tab.run_event(plan.run, RunEvent::Range(r));
        }
        let r = match &plan.statements {
            Err(why) => Err(Stop::Refused(why)),
            Ok(statements) => match self
                .on_session_state(tab, seat, ticket, async |s, state| {
                    // SQL Server's sessions for the client are not read-only on the server: only a
                    // login that is shown to do no more than read runs anything of the client's.
                    // Asked before each run, as its rights may have changed since the last one; a
                    // right it gets after the answer is missed by every batch of this run.
                    if matches!(plan.kind, Kind::Client { .. }) {
                        let rights = s.rights(self.rights_within).await;
                        // Cancelled meanwhile, whatever became of the question.
                        if ticket.cancelled() {
                            return Err(Stop::Cancelled);
                        }
                        match rights.map_err(Stop::Failed)? {
                            Rights::ReadOnly => {}
                            Rights::Writes => return Err(Stop::Refused(refusal::RIGHTS)),
                            // The user reads the reason in the tab: it can hold what the server
                            // said, which the client is not told.
                            Rights::Unknown { why, note } => {
                                let text = format!("Nothing ran: what the login can do could not be established ({note}).");
                                tab.run_event(plan.run, RunEvent::Message(Message::warning(text)));
                                return Err(Stop::Refused(why));
                            }
                        }
                    }
                    if let Some(text) = state.lost_note() {
                        tab.run_event(plan.run, RunEvent::Message(Message::warning(text)));
                    }
                    // Each block sets its own range ([`statements_of`]); a run without one sends
                    // none, whatever the session's last run sent.
                    s.set_timespan(None);
                    s.set_limits(self.session_limits()).await;
                    // A grid asks the schema for its columns' orders and type names; `--exec` only writes rows.
                    let schema = (!matches!(plan.kind, Kind::User { delivery: Delivery::Stream })).then(|| self.clone());
                    let mut sink = GridSink::new(tab.clone(), plan.run, ticket.clone(), self.limits(tab, &plan.kind), schema);
                    let r = statements_of(ctx, s, &mut state.told, &plan, statements, &mut sink, &mut record).await;
                    // Between the user's statements again: what only this session sees.
                    sink.read_in_transaction(s).await;
                    // What the sink held back goes out before the run's end.
                    drop(sink);
                    r.map_err(Stop::Failed)
                })
                .await
            {
                Ok(r) => r,
                Err(Halt::Cancelled) => Err(Stop::Cancelled),
                Err(Halt::Failed(e)) => Err(Stop::Failed(e)),
            },
        };
        let (summary, recorded) = match r {
            Err(Stop::Refused(why)) => {
                tab.run_event(plan.run, RunEvent::McpRefused(why));
                (record.end(), false)
            }
            Err(Stop::Cancelled) => {
                record.total.cancelled = true;
                (record.end(), false)
            }
            r => {
                if let Err(Stop::Failed(e)) = r {
                    record.total.error = Some(e);
                }
                if plan.history { record.record(&self.history) } else { (record.end(), false) }
            }
        };
        tab.run_event(plan.run, RunEvent::Done { summary, recorded });
    }

    /// The limits of a run's output, read from the settings as the run starts on its session.
    fn limits(&self, tab: &Tab, kind: &Kind) -> GridLimits {
        let settings = self.settings.borrow();
        let page = u64::from(settings.row_page.max(1));
        let timeout = self.paused_timeout.or(settings.paused_timeout());
        match kind {
            Kind::User { delivery } => {
                let grid = *delivery == Delivery::Grid;
                GridLimits { page, budget: grid.then(|| settings.memory_budget_bytes()), timeout, page_end: PageEnd::Pause }
            }
            Kind::Client { .. } => {
                // A paused read-only transaction holds a snapshot open (and on PostgreSQL holds
                // back vacuum): on prod it goes after a minute (PLAN-MCP section 6).
                let prod = tab.connection.borrow().env == Some(Env::Prod);
                let timeout = if prod { Some(timeout.map_or(MCP_PROD_PAUSE, |t| t.min(MCP_PROD_PAUSE))) } else { timeout };
                GridLimits { page, budget: Some(settings.memory_budget_bytes()), timeout, page_end: PageEnd::NextStatement }
            }
        }
    }
}

/// Says that the run started, and whether it goes on. A run cancelled while it waited for the
/// tab ends there: nothing of it reaches the server or the history.
fn start(ctx: Ctx<'_>, run: RunId) -> bool {
    ctx.tab.run_event(run, RunEvent::Started);
    if ctx.ticket.cancelled() {
        let summary = Summary { cancelled: true, ..Summary::default() };
        ctx.tab.run_event(run, RunEvent::Done { summary, recorded: false });
        return false;
    }
    true
}

/// The statements of a run, in order. It stops at the first error and at a cancel. It also
/// stops where the session ended after a statement (it was lost, or given up when its state was
/// not known, also for a cancel the server did not answer): the statements after it do not run,
/// and that one's end says so, or the run would look complete.
///
/// A mysql client command among them runs as the app carries it out ([`ClientCommand`]): `\u
/// db` as the `USE` it sends, a statement like any other; one that sends nothing as a message
/// that says so, and no statement; and `\q` ends the run there, with a message.
async fn statements_of(
    ctx: Ctx<'_>,
    s: &mut DriverSession,
    told: &mut Told,
    plan: &RunPlan,
    statements: &[Batch],
    sink: &mut GridSink,
    record: &mut RunRecord<'_>,
) -> Result<(), DbError> {
    let count = steps(&plan.sql, statements).filter(|s| matches!(s, Step::Send { .. })).count();
    let mut index = 0;
    // The range told last, at first the run's as a whole ([`Core::run_statements`]): a block
    // sent with another one tells its own first.
    let mut told_range = plan.range.map(|p| p.of(&plan.sql));
    for step in steps(&plan.sql, statements) {
        if ctx.ticket.cancelled() {
            record.total.cancelled = true;
            return Ok(());
        }
        let (batch, text) = match step {
            Step::Send { batch, text } => (batch, text),
            Step::Note(text) => {
                ctx.tab.run_event(plan.run, RunEvent::Message(Message::warning(text)));
                continue;
            }
        };
        // Each block of the run takes its own time range: none for one that filters on its own
        // time under the tab's range, the tab's or the given one for the others.
        if let Some(p) = &plan.range {
            let r = p.of(&text);
            s.set_timespan(r.sent);
            record.sent_with(r);
            if told_range != Some(r) {
                ctx.tab.run_event(plan.run, RunEvent::Range(r));
                told_range = Some(r);
            }
        }
        let range = &batch.sql;
        ctx.tab.run_event(plan.run, RunEvent::StatementStarted { index, range: range.clone() });
        let last = index + 1 == count;
        sink.next_statement(last);
        let mut summary = statement(ctx, s, plan, &text, sink).await;
        if let Some(e) = summary.error.as_mut()
            && let Some(p) = e.position
        {
            // Into the text as written: what was left out of the text sent comes back in.
            e.position = Some(match p {
                SqlPosition::Offset(at) => SqlPosition::Offset(batch.original(at)),
                SqlPosition::Line(_) => p.shifted(range.start, line_of(&plan.sql, range.start)),
            });
        }
        record.add(&summary);
        told.transaction(ctx.tab, s.transaction());
        told.place(ctx.tab, s.info());
        if summary.error.is_none() && !summary.cancelled && !s.is_alive() && !last {
            let why = "the session ended after this statement; the statements after it did not run";
            summary.error = Some(DbError::new(Stage::Disconnected, why));
        }
        let error = summary.error.clone();
        let cancelled = summary.cancelled;
        ctx.tab.run_event(plan.run, RunEvent::StatementDone { index, summary });
        index += 1;
        if let Some(e) = error {
            return Err(e);
        }
        if cancelled || !s.is_alive() {
            return Ok(());
        }
    }
    Ok(())
}

/// One statement of the run: a batch of the user's as it is, or one of the client's in a
/// read-only transaction of its own.
async fn statement(ctx: Ctx<'_>, s: &mut DriverSession, plan: &RunPlan, text: &str, sink: &mut GridSink) -> Summary {
    match plan.kind {
        Kind::User { .. } => s.run(text, sink).await,
        Kind::Client { explain } => client_statement(ctx, s, text, explain, sink).await,
    }
}

/// Sends `stmt`, one statement of the MCP client's, to the server: the prepare that proves it
/// single ([`DriverSession::prove_single`]), then `work` with it (its run, its plan), all inside
/// the read-only transaction that is rolled back ([`DriverSession::read_only`]).
///
/// This is where the rule holds that everything sent for a statement of the client's runs inside
/// the read-only transaction, its prepare included, as planning it can evaluate functions, for a
/// run and for its estimate alike. A refused prepare ends the transaction as any error does. The one
/// thing sent outside is `check_sql`'s prepare ([`DriverSession::check`]): it only describes the
/// result, and is also asked for the writes the client proposes for the user to run.
///
/// `stopped` is looked at after the BEGIN and after the prepare, as a cancel that comes then finds
/// no run of the statement to stop; `None` when it stopped there, before the statement ran.
pub(super) async fn read_only_statement<T>(
    s: &mut DriverSession,
    stmt: &str,
    stopped: impl Fn() -> bool,
    work: impl AsyncFnOnce(&mut DriverSession) -> Result<T, DbError>,
) -> Result<Option<T>, DbError> {
    s.read_only(async |s| {
        if stopped() {
            return Ok(None);
        }
        s.prove_single(stmt).await?;
        if stopped() {
            return Ok(None);
        }
        work(s).await.map(Some)
    })
    .await
}

/// One statement of the client's, in a read-only transaction of its own that is rolled back.
/// One transaction per statement: stopping an earlier statement's result at its first page
/// cancels it on the server, which in PostgreSQL ends the transaction it is in.
async fn client_statement(ctx: Ctx<'_>, s: &mut DriverSession, text: &str, explain: bool, sink: &mut GridSink) -> Summary {
    let cancelled = || ctx.ticket.cancelled();
    // How the statement's run ended; `None` when it was cancelled before it ran: the statement
    // must not start after a cancel.
    let ran = read_only_statement(s, text, cancelled, async |s| {
        if !explain {
            return Ok(s.run_mcp(text, sink).await);
        }
        // The plan's rows go to the tab's grid too, so the user sees the whole plan the client
        // gets a part of.
        let (summary, plan) = s.explain(text, sink).await;
        // A cancelled explain is answered as cancelled: its plan may be cut short, and an
        // error that came of the cancel is not the statement's.
        if !cancelled() {
            ctx.tab.run_event(sink.run(), RunEvent::Explained(plan.clone()));
        }
        plan.map(|_| summary)
    })
    .await;
    match ran {
        Ok(Some(summary)) if !(explain && cancelled()) => summary,
        Err(e) if !cancelled() => Summary { error: Some(e), ..Summary::default() },
        // Stopped before it ran, or an explain stopped on the way: by the user, so not an error.
        _ => Summary { cancelled: true, ..Summary::default() },
    }
}

fn line_of(text: &str, offset: usize) -> u32 {
    1 + text.as_bytes()[..offset.min(text.len())].iter().filter(|&&b| b == b'\n').count() as u32
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};

    use rusqlite::Connection;

    use super::{line_of, read_only_statement};
    use crate::session::{DriverSession, TxState};
    use crate::sqlite::{OpenMode, SqliteSession};

    /// A file with an empty table `t`, and a session on it that opens and ends a transaction
    /// around each statement of the client's as a server's session does. `BEGIN IMMEDIATE`
    /// takes the file's write lock at once, so [`held`] can tell from outside whether the
    /// transaction is open.
    async fn session(dir: &Path) -> (PathBuf, DriverSession) {
        let path = dir.join("t.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE t (x INTEGER)").unwrap();
        let s = SqliteSession::open(path.clone(), OpenMode::Existing).await.unwrap().with_read_only_tx("BEGIN IMMEDIATE", "ROLLBACK");
        (path, DriverSession::Sqlite(s))
    }

    /// Whether a transaction holds the write lock of the file at `path`: another connection,
    /// which does not wait for it, cannot take it.
    fn held(path: &Path) -> bool {
        let other = Connection::open(path).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        match other.execute_batch("BEGIN IMMEDIATE") {
            Ok(()) => {
                other.execute_batch("ROLLBACK").unwrap();
                false
            }
            Err(e) => {
                assert_eq!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy), "{e}");
                true
            }
        }
    }

    /// B28: a statement of the client's that is stopped after the BEGIN, or after the prepare,
    /// is not run, and the transaction is ended all the same; so is one whose prepare is
    /// refused. The session is left as it was, not given up. The cancel is played by `stopped`,
    /// which says yes from its `stop_at`th look on, so no timing is involved. Each look is made
    /// inside the transaction, and the prepare comes between the two: a statement the prepare
    /// refuses (`nowhere` is no table) is not prepared when stopped at the first look.
    #[tokio::test(flavor = "current_thread")]
    async fn a_statement_stopped_before_it_runs_is_rolled_back_unrun() {
        const GOOD: &str = "SELECT x FROM t";
        const REFUSED: &str = "SELECT x FROM nowhere";
        // The statement, the look that stops it, whether it ends in the prepare's error, and
        // the looks made.
        for (stmt, stop_at, refused, looks_made) in [(GOOD, 1, false, 1), (GOOD, 2, false, 2), (REFUSED, 1, false, 1), (REFUSED, 2, true, 1)] {
            let case = format!("{stmt:?} stopped at look {stop_at}");
            let dir = tempfile::tempdir().unwrap();
            let (path, mut s) = session(dir.path()).await;
            let looks = RefCell::new(Vec::new());
            let stopped = || {
                looks.borrow_mut().push(held(&path));
                looks.borrow().len() >= stop_at
            };
            let ran = Cell::new(false);
            let r = read_only_statement(&mut s, stmt, stopped, async |_| {
                ran.set(true);
                Ok(())
            })
            .await;
            match r {
                Err(e) if refused => assert!(e.message.contains("nowhere"), "{case}: {e:?}"),
                Ok(None) if !refused => {}
                other => panic!("{case}: {other:?}"),
            }
            assert!(!ran.get(), "{case}: the statement ran");
            assert_eq!(*looks.borrow(), vec![true; looks_made], "{case}: each look is inside the transaction, and none comes after the stop");
            assert!(!held(&path), "{case}: the transaction is ended");
            assert_eq!(s.transaction(), TxState::Idle, "{case}");
            assert!(s.is_alive(), "{case}: the session is kept");
        }
    }

    /// Against the test above: not stopped, the statement runs inside the transaction (its
    /// write is there while it runs), and the transaction is rolled back after it.
    #[tokio::test(flavor = "current_thread")]
    async fn a_statement_not_stopped_runs_inside_the_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let (path, mut s) = session(dir.path()).await;
        let looks = Cell::new(0);
        let stopped = || {
            looks.set(looks.get() + 1);
            false
        };
        let r = read_only_statement(&mut s, "INSERT INTO t VALUES (1)", stopped, async |s| {
            s.quiet("INSERT INTO t VALUES (1)").await?;
            Ok(s.transaction())
        })
        .await;
        assert!(matches!(r, Ok(Some(TxState::Open))), "{r:?}");
        assert_eq!(looks.get(), 2, "one look after the BEGIN, one after the prepare");
        assert!(!held(&path));
        let rows: i64 = Connection::open(&path).unwrap().query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "the write was rolled back");
    }

    #[test]
    fn lines_count_from_one() {
        assert_eq!(line_of("a\nb\nc", 0), 1);
        assert_eq!(line_of("a\nb\nc", 2), 2);
        assert_eq!(line_of("a\nb\nc", 4), 3);
        assert_eq!(line_of("a", 99), 1);
    }
}

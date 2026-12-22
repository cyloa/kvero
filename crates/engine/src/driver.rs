//! The interface every database driver implements, and the one place a run is timed, counted and
//! ended.
//!
//! [`Driver`] has what each engine must say for itself (run a batch, check a statement, its
//! state) and, with defaults, what only some engines do differently (prove a statement single,
//! run one for the MCP client, explain it, read collations, check the login's rights). A new
//! capability is then a method here and an override in the one driver that has it. What every
//! session keeps alike (its cancel handle, the watch on it, whether it is gone) is its [`Shell`],
//! which the defaults read.
//!
//! A driver's run writes into a [`Tally`], not into the sink itself: the tally passes everything
//! on and counts the result sets, the rows and the rows affected as they go by, so the summary
//! says what reached the sink and nothing else. [`counted`] (and [`quiet`], for the engine's own
//! statements) times a run, hands the driver its tally, calls [`Sink::done`] exactly once, also
//! after an error, and returns the [`Summary`]; the drivers never build one. [`explained`] runs
//! a plan that way and reads it from what the run passed on, with the reader of the driver
//! whose statement it was ([`Driver::read_plan`]).
//!
//! It also watches every run for a cancel the server does not answer ([`Stall`]): such a run ends
//! where it is, as cancelled, and its session is given up, so the next run connects again. Every
//! job that runs SQL on a session (a user's or the client's run, a pin, a refresh, an export, the
//! engine's own statements) passes here, and so has the rule.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kvero_core::assist::refusal;
use kvero_core::assist::shape::PlanStep;
use kvero_core::driver::{AbsoluteRange, CancelHandle, Column, DbError, Engine, Flow, FromSchema, Message, RunNote, Sink, Stage, Summary};
use kvero_core::result::Chunk;

use crate::cancel::{Stall, Watching};
use crate::history::Source;
use crate::session::{SessionInfo, SessionLimits, TxState};

/// An open database session of one engine.
///
/// The engine drives these futures on its single-threaded runtime and dispatches over the
/// drivers with an enum ([`crate::session::DriverSession`]), never through `dyn`, so they need
/// not be `Send`; that is why the lint about `async fn` in public traits is allowed.
#[allow(async_fn_in_trait)]
pub trait Driver {
    /// The server kind, which is also the SQL family the session's text is cut and lexed as.
    const ENGINE: Engine;

    /// What the session keeps besides its client: its cancel handle, the watch on it, and
    /// whether it is gone.
    fn shell(&self) -> &Shell;
    /// [`Driver::shell`], to give the session up or take in its errors.
    fn shell_mut(&mut self) -> &mut Shell;
    /// Runs one batch; its output goes to `out` in order. The run's end is [`counted`]'s to
    /// report.
    async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError>;
    /// The result columns of `sql`, prepared and never run (`check_sql`): PostgreSQL's Parse,
    /// MySQL's `COM_STMT_PREPARE`, SQL Server's `sp_describe_first_result_set`, SQLite's
    /// prepare.
    async fn check(&mut self, sql: &str) -> Result<Vec<Column>, DbError>;
    /// The transaction state after the last run.
    fn transaction(&self) -> TxState;
    /// What the status bar shows about the session.
    fn info(&self) -> SessionInfo;

    /// A handle that interrupts the running batch from outside, from any thread.
    fn cancel_handle(&self) -> CancelHandle {
        self.shell().cancel()
    }

    /// What notices a cancel the server does not answer: every cancel sent through
    /// [`Driver::cancel_handle`] arms it ([`Stall::handle`]). `None` where a cancel is carried
    /// out in this process, which always answers (SQLite, Azure Monitor Logs).
    fn stall(&self) -> Option<&Arc<Stall>> {
        self.shell().stall()
    }

    /// False once the connection to the server is known to be gone, or the session was given
    /// up; the next run reconnects. A driver that can see more (a connection the server closed
    /// while the session was idle) says so besides.
    fn is_alive(&self) -> bool {
        !self.shell().gone()
    }

    /// Gives the session up, so the next run connects again: its state is not known.
    fn give_up(&mut self) {
        self.shell_mut().give_up();
    }

    /// Lets the server confirm that `sql` is one statement before it runs for the client
    /// (PLAN-MCP section 7). PostgreSQL and MySQL prepare it, which refuses more than one;
    /// SQLite's prepare refuses a tail when the statement runs, and SQL Server has no such mode.
    async fn prove_single(&mut self, _sql: &str) -> Result<(), DbError> {
        Ok(())
    }

    /// Runs one statement of the client's, the way that keeps it one statement: MySQL as a
    /// prepared statement, the others as usual after [`Driver::prove_single`].
    async fn run_mcp(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
        self.run(sql, out).await
    }

    /// Runs the estimated plan of `stmt`, a statement the server has proven single, into `out`:
    /// each driver with plans sends its own plan statement, whose rows its
    /// [`Driver::read_plan`] reads. An engine without plans (Azure Monitor Logs) says so and
    /// sends nothing.
    async fn explain(&mut self, _stmt: &str, _out: &mut Tally<'_>) -> Result<(), DbError> {
        Err(DbError::new(Stage::Driver, crate::plan::no_plans(Self::ENGINE)))
    }

    /// The plan in the rows [`Driver::explain`] returned, each cell as text, reduced to its
    /// allowed fields ([`crate::plan`]); or why it could not be read.
    fn read_plan(_rows: &[Vec<Option<String>>]) -> Result<Vec<PlanStep>, &'static str> {
        Err(crate::plan::NO_PLANS)
    }

    /// The fixed time range the session's next runs are sent with, where the engine has one
    /// ([`Engine::has_time_range`]; `None`: "set in query"). Every job that runs a query of the
    /// user's on such a session sets it first: a run, a pin, a full export. The other engines
    /// have none, and ignore it.
    fn set_timespan(&mut self, _timespan: Option<AbsoluteRange>) {}

    /// The limits the session's next runs keep to, from the settings as they are now: a session
    /// opened before they changed takes them in here. MySQL tells its server, Azure Monitor Logs
    /// reads its answers by them; the other engines have nothing to keep to, and ignore them. A
    /// job looks at its cancel after this, as a cancel may have ended the statement sent here.
    async fn set_limits(&mut self, _limits: SessionLimits) {}

    /// Whether a batch's answer is read whole before its rows are handed over, and says only
    /// at its end, after every result set, whether it is complete ([`Tally::incomplete`]):
    /// Azure Monitor Logs. A sink that keeps only the first result set then reads on past the
    /// others, which costs the server nothing more, to hear it.
    fn answers_whole(&self) -> bool {
        false
    }

    /// The statements that open and end the transaction a statement of the client's runs in:
    /// read-only where the server has such a mode, else (SQL Server) one that is rolled back.
    /// None where the session itself is read-only (SQLite).
    fn read_only_tx(&self) -> Option<(&'static str, &'static str)> {
        None
    }

    /// The session settings that keep the schema session's waits short (see
    /// [`crate::session::DriverSession::limit_waits`]); none where there is nothing to wait on.
    fn wait_limits(&self) -> &'static [&'static str] {
        &[]
    }

    /// What the schema says of `columns`, a result's columns from a session of the same
    /// connection, where their metadata does not ([`Column::schema_source`]): an enum's order,
    /// a MySQL column's collation, a SQL Server alias type's name. One per column, nothing for
    /// a column without a source, or whose source the schema does not know (any more). Asked
    /// on the connection's schema session, never on the one the result came from, so nothing
    /// reaches a tab's transaction; it reads the catalog alone.
    async fn schema_of(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        Ok(vec![FromSchema::default(); columns.len()])
    }

    /// What only this session can say of `columns`, a result's columns from it: what its own
    /// transaction made and has not committed, which [`Driver::schema_of`] on another session
    /// cannot see (a PostgreSQL enum type made in it). Asked on the session the result came from,
    /// after the run, while it is in a transaction that has not failed; a driver answers only
    /// what it can read without changing or aborting that transaction, and an error means the
    /// transaction could not be kept as it was. One per column; the default reads nothing.
    async fn schema_in_transaction(&mut self, columns: &[Column]) -> Result<Vec<FromSchema>, DbError> {
        Ok(vec![FromSchema::default(); columns.len()])
    }

    /// For a session that runs the client's SQL, asked before each of its runs: what its login can
    /// do now, told within `within`. Only SQL Server's sessions for the client are not read-only
    /// on the server, so only it has to ask; the others send nothing. An error when the question
    /// was cancelled, the connection lost, or somebody else's lock in the way.
    async fn rights(&mut self, _within: Duration) -> Result<Rights, DbError> {
        Ok(Rights::ReadOnly)
    }

    /// Work of the driver's own after the run's end was reported, which neither holds that end
    /// up nor counts in the run's time (PostgreSQL asks how `money` is written once a statement
    /// may have changed it).
    async fn after_run(&mut self) {}

    /// Copies rows into a table with `sql`, a `COPY … FROM STDIN` in its text format, whose data
    /// `copy` gives (PLAN-UPLOAD section 3): only PostgreSQL has it, and its upload goes this way.
    async fn copy_in(&mut self, _sql: &str, _copy: &mut CopyIn<'_>, _out: &mut Tally<'_>) -> Result<(), DbError> {
        Err(DbError::new(Stage::Driver, format!("{} has no COPY", Self::ENGINE.label())))
    }

    /// Loads rows into `table` with the bulk load of TDS, the rows from `load` (PLAN-UPLOAD U5):
    /// only SQL Server has it, and its upload goes this way into its staging table, whose first
    /// column takes the row's number and each other one value. Rows that stop coming before
    /// [`LoadData::End`] end the load with those sent, as cancelled.
    async fn load_in(&mut self, _table: &str, _load: &mut LoadIn<'_>, _out: &mut Tally<'_>) -> Result<(), DbError> {
        Err(DbError::new(Stage::Driver, format!("{} has no bulk load", Self::ENGINE.label())))
    }
}

/// What the login of a session that runs the client's SQL can do ([`Driver::rights`]), and with it
/// what of the client's runs ([`Rights::refuse`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Rights {
    /// Nothing but read, as far as the check looks.
    ReadOnly,
    /// It holds a right that changes something.
    Writes,
    /// All that the check is told of only reads, but a Microsoft Entra login may have more through
    /// a group, which it is not told of. `note` is as for `Unknown`.
    Grouped { note: String },
    /// Neither is established: `why` is what the client is told ([`kvero_core::assist::refusal`]),
    /// and `note` what the user can read of it, which may hold the server's own words.
    Unknown { why: &'static str, note: String },
}

impl Rights {
    /// Why a run of the client's that came by `source` does not run with these rights, if it does
    /// not: what the client is told, and what the user can read of it where there is more to say.
    ///
    /// [`Rights::Grouped`] is for the user to decide, run by run: only what they approved on its
    /// card, which says that the login may write, or edited and ran themselves goes on. A grant
    /// does not cover it, and the app gives none there.
    pub fn refuse(self, source: Source) -> Option<(&'static str, Option<String>)> {
        match self {
            Rights::ReadOnly => None,
            Rights::Grouped { .. } if matches!(source, Source::McpApproved | Source::McpEdited) => None,
            Rights::Grouped { note } => Some((refusal::RIGHTS_UNKNOWN, Some(note))),
            Rights::Writes => Some((refusal::RIGHTS, None)),
            Rights::Unknown { why, note } => Some((why, Some(note))),
        }
    }
}

/// What [`Driver::load_in`] sends, piece by piece.
#[derive(Debug)]
pub enum LoadData {
    /// Rows numbered from `first` on, each value for its column.
    Rows { first: u64, rows: Vec<Vec<kvero_core::upload::Loaded>> },
    /// All rows are sent.
    End,
}

/// The data of a [`Driver::load_in`].
pub struct LoadIn<'a> {
    pub data: &'a mut tokio::sync::mpsc::Receiver<LoadData>,
}

/// What [`Driver::copy_in`] sends, piece by piece.
#[derive(Debug)]
pub enum CopyData {
    /// Rows in `COPY`'s text format, each ended by a line feed.
    Rows(Vec<u8>),
    /// All rows are sent: the copy is completed. A channel that closes without this aborts the
    /// copy, and nothing of it is kept.
    End,
}

/// The data of a [`Driver::copy_in`] and where the server refused it.
pub struct CopyIn<'a> {
    pub data: &'a mut tokio::sync::mpsc::Receiver<CopyData>,
    /// The line of the data the server refused (1 for the first) and the column, as it said
    /// them, when it said them.
    pub refused_at: Option<(u64, Option<String>)>,
}

/// What a [`counted`] run carries out.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Work<'a> {
    /// A batch ([`Driver::run`]).
    Run(&'a str),
    /// A statement of the MCP client's ([`Driver::run_mcp`]).
    Mcp(&'a str),
    /// The estimated plan of a statement ([`Driver::explain`]).
    Explain(&'a str),
}

/// Runs `work` on `driver` into `out`: times it, counts what reaches `out` through a [`Tally`],
/// watches it for a cancel the server does not answer, and ends it with exactly one
/// [`Sink::done`], also after an error. Returns how it ended.
pub(crate) async fn counted<D: Driver>(driver: &mut D, work: Work<'_>, out: &mut dyn Sink) -> Summary {
    timed(driver, out, async |d: &mut D, tally: &mut Tally<'_>| match work {
        Work::Run(sql) => d.run(sql, tally).await,
        Work::Mcp(sql) => d.run_mcp(sql, tally).await,
        Work::Explain(stmt) => d.explain(stmt, tally).await,
    })
    .await
}

/// Runs the estimated plan of `stmt` on `driver` as [`counted`] runs a batch, its output into
/// `out` and kept on the way ([`crate::plan::PlanTee`]), and reads the plan from what was kept
/// ([`Driver::read_plan`]). How the run ended, and the plan: the run's error, if it failed.
pub(crate) async fn explained<D: Driver>(driver: &mut D, stmt: &str, out: &mut dyn Sink) -> (Summary, Result<Vec<PlanStep>, DbError>) {
    let mut tee = crate::plan::PlanTee::new(out);
    let summary = counted(driver, Work::Explain(stmt), &mut tee).await;
    let plan = if let Some(e) = &summary.error {
        Err(e.clone())
    } else if summary.cancelled {
        Err(DbError::new(Stage::Query, "the plan was cancelled"))
    } else if tee.truncated() {
        Err(DbError::new(Stage::Driver, "the plan is larger than the limit Kvero keeps"))
    } else {
        D::read_plan(tee.kept()).map_err(|m| DbError::new(Stage::Driver, m))
    };
    (summary, plan)
}

/// Runs a statement of the engine's own on `driver` and drops what it returns. A statement that
/// was cancelled, or skipped for a cancel, is an error: what follows it (a statement in the
/// read-only transaction it opens, the session's state after its ROLLBACK) counts on it.
///
/// It runs as [`counted`] runs a batch. It does not go through [`counted`] itself, as the drivers
/// that explain with statements of their own call it from [`Driver::explain`].
pub(crate) async fn quiet<D: Driver>(driver: &mut D, sql: &str) -> Result<(), DbError> {
    let summary = timed(driver, &mut Quiet, async |d: &mut D, tally: &mut Tally<'_>| d.run(sql, tally).await).await;
    match summary.error {
        Some(e) => Err(e),
        None if summary.cancelled => Err(DbError::new(Stage::Query, format!("{} was cancelled", statement_kind(sql)))),
        None => Ok(()),
    }
}

/// A statement as an error may name it: by its first word alone (`INSERT`, `ROLLBACK`). The
/// statement itself can hold rows (an upload's `INSERT`), which no error carries.
pub(crate) fn statement_kind(sql: &str) -> String {
    let word: String = sql.trim_start().chars().take_while(|c| c.is_ascii_alphabetic() || *c == '_').take(20).collect();
    if word.is_empty() { "The statement".to_string() } else { word.to_ascii_uppercase() }
}

/// Runs [`Driver::load_in`] on `driver` as [`copied`] runs a copy.
pub(crate) async fn loaded<D: Driver>(driver: &mut D, table: &str, load: &mut LoadIn<'_>, out: &mut dyn Sink) -> Summary {
    timed(driver, out, async |d: &mut D, tally: &mut Tally<'_>| d.load_in(table, load, tally).await).await
}

/// Runs [`Driver::copy_in`] on `driver` as [`counted`] runs a batch: timed, watched for a cancel
/// the server does not answer, and ended with one [`Sink::done`].
pub(crate) async fn copied<D: Driver>(driver: &mut D, sql: &str, copy: &mut CopyIn<'_>, out: &mut dyn Sink) -> Summary {
    timed(driver, out, async |d: &mut D, tally: &mut Tally<'_>| d.copy_in(sql, copy, tally).await).await
}

/// What [`counted`] and [`quiet`] do around a run: `work` on `driver` into `out`, timed, counted,
/// watched, ended once, and then the driver's own work after the run.
///
/// Once the run has been cancelled and the server has said nothing of it for the watch's wait,
/// the run ends where it is ([`unanswered`]). So does the driver's work after it, which has no
/// run to say so in: the session is given up all the same.
async fn timed<D: Driver>(driver: &mut D, out: &mut dyn Sink, work: impl AsyncFnOnce(&mut D, &mut Tally<'_>) -> Result<(), DbError>) -> Summary {
    let start = Instant::now();
    let stall = driver.stall().cloned();
    // A driver's own statement inside a run (an explain's session setting) is watched as part of
    // that run.
    let watching = stall.as_deref().and_then(Stall::begin);
    let mut tally = Tally::new(out, stall.clone());
    let answered = until_unanswered(watching.as_ref(), work(driver, &mut tally)).await;
    let given_up = answered.is_none();
    let r = answered.unwrap_or_else(|| {
        unanswered(driver, &mut tally, watching.as_ref());
        Ok(())
    });
    let summary = tally.done(start.elapsed(), r);
    if !given_up && until_unanswered(watching.as_ref(), driver.after_run()).await.is_none() {
        driver.give_up();
    }
    summary
}

/// `work`'s output, or `None` once the run of `watching` has been cancelled and the server has
/// said nothing of it for the watch's wait: `work` is dropped where it is.
async fn until_unanswered<T>(watching: Option<&Watching<'_>>, work: impl Future<Output = T>) -> Option<T> {
    let Some(watching) = watching else { return Some(work.await) };
    tokio::select! {
        out = work => Some(out),
        () = watching.unanswered() => None,
    }
}

/// Ends a run whose cancel the server did not answer: as cancelled, with what of it reached the
/// sink, and with its session given up, as nobody knows what state it is in. The next run
/// connects again.
fn unanswered<D: Driver>(driver: &mut D, tally: &mut Tally<'_>, watching: Option<&Watching<'_>>) {
    driver.give_up();
    tally.cancelled();
    let secs = watching.map_or(Duration::ZERO, Watching::wait).as_secs();
    tally.message(Message::warning(format!("The server did not answer the cancel within {secs} s, so the session was closed; the next run connects again.")));
}

/// A sink that drops everything, for the engine's own statements, and for a plan that no grid
/// shows (the estimate of a run).
pub(crate) struct Quiet;

impl Sink for Quiet {
    fn columns(&mut self, _: &[Column]) {}
    fn rows(&mut self, _: Chunk) -> Flow {
        Flow::Continue
    }
    fn message(&mut self, _: Message) {}
}

/// The sink of one run as a driver sees it: everything goes on to the real sink, and the result
/// sets, the rows and the rows affected are counted on the way. A row counts once its chunk has
/// been handed over, so the count is what reached the sink: rows a driver read but dropped (for a
/// cancel, or an error that ended the result) are not in it (B8). Only [`counted`] ends the run.
pub struct Tally<'a> {
    out: &'a mut dyn Sink,
    /// The session's watch on its cancels, which hears what the server sends.
    stall: Option<Arc<Stall>>,
    result_sets: u32,
    rows: u64,
    rows_affected: Option<u64>,
    cancelled: bool,
    /// The warning that said the server sent only a part of the result ([`Tally::incomplete`]).
    incomplete: Option<String>,
}

impl<'a> Tally<'a> {
    fn new(out: &'a mut dyn Sink, stall: Option<Arc<Stall>>) -> Tally<'a> {
        Tally { out, stall, result_sets: 0, rows: 0, rows_affected: None, cancelled: false, incomplete: None }
    }

    /// A new result set starts with these columns.
    pub fn columns(&mut self, cols: &[Column]) {
        self.result_sets += 1;
        self.out.columns(cols);
    }

    /// Rows of the current result set; the sink's answer applies backpressure.
    pub fn rows(&mut self, chunk: Chunk) -> Flow {
        self.rows += chunk.rows() as u64;
        self.out.rows(chunk)
    }

    /// `PRINT`, `NOTICE`, warnings, "n rows affected" (which add up).
    pub fn message(&mut self, m: Message) {
        if let Some(n) = m.rows_affected {
            self.rows_affected = Some(self.rows_affected.unwrap_or(0) + n);
        }
        self.out.message(m);
    }

    /// The warning `m` that the server sent only a part of the result, though the batch did not
    /// fail: it goes to the sink as any message, and the summary keeps it
    /// ([`Summary::incomplete`]), so that an export or a pin keeps what it had.
    pub fn incomplete(&mut self, m: Message) {
        self.incomplete.get_or_insert_with(|| m.text.clone());
        self.message(m);
    }

    /// What the driver says of the batch besides its rows and messages (see [`Sink::note`]).
    pub fn note(&mut self, note: RunNote) {
        self.out.note(note);
    }

    /// The server sent something of the run, also what the driver drops after a cancel: the run
    /// is not stalled, and once cancelled its wait for an answer starts again ([`Stall::heard`]).
    pub fn heard(&self) {
        if let Some(stall) = &self.stall {
            stall.heard();
        }
    }

    /// The run was cancelled, by the user or because the sink stopped it.
    pub fn cancelled(&mut self) {
        self.cancelled = true;
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    /// Ends the run with its summary, which the sink hears and may correct.
    fn done(self, elapsed: Duration, result: Result<(), DbError>) -> Summary {
        let mut summary = Summary {
            elapsed,
            result_sets: self.result_sets,
            rows: self.rows,
            rows_affected: self.rows_affected,
            cancelled: self.cancelled,
            error: result.err(),
            incomplete: self.incomplete,
        };
        self.out.done(&mut summary);
        summary
    }
}

/// What every driver's session keeps besides its client: whether the session is gone, and its
/// cancel handle, with the watch on it ([`Stall`]) where the cancel goes to a server. A separate
/// field from the client, so that a driver can say the session is gone while a response borrows
/// its client.
pub(crate) struct Shell {
    /// The connection is known to be gone, or the session was given up: the next run connects
    /// again.
    gone: bool,
    cancel: CancelHandle,
    /// `None` where the cancel is carried out in this process, which always answers.
    stall: Option<Arc<Stall>>,
}

impl Shell {
    /// The shell of a session whose driver cancels its run with `cancel` on the server, which
    /// may never answer: the cancel arms a watch on the run ([`Stall`]).
    pub(crate) fn network(cancel: CancelHandle) -> Shell {
        Shell::watched(cancel, Arc::new(Stall::default()))
    }

    /// [`Shell::network`] with the watch `stall`.
    fn watched(cancel: CancelHandle, stall: Arc<Stall>) -> Shell {
        Shell { gone: false, cancel: stall.handle(cancel), stall: Some(stall) }
    }

    /// The shell of a session whose driver carries its cancel out in this process (an
    /// interrupt, a request dropped), which nothing has to watch.
    pub(crate) fn local(cancel: CancelHandle) -> Shell {
        Shell { gone: false, cancel, stall: None }
    }

    /// The session's cancel handle, which arms the watch ([`Driver::cancel_handle`]).
    pub(crate) fn cancel(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// See [`Driver::stall`].
    pub(crate) fn stall(&self) -> Option<&Arc<Stall>> {
        self.stall.as_ref()
    }

    /// An error of the session's, passed on. One that says the connection is gone gives the
    /// session up.
    pub(crate) fn error(&mut self, e: DbError) -> DbError {
        if e.stage == Stage::Disconnected {
            self.gone = true;
        }
        e
    }

    /// See [`Driver::give_up`].
    pub(crate) fn give_up(&mut self) {
        self.gone = true;
    }

    /// Whether the session was given up, or its connection is known to be gone.
    pub(crate) fn gone(&self) -> bool {
        self.gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::ResultWriter;
    use kvero_core::driver::{ColumnKind, Engine, MessageLevel};
    use kvero_core::result::ChunkBuilder;

    /// Only a login that is shown to read runs whatever comes. One that may be in a group runs what
    /// the user let run by itself; a login that writes, or of which nothing is established, runs
    /// nothing, also when the user approved it.
    #[test]
    fn what_the_user_approves_runs_on_a_login_that_may_be_in_a_group() {
        let approved = [Source::McpApproved, Source::McpEdited];
        for source in [Source::User, Source::McpApproved, Source::McpEdited, Source::McpGranted, Source::McpRejected] {
            let note = || "the server: because".to_string();
            assert_eq!(Rights::ReadOnly.refuse(source), None);
            let grouped = (!approved.contains(&source)).then(|| (refusal::RIGHTS_UNKNOWN, Some(note())));
            assert_eq!(Rights::Grouped { note: note() }.refuse(source), grouped, "{source:?}");
            assert_eq!(Rights::Writes.refuse(source), Some((refusal::RIGHTS, None)), "{source:?}");
            for why in [refusal::RIGHTS_UNKNOWN, refusal::RIGHTS_UNANSWERED, refusal::RIGHTS_LATE] {
                assert_eq!(Rights::Unknown { why, note: note() }.refuse(source), Some((why, Some(note()))), "{source:?}");
            }
        }
    }

    /// What reached the sink; with `stop`, it stops the first result at its first rows.
    #[derive(Default)]
    struct Seen {
        rows: u64,
        warnings: Vec<String>,
        summaries: Vec<Summary>,
        stop: bool,
    }

    impl Sink for Seen {
        fn columns(&mut self, _: &[Column]) {}
        fn rows(&mut self, chunk: Chunk) -> Flow {
            self.rows += chunk.rows() as u64;
            if self.stop { Flow::Stop } else { Flow::Continue }
        }
        fn message(&mut self, m: Message) {
            if m.level == MessageLevel::Warning {
                self.warnings.push(m.text);
            }
        }
        fn done(&mut self, summary: &mut Summary) {
            self.summaries.push(summary.clone());
        }
    }

    /// A driver that sends one result set of `delivered` rows, reads `dropped` more that it never
    /// hands over, says it affected 2 and then 3 rows, and fails if told to.
    struct Fake {
        shell: Shell,
        delivered: usize,
        dropped: usize,
        fail: bool,
        after: u32,
    }

    impl Fake {
        fn new(delivered: usize, dropped: usize, fail: bool) -> Fake {
            Fake { shell: Shell::local(CancelHandle::new(|| {})), delivered, dropped, fail, after: 0 }
        }
    }

    impl Driver for Fake {
        const ENGINE: Engine = Engine::Sqlite;

        fn shell(&self) -> &Shell {
            &self.shell
        }
        fn shell_mut(&mut self) -> &mut Shell {
            &mut self.shell
        }
        async fn run(&mut self, _: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
            out.columns(&[Column::new("n", "int", ColumnKind::Integer)]);
            let mut b = ChunkBuilder::new(1);
            for i in 0..self.delivered {
                b.push_i64(i as i64);
                b.end_row();
            }
            if let Some(c) = b.take() {
                let _ = out.rows(c);
            }
            for i in 0..self.dropped {
                b.push_i64(i as i64);
                b.end_row();
            }
            out.message(Message::rows_affected(2));
            out.message(Message::info("note"));
            out.message(Message::rows_affected(3));
            if self.fail {
                out.cancelled();
                return Err(DbError::new(Stage::Query, "broke off"));
            }
            Ok(())
        }
        async fn check(&mut self, _: &str) -> Result<Vec<Column>, DbError> {
            Ok(Vec::new())
        }
        fn transaction(&self) -> TxState {
            TxState::Idle
        }
        fn info(&self) -> SessionInfo {
            SessionInfo::new(Engine::Sqlite)
        }
        async fn after_run(&mut self) {
            self.after += 1;
        }
    }

    /// The summary counts what reached the sink, and the sink hears the end once, also after an
    /// error; the driver's own work after the run comes once too.
    #[tokio::test(flavor = "current_thread")]
    async fn a_run_counts_what_reached_the_sink_and_ends_once() {
        for fail in [false, true] {
            let mut d = Fake::new(7, 5, fail);
            let mut seen = Seen::default();
            let r = counted(&mut d, Work::Run("x"), &mut seen).await;
            assert_eq!(r.error.is_some(), fail);
            assert_eq!(seen.summaries, std::slice::from_ref(&r), "done exactly once, with what the run returns");
            let s = &r;
            assert_eq!((s.result_sets, s.rows, s.rows_affected), (1, 7, Some(5)), "fail: {fail}");
            assert_eq!(s.rows, seen.rows, "rows counted against rows delivered");
            assert_eq!(s.cancelled, fail);
            assert_eq!(s.error.as_ref().map(|e| e.message.as_str()), fail.then_some("broke off"));
            assert_eq!(d.after, 1);
        }
    }

    /// A network session is gone once one of its errors says the connection is, or once it is
    /// given up; other errors leave it as it was. Every request of a driver's passes its errors
    /// through the shell, also SQL Server's own queries, whose response borrows the client.
    #[test]
    fn a_session_is_gone_after_a_lost_connection_or_giving_up() {
        let mut shell = Shell::network(CancelHandle::new(|| {}));
        assert_eq!(shell.error(DbError::new(Stage::Query, "no such table")).message, "no such table");
        assert!(!shell.gone());
        shell.error(DbError::new(Stage::Disconnected, "connection reset"));
        assert!(shell.gone());
        let mut shell = Shell::network(CancelHandle::new(|| {}));
        shell.give_up();
        assert!(shell.gone());
    }

    /// A driver without plans of its own (Azure Monitor Logs) says so and sends nothing; the
    /// run still ends once.
    #[tokio::test(flavor = "current_thread")]
    async fn a_driver_without_plans_says_so() {
        let mut d = Fake::new(3, 0, false);
        let mut seen = Seen::default();
        let (summary, plan) = explained(&mut d, "select 1", &mut seen).await;
        let e = plan.unwrap_err();
        assert_eq!(e.message, "the engine has no plans: SQLite has no plan API");
        assert_eq!(summary.error.as_ref(), Some(&e));
        assert_eq!((seen.rows, seen.summaries.len()), (0, 1), "nothing ran, and the run ended once");
    }

    /// The engine's own statement: a cancel of it is an error, and so is its failure.
    #[tokio::test(flavor = "current_thread")]
    async fn a_quiet_statement_that_was_cancelled_fails() {
        let mut d = Fake::new(1, 0, false);
        assert!(quiet(&mut d, "SET x = 1").await.is_ok());
        d.fail = true;
        assert_eq!(quiet(&mut d, "SET x = 1").await.unwrap_err().message, "broke off");
    }

    /// How long [`Stuck`]'s watch waits for an answer.
    const WAIT: Duration = Duration::from_millis(100);

    /// A network driver whose server may stop answering. Its run sends a result of three rows
    /// through a [`ResultWriter`], as the drivers do, then for `drain` steps of 30 ms sends
    /// something more, says nothing for `silence`, and then ends, unless `hang` (the network died,
    /// or the server hangs): then it waits for good. Its explain runs [`quiet`] on `"hang"`, a run
    /// that hangs that way.
    struct Stuck {
        shell: Shell,
        drain: u32,
        silence: Duration,
        hang: bool,
        /// The work after the run waits for good too.
        after_hangs: bool,
        after: u32,
    }

    impl Stuck {
        /// A network driver, watched; `local` for one whose cancel is local, without a watch.
        fn new(local: bool) -> Stuck {
            let plain = CancelHandle::new(|| {});
            let shell = if local { Shell::local(plain) } else { Shell::watched(plain, Arc::new(Stall::new(WAIT))) };
            Stuck { shell, drain: 0, silence: Duration::ZERO, hang: true, after_hangs: false, after: 0 }
        }

        /// Whether the driver gave its session up.
        fn gave_up(&self) -> bool {
            self.shell.gone()
        }
    }

    impl Driver for Stuck {
        const ENGINE: Engine = Engine::Postgres;

        fn shell(&self) -> &Shell {
            &self.shell
        }
        fn shell_mut(&mut self) -> &mut Shell {
            &mut self.shell
        }
        async fn run(&mut self, sql: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
            let mut w = ResultWriter::new(out, self.shell.cancel());
            w.start_set(&[Column::new("n", "int", ColumnKind::Integer)]);
            for i in 0..3 {
                if let Some(b) = w.row() {
                    b.push_i64(i);
                    w.end_row().await;
                }
            }
            w.end_set().await;
            for _ in 0..self.drain {
                tokio::time::sleep(Duration::from_millis(30)).await;
                w.out().heard();
            }
            tokio::time::sleep(self.silence).await;
            if self.hang || sql == "hang" {
                std::future::pending::<()>().await;
            }
            w.end().await;
            Ok(())
        }
        async fn check(&mut self, _: &str) -> Result<Vec<Column>, DbError> {
            Ok(Vec::new())
        }
        fn transaction(&self) -> TxState {
            TxState::Idle
        }
        fn info(&self) -> SessionInfo {
            SessionInfo::new(Engine::Postgres)
        }
        async fn explain(&mut self, _: &str, _: &mut Tally<'_>) -> Result<(), DbError> {
            quiet(self, "hang").await
        }
        async fn after_run(&mut self) {
            self.after += 1;
            if self.after_hangs {
                std::future::pending::<()>().await;
            }
        }
    }

    /// Runs `work` on `d`, cancelling it after `cancel_after` if given; how it ended, what the
    /// sink saw, and how long it took.
    async fn cancelled_run(d: &mut Stuck, work: Work<'_>, mut seen: Seen, cancel_after: Option<Duration>) -> (Summary, Seen, Duration) {
        let cancel = d.cancel_handle();
        let start = Instant::now();
        let (summary, ()) = tokio::join!(counted(d, work, &mut seen), async {
            if let Some(after) = cancel_after {
                tokio::time::sleep(after).await;
                cancel.cancel();
            }
        });
        (summary, seen, start.elapsed())
    }

    fn gave_up_warning(seen: &Seen) -> bool {
        seen.warnings.iter().any(|w| w.contains("did not answer the cancel within"))
    }

    /// A cancel the server does not answer ends the run where it is once the server has said
    /// nothing for the wait: as cancelled, with what reached the sink, the session given up and
    /// the warning said. Whoever sent the cancel: the user, or the sink, which stopped a result
    /// (a paused result given up, the first page of an MCP statement, the memory budget). The
    /// driver's own work after the run is skipped. A run inside a driver's explain is watched as
    /// part of the explain.
    #[tokio::test(flavor = "current_thread")]
    async fn a_cancel_the_server_does_not_answer_gives_the_session_up() {
        let user = Some(Duration::from_millis(20));
        let by_sink = Seen { stop: true, ..Seen::default() };
        for (what, work, seen, cancel_after) in [
            ("the user's cancel", Work::Run("x"), Seen::default(), user),
            ("the sink's stop", Work::Run("x"), by_sink, None),
            ("an explain's own statement", Work::Explain("x"), Seen::default(), user),
        ] {
            let mut d = Stuck::new(false);
            let (summary, seen, took) = cancelled_run(&mut d, work, seen, cancel_after).await;
            assert!(took >= WAIT && took < WAIT * 10, "{what}: {took:?}");
            assert!(summary.cancelled && summary.error.is_none(), "{what}: {summary:?}");
            assert!(d.gave_up() && gave_up_warning(&seen), "{what}: {:?}", seen.warnings);
            assert_eq!(seen.summaries, std::slice::from_ref(&summary), "{what}: done exactly once");
            if matches!(work, Work::Run(_)) {
                assert_eq!((summary.result_sets, summary.rows), (1, seen.rows), "{what}: counted as it reached the sink");
            }
            assert_eq!(d.after, 0, "{what}: nothing more is sent on a session given up");
        }
    }

    /// A server that still sends something after the cancel, longer than the wait in all, is
    /// answering: a slow link draining a result. A run that is quiet for long without a cancel is
    /// left alone, and so is one after a cancel that came between runs, which has nothing to
    /// answer. A driver whose cancel is local has no watch at all.
    #[tokio::test(flavor = "current_thread")]
    async fn a_server_that_answers_keeps_its_session() {
        let cancel = Some(Duration::from_millis(20));
        let ends = |local: bool, drain: u32, silence: u64| {
            let mut d = Stuck::new(local);
            (d.drain, d.silence, d.hang) = (drain, Duration::from_millis(silence), false);
            d
        };
        for (what, mut d, cancel_after) in
            [("a drain", ends(false, 10, 0), cancel), ("no cancel", ends(false, 0, 300), None), ("a local cancel", ends(true, 0, 300), cancel)]
        {
            let (summary, seen, _) = cancelled_run(&mut d, Work::Run("x"), Seen::default(), cancel_after).await;
            assert!(!d.gave_up() && !gave_up_warning(&seen), "{what}: {:?}", seen.warnings);
            assert!(summary.error.is_none(), "{what}: {summary:?}");
            assert_eq!(d.after, 1, "{what}");
        }

        let mut d = ends(false, 0, 300);
        d.cancel_handle().cancel();
        let (_, seen, _) = cancelled_run(&mut d, Work::Run("x"), Seen::default(), None).await;
        assert!(!d.gave_up() && !gave_up_warning(&seen), "a cancel between runs: {:?}", seen.warnings);
    }

    /// The driver's own work after the run, which no run reports on: a cancel the server does not
    /// answer there gives the session up all the same, and the run's end stands.
    #[tokio::test(flavor = "current_thread")]
    async fn work_after_the_run_that_hangs_gives_the_session_up() {
        let mut d = Stuck::new(false);
        d.hang = false;
        d.after_hangs = true;
        let (summary, seen, took) = cancelled_run(&mut d, Work::Run("x"), Seen::default(), Some(Duration::from_millis(20))).await;
        assert!(took >= WAIT && took < WAIT * 10, "{took:?}");
        assert!(d.gave_up() && !summary.cancelled && summary.error.is_none(), "{summary:?}");
        assert!(!gave_up_warning(&seen), "the run had ended: {:?}", seen.warnings);
    }
}

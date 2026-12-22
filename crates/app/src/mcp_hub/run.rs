//! A run in an MCP tab on its way to the answer (PLAN-MCP section 3, "Result shape returned by
//! `run`"): what the client sent and what runs, and what the engine tells of the statements as
//! their events come in. Rows are counted, never kept. The client's answer is made of it in one
//! place, as it goes out ([`Active::answer`]).

use std::ops::Range;
use std::time::Instant;

use kvero_core::assist::shape::{self, LoadedTables, PlanStep, SchemaLimit};
use kvero_core::assist::{ClientNames, ColumnShape, DurationStep, Ident, KqlNames, Outcome, Response, RunShape, SafeError, SetShape, StatementShape, UserText};
use kvero_core::config::azure::fingerprint;
use kvero_core::config::{Connection, SshProfile};
use kvero_core::driver::{Column, DbError, Engine, Language, RunRange, Summary};
use kvero_core::result::ResultState;
use kvero_core::schema::SchemaCache;
use kvero_engine::{HistorySource, RunId};

use super::{Approved, Ask, CallRef};

/// What a profile lets the client see of a run's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `mcp_counts`: the row counts go into the answer, and whether there are more rows.
    pub counts: bool,
    /// What it may see of the schema.
    pub schema: SchemaLimit,
}

impl Limits {
    pub fn of(conn: &Connection) -> Limits {
        Limits { counts: conn.mcp_counts, schema: SchemaLimit::of(conn) }
    }

    /// The stricter of the two, setting by setting.
    fn and(&self, other: &Limits) -> Limits {
        Limits { counts: self.counts && other.counts, schema: self.schema.and(&other.schema) }
    }
}

/// What the user agreed to with an approval on the card or with a grant. It goes with the
/// request until its answer, however long it waits: the client sees no more than `limits` let it,
/// whatever the profile shows by then, and the run goes to `target` or nowhere.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terms {
    pub limits: Limits,
    /// Where the connection went, and as which login ([`fingerprint`]). Its environment is no
    /// part of that: it only says what the place is called.
    pub target: u64,
}

impl Terms {
    /// The terms of an approval given while the profile is `conn` and the file's SSH profiles are
    /// `ssh`.
    pub fn of(conn: &Connection, ssh: &[SshProfile]) -> Terms {
        Terms { limits: Limits::of(conn), target: fingerprint(conn, ssh) }
    }

    /// These terms, with nothing shown that the profile `conn` hides.
    pub fn within(&self, conn: &Connection) -> Terms {
        Terms { limits: self.limits.and(&Limits::of(conn)), target: self.target }
    }
}

/// A result set of a run, as far as it came: its columns as the engine told them, which only
/// [`Active::answer`] makes fit for the client.
#[derive(Clone, Debug, Default, PartialEq)]
struct SetSoFar {
    columns: Vec<Column>,
    rows: u64,
    more: bool,
}

/// A statement of a run, as far as it came.
#[derive(Clone, Debug)]
struct StatementSoFar {
    started: Instant,
    sets: Vec<SetSoFar>,
    messages: u32,
}

impl StatementSoFar {
    /// The statement as it stands, ended or paused, after `duration` and with `outcome`.
    fn ran(self, duration: DurationStep, outcome: Outcome) -> StatementRan {
        StatementRan { sets: self.sets, messages: self.messages, duration, outcome }
    }
}

/// A statement of a run that ended, or paused at its last result, as the engine told it: not
/// yet what the client may see of it ([`Active::answer`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StatementRan {
    sets: Vec<SetSoFar>,
    messages: u32,
    duration: DurationStep,
    outcome: Outcome,
}

/// What a run in an MCP tab answers, and with what.
#[derive(Clone, Debug)]
pub struct RunSpec {
    pub call: CallRef,
    /// The run's number (`Command::McpRun`'s): its events carry it, and the client's cancel
    /// names it.
    pub run: RunId,
    pub ask: Ask,
    /// The connection's id.
    pub connection: String,
    pub dialect: Engine,
    /// The SQL the client sent.
    pub asked: String,
    /// The SQL as it runs: the same, or the user's edit of it. Error positions point into it.
    pub sql: String,
    /// Its statements (batches), from the statement check.
    pub batches: Vec<Range<usize>>,
    /// The user's edit goes back to the client with the answer.
    pub send_back: bool,
    pub source: HistorySource,
    /// What the request was approved for, with nothing shown that the profile hid when the run
    /// was sent. The answer goes by this and by the profile as it is then ([`Active::answer`]).
    pub terms: Terms,
}

/// Where a run that answers a request is, from the moment it is sent to its answer.
#[derive(Clone, Debug)]
pub enum Phase {
    /// Sent to the engine and not started yet. It keeps the request as approved: refused
    /// because the tab is still busy, the request waits for the tab again with it.
    Sent(Box<Approved>),
    /// Started, and not answered yet.
    Running,
    /// Answered before it started: stopped (the client cancelled, its bridge went, the profile
    /// changed) while the engine had not started it. It keeps the tab and the call's number
    /// until the engine starts it (to stop it) or refuses it.
    StoppedUnstarted,
    /// Answered (at the last statement's pause, at its end, or stopped): later events change
    /// nothing.
    Answered,
    /// Answered, and the paused result left of it is being ended, for the tab to connect anew
    /// before its next request ([`super::McpLane::end_paused`]). It keeps the tab until its end
    /// comes.
    Ending,
}

/// A run in an MCP tab, from the request it answers to its answer.
#[derive(Clone, Debug)]
pub struct Active {
    pub spec: RunSpec,
    pub phase: Phase,
    done: Vec<StatementRan>,
    current: Option<StatementSoFar>,
    /// The statement under way.
    index: usize,
    plan: Option<Result<Vec<PlanStep>, DbError>>,
    /// The fixed time range an Azure Monitor Logs query was sent with, as the engine told it.
    pub range: Option<RunRange>,
    /// The names a KQL result may give the client, read once, at the first result's columns:
    /// following the shape through a large `union *` is slow.
    kql_names: Option<KqlNames>,
}

/// What a run's events come to, which [`Active::answer`] makes the answer to the client of.
#[derive(Debug, PartialEq)]
pub enum Settled {
    /// Not yet.
    Waiting,
    /// The run reached what the client gets: its statements, or for `explain` the plan, both as
    /// the engine told them.
    Ran(Vec<StatementRan>),
    Plan(Result<Vec<PlanStep>, DbError>),
    /// The run ended before any statement, with this error (the connection failed).
    Failed(DbError),
    /// The run was cancelled before any statement ended, or for `explain` before its plan came.
    Cancelled,
}

impl Active {
    /// The run that `spec` says, under way; [`super::McpLane::sent`] holds it as sent until it
    /// starts.
    pub fn new(spec: RunSpec) -> Active {
        Active { spec, phase: Phase::Running, done: Vec::new(), current: None, index: 0, plan: None, range: None, kql_names: None }
    }

    /// The engine started the run.
    pub fn started(&mut self) {
        self.phase = match &self.phase {
            Phase::Sent(_) | Phase::Running => Phase::Running,
            Phase::StoppedUnstarted | Phase::Answered => Phase::Answered,
            Phase::Ending => Phase::Ending,
        };
    }

    /// The request is answered, by the run or because the run is not wanted any more. A run
    /// not started yet stays unstarted until the engine starts or refuses it. What was kept of
    /// its results was for the answer, and goes: the user may read on in the grid for long.
    pub fn set_answered(&mut self) {
        self.phase = match &self.phase {
            Phase::Sent(_) | Phase::StoppedUnstarted => Phase::StoppedUnstarted,
            Phase::Running | Phase::Answered => Phase::Answered,
            Phase::Ending => Phase::Ending,
        };
        self.done = Vec::new();
        self.current = None;
        self.plan = None;
        self.kql_names = None;
    }

    /// Whether the request is answered: later events of the run change nothing.
    pub fn is_answered(&self) -> bool {
        matches!(self.phase, Phase::StoppedUnstarted | Phase::Answered | Phase::Ending)
    }

    /// The request as approved, while the run is sent and not yet started or stopped.
    pub fn unstarted(&self) -> Option<&Approved> {
        match &self.phase {
            Phase::Sent(a) => Some(a.as_ref()),
            Phase::Running | Phase::StoppedUnstarted | Phase::Answered | Phase::Ending => None,
        }
    }

    /// The user edited the SQL before running it.
    pub fn edited(&self) -> bool {
        self.spec.sql.trim() != self.spec.asked.trim()
    }

    /// The user edited the SQL and keeps the edit: then nothing that could carry a part of it
    /// goes back, neither a column named after an expression's text, nor a name or a position
    /// from an error, nor an alias in a plan (PLAN-MCP section 3; the edit often holds keys
    /// pasted from the grid).
    pub fn keeps_edit(&self) -> bool {
        self.edited() && !self.spec.send_back
    }

    /// The SQL the client knows of this run: what ran, or what it sent when the edit is kept.
    pub fn known_sql(&self) -> &str {
        if self.keeps_edit() { &self.spec.asked } else { &self.spec.sql }
    }

    fn is_last(&self, index: usize) -> bool {
        index + 1 >= self.spec.batches.len()
    }

    pub fn statement_started(&mut self, index: usize, now: Instant) {
        self.index = index;
        self.current = Some(StatementSoFar { started: now, sets: Vec::new(), messages: 0 });
    }

    /// A result set's columns came: they are kept as they are, for the answer to shape. `cache`
    /// is the connection's schema cache, which a KQL result's names are told by.
    pub fn columns(&mut self, columns: &[Column], cache: Option<&SchemaCache>) {
        if self.spec.dialect.language() == Language::Kql && self.kql_names.is_none() {
            self.kql_names = Some(KqlNames::of(self.known_sql(), &LoadedTables::new(cache)));
        }
        if let Some(c) = &mut self.current {
            c.sets.push(SetSoFar { columns: columns.to_vec(), ..SetSoFar::default() });
        }
    }

    /// Rows arrived: only their number is kept.
    pub fn rows(&mut self, n: usize) {
        if let Some(s) = self.current.as_mut().and_then(|c| c.sets.last_mut()) {
            s.rows += n as u64;
        }
    }

    pub fn message(&mut self) {
        if let Some(c) = &mut self.current {
            c.messages += 1;
        }
    }

    pub fn plan(&mut self, result: Result<Vec<PlanStep>, DbError>) {
        self.plan = Some(result);
    }

    /// A result set's state changed. A pause of the last statement's result is where the answer
    /// goes: the user reads on in the grid, the client has the shape. What was kept of the
    /// results goes with it.
    pub fn result_state(&mut self, state: ResultState, now: Instant) -> Settled {
        if let Some(s) = self.current.as_mut().and_then(|c| c.sets.last_mut())
            && matches!(state, ResultState::Paused | ResultState::Truncated)
        {
            s.more = true;
        }
        if state == ResultState::Paused && self.spec.ask == Ask::Run && self.is_last(self.index) && !self.is_answered() {
            let mut ran = std::mem::take(&mut self.done);
            if let Some(c) = self.current.take() {
                let duration = DurationStep::of(now.saturating_duration_since(c.started));
                ran.push(c.ran(duration, Outcome::Ok));
            }
            return Settled::Ran(ran);
        }
        Settled::Waiting
    }

    /// Result columns for the client, as `limits` lets it see them. With the user's edit kept,
    /// a column's name goes only when the client's own SQL, whose names are `asked`, has it as a
    /// name. A KQL result's names go only as [`KqlNames`] lets them, told by the text the client
    /// knows and the connection's schema cache: a query can name columns after values of the
    /// data (PLAN-APPINSIGHTS section 9).
    fn columns_of(&self, columns: &[Column], limits: &Limits, asked: Option<&ClientNames>) -> Vec<ColumnShape> {
        if let Some(names) = &self.kql_names {
            return shape::kql_columns(columns, names);
        }
        let mut out = shape::columns(columns, &limits.schema);
        if let Some(names) = asked {
            for (c, col) in out.iter_mut().zip(columns) {
                c.name = names.name(&col.name).unwrap_or_else(Ident::withheld);
            }
        }
        out
    }

    /// A statement ended.
    pub fn statement_done(&mut self, summary: &Summary) {
        let Some(mut c) = self.current.take() else { return };
        if summary.incomplete.is_some() {
            for s in &mut c.sets {
                s.more = true;
            }
        }
        // An earlier statement's result that the engine stopped at its first page is not
        // cancelled: it ran, with more rows.
        let outcome = match &summary.error {
            Some(e) => Outcome::Error(self.safe(e)),
            None if summary.cancelled => Outcome::Cancelled,
            None if summary.incomplete.is_some() => {
                Outcome::Error(SafeError { code: None, message: "the result is incomplete: the server returned only part of it", position: None, ident: None })
            }
            None => Outcome::Ok,
        };
        self.done.push(c.ran(DurationStep::of(summary.elapsed), outcome));
    }

    /// An error of the run as the client gets it.
    pub fn safe(&self, e: &DbError) -> SafeError {
        if self.keeps_edit() {
            // The position points into the edit, and a name would be one of its words.
            let mut safe = kvero_core::assist::errors::safe_error(self.spec.dialect, e, "");
            safe.position = None;
            return safe;
        }
        kvero_core::assist::errors::safe_error(self.spec.dialect, e, &self.spec.sql)
    }

    /// The answer to the client for what the run's events came to, by `conn`, the connection's
    /// profile as it is when the answer goes out, or why it tells nothing ([`super::runs_by`]);
    /// `None` while there is nothing to answer.
    ///
    /// Every answer that tells something of a run is made here, of what was kept as the engine
    /// told it: a profile that hides more than it did when the run was sent hides it in the whole
    /// answer, also in the results that came before the change. One that shows more by now does
    /// not: the run was approved, or a grant covered it, as the profile was then, so each setting
    /// counts as the strictest of the approval, the sending and now. A connection that is gone,
    /// closed to runs or goes elsewhere is answered so ([`super::Hub::follow_profiles`] and
    /// [`super::Hub::end_outdated`] do that as the profiles change, and nothing of the run goes out
    /// should an event come first).
    pub fn answer(&self, settled: Settled, conn: Result<&Connection, &'static str>) -> Option<Response> {
        let limits = conn.map(|c| self.spec.terms.within(c).limits);
        Some(match (settled, limits) {
            (Settled::Waiting, _) => return None,
            (_, Err(why)) => Response::Refused(why),
            (Settled::Cancelled, Ok(_)) => Response::Cancelled,
            (Settled::Ran(ran), Ok(limits)) => Response::Ran(self.shape(&ran, &limits)),
            (Settled::Plan(Ok(steps)), Ok(limits)) => {
                Response::Plan(shape::plan_within(self.spec.dialect, &limits.schema, self.known_sql(), self.keeps_edit(), &steps))
            }
            (Settled::Plan(Err(e)) | Settled::Failed(e), Ok(_)) => Response::Error(self.safe(&e)),
        })
    }

    /// The shape of the statements `ran`, as `limits` lets the client see them.
    fn shape(&self, ran: &[StatementRan], limits: &Limits) -> RunShape {
        let asked = self.keeps_edit().then(|| ClientNames::of(self.spec.dialect, &self.spec.asked));
        let set = |s: &SetSoFar| SetShape {
            columns: self.columns_of(&s.columns, limits, asked.as_ref()),
            rows: limits.counts.then_some(s.rows),
            more: limits.counts.then_some(s.more),
        };
        let statement = |s: &StatementRan| StatementShape {
            sets: s.sets.iter().map(set).collect(),
            duration: s.duration,
            outcome: s.outcome.clone(),
            messages: s.messages,
        };
        RunShape {
            statements: ran.iter().map(statement).collect(),
            sql_ran: (self.edited() && self.spec.send_back).then(|| UserText::typed_for_client(&self.spec.sql)),
            edited: self.edited(),
            range: self.range,
        }
    }

    /// The run ended.
    pub fn run_done(&mut self, summary: &Summary) -> Settled {
        if self.is_answered() {
            return Settled::Waiting;
        }
        if self.spec.ask == Ask::Explain {
            return match (self.plan.take(), &summary.error) {
                (Some(p), _) => Settled::Plan(p),
                (None, Some(e)) => Settled::Failed(e.clone()),
                (None, None) if summary.cancelled => Settled::Cancelled,
                (None, None) => Settled::Plan(Ok(Vec::new())),
            };
        }
        if self.done.is_empty() {
            if let Some(e) = &summary.error {
                return Settled::Failed(e.clone());
            }
            if summary.cancelled {
                return Settled::Cancelled;
            }
        }
        Settled::Ran(std::mem::take(&mut self.done))
    }
}

impl RunSpec {
    /// The run `run` that answers approved request `a` in an MCP tab on `conn` (the tab's
    /// profile, whose MCP settings are the connection's also while another change of it waits
    /// for the tab's session), with `batches` from the statement check of the SQL as it runs.
    pub fn new(a: &Approved, run: RunId, conn: &Connection, batches: Vec<Range<usize>>) -> RunSpec {
        RunSpec {
            call: a.pending.call,
            run,
            ask: a.pending.ask,
            connection: conn.id.clone(),
            dialect: conn.engine,
            asked: a.pending.sql.clone(),
            sql: a.sql.clone(),
            batches,
            send_back: a.send_back,
            source: a.source,
            terms: a.terms.within(conn),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_hub::tests::{col, conn, spec};
    use kvero_core::driver::{SqlPosition, Stage};
    use std::time::Duration;

    /// The shape `a` answers with for `settled`, its connection's profile showing everything.
    fn shape_of(a: &Active, settled: Settled) -> RunShape {
        match a.answer(settled, Ok(&conn("dev", None))) {
            Some(Response::Ran(shape)) => shape,
            other => panic!("no shape: {other:?}"),
        }
    }

    /// The answer is the shape: column names and types, row counts, more-rows flags, coarse
    /// durations, outcomes; at the last statement's pause, or at the run's end.
    #[test]
    fn runs_come_to_their_shape() {
        let t0 = Instant::now();
        let sql = "select 1; select x from t";
        let mut a = Active::new(spec(sql, sql, vec![0..8, 10..25], true, true));
        a.statement_started(0, t0);
        a.columns(&[col("one")], None);
        a.rows(1);
        a.result_state(ResultState::Complete, t0);
        a.statement_done(&Summary { elapsed: Duration::from_millis(5), result_sets: 1, rows: 1, ..Summary::default() });
        a.statement_started(1, t0);
        a.columns(&[col("x")], None);
        a.rows(512);
        a.rows(512);
        let settled = a.result_state(ResultState::Paused, t0 + Duration::from_secs(2));
        let shape = shape_of(&a, settled);
        assert_eq!(shape.statements.len(), 2);
        assert_eq!(shape.statements[1].sets[0].rows, Some(1024));
        assert_eq!(shape.statements[1].sets[0].more, Some(true));
        assert_eq!(shape.statements[1].duration, DurationStep::OneToTen);
        assert_eq!(shape.statements[0].sets[0].columns[0].name.as_str(), "one");
        assert!(!shape.edited && shape.sql_ran.is_none());

        // Without counts, no numbers; an error of preparing is mapped with its name; the edit
        // goes back when the user lets it.
        let mut a = Active::new(spec(sql, "select 1", vec![0..8, 10..25], true, false));
        a.statement_started(0, t0);
        a.columns(&[col("one")], None);
        a.rows(3);
        a.statement_done(&Summary::default());
        a.statement_started(1, t0);
        let e = DbError::new(Stage::Query, "column \"x\" does not exist").with_sqlstate("42703").at_prepare();
        a.statement_done(&Summary { error: Some(e.clone()), ..Summary::default() });
        let settled = a.run_done(&Summary { error: Some(e), ..Summary::default() });
        let shape = shape_of(&a, settled);
        assert_eq!(shape.statements[0].sets[0].rows, None);
        let Outcome::Error(se) = &shape.statements[1].outcome else { panic!() };
        assert_eq!((se.message, se.ident.as_ref().map(|i| i.as_str())), ("column does not exist", Some("x")));
        assert_eq!(shape.sql_ran.as_ref().map(|s| s.as_str()), Some(sql));

        // A connection that never opened is the run's error.
        let mut a = Active::new(spec(sql, sql, std::iter::once(0..8).collect(), true, true));
        let e = DbError::new(Stage::SshAuth, "SSH authentication as me@h failed");
        assert_eq!(a.run_done(&Summary { error: Some(e.clone()), ..Summary::default() }), Settled::Failed(e));

        // An earlier statement stopped at its first page ran; the user's cancel is a cancel.
        let mut a = Active::new(spec(sql, sql, vec![0..8, 10..25], true, true));
        a.statement_started(0, t0);
        a.columns(&[col("one")], None);
        a.result_state(ResultState::Truncated, t0);
        a.statement_done(&Summary::default());
        a.statement_started(1, t0);
        a.columns(&[col("x")], None);
        a.statement_done(&Summary { cancelled: true, ..Summary::default() });
        let settled = a.run_done(&Summary::default());
        let shape = shape_of(&a, settled);
        assert_eq!((&shape.statements[0].outcome, shape.statements[0].sets[0].more), (&Outcome::Ok, Some(true)));
        assert_eq!(shape.statements[1].outcome, Outcome::Cancelled);

        // The user cancels the first of two statements while its rows come: a cancel, not ok.
        let mut a = Active::new(spec(sql, sql, vec![0..8, 10..25], true, true));
        a.statement_started(0, t0);
        a.columns(&[col("one")], None);
        a.rows(40);
        a.result_state(ResultState::Truncated, t0);
        a.statement_done(&Summary { cancelled: true, ..Summary::default() });
        let settled = a.run_done(&Summary { cancelled: true, ..Summary::default() });
        let shape = shape_of(&a, settled);
        assert_eq!(shape.statements.len(), 1);
        assert_eq!(shape.statements[0].outcome, Outcome::Cancelled);

        // Cancelled before any statement: a cancel, for `run` and for `explain` (not an empty plan).
        let cancelled = Summary { cancelled: true, ..Summary::default() };
        let mut a = Active::new(spec(sql, sql, vec![0..8, 10..25], true, true));
        assert_eq!(a.run_done(&cancelled), Settled::Cancelled);
        let mut explain = spec("select 1", "select 1", std::iter::once(0..8).collect(), true, true);
        explain.ask = Ask::Explain;
        assert_eq!(Active::new(explain.clone()).run_done(&cancelled), Settled::Cancelled);
        let mut a = Active::new(explain);
        a.plan(Ok(Vec::new()));
        assert_eq!(a.run_done(&cancelled), Settled::Plan(Ok(Vec::new())), "a plan that came is the answer");
    }

    /// The user edited the SQL and keeps the edit: no column named after its text, no name and
    /// no position from an error, and not the SQL itself.
    #[test]
    fn a_kept_edit_stays_home() {
        let t0 = Instant::now();
        let asked = "select id from customers";
        let edited = "select id, 'jane@acme.example' = email from customers where nme = 1";
        let mut a = Active::new(spec(edited, asked, std::iter::once(0..edited.len()).collect(), false, true));
        assert_eq!(a.known_sql(), asked);
        a.statement_started(0, t0);
        a.columns(&[col("id"), col("'jane@acme.example' = email")], None);
        let e = DbError::new(Stage::Query, "column \"nme\" does not exist").with_sqlstate("42703").with_position(SqlPosition::Offset(61)).at_prepare();
        a.statement_done(&Summary { error: Some(e.clone()), ..Summary::default() });
        let settled = a.run_done(&Summary { error: Some(e), ..Summary::default() });
        let shape = shape_of(&a, settled);
        let cols: Vec<&str> = shape.statements[0].sets[0].columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(cols, ["id", "(withheld)"]);
        let Outcome::Error(se) = &shape.statements[0].outcome else { panic!() };
        assert_eq!((se.message, se.ident.as_ref(), se.position), ("column does not exist", None, None));
        assert!(shape.edited && shape.sql_ran.is_none());
    }

    /// What the engine told of a run's results is kept for the answer alone: once it went at a
    /// pause, or the run was stopped, nothing of it is left while the user reads on in the grid.
    #[test]
    fn an_answered_run_keeps_nothing_of_its_results() {
        let t0 = Instant::now();
        let kept = |a: &Active| (a.done.len(), a.current.is_some(), a.kql_names.is_some());
        for dialect in [Engine::Postgres, Engine::AzureLogs] {
            let going = || {
                let mut s = spec("select 1; select x from t", "select 1; select x from t", vec![0..8, 10..25], true, true);
                s.dialect = dialect;
                let mut a = Active::new(s);
                a.statement_started(0, t0);
                a.columns(&[col("one")], None);
                a.rows(1);
                a.statement_done(&Summary::default());
                a.statement_started(1, t0);
                a.columns(&[col("x")], None);
                a.rows(2);
                a
            };
            let mut a = going();
            let settled = a.result_state(ResultState::Paused, t0);
            let shape = shape_of(&a, settled);
            assert_eq!(shape.statements.iter().map(|s| s.sets[0].rows).collect::<Vec<_>>(), [Some(1), Some(2)], "the answer has both");
            a.set_answered();
            assert_eq!(kept(&a), (0, false, false), "{dialect:?}, answered at a pause");

            let mut a = going();
            a.set_answered();
            assert_eq!(kept(&a), (0, false, false), "{dialect:?}, stopped");
        }
    }
}

//! A connection's schema session: one task per connection, opened on its first job, that loads
//! the schema tree, reads what the schema says of a result's columns ([`SchemaAsks`]: an
//! enum's order, a MySQL column's collation, a SQL Server alias type's name) and, for the
//! MCP client, prepares `check_sql`, lists `describe` and asks the planner for the estimate of a
//! run the user approved. It never queues behind a query in a tab, and is in none of a tab's
//! transactions.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use kvero_core::assist::check::{self, Purpose};
use kvero_core::assist::shape::{self, DescribeScope, Described, DescribedTable, SchemaLimit};
use kvero_core::driver::{Column, DbError, Engine, FromSchema, SchemaSource, Stage};
use kvero_core::query_store::QueryHash;
use kvero_core::schema::{SchemaPath, SchemaRequest, TableInfo};
use tokio::sync::mpsc;

use super::core::Core;
use super::protocol::{Command, Estimate, Event};
use super::run::read_only_statement;
use crate::driver::Quiet;
use crate::session::{DriverSession, TxState};

/// A job for a connection's schema session.
pub(super) enum SchemaJob {
    Load(SchemaRequest),
    Check {
        job: u64,
        sql: String,
    },
    Describe {
        job: u64,
        scope: DescribeScope,
    },
    Estimate {
        job: u64,
        sql: String,
        target: u64,
    },
    /// The query that gives the hash of a Query Store query ([`super::Command::HashQuery`]).
    HashQuery {
        job: u64,
        sql: String,
    },
    /// What the schema says of a result's columns where their metadata does not: `reply` takes
    /// the answer, one per column, and is dropped uncalled if the session cannot give it.
    FromSchema {
        columns: Vec<Column>,
        reply: Box<dyn FnOnce(Vec<FromSchema>)>,
    },
    /// The connection's profile changed: the jobs after this one work on a session opened
    /// with the new one ([`Core::set_config`]).
    Reset,
    /// `job`, for a request of the MCP client `client` ([`Command::ForClient`]).
    ForClient {
        client: String,
        job: Box<SchemaJob>,
    },
}

impl SchemaJob {
    /// The connection and the job of a command its schema session takes from the application,
    /// for the user or for the MCP client alike; none for another command.
    pub(super) fn of(cmd: Command) -> Option<(String, SchemaJob)> {
        Some(match cmd {
            Command::LoadSchema { connection, request } => (connection, SchemaJob::Load(request)),
            Command::Check { job, connection, sql } => (connection, SchemaJob::Check { job, sql }),
            Command::Estimate { job, connection, sql, target } => (connection, SchemaJob::Estimate { job, sql, target }),
            Command::Describe { job, connection, scope } => (connection, SchemaJob::Describe { job, scope }),
            _ => return None,
        })
    }
}

/// How long the tables `describe` listed are taken as they were.
const LISTING_AGE: Duration = Duration::from_secs(60);

/// The tables of a connection as `describe` last listed them.
struct Listing {
    at: Instant,
    /// The profile's limit then: another is another listing.
    limit: SchemaLimit,
    tables: Vec<(SchemaPath, TableInfo)>,
    /// The schemas the profile hides, for the answer to leave out code that names one.
    hidden: Vec<String>,
}

/// A connection's session for schema jobs: opened by the first job that needs it, and dropped
/// once it is found gone, so the next job opens another.
struct SchemaSession {
    connection: String,
    /// The MCP client whose request the job under way is for: a connect it needs says so.
    client: Option<String>,
    session: Option<DriverSession>,
}

impl SchemaSession {
    /// Drops a session the driver knows to be gone; true if it did.
    fn drop_if_gone(&mut self) -> bool {
        let gone = self.session.as_ref().is_some_and(|s| !s.is_alive());
        if gone {
            self.session = None;
        }
        gone
    }

    /// Runs `job` on the session, opening it first if there is none. A job that finds the
    /// session gone drops it.
    async fn with<T>(&mut self, core: &Core, job: impl AsyncFnOnce(&mut DriverSession) -> Result<T, DbError>) -> Result<T, DbError> {
        if self.session.is_none() {
            let conn = core.connection(&self.connection)?;
            let mut s = core.open_session_for(self.client.as_deref(), &conn, &mut |_| {}).await?;
            s.limit_waits().await;
            self.session = Some(s);
        }
        let s = self.session.as_mut().expect("just opened");
        s.set_limits(core.session_limits()).await;
        let result = job(s).await;
        if lost(&result) {
            self.session = None;
        }
        result
    }
}

/// The job failed because its session is gone.
fn lost<T>(result: &Result<T, DbError>) -> bool {
    result.as_ref().is_err_and(|e| e.stage == Stage::Disconnected)
}

impl Core {
    /// Hands a job to the connection's schema session, starting it if there is none.
    pub(super) fn schema_job(self: &Rc<Self>, connection: String, job: SchemaJob) {
        let tx = {
            let mut map = self.schema.borrow_mut();
            match map.get(&connection) {
                Some(tx) if !tx.is_closed() => tx.clone(),
                _ => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    let core = self.clone();
                    let id = connection.clone();
                    tokio::task::spawn_local(async move { core.schema_task(id, rx).await });
                    map.insert(connection, tx.clone());
                    tx
                }
            }
        };
        let _ = tx.send(job);
    }

    async fn schema_task(self: Rc<Self>, connection: String, mut rx: mpsc::UnboundedReceiver<SchemaJob>) {
        let mut session = SchemaSession { connection: connection.clone(), client: None, session: None };
        // The tables `describe` last listed, so its pages and filters do not ask the server for
        // every schema again while the user's completion waits behind them.
        let mut listing: Option<Listing> = None;
        while let Some(job) = rx.recv().await {
            if session.drop_if_gone() {
                listing = None;
            }
            let (client, job) = match job {
                SchemaJob::ForClient { client, job } => (Some(client), *job),
                job => (None, job),
            };
            session.client = client;
            match job {
                SchemaJob::ForClient { .. } => debug_assert!(false, "one client a job"),
                SchemaJob::Load(request) => {
                    // The user loads the tree from its top again (F5): what was listed is old.
                    if matches!(request, SchemaRequest::Databases | SchemaRequest::Schemas { .. }) {
                        listing = None;
                    }
                    let result = session.with(&self, async |s| s.schema(&request).await).await;
                    self.ev.send(Event::Schema { connection: connection.clone(), request, result });
                }
                SchemaJob::Check { job, sql } => {
                    let result = session.with(&self, async |s| s.check(&sql).await).await;
                    self.ev.send(Event::Checked { job, result });
                }
                SchemaJob::Estimate { job, sql, target } => {
                    // The profile may have changed while other jobs were before this one. The
                    // session that is open, or opens now, is the one of the profile as it is now.
                    let result = if self.goes_to(&connection, target) {
                        session
                            .with(&self, async |s| {
                                let result = estimate(s, &sql).await;
                                drop_locks(s).await;
                                result
                            })
                            .await
                    } else {
                        Ok(None)
                    };
                    self.ev.send(Event::Estimated { job, result });
                }
                SchemaJob::HashQuery { job, sql } => {
                    let result = session.with(&self, async |s| s.texts(&sql).await).await;
                    self.ev.send(Event::QueryHashed { job, result: result.map(|rows| QueryHash::read(&rows)) });
                }
                SchemaJob::FromSchema { columns, reply } => {
                    if let Ok(found) = session.with(&self, async |s| s.schema_of(&columns).await).await {
                        reply(found);
                    }
                }
                SchemaJob::Describe { job, scope } => {
                    let result = session.with(&self, async |s| self.describe(s, &connection, &scope, &mut listing).await).await;
                    // What a lost session listed is listed again by the next one.
                    if lost(&result) {
                        listing = None;
                    }
                    self.ev.send(Event::Described { job, result });
                }
                SchemaJob::Reset => {
                    session.session = None;
                    listing = None;
                }
            }
        }
    }

    /// A page of `describe` (PLAN-MCP section 3): the schemas the client may see, their tables, and
    /// for a filter the matching tables of the page in full. Hidden schemas are never asked for.
    /// What the client may see is `scope`'s limit, the profile's as the call came, which the
    /// answer is held against: the profile may say something else by now.
    /// The table list is kept in `listing` for a while, so a page or another filter costs the
    /// described tables only.
    async fn describe(&self, s: &mut DriverSession, connection: &str, scope: &DescribeScope, listing: &mut Option<Listing>) -> Result<Described, DbError> {
        let dialect = self.connection(connection)?.engine;
        if !listing.as_ref().is_some_and(|l| l.limit == scope.limit && l.at.elapsed() < LISTING_AGE) {
            let schemas = s.schemas().await?;
            let mut tables = Vec::new();
            for name in schemas.iter().filter(|n| scope.limit.lists(dialect, n)) {
                let path = SchemaPath::of_schema(dialect, name);
                let found = s.tables(&path).await?;
                tables.extend(found.into_iter().map(|t| (path.clone(), t)));
            }
            let hidden = schemas.iter().filter(|n| !scope.limit.lists(dialect, n) && !shape::is_system_schema(dialect, n)).cloned().collect();
            *listing = Some(Listing { at: Instant::now(), limit: scope.limit.clone(), tables, hidden });
        }
        let all = listing.as_ref().map_or(&[][..], |l| &l.tables);
        let mut matching: Vec<(SchemaPath, TableInfo)> = all.iter().filter(|(path, t)| scope.matches(path.schema_name(dialect), &t.name)).cloned().collect();
        let total = matching.len();
        let (window, next_page) = scope.window(total);
        let mut tables = Vec::new();
        for (path, info) in matching.drain(window) {
            let (mut columns, mut details) = (None, None);
            if scope.full() {
                columns = Some(s.columns(&path, &info.name).await?);
                details = Some(s.details(&path, &info.name, scope.limit.details()).await?);
            }
            tables.push(DescribedTable { path, info, columns, details });
        }
        let hidden = listing.as_ref().map(|l| l.hidden.clone()).unwrap_or_default();
        Ok(Described { tables, total, next_page, hidden })
    }
}

/// The result sets a job asked the connection's schema session about ([`SchemaAsks::ask`]),
/// and its answers as they came; after the run, what only the result's own session can say of
/// them ([`SchemaAsks::late`]). A run's grid and a pin each keep one. Clones are the same record:
/// the schema session's answer is written into it as it comes.
#[derive(Clone, Default)]
pub(super) struct SchemaAsks(Rc<RefCell<Vec<Asked>>>);

/// A result set whose columns the schema session was asked about, and its answer once it came.
struct Asked {
    set: u32,
    columns: Vec<Column>,
    answer: Option<Vec<FromSchema>>,
}

impl SchemaAsks {
    /// Asks the connection's schema session what the schema says of `columns`, result set
    /// `set`'s from a session of `connection`, where their metadata does not
    /// ([`Column::schema_source`]), if a column has a source that `wanted` takes. The answer,
    /// one per column, is kept and handed to `on_answer` when it comes; neither happens if the
    /// session cannot give it. The result's rows do not wait for it, and nothing of it reaches
    /// the session the result came from, whose transaction it can neither see into nor abort.
    /// False, asking nothing, when no column is wanted: a result of plain columns costs nothing.
    pub(super) fn ask(
        &self,
        core: &Rc<Core>,
        connection: &str,
        set: u32,
        columns: &[Column],
        wanted: fn(&SchemaSource) -> bool,
        on_answer: impl FnOnce(Vec<FromSchema>) + 'static,
    ) -> bool {
        if !columns.iter().any(|c| c.schema_source.as_ref().is_some_and(wanted)) {
            return false;
        }
        let at = {
            let mut asked = self.0.borrow_mut();
            asked.push(Asked { set, columns: columns.to_vec(), answer: None });
            asked.len() - 1
        };
        let record = self.clone();
        let reply = move |found: Vec<FromSchema>| {
            record.0.borrow_mut()[at].answer = Some(found.clone());
            on_answer(found);
        };
        core.schema_job(connection.to_string(), SchemaJob::FromSchema { columns: columns.to_vec(), reply: Box::new(reply) });
        true
    }

    /// After the run, on the session `s` it ran on: for each result set asked about, in order,
    /// what only that session can say of its columns ([`schema_in_transaction`]), where there is
    /// anything to ask. An error ends it there: the transaction may not be as it was any more,
    /// so nothing more is read in it.
    pub(super) async fn late(&self, s: &mut DriverSession) -> Vec<(u32, Result<Vec<FromSchema>, DbError>)> {
        let sets: Vec<(u32, Vec<Column>, Option<Vec<FromSchema>>)> = self.0.borrow().iter().map(|a| (a.set, a.columns.clone(), a.answer.clone())).collect();
        let mut late = Vec::new();
        for (set, columns, answer) in sets {
            let Some(r) = schema_in_transaction(s, &columns, answer.as_deref()).await else { continue };
            let failed = r.is_err();
            late.push((set, r));
            if failed {
                break;
            }
        }
        late
    }
}

/// What the run's messages say when the order of a type made in the transaction could not be
/// read without leaving the transaction changed.
pub(super) fn late_failed(e: &DbError) -> String {
    format!("Reading the order of an enum type made in this transaction failed, and the transaction may have failed or ended with it: {}", e.message)
}

/// What only the session a result came from can say of the result's `columns`, which the
/// schema session found nothing for (`answer`, when it came): the order of an enum type its own
/// transaction made and has not committed ([`DriverSession::schema_in_transaction`]). Asked
/// after the run, so between the user's statements, and only while the session is in a
/// transaction that has not failed. None when there is nothing to ask; an error when the
/// transaction could not be kept as it was.
async fn schema_in_transaction(s: &mut DriverSession, columns: &[Column], answer: Option<&[FromSchema]>) -> Option<Result<Vec<FromSchema>, DbError>> {
    if s.transaction() != TxState::Open || !s.is_alive() {
        return None;
    }
    let found = |i: usize| answer.and_then(|a| a.get(i)).is_some_and(|f| f.order.is_some());
    let asked: Vec<Column> = columns.iter().enumerate().map(|(i, c)| if found(i) { c.clone().with_schema_source(None) } else { c.clone() }).collect();
    if !asked.iter().any(|c| c.schema_source.is_some()) {
        return None;
    }
    Some(s.schema_in_transaction(&asked).await)
}

/// Gives back the locks that planning took on the session `s`. A function it calls can take one
/// that outlasts the rollback, and the run being estimated, on a session of its own, would wait
/// for it. The schema session takes none for itself. A server that knows no such statement
/// (MariaDB before 10.5) keeps them.
async fn drop_locks(s: &mut DriverSession) {
    let sql = match s.engine() {
        Engine::Postgres => "SELECT pg_advisory_unlock_all()",
        Engine::Mysql => "SELECT RELEASE_ALL_LOCKS()",
        _ => return,
    };
    if s.is_alive() {
        let _ = s.quiet(sql).await;
    }
}

/// The planner's estimate of an MCP run, statement by statement: the root node's rows and cost,
/// summed. Each statement is first proven single by the server, so the plan statement around it
/// can run nothing else. Only where planning is cheap ([`Engine::plans_cheaply`]); `None`
/// elsewhere, and when a plan could not be read.
///
/// [`Engine::plans_cheaply`]: kvero_core::driver::Engine::plans_cheaply
async fn estimate(s: &mut DriverSession, sql: &str) -> Result<Option<Estimate>, DbError> {
    let dialect = s.engine();
    if !dialect.plans_cheaply() {
        return Ok(None);
    }
    let Ok(batches) = check::check_batches(dialect, sql, Purpose::Run) else { return Ok(None) };
    // The user approved the SQL for a read-only run, so its prepare and its plan run in a
    // read-only transaction that is rolled back, as everything sent for the client's statements does
    // ([`read_only_statement`]). Left open, the schema session's later work would run inside it.
    if s.read_only_tx().is_none() {
        return Ok(None);
    }
    let mut total = Estimate::default();
    for b in batches {
        let stmt = &*b.text(sql);
        // The plan's run failing fails the estimate; its plan not read leaves it out.
        let explained = read_only_statement(
            s,
            stmt,
            || false,
            async |s| {
                let (summary, plan) = s.explain(stmt, &mut Quiet).await;
                summary.error.map_or(Ok(plan), Err)
            },
        )
        .await?;
        let Some(Ok(steps)) = explained else { return Ok(None) };
        let Some(root) = steps.first() else { continue };
        let add = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        total.rows = add(total.rows, root.rows);
        total.cost = add(total.cost, root.cost);
    }
    Ok(Some(total))
}

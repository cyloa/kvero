//! MCP clients' requests inside the app (PLAN-MCP section 6): the bridges and what they
//! asked, the queue of `run` and `explain` requests waiting for the user, grants with their
//! limits, each MCP tab's lane, and the shape of a run as its events come in. No window here;
//! the state's glue is in `state::mcp`.
//!
//! The hub is made of small state machines, each in a module of its own: grants and their
//! rate limit ([`Bridge`]), the requests waiting for the user ([`Queue`]), a run on its way to
//! the answer ([`Active`]), and what each MCP tab does for the clients ([`McpLane`]). The hub
//! keeps one lane per MCP tab and answers the clients from what the engine reports.

mod grants;
mod lane;
mod queue;
mod run;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

use kvero_core::assist::check::Purpose;
use kvero_core::assist::shape::{self, DescribeScope, Described, LoadedTables, SchemaLimit};
use kvero_core::assist::{KqlNames, Response, SafeError, refusal};
use kvero_core::config::{Connection, McpAccess, SshProfile};
use kvero_core::driver::{Column, DbError, Engine, Language};
use kvero_core::kql;
use kvero_engine::{HistorySource, Refusal, RunEvent, RunId, TabId};

use crate::connections::Connections;
use crate::control::{BridgeId, ControlLink};
use crate::schema::Schemas;
use crate::tab::Activity;

pub use grants::{Bridge, GRANT_MINUTES, GRANT_RATE, GrantFor, grants_allowed};
pub use lane::{Approved, Cancelled, Editing, McpLane, Stop};
pub use queue::{Pending, QUEUE_LIMIT, Queue};
pub use run::{Active, Phase, RunSpec, Settled};

/// A call of a bridge: what an answer goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CallRef {
    pub bridge: BridgeId,
    pub call: u64,
}

/// What a request waiting for the user asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Run,
    /// The estimated plan only; nothing runs (the card says "plan only").
    Explain,
}

impl Ask {
    /// What the statement check takes the SQL for.
    pub fn purpose(self) -> Purpose {
        match self {
            Ask::Run => Purpose::Run,
            Ask::Explain => Purpose::Explain,
        }
    }
}

/// A `check_sql` or `describe` on its way through the engine.
#[derive(Clone, Debug)]
pub enum Job {
    /// `asked` is the SQL as the client sent it, whose statement starts at byte `start`: the
    /// statement alone is prepared, and an error's position is told in the client's text.
    Check {
        call: CallRef,
        /// The connection's id: its schema cache tells a KQL answer's names.
        connection: String,
        dialect: Engine,
        asked: String,
        start: usize,
        limit: SchemaLimit,
    },
    Describe {
        call: CallRef,
        connection: String,
        scope: DescribeScope,
    },
    /// The planner's estimate of a waiting run, for its card.
    Estimate {
        call: CallRef,
    },
}

/// A request on KQL that waits for the target's tables before it is checked further: the
/// columns of the names its text reads tables by ([`kql::Analysis::sources`]) are on their way,
/// and until they come the check cannot tell a table from a saved function
/// (`assist::check::kql_tables`, PLAN-APPINSIGHTS section 9). Taken up again as schema levels
/// of its connection arrive (`AppState::mcp_tables_arrived`), through the same entry it came by
/// (`AppState::mcp_take`).
#[derive(Clone, Debug)]
pub struct Parked {
    pub call: CallRef,
    /// The connection's id.
    pub connection: String,
    pub what: ParkedAsk,
    /// Its text as the gate took it when it came, which the check of its tables goes on from
    /// when it is taken up again: the text is the same, so it is not read again.
    pub read: kql::Analysis,
}

/// What a request that checks, proposes or runs text asks for, as it came: what goes through
/// `AppState::mcp_take`, and what waits there for its tables ([`Parked`]).
#[derive(Clone, Debug)]
pub enum ParkedAsk {
    /// `check_sql`.
    Check { sql: String },
    /// `propose`.
    Propose { sql: String, note: String, timespan: Option<kvero_core::driver::TimeRange> },
    /// `run` or `explain`, as it would wait for the user.
    Ask(Pending),
}

impl ParkedAsk {
    /// The client's text.
    pub fn sql(&self) -> &str {
        match self {
            ParkedAsk::Check { sql } | ParkedAsk::Propose { sql, .. } => sql,
            ParkedAsk::Ask(p) => &p.sql,
        }
    }
}

/// What the profiles, as they are now, say of a connection that requests wait or run on: what
/// [`Hub::follow_profiles`] goes by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// Why runs on it are refused, if they are: it is gone, or not open for runs.
    pub closed: Option<&'static str>,
    /// Whether a grant counts on it: dev or staging, and its MCP tab not on a session opened
    /// on prod.
    pub grants: bool,
}

/// Answers nothing: the app before its control socket is up, and when it could not start.
pub struct NoLink;

impl ControlLink for NoLink {
    fn respond(&self, _: BridgeId, _: u64, _: &Response) {}
}

/// Everything of the MCP clients' the app keeps.
pub struct Hub {
    link: Box<dyn ControlLink>,
    /// Says that a request waits, while the window is not in front: the connection's name only.
    notify: Box<dyn Fn(&str)>,
    bridges: HashMap<BridgeId, Bridge>,
    queue: Queue,
    jobs: HashMap<u64, Job>,
    next_job: u64,
    /// The MCP tabs, each with the connection it is for and what it does for the clients.
    lanes: HashMap<TabId, McpLane>,
    /// The planner's estimates of waiting runs, for their cards; never sent to the client. A
    /// call is in `estimating` from the moment its estimate is asked for, and in `estimates`
    /// once it came; both forget a request once it no longer waits ([`Hub::estimated`]).
    estimates: HashMap<CallRef, kvero_engine::Estimate>,
    estimating: HashSet<CallRef>,
    /// Connections whose MCP runs the engine refused for good (a SQL Server login that can
    /// write), with why: the profile form says so. It holds until a run there passes the check,
    /// or the profile connects elsewhere or as another login (`AppState::config_changed`).
    refused: HashMap<String, &'static str>,
    /// KQL requests waiting for their tables to load, at most [`QUEUE_LIMIT`].
    parked: Vec<Parked>,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub {
            link: Box::new(NoLink),
            notify: Box::new(|_| {}),
            bridges: HashMap::new(),
            queue: Queue::default(),
            jobs: HashMap::new(),
            next_job: 1,
            lanes: HashMap::new(),
            estimates: HashMap::new(),
            estimating: HashSet::new(),
            refused: HashMap::new(),
            parked: Vec::new(),
        }
    }
}

impl Hub {
    /// Where the answers go from now on: the control socket's server.
    pub fn set_link(&mut self, link: Box<dyn ControlLink>) {
        self.link = link;
    }

    /// How a request that waits is said while the window is not in front.
    pub fn set_notify(&mut self, notify: Box<dyn Fn(&str)>) {
        self.notify = notify;
    }

    /// Says that a request on connection `name` waits, while the window is not in front.
    pub fn notify(&self, name: &str) {
        (self.notify)(name);
    }

    pub fn answer(&self, call: CallRef, r: &Response) {
        self.link.respond(call.bridge, call.call, r);
    }

    /// A bridge connected; it has asked nothing yet.
    pub fn bridge_connected(&mut self, bridge: BridgeId) {
        self.bridges.insert(bridge, Bridge::default());
    }

    /// The bridge `bridge`, known from now on if it was not (a request before its hello).
    pub fn bridge(&mut self, bridge: BridgeId) -> &mut Bridge {
        self.bridges.entry(bridge).or_default()
    }

    /// Whether a grant of bridge `bridge` covers a run on `conn` now (and counts it).
    pub fn covers(&mut self, bridge: BridgeId, conn: &Connection, ssh: &[SshProfile], now: Instant) -> bool {
        self.bridges.get_mut(&bridge).is_some_and(|b| b.covers(conn, ssh, now))
    }

    /// The connections any bridge has a grant on.
    pub fn granted(&self) -> BTreeSet<String> {
        self.bridges.values().flat_map(Bridge::granted).map(str::to_string).collect()
    }

    /// Ends, on every bridge, the grants on connections whose target or login changed since
    /// ([`Bridge::end_changed`]), and names those connections.
    pub fn end_changed_grants(&mut self, now: &dyn Fn(&str) -> Option<u64>) -> BTreeSet<String> {
        self.bridges.values_mut().flat_map(|b| b.end_changed(now)).collect()
    }

    /// Gives bridge `bridge` a grant on `conn`, if it is still connected. Whether it was given.
    pub fn grant(&mut self, bridge: BridgeId, conn: &Connection, ssh: &[SshProfile], how: GrantFor, now: Instant) -> bool {
        self.bridges.get_mut(&bridge).is_some_and(|b| b.grant(conn, ssh, how, now))
    }

    /// The requests waiting for the user, the first one first.
    pub fn queued(&self) -> &Queue {
        &self.queue
    }

    /// How many requests wait for the user.
    pub fn waiting(&self) -> usize {
        self.queue.len()
    }

    /// Request `p` waits for the user, unless the queue is full: whether it waits.
    pub fn ask_user(&mut self, p: Pending) -> bool {
        self.queue.push(p)
    }

    /// Request `p` waits for its tables, unless [`QUEUE_LIMIT`] requests do: whether it waits.
    pub fn park(&mut self, p: Parked) -> bool {
        if self.parked.len() >= QUEUE_LIMIT {
            return false;
        }
        self.parked.push(p);
        true
    }

    /// The parked requests `which` picks, taken out to go on or be answered, in their order.
    pub fn unpark_where(&mut self, which: impl Fn(&Parked) -> bool) -> Vec<Parked> {
        let (out, keep) = std::mem::take(&mut self.parked).into_iter().partition(|p| which(p));
        self.parked = keep;
        out
    }

    /// Request `p` waits for the user again, where it stood by its arrival.
    pub fn put_back(&mut self, p: Pending) {
        self.queue.put_back(p);
    }

    /// The waiting request `call`, taken out to be answered.
    pub fn take_queued(&mut self, call: CallRef) -> Option<Pending> {
        self.queue.remove(call)
    }

    /// Every waiting request, taken out to be answered.
    pub fn take_all_queued(&mut self) -> Vec<Pending> {
        self.queue.clear()
    }

    /// Whether the planner's estimate of waiting request `call` is to be asked for now: it was
    /// not yet. From now on it counts as asked.
    pub fn want_estimate(&mut self, call: CallRef) -> bool {
        !self.estimates.contains_key(&call) && self.estimating.insert(call)
    }

    /// The planner's estimate of waiting request `call`, once it came.
    pub fn estimate(&self, call: CallRef) -> Option<&kvero_engine::Estimate> {
        self.estimates.get(&call)
    }

    /// The waiting requests whose estimate was asked for.
    pub fn estimating(&self) -> impl Iterator<Item = &CallRef> {
        self.estimating.iter()
    }

    /// Why the engine refuses MCP runs on connection `id` for good, if it does.
    pub fn refusal(&self, id: &str) -> Option<&'static str> {
        self.refused.get(id).copied()
    }

    /// Whether the engine refuses MCP runs on any connection for good.
    pub fn any_refusal(&self) -> bool {
        !self.refused.is_empty()
    }

    /// The profiles changed: a refusal holds only for connections that `stays` says still
    /// connect where they did, as the same login.
    pub fn keep_refusals(&mut self, stays: impl Fn(&str) -> bool) {
        self.refused.retain(|id, _| stays(id));
    }

    /// Notes a job for the engine; its number.
    pub fn job(&mut self, job: Job) -> u64 {
        let id = self.next_job;
        self.next_job += 1;
        self.jobs.insert(id, job);
        id
    }

    /// The asking project of a bridge, as the card shows it.
    pub fn project(&self, bridge: BridgeId) -> String {
        self.bridges.get(&bridge).and_then(|b| b.project.clone()).unwrap_or_else(|| "an MCP client".to_string())
    }

    /// The name the bridge's MCP client gave, as the card shows it; `None` when it gave none.
    pub fn client(&self, bridge: BridgeId) -> Option<String> {
        self.bridges.get(&bridge).and_then(|b| b.client.clone())
    }

    /// The MCP tab of connection `id`, if it has one.
    pub fn tab_of(&self, id: &str) -> Option<TabId> {
        self.lanes.iter().find(|(_, l)| l.connection == id).map(|(t, _)| *t)
    }

    /// The lane of MCP tab `tab`, which is on connection `id`: made the first time, as the
    /// window opens the tab.
    pub fn lane(&mut self, tab: TabId, id: &str) -> &mut McpLane {
        self.lanes.entry(tab).or_insert_with(|| McpLane::new(id.to_string()))
    }

    /// Whether MCP tab `tab`, doing `activity`, may start its next approved request.
    pub fn may_start(&self, tab: TabId, activity: Activity) -> bool {
        self.lanes.get(&tab).is_some_and(|l| l.may_start(activity))
    }

    /// The approved request MCP tab `tab` is to start next, taken out.
    pub fn take_next(&mut self, tab: TabId) -> Option<Approved> {
        self.lanes.get_mut(&tab).and_then(McpLane::take_next)
    }

    /// The request the editor of MCP tab `tab` answers, if it holds one.
    pub fn editing(&self, tab: TabId) -> Option<&Editing> {
        self.lanes.get(&tab).and_then(|l| l.editing.as_ref())
    }

    /// The request the editor of MCP tab `tab` answers, taken out to be answered.
    pub fn take_edit(&mut self, tab: TabId) -> Option<Editing> {
        self.lanes.get_mut(&tab).and_then(|l| l.editing.take())
    }

    /// The switch over MCP tab `tab`'s editor: whether the edited SQL goes back, the other way.
    pub fn toggle_send_back(&mut self, tab: TabId) {
        if let Some(e) = self.lanes.get_mut(&tab).and_then(|l| l.editing.as_mut()) {
            e.send_back = !e.send_back;
        }
    }

    /// Whether approved requests wait for MCP tab `tab`.
    pub fn has_waiting(&self, tab: TabId) -> bool {
        self.lanes.get(&tab).is_some_and(|l| !l.waiting.is_empty())
    }

    /// Whether a request with this call number is still to be answered: waiting for its tables
    /// or for the user, being edited, approved and waiting for its tab, starting or running, or
    /// with the engine.
    pub fn call_in_use(&self, call: CallRef) -> bool {
        self.queue.position(call).is_some()
            || self.parked.iter().any(|p| p.call == call)
            || self.lanes.values().any(|l| l.holds(call))
            || self.jobs.values().any(|j| matches!(j, Job::Check { call: c, .. } | Job::Describe { call: c, .. } if *c == call))
    }

    /// Edit: request `p` goes into the editor of its connection's MCP tab `tab`, to be answered
    /// from there. The request edited there before waits for the user again.
    pub fn edit(&mut self, tab: TabId, p: Pending) {
        let id = p.connection.clone();
        if let Some(before) = self.lane(tab, &id).edit(p) {
            self.queue.put_back(before);
        }
    }

    /// The MCP client gave up on `call` (Esc): a request waiting for its tables, the user or its tab
    /// leaves, so does one being edited, and a run under way is stopped. Either way the client
    /// hears `cancelled`.
    pub fn cancel(&mut self, call: CallRef) -> Cancelled {
        let parked = !self.unpark_where(|p| p.call == call).is_empty();
        let mut out = Cancelled { found: self.queue.remove(call).is_some() || parked, ..Cancelled::default() };
        for (&tab, lane) in &mut self.lanes {
            lane.cancel(tab, call, &mut out);
        }
        if out.found {
            self.answer(call, &Response::Cancelled);
        }
        out
    }

    /// A bridge went: its waiting requests and its jobs go, its grants end, and its runs under
    /// way are to be stopped (the runs returned).
    pub fn bridge_gone(&mut self, bridge: BridgeId) -> Vec<Stop> {
        self.bridges.remove(&bridge);
        self.queue.remove_bridge(bridge);
        self.parked.retain(|p| p.call.bridge != bridge);
        let stops = self.lanes.iter_mut().filter_map(|(&tab, lane)| lane.bridge_gone(bridge).map(|run| Stop { tab, run })).collect();
        self.jobs.retain(|_, j| match j {
            Job::Check { call, .. } | Job::Describe { call, .. } | Job::Estimate { call } => call.bridge != bridge,
        });
        self.estimates.retain(|c, _| c.bridge != bridge);
        self.estimating.retain(|c| c.bridge != bridge);
        stops
    }

    /// MCP tab `tab` closed: what it was doing for the clients is cancelled, and they hear so.
    /// Whether MCP tab `tab` does something for a client that closing it would cancel.
    pub fn serving(&self, tab: TabId) -> bool {
        self.lanes.get(&tab).is_some_and(McpLane::holds_calls)
    }

    pub fn close_lane(&mut self, tab: TabId) {
        let Some(lane) = self.lanes.remove(&tab) else { return };
        for call in lane.close() {
            self.answer(call, &Response::Cancelled);
        }
    }

    /// The connections that requests wait or run on, for [`Hub::follow_profiles`].
    pub fn connections(&self) -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = self.queue.iter().map(|p| p.connection.clone()).collect();
        for lane in self.lanes.values() {
            ids.insert(lane.connection.clone());
            ids.extend(lane.waiting.iter().map(|a| a.pending.connection.clone()));
            if let Some(a) = &lane.active {
                ids.insert(a.spec.connection.clone());
                ids.extend(a.unstarted().map(|u| u.pending.connection.clone()));
            }
        }
        ids
    }

    /// The profiles changed, and `standing` says what they say now of each connection
    /// [`Hub::connections`] names (one it does not name is open, without grants). A request on a
    /// connection that is gone, or no longer open for runs, is answered so, whether it waits
    /// for the user, approved for its MCP tab, or runs there: a card could not be shown for it,
    /// and it would block the ones behind. A request a grant covered, on a connection where
    /// grants do not count now, waits for the user's card. The runs the engine is to stop.
    pub fn follow_profiles(&mut self, standing: &HashMap<String, Standing>) -> Vec<Stop> {
        let of = |id: &str| standing.get(id).copied().unwrap_or_default();
        let mut stops = Vec::new();
        // Runs on a connection closed to runs, also one sent and not started.
        let mut refused = Vec::new();
        for (&tab, lane) in &mut self.lanes {
            let Some(a) = lane.active.as_ref().filter(|a| !a.is_answered()) else { continue };
            if let Some(why) = of(&a.spec.connection).closed {
                refused.push((a.spec.call, why));
                stops.extend(lane.stop().map(|run| Stop { tab, run }));
            }
        }
        for (call, why) in refused {
            self.answer(call, &Response::Refused(why));
        }
        // A granted run sent and not started is stopped, and waits for the card.
        for (&tab, lane) in &mut self.lanes {
            let Some(Phase::Sent(p)) = lane.active.as_ref().map(|a| &a.phase) else { continue };
            if p.source != HistorySource::McpGranted || of(&p.pending.connection).grants {
                continue;
            }
            let p = p.pending.clone();
            stops.extend(lane.stop().map(|run| Stop { tab, run }));
            self.queue.put_back(p);
        }
        // So do the granted requests waiting for their tab.
        for lane in self.lanes.values_mut() {
            for p in lane.ungranted(|id| !of(id).grants) {
                self.queue.put_back(p);
            }
        }
        // Requests on a connection closed to runs, waiting for the user or for their tab.
        let closed: Vec<(CallRef, &'static str)> = self
            .queue
            .iter()
            .map(|p| (p.call, &p.connection))
            .chain(self.lanes.values().flat_map(|l| &l.waiting).map(|a| (a.pending.call, &a.pending.connection)))
            .filter_map(|(call, id)| of(id).closed.map(|why| (call, why)))
            .collect();
        if !closed.is_empty() {
            let gone = |call: CallRef| closed.iter().any(|(c, _)| *c == call);
            self.queue.remove_where(|p| gone(p.call));
            for lane in self.lanes.values_mut() {
                lane.waiting.retain(|a| !gone(a.pending.call));
            }
            for (call, why) in closed {
                self.answer(call, &Response::Refused(why));
            }
        }
        stops
    }

    /// The engine prepared the statement of a `check_sql`: the client gets its columns, or its
    /// error with the position in the text it sent. `schemas` holds the connections' schema
    /// caches: the names of a KQL query's columns go only as [`KqlNames`] lets them, as a query
    /// can name columns after values of the data (PLAN-APPINSIGHTS section 9).
    pub fn checked(&mut self, job: u64, result: &Result<Vec<Column>, DbError>, schemas: &Schemas) {
        let Some(Job::Check { call, connection, dialect, asked, start, limit }) = self.jobs.remove(&job) else { return };
        let r = match result {
            Ok(cols) if dialect.language() == Language::Kql => {
                let names = KqlNames::of(&asked, &LoadedTables::new(schemas.cache(&connection)));
                Response::Checked(shape::kql_columns(cols, &names))
            }
            Ok(cols) => Response::Checked(shape::columns(cols, &limit)),
            Err(e) => {
                // The statement was prepared alone: its position, in the client's text.
                let mut e = e.clone();
                let line = 1 + asked[..start].matches('\n').count() as u32;
                e.position = e.position.map(|p| p.shifted(start, line));
                Response::Error(kvero_core::assist::errors::safe_error(dialect, &e, &asked))
            }
        };
        self.answer(call, &r);
    }

    /// A page of a `describe` came: the client gets it as its profile in `conns` lets it.
    pub fn described(&mut self, job: u64, result: &Result<Described, DbError>, conns: &Connections) {
        let Some(Job::Describe { call, connection, scope }) = self.jobs.remove(&job) else { return };
        let Some(conn) = conns.get(&connection).filter(|c| c.mcp != McpAccess::Off) else {
            return self.answer(call, &Response::Refused(refusal::NOT_OPEN_TO_MCP));
        };
        let r = match result {
            Ok(d) => Response::Description(shape::description(&conn, &scope, d)),
            Err(e) => Response::Error(kvero_core::assist::errors::safe_error(conn.engine, e, "")),
        };
        self.answer(call, &r);
    }

    /// The planner's estimate of a waiting run came. The call it is for, when it still waits:
    /// its open card shows the estimate.
    pub fn estimated(&mut self, job: u64, result: &Result<Option<kvero_engine::Estimate>, DbError>) -> Option<CallRef> {
        let Some(Job::Estimate { call }) = self.jobs.remove(&job) else { return None };
        // Those of requests answered since go.
        let queue = &self.queue;
        self.estimates.retain(|c, _| queue.position(*c).is_some());
        self.estimating.retain(|c| queue.position(*c).is_some());
        if let Ok(Some(e)) = result
            && self.queue.position(call).is_some()
        {
            self.estimates.insert(call, *e);
            return Some(call);
        }
        None
    }

    /// The engine did not start run `run` of tab `tab`. On an MCP tab the request it answers is
    /// not left hanging: refused because the tab was still busy, it waits for the tab again;
    /// for any other reason the client is told. Whether the refusal is the hub's alone: an MCP
    /// tab's run refused as busy, which the user is not told of.
    pub fn run_refused(&mut self, tab: TabId, run: RunId, why: Refusal) -> bool {
        let Some(lane) = self.lanes.get_mut(&tab) else { return false };
        let busy = why == Refusal::Busy;
        if let Some(next) = lane.not_started(run, busy) {
            let e = SafeError::app("the app could not start the run");
            self.answer(next.pending.call, &Response::Error(e));
        }
        busy
    }

    /// An event of run `run` of tab `tab`: the run that answers a request reports to it, and
    /// the client gets its answer when the run comes to one. `conns` holds the profile a plan
    /// is told by, `schemas` the schema caches a KQL result's names are told by.
    pub fn run_event(&mut self, tab: TabId, run: RunId, ev: &RunEvent, now: Instant, conns: &Connections, schemas: &Schemas) {
        let Some(lane) = self.lanes.get_mut(&tab) else { return };
        let Some(a) = lane.active.as_mut().filter(|a| a.spec.run == run) else { return };
        match ev {
            RunEvent::Started => a.started(),
            RunEvent::Explained(result) => a.plan(result.clone()),
            // Answered already: later events change nothing.
            _ if a.is_answered() && !matches!(ev, RunEvent::Done { .. }) => {}
            RunEvent::McpRefused(reason) => {
                a.set_answered();
                let (call, connection) = (a.spec.call, a.spec.connection.clone());
                if *reason == refusal::RIGHTS {
                    self.refused.insert(connection, reason);
                }
                self.answer(call, &Response::Refused(reason));
            }
            RunEvent::StatementStarted { index, .. } => {
                // The run passed the engine's check of the login's rights, so a refusal found
                // before (the rights since taken away on the server) no longer holds.
                self.refused.remove(&a.spec.connection);
                a.statement_started(*index, now);
            }
            RunEvent::Columns { columns, .. } => a.columns(columns, schemas.cache(&a.spec.connection)),
            // The fixed range an Azure Monitor Logs query was sent with goes back with the
            // answer; its render and cost are for the user's grid only.
            RunEvent::Range(r) => a.range = Some(*r),
            RunEvent::Render { .. } | RunEvent::Statistics { .. } => {}
            RunEvent::Rows { chunk, .. } => a.rows(chunk.rows()),
            RunEvent::Message(_) => a.message(),
            RunEvent::ResultState { state, .. } => {
                if let Settled::Ran(shape) = a.result_state(*state, now) {
                    a.set_answered();
                    let call = a.spec.call;
                    self.answer(call, &Response::Ran(shape));
                }
            }
            RunEvent::StatementDone { summary, .. } => a.statement_done(summary),
            RunEvent::Done { summary, .. } => {
                let Some(mut a) = lane.active.take() else { return };
                let conn = conns.get(&a.spec.connection);
                let r = match a.run_done(summary) {
                    Settled::Waiting => None,
                    Settled::Cancelled => Some(Response::Cancelled),
                    Settled::Ran(shape) => Some(Response::Ran(shape)),
                    Settled::Plan(Ok(steps)) => match &conn {
                        Some(c) => Some(Response::Plan(shape::plan(c, a.known_sql(), a.keeps_edit(), &steps))),
                        None => Some(Response::Refused(refusal::NOT_OPEN_TO_MCP)),
                    },
                    Settled::Plan(Err(e)) | Settled::Failed(e) => Some(Response::Error(a.safe(&e))),
                };
                if let Some(r) = r {
                    self.answer(a.spec.call, &r);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ops::Range;
    use std::rc::Rc;

    use super::*;
    use kvero_core::config::Env;
    use kvero_core::driver::{ColumnKind, Engine};

    pub(super) fn conn(id: &str, env: Option<Env>) -> Connection {
        let mut c = Connection::new(Engine::Postgres);
        c.id = id.into();
        c.name = id.into();
        c.env = env;
        c.mcp = McpAccess::Run;
        c
    }

    pub(super) fn pending(bridge: BridgeId, call: u64) -> Pending {
        Pending {
            call: CallRef { bridge, call },
            ask: Ask::Run,
            connection: "dev".into(),
            engine: Engine::Postgres,
            sql: "select 1".into(),
            note: String::new(),
            range: None,
            range_asked: false,
            project: "/p".into(),
            client: None,
            arrived: Instant::now(),
        }
    }

    pub(super) fn col(name: &str) -> Column {
        Column::new(name, "int4", ColumnKind::Integer)
    }

    pub(super) fn spec(sql: &str, asked: &str, batches: Vec<Range<usize>>, send_back: bool, counts: bool) -> RunSpec {
        RunSpec {
            call: CallRef { bridge: 1, call: 9 },
            run: 1,
            ask: Ask::Run,
            connection: "dev".into(),
            dialect: Engine::Postgres,
            asked: asked.into(),
            sql: sql.into(),
            batches,
            send_back,
            source: HistorySource::McpApproved,
            counts,
            limit: SchemaLimit::default(),
        }
    }

    /// Call `call` of bridge `bridge` on "dev", approved as `source` says.
    pub(super) fn approved(bridge: BridgeId, call: u64, source: HistorySource) -> Approved {
        Approved { pending: pending(bridge, call), source, sql: "select 1".into(), send_back: true }
    }

    /// Run `run` on "dev", sent to answer call `call` of bridge 1.
    pub(super) fn active(call: u64, run: RunId) -> Active {
        let mut s = spec("select 1", "select 1", std::iter::once(0..8).collect(), true, true);
        (s.call, s.run) = (CallRef { bridge: 1, call }, run);
        Active::new(s)
    }

    /// What the hub told the clients, by call number.
    #[derive(Clone, Default)]
    struct Told(Rc<RefCell<Vec<(u64, Response)>>>);

    impl ControlLink for Told {
        fn respond(&self, _: BridgeId, call: u64, r: &Response) {
            self.0.borrow_mut().push((call, r.clone()));
        }
    }

    impl Told {
        fn take(&self) -> Vec<(u64, Response)> {
            std::mem::take(&mut self.0.borrow_mut())
        }
    }

    fn hub() -> (Hub, Told) {
        let told = Told::default();
        (Hub { link: Box::new(told.clone()), ..Hub::default() }, told)
    }

    /// A cancel finds its call in the queue, waiting for a tab, in an editor or running, and
    /// the client hears `cancelled` once; a call nobody holds hears nothing. A closed tab
    /// cancels what it held, and its connection has no MCP tab after.
    #[test]
    fn cancels_and_closes_answer_once() {
        let (mut hub, told) = hub();
        hub.queue.push(pending(1, 2));
        let lane = hub.lane(5, "dev");
        lane.sent(active(1, 11), approved(1, 1, HistorySource::McpApproved));
        lane.approved(approved(1, 3, HistorySource::McpApproved));
        hub.edit(5, pending(1, 4));
        assert_eq!(hub.tab_of("dev"), Some(5));
        for call in [1, 2, 3, 4] {
            assert!(hub.call_in_use(CallRef { bridge: 1, call }), "{call}");
        }

        let c = hub.cancel(CallRef { bridge: 1, call: 1 });
        assert_eq!((c.found, c.edited, c.stops), (true, false, vec![Stop { tab: 5, run: 11 }]));
        assert!(hub.call_in_use(CallRef { bridge: 1, call: 1 }), "sent and not started: its number stays taken");
        assert!(hub.cancel(CallRef { bridge: 1, call: 4 }).edited);
        assert!(hub.editing(5).is_none());
        assert!(hub.cancel(CallRef { bridge: 1, call: 2 }).found && hub.queue.is_empty());
        assert!(!hub.cancel(CallRef { bridge: 1, call: 9 }).found);
        assert_eq!(told.take(), [(1, Response::Cancelled), (4, Response::Cancelled), (2, Response::Cancelled)]);

        assert!(hub.has_waiting(5));
        hub.close_lane(5);
        assert_eq!(told.take(), [(3, Response::Cancelled)], "the run answered when it was cancelled");
        assert_eq!(hub.tab_of("dev"), None);
    }

    /// Changed profiles: a run on a connection that is gone is stopped and refused, a granted
    /// one sent on a connection without grants now is stopped and waits for the card, as do the
    /// granted requests waiting for their tab; requests on a gone connection are refused.
    #[test]
    fn requests_follow_the_profiles() {
        let (mut hub, told) = hub();
        let mut gone = pending(1, 5);
        gone.connection = "gone".into();
        hub.queue.push(gone.clone());
        let mut run = active(1, 11);
        run.spec.connection = "gone".into();
        hub.lane(5, "gone")
            .sent(run, Approved { pending: Pending { call: CallRef { bridge: 1, call: 1 }, ..gone }, ..approved(1, 1, HistorySource::McpApproved) });
        let dev = hub.lane(6, "dev");
        dev.sent(active(2, 12), approved(1, 2, HistorySource::McpGranted));
        dev.approved(approved(1, 3, HistorySource::McpGranted));
        dev.approved(approved(1, 4, HistorySource::McpApproved));
        assert_eq!(hub.connections().into_iter().collect::<Vec<_>>(), ["dev", "gone"]);

        let standing: HashMap<String, Standing> = [
            ("gone".to_string(), Standing { closed: Some(refusal::NOT_OPEN_TO_MCP), grants: false }),
            ("dev".to_string(), Standing { closed: None, grants: false }),
        ]
        .into();
        let mut stops = hub.follow_profiles(&standing);
        stops.sort_by_key(|s| s.tab);
        assert_eq!(stops, [Stop { tab: 5, run: 11 }, Stop { tab: 6, run: 12 }]);
        assert_eq!(told.take(), [(1, Response::Refused(refusal::NOT_OPEN_TO_MCP)), (5, Response::Refused(refusal::NOT_OPEN_TO_MCP))]);
        let mut back: Vec<u64> = hub.queue.iter().map(|p| p.call.call).collect();
        back.sort();
        assert_eq!(back, [2, 3], "the granted ones wait for the card");
        assert_eq!(hub.lanes[&6].waiting.iter().map(|a| a.pending.call.call).collect::<Vec<_>>(), [4]);
        assert!(hub.lanes[&6].active.as_ref().is_some_and(|a| matches!(a.phase, Phase::StoppedUnstarted)), "kept until the engine starts or refuses it");
    }

    /// A run the engine could not start is told so, once; one refused as busy waits for its
    /// tab again. A bridge that goes takes its requests and stops its runs.
    #[test]
    fn refusals_and_bridges() {
        let (mut hub, told) = hub();
        hub.lane(5, "dev").sent(active(1, 11), approved(1, 1, HistorySource::McpApproved));
        hub.run_refused(5, 11, Refusal::Busy);
        assert!(hub.has_waiting(5) && told.take().is_empty());
        let next = hub.lane(5, "dev").take_next().unwrap();
        hub.lane(5, "dev").sent(active(1, 12), next);
        hub.run_refused(5, 12, Refusal::NoTab);
        assert_eq!(told.take(), [(1, Response::Error(SafeError::app("the app could not start the run")))]);
        hub.run_refused(5, 12, Refusal::NoTab);
        assert!(told.take().is_empty(), "answered once");

        hub.bridges.insert(1, Bridge::default());
        hub.queue.push(pending(1, 2));
        hub.lane(5, "dev").sent(active(3, 13), approved(1, 3, HistorySource::McpApproved));
        hub.lane(6, "dev2").approved(approved(1, 4, HistorySource::McpApproved));
        let check = hub.job(Job::Estimate { call: CallRef { bridge: 1, call: 2 } });
        assert_eq!(hub.bridge_gone(1), [Stop { tab: 5, run: 13 }]);
        assert!(hub.queue.is_empty() && !hub.has_waiting(6) && !hub.jobs.contains_key(&check) && hub.bridges.is_empty());
        assert!(told.take().is_empty(), "nobody to tell");
    }

    /// A KQL request waiting for its tables holds its call number, a cancel finds it (once), it
    /// goes with its bridge, and no more than the queue's limit wait so.
    #[test]
    fn parked_requests_hold_their_calls() {
        let (mut hub, told) = hub();
        let parked = |bridge: BridgeId, call: u64, connection: &str| Parked {
            call: CallRef { bridge, call },
            connection: connection.into(),
            what: ParkedAsk::Check { sql: "T | take 1".into() },
            read: kql::gate("T | take 1").unwrap(),
        };
        assert!(hub.park(parked(1, 1, "logs")) && hub.park(parked(1, 2, "other")) && hub.park(parked(2, 3, "logs")));
        assert!(hub.call_in_use(CallRef { bridge: 1, call: 1 }));
        assert!(hub.cancel(CallRef { bridge: 1, call: 1 }).found);
        assert!(!hub.cancel(CallRef { bridge: 1, call: 1 }).found);
        assert_eq!(told.take(), [(1, Response::Cancelled)]);
        hub.bridge_gone(2);
        let left: Vec<u64> = hub.unpark_where(|p| p.connection == "logs").iter().map(|p| p.call.call).collect();
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(hub.unpark_where(|_| true).iter().map(|p| p.what.sql().to_string()).collect::<Vec<_>>(), ["T | take 1"]);
        for call in 0..QUEUE_LIMIT as u64 {
            assert!(hub.park(parked(1, call, "logs")));
        }
        assert!(!hub.park(parked(1, 99, "logs")), "full");
    }

    /// A run stopped before it starts moves to `Answered` on `Started` (freeing its call number
    /// and a paused lane) without answering again on `ResultState` or `Done`. `McpRefused` while
    /// still `Sent` answers once and records a rights refusal, and the following `Done` clears
    /// the lane without answering again.
    #[test]
    fn stopped_unstarted_start_and_mcp_refused_answer_once() {
        use kvero_core::driver::Summary;
        use kvero_core::result::ResultState;

        let (mut hub, told) = hub();
        let conns = Connections::load(std::path::PathBuf::new(), None, None);
        let schemas = Schemas::default();
        let now = Instant::now();

        // Stopped before `Started`, then `Started`, `ResultState::Paused`, and `Done`.
        hub.lane(5, "dev").sent(active(1, 11), approved(1, 1, HistorySource::McpApproved));
        let call = CallRef { bridge: 1, call: 1 };
        assert!(hub.cancel(call).found);
        assert_eq!(told.take(), [(1, Response::Cancelled)]);
        assert!(hub.call_in_use(call) && !hub.may_start(5, Activity::Paused));

        hub.run_event(5, 11, &RunEvent::Started, now, &conns, &schemas);
        assert!(hub.lanes[&5].active.as_ref().is_some_and(|a| matches!(a.phase, Phase::Answered)));
        assert!(!hub.call_in_use(call) && hub.may_start(5, Activity::Paused));
        hub.run_event(5, 11, &RunEvent::ResultState { set: 0, state: ResultState::Paused, note: None }, now, &conns, &schemas);
        hub.run_event(5, 11, &RunEvent::Done { summary: Summary::default(), recorded: false }, now, &conns, &schemas);
        assert!(told.take().is_empty(), "never answered a second time");
        assert!(hub.lanes[&5].active.is_none());

        // `McpRefused` arriving while still `Sent`, followed by `Done`.
        hub.lane(5, "dev").sent(active(2, 12), approved(1, 2, HistorySource::McpApproved));
        let call2 = CallRef { bridge: 1, call: 2 };
        hub.run_event(5, 12, &RunEvent::McpRefused(refusal::RIGHTS), now, &conns, &schemas);
        assert_eq!(told.take(), [(2, Response::Refused(refusal::RIGHTS))]);
        assert_eq!(hub.refusal("dev"), Some(refusal::RIGHTS));
        assert!(hub.lanes[&5].active.as_ref().is_some_and(|a| matches!(a.phase, Phase::StoppedUnstarted)));
        hub.run_event(5, 12, &RunEvent::Done { summary: Summary::default(), recorded: false }, now, &conns, &schemas);
        assert!(told.take().is_empty(), "Done after McpRefused does not answer again");
        assert!(hub.lanes[&5].active.is_none() && !hub.call_in_use(call2) && hub.may_start(5, Activity::Idle));
    }
}

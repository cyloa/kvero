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

use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use kvero_core::assist::check::Purpose;
use kvero_core::assist::shape::{self, DescribeScope, Described, LoadedTables, SchemaLimit};
use kvero_core::assist::{KqlNames, Response, SafeError, refusal};
use kvero_core::config::azure::fingerprint;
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
pub use run::{Active, Limits, Phase, RunSpec, Settled, Terms};

/// The refusal of a request whose connection was changed while it was under way: it now goes
/// elsewhere than the request was approved for or was asked at, or a `describe` would show other
/// schemas than it looked at.
pub const PROFILE_CHANGED: &str = "the connection's profile was changed while this request was on its way; call it again";

/// The connection whose profile is `conn` now, if it is open to MCP runs; else why a request on
/// it does not run, and a run on it does not tell what it found.
pub fn open_for_runs(conn: Option<&Connection>) -> Result<&Connection, &'static str> {
    let conn = conn.ok_or(refusal::NOT_OPEN_TO_MCP)?;
    match conn.mcp_level() {
        McpAccess::Run => Ok(conn),
        // Set to `run`, which its login does not allow.
        McpAccess::Schema if conn.mcp == McpAccess::Run => Err(refusal::RIGHTS_ENTRA),
        McpAccess::Schema => Err(refusal::NEEDS_RUN),
        McpAccess::Off => Err(refusal::NOT_OPEN_TO_MCP),
    }
}

/// The profile that a `check_sql`, a `describe` or a request waiting for its tables on connection
/// `id` goes on by, as it is in `conns` now; else why it does not. The connection has to be open
/// to MCP still, and to connect where it did when the request came (`target`, its [`fingerprint`]
/// then, as grants go by it): the engine may have asked the server of before, and the profile's
/// limits are now for another one.
pub fn answers_by<'a>(conns: &'a Connections, id: &str, target: u64) -> Result<&'a Connection, &'static str> {
    at_target(conns, conns.find(id).filter(|c| c.mcp != McpAccess::Off).ok_or(refusal::NOT_OPEN_TO_MCP)?, target)
}

/// As [`answers_by`], for a run or a plan approved for `target`: the connection has to be open to
/// runs still ([`open_for_runs`]).
pub fn runs_by<'a>(conns: &'a Connections, id: &str, target: u64) -> Result<&'a Connection, &'static str> {
    at_target(conns, open_for_runs(conns.find(id))?, target)
}

/// Connection `conn` of `conns`, if it goes to `target` ([`fingerprint`]).
fn at_target<'a>(conns: &'a Connections, conn: &'a Connection, target: u64) -> Result<&'a Connection, &'static str> {
    if fingerprint(conn, conns.file.ssh_profiles()) == target { Ok(conn) } else { Err(PROFILE_CHANGED) }
}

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

/// A `check_sql` or `describe` on its way through the engine. The answer goes by the profile as
/// it is when it goes out: a job keeps no setting of the profile to answer by, only what tells
/// that the profile changed (`target`, and the limit in a describe's `scope`).
#[derive(Clone, Debug)]
pub enum Job {
    /// `asked` is the SQL as the client sent it, whose statement starts at byte `start`: the
    /// statement alone is prepared, and an error's position is told in the client's text.
    Check {
        call: CallRef,
        /// The connection's id: its schema cache tells a KQL answer's names.
        connection: String,
        /// Where the connection went when the request came ([`fingerprint`]).
        target: u64,
        dialect: Engine,
        asked: String,
        start: usize,
    },
    Describe {
        call: CallRef,
        connection: String,
        /// As for a check.
        target: u64,
        scope: DescribeScope,
    },
    /// The planner's estimate of run `run` of tab `tab`, which answers `call`, for the user.
    Estimate { call: CallRef, tab: TabId, run: RunId },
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
    /// Where the connection went when the request came ([`fingerprint`]): the tables on their way
    /// are of there.
    pub target: u64,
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
    /// Connections whose login the engine refused for its rights (a SQL Server login that can
    /// write, or that nothing shows to only read), with which of the two it was last: the profile
    /// form says so. A check that failed says nothing of the login and is not kept. The engine
    /// asks anew before each run, so it holds until a run there passes the check, or the profile
    /// connects elsewhere or as another login (`AppState::config_changed`).
    refused: HashMap<String, &'static str>,
    /// KQL requests waiting for their tables to load, at most [`QUEUE_LIMIT`].
    parked: Vec<Parked>,
    /// Requests a grant covered that went back to wait for the user, and the user is not told yet
    /// ([`Hub::take_returned`]).
    returned: Vec<CallRef>,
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
            refused: HashMap::new(),
            parked: Vec::new(),
            returned: Vec::new(),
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

    /// The terms a run on `conn` runs under now, if a grant of bridge `bridge` covers it (and
    /// counts it).
    pub fn covers(&mut self, bridge: BridgeId, conn: &Connection, ssh: &[SshProfile], now: Instant) -> Option<Terms> {
        self.bridges.get_mut(&bridge)?.covers(conn, ssh, now)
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

    /// Request `p`, which a grant covered, waits for the user after all, where it stood by its
    /// arrival. The user is to be told of it as of any request that waits
    /// ([`Hub::take_returned`]).
    pub fn give_back(&mut self, p: Pending) {
        self.returned.push(p.call);
        self.queue.put_back(p);
    }

    /// The connections of the requests given back to the user since this was last asked, each
    /// once. One answered meanwhile (its connection was closed) does not count.
    pub fn take_returned(&mut self) -> Vec<String> {
        let returned = std::mem::take(&mut self.returned);
        let mut ids: Vec<String> = Vec::new();
        for p in self.queue.iter().filter(|p| returned.contains(&p.call)) {
            if !ids.contains(&p.connection) {
                ids.push(p.connection.clone());
            }
        }
        ids
    }

    /// The waiting request `call`, taken out to be answered.
    pub fn take_queued(&mut self, call: CallRef) -> Option<Pending> {
        self.queue.remove(call)
    }

    /// Every waiting request, taken out to be answered.
    pub fn take_all_queued(&mut self) -> Vec<Pending> {
        self.queue.clear()
    }

    /// What run `run` of tab `tab` answers, while it runs and its answer is still to come.
    pub fn running(&self, tab: TabId, run: RunId) -> Option<&RunSpec> {
        self.lanes.get(&tab)?.active.as_ref().filter(|a| a.spec.run == run && matches!(a.phase, Phase::Running)).map(|a| &a.spec)
    }

    /// What the engine has against the login of connection `id`, if it refused it for its rights.
    pub fn refusal(&self, id: &str) -> Option<&'static str> {
        self.refused.get(id).copied()
    }

    /// Whether the engine has refused the login of any connection for its rights.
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

    /// MCP tab `tab` connects anew before its next request: the run whose paused result the engine
    /// is to end for that, the first time this is asked ([`McpLane::end_paused`]).
    pub fn end_paused(&mut self, tab: TabId) -> Option<Stop> {
        let run = self.lanes.get_mut(&tab)?.end_paused()?;
        Some(Stop { tab, run })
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
    /// from there, from a card that stood for `terms`. The request edited there before waits for
    /// the user again.
    pub fn edit(&mut self, tab: TabId, p: Pending, terms: Terms) {
        let id = p.connection.clone();
        if let Some(before) = self.lane(tab, &id).edit(p, terms) {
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
            Job::Check { call, .. } | Job::Describe { call, .. } | Job::Estimate { call, .. } => call.bridge != bridge,
        });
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

    /// The profiles are now as `conns` has them. What is under way and may not go on by them ends
    /// here, whatever the engine or the server still makes of it, and the client is told why: the
    /// connection goes elsewhere than it did when the request was approved, or came, or it was
    /// closed. That is a run approved for the tab, sent, going on or paused before its answer; a
    /// `check_sql` or `describe` with the engine; a request waiting for the old place's tables.
    /// The runs the engine is to stop.
    ///
    /// Two kinds of request go on when their connection moves, as nothing was approved for them
    /// alone. One that waits for the user's card stays there, and its card shows the place as it
    /// is now. One that a grant covered and that has not started joins it, as the grant ended
    /// with the place it was for.
    pub fn end_outdated(&mut self, conns: &Connections) -> Vec<Stop> {
        let run_ends = |id: &str, target: u64| runs_by(conns, id, target).err();
        let ends = |id: &str, target: u64| answers_by(conns, id, target).err();
        let (mut stops, mut unapproved, mut ended) = (Vec::new(), Vec::new(), Vec::new());
        for (&tab, lane) in &mut self.lanes {
            let mut end = |a: &Approved, why: &'static str| match a.source {
                HistorySource::McpGranted if why == PROFILE_CHANGED => unapproved.push(a.pending.clone()),
                _ => ended.push((a.pending.call, why)),
            };
            for a in lane.take_waiting(|a| run_ends(&a.pending.connection, a.terms.target).is_some()) {
                end(&a, run_ends(&a.pending.connection, a.terms.target).unwrap_or(PROFILE_CHANGED));
            }
            let Some(a) = lane.active.as_ref().filter(|a| !a.is_answered()) else { continue };
            let Some(why) = run_ends(&a.spec.connection, a.spec.terms.target) else { continue };
            match a.unstarted() {
                Some(a) => end(a, why),
                None => ended.push((a.spec.call, why)),
            }
            stops.extend(lane.stop().map(|run| Stop { tab, run }));
        }
        self.jobs.retain(|_, j| {
            let (Job::Check { call, connection, target, .. } | Job::Describe { call, connection, target, .. }) = j else { return true };
            let why = ends(connection, *target);
            ended.extend(why.map(|why| (*call, why)));
            why.is_none()
        });
        for p in self.unpark_where(|p| ends(&p.connection, p.target).is_some()) {
            ended.push((p.call, ends(&p.connection, p.target).unwrap_or(PROFILE_CHANGED)));
        }
        for p in unapproved {
            self.give_back(p);
        }
        for (call, why) in ended {
            self.answer(call, &Response::Refused(why));
        }
        stops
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
        let mut back = Vec::new();
        for (&tab, lane) in &mut self.lanes {
            let Some(Phase::Sent(p)) = lane.active.as_ref().map(|a| &a.phase) else { continue };
            if p.source != HistorySource::McpGranted || of(&p.pending.connection).grants {
                continue;
            }
            let p = p.pending.clone();
            stops.extend(lane.stop().map(|run| Stop { tab, run }));
            back.push(p);
        }
        // So do the granted requests waiting for their tab.
        for lane in self.lanes.values_mut() {
            back.extend(lane.ungranted(|id| !of(id).grants));
        }
        for p in back {
            self.give_back(p);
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

    /// The engine prepared the statement of a `check_sql`: the client gets its columns as its
    /// profile in `conns` lets it, or its error with the position in the text it sent. `schemas`
    /// holds the connections' schema caches: the names of a KQL query's columns go only as
    /// [`KqlNames`] lets them, as a query can name columns after values of the data
    /// (PLAN-APPINSIGHTS section 9); that goes by the text and the caches, by no setting.
    pub fn checked(&mut self, job: u64, result: &Result<Vec<Column>, DbError>, conns: &Connections, schemas: &Schemas) {
        let Some(Job::Check { call, connection, target, dialect, asked, start }) = self.jobs.remove(&job) else { return };
        let conn = match answers_by(conns, &connection, target) {
            Ok(c) => c,
            Err(why) => return self.answer(call, &Response::Refused(why)),
        };
        let r = match result {
            Ok(cols) if dialect.language() == Language::Kql => {
                let names = KqlNames::of(&asked, &LoadedTables::new(schemas.cache(&connection)));
                Response::Checked(shape::kql_columns(cols, &names))
            }
            Ok(cols) => Response::Checked(shape::columns(cols, &SchemaLimit::of(conn))),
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

    /// A page of a `describe` came: the client gets it as its profile in `conns` lets it. Once
    /// the profile names other schemas than when the call came, the page does not fit it: the
    /// engine counted the tables of the schemas of before, and does not name the ones hidden
    /// since, which code from the catalog may hold. The client calls again then.
    pub fn described(&mut self, job: u64, result: &Result<Described, DbError>, conns: &Connections) {
        let Some(Job::Describe { call, connection, target, scope }) = self.jobs.remove(&job) else { return };
        let conn = match answers_by(conns, &connection, target) {
            Ok(c) if SchemaLimit::of(c).same_schemas(&scope.limit) => c,
            Ok(_) => return self.answer(call, &Response::Refused(PROFILE_CHANGED)),
            Err(why) => return self.answer(call, &Response::Refused(why)),
        };
        let r = match result {
            Ok(d) => Response::Description(shape::description(conn, &scope, d)),
            Err(e) => Response::Error(kvero_core::assist::errors::safe_error(conn.engine, e, "")),
        };
        self.answer(call, &r);
    }

    /// The answer to the estimate `job` came: the tab and the run it is of. It is for the user,
    /// and never sent to the client.
    pub fn estimated(&mut self, job: u64) -> Option<(TabId, RunId)> {
        let Some(Job::Estimate { tab, run, .. }) = self.jobs.remove(&job) else { return None };
        Some((tab, run))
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
    /// the client gets its answer when the run comes to one ([`Active::answer`]). `conns` holds
    /// the profile it is told by, `schemas` the schema caches a KQL result's names are told by.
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
                // What holds of the login until it is changed. That the check failed this time
                // is told to the client only: the next one may pass.
                if matches!(*reason, refusal::RIGHTS | refusal::RIGHTS_UNKNOWN) {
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
                let settled = a.result_state(*state, now);
                if let Some(r) = a.answer(settled, runs_by(conns, &a.spec.connection, a.spec.terms.target)) {
                    a.set_answered();
                    let call = a.spec.call;
                    self.answer(call, &r);
                }
            }
            RunEvent::StatementDone { summary, .. } => a.statement_done(summary),
            RunEvent::Done { summary, .. } => {
                let Some(mut a) = lane.active.take() else { return };
                let settled = a.run_done(summary);
                if let Some(r) = a.answer(settled, runs_by(conns, &a.spec.connection, a.spec.terms.target)) {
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
    use std::sync::Arc;

    use super::*;
    use kvero_core::assist::wire;
    use kvero_core::config::Env;
    use kvero_core::driver::{ColumnKind, Engine, SqlPosition, Stage, Summary};
    use kvero_core::result::{ChunkBuilder, ResultState};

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
            terms: Terms { limits: Limits { counts, schema: SchemaLimit::default() }, target: 0 },
        }
    }

    /// The terms of an approval for "dev" that shows everything.
    pub(super) fn terms() -> Terms {
        Terms::of(&conn("dev", None), &[])
    }

    /// Call `call` of bridge `bridge` on "dev", approved as `source` says.
    pub(super) fn approved(bridge: BridgeId, call: u64, source: HistorySource) -> Approved {
        Approved { pending: pending(bridge, call), source, sql: "select 1".into(), send_back: true, terms: terms() }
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
        hub.edit(5, pending(1, 4), terms());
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
        let check = hub.job(Job::Estimate { call: CallRef { bridge: 1, call: 3 }, tab: 5, run: 13 });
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
            target: 0,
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

    /// What the engine has against a login is kept with which of the two it is, so that nobody
    /// reads that a login writes of which that is not known. A check that failed or took too long
    /// is told to the client and not kept, and leaves what was known before. A run that starts has
    /// passed the check. The words of the server that the engine gives the user before a refusal
    /// do not reach the client.
    #[test]
    fn a_refusal_for_the_rights_is_kept_only_where_it_is_the_logins() {
        let (mut hub, told) = hub();
        let conns = Connections::load(std::path::PathBuf::new(), None, None);
        let schemas = Schemas::default();
        let now = Instant::now();
        let mut n = 0;
        let mut refused = |hub: &mut Hub, reason: &'static str| {
            n += 1;
            hub.lane(5, "dev").sent(active(n, 10 + n), approved(1, n, HistorySource::McpApproved));
            hub.run_event(5, 10 + n, &RunEvent::Started, now, &conns, &schemas);
            let server = RunEvent::Message(kvero_core::driver::Message::warning("error of the server: CANARY"));
            hub.run_event(5, 10 + n, &server, now, &conns, &schemas);
            hub.run_event(5, 10 + n, &RunEvent::McpRefused(reason), now, &conns, &schemas);
            hub.run_event(5, 10 + n, &RunEvent::Done { summary: Summary::default(), recorded: false }, now, &conns, &schemas);
            assert_eq!(told.take(), [(n, Response::Refused(reason))], "the reason alone, once");
        };
        for failed in [refusal::RIGHTS_UNANSWERED, refusal::RIGHTS_LATE] {
            refused(&mut hub, failed);
            assert!(hub.refusal("dev").is_none() && !hub.any_refusal(), "{failed}");
        }
        for known in [refusal::RIGHTS, refusal::RIGHTS_UNKNOWN, refusal::RIGHTS] {
            refused(&mut hub, known);
            assert_eq!(hub.refusal("dev"), Some(known));
            refused(&mut hub, refusal::RIGHTS_LATE);
            assert_eq!(hub.refusal("dev"), Some(known), "as before");
        }
        hub.lane(5, "dev").sent(active(90, 100), approved(1, 90, HistorySource::McpApproved));
        hub.run_event(5, 100, &RunEvent::Started, now, &conns, &schemas);
        hub.run_event(5, 100, &RunEvent::StatementStarted { index: 0, range: 0..1 }, now, &conns, &schemas);
        assert!(!hub.any_refusal(), "the run passed the check");
    }

    /// `connections.toml` in a folder of its own with the profile "dev", which the user changes
    /// while a request is on its way.
    struct Profiles {
        dir: tempfile::TempDir,
        conns: Connections,
    }

    impl Profiles {
        /// "dev" on PostgreSQL, open to MCP runs, with `keys` more in its profile.
        fn new(keys: &str) -> Profiles {
            Profiles::of(&format!("{DEV}{keys}"))
        }

        /// The file is `text`, and the user agreed to what it opens: it is the first one read.
        fn of(text: &str) -> Profiles {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("connections.toml");
            std::fs::write(&path, text).unwrap();
            Profiles { dir, conns: Connections::load(path, None, None) }
        }

        /// The file is `text` from now on, and read again.
        fn set(&mut self, text: &str) {
            std::fs::write(self.dir.path().join("connections.toml"), text).unwrap();
            self.conns.reload().unwrap();
        }

        fn dev(&self) -> Connection {
            self.conns.get("dev").unwrap()
        }

        fn target(&self) -> u64 {
            self.terms().target
        }

        /// The terms of an approval as the profile is now.
        fn terms(&self) -> Terms {
            Terms::of(&self.dev(), self.conns.file.ssh_profiles())
        }
    }

    const DEV: &str = "[[connection]]\nid = \"dev\"\nname = \"Dev\"\nengine = \"postgres\"\nhost = \"db\"\nmcp = \"run\"\n";

    /// Columns `names`, each of a type in the schema `finance`.
    fn money(names: &[&str]) -> Vec<Column> {
        names.iter().map(|n| Column::new(*n, "finance.money", ColumnKind::Other)).collect()
    }

    fn not_a_column() -> DbError {
        DbError::new(Stage::Query, "column \"nope\" does not exist").with_sqlstate("42703").with_position(SqlPosition::Offset(7)).at_prepare()
    }

    /// The one answer the client got, and the line it reads.
    fn one_answer(told: &Told) -> (Response, String) {
        let mut said = told.take();
        assert_eq!(said.len(), 1, "{said:?}");
        let (call, r) = said.pop().unwrap();
        let line = wire::encode_response(call, &r);
        (r, line)
    }

    /// What a `check_sql` of `asked` on "dev" is answered when the profile, opened with `keys`,
    /// turns into `then` before `result` comes.
    fn check_answer(keys: &str, then: &str, asked: &str, result: Result<Vec<Column>, DbError>) -> (Response, String) {
        let (mut hub, told) = hub();
        let mut p = Profiles::new(keys);
        let call = CallRef { bridge: 1, call: 1 };
        let job = Job::Check { call, connection: "dev".into(), target: p.target(), dialect: p.dev().engine, asked: asked.into(), start: 0 };
        let job = hub.job(job);
        p.set(then);
        hub.checked(job, &result, &p.conns, &Schemas::default());
        one_answer(&told)
    }

    const ASKED: &str = "SELECT nope, total FROM orders";

    /// A `check_sql` on a connection removed while the engine prepared it is refused, whether
    /// the statement prepared or failed.
    #[test]
    fn a_check_on_a_removed_connection_is_refused() {
        for result in [Ok(money(&["total"])), Err(not_a_column())] {
            assert_eq!(check_answer("", "", ASKED, result).0, Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
    }

    /// So is one on a connection closed to MCP meanwhile, in KQL too; one closed to runs alone
    /// is still open to checks.
    #[test]
    fn a_check_on_a_closed_connection_is_refused() {
        for result in [Ok(money(&["total"])), Err(not_a_column())] {
            let off = DEV.replace("\"run\"", "\"off\"");
            assert_eq!(check_answer("", &off, ASKED, result).0, Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
        let schema = DEV.replace("\"run\"", "\"schema\"");
        let (r, _) = check_answer("", &schema, ASKED, Ok(money(&["total"])));
        assert_eq!(r, Response::Checked(shape::columns(&money(&["total"]), &SchemaLimit::default())));

        let logs = DEV.replace("postgres\"\nhost = \"db", "azure-logs\"\nworkspace = \"aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa");
        for (then, open) in [(logs.clone(), true), (logs.replace("\"run\"", "\"off\""), false)] {
            let (mut hub, told) = hub();
            let mut p = Profiles::of(&logs);
            let call = CallRef { bridge: 1, call: 1 };
            let asked = "T | project Name".to_string();
            let job = hub.job(Job::Check { call, connection: "dev".into(), target: p.target(), dialect: Engine::AzureLogs, asked, start: 0 });
            p.set(&then);
            let columns = ["Name", "jane@acme.example"].map(|n| Column::new(n, "string", ColumnKind::Text));
            hub.checked(job, &Ok(columns.to_vec()), &p.conns, &Schemas::default());
            let (r, line) = one_answer(&told);
            assert_eq!(matches!(r, Response::Checked(_)), open, "{line}");
            assert!(!line.contains("jane"), "a name that may come from the data: {line}");
            assert!(open || r == Response::Refused(refusal::NOT_OPEN_TO_MCP), "{line}");
        }
    }

    /// The schemas are those the profile names when the answer goes out, not those it named when
    /// the request came. A check waits for nobody's approval, so more of them show too.
    #[test]
    fn a_check_shows_the_schemas_of_the_profile_now() {
        let limited = format!("{DEV}mcp_schemas = [\"public\"]\n");
        let (_, line) = check_answer("", &limited, ASKED, Ok(money(&["total"])));
        assert!(line.contains("\"money\"") && !line.contains("finance"), "{line}");
        let (_, line) = check_answer("mcp_schemas = [\"public\"]\n", DEV, ASKED, Ok(money(&["total"])));
        assert!(line.contains("\"finance.money\""), "{line}");
        let (r, line) = check_answer("", &limited, ASKED, Err(not_a_column()));
        assert!(matches!(&r, Response::Error(e) if e.message == "column does not exist" && e.position.is_some()), "{line}");
        assert!(line.contains("\"nope\""), "the client's own name: {line}");
    }

    /// An unchanged profile answers a check as ever; a change of its name or environment, and a
    /// change of another profile, are none that matter.
    #[test]
    fn a_check_on_an_unchanged_connection_is_answered() {
        let other = DEV.replace("\"dev\"", "\"dev2\"").replace("\"Dev\"", "\"Two\"");
        for then in [DEV.to_string(), format!("{}env = \"prod\"\n", DEV.replace("\"Dev\"", "\"Shop\"")), format!("{other}\n{DEV}")] {
            let (_, line) = check_answer("", &then, ASKED, Ok(money(&["total"])));
            assert!(line.contains("\"total\"") && line.contains("\"finance.money\""), "{line}");
            let (r, _) = check_answer("", &then, ASKED, Err(not_a_column()));
            assert!(matches!(r, Response::Error(_)), "{r:?}");
        }
    }

    /// A profile pointed at another server or engine under a check: what came is of the server of
    /// before, and the profile's limits are for the one now, so the client asks again.
    #[test]
    fn a_check_of_another_target_is_not_answered_by_this_ones_profile() {
        for (was, then) in [("host = \"db\"", "host = \"other\""), ("engine = \"postgres\"", "engine = \"mssql\"")] {
            for result in [Ok(money(&["total"])), Err(not_a_column())] {
                let (r, _) = check_answer("mcp_schemas = [\"public\"]\n", &DEV.replace(was, then), ASKED, result);
                assert_eq!(r, Response::Refused(PROFILE_CHANGED), "{then}");
            }
        }
    }

    /// A `describe` follows the profile too. The page the engine loaded is for the schemas the
    /// profile named when the call came: its count of tables, and the hidden names that code
    /// from the catalog is searched for. With other schemas the client calls again.
    #[test]
    fn a_describe_follows_the_profile() {
        use kvero_core::assist::shape::DescribedTable;
        use kvero_core::schema::{SchemaPath, TableDetails, TableExtra, TableInfo, TableKind};
        let answer = |keys: &str, then: &str, failed: bool| {
            let (mut hub, told) = hub();
            let mut p = Profiles::new(keys);
            let scope = DescribeScope::new(&p.dev(), Some("orders"), 0);
            let job = hub.job(Job::Describe { call: CallRef { bridge: 1, call: 1 }, connection: "dev".into(), target: p.target(), scope });
            p.set(then);
            let extra = TableExtra { definition: Some("SELECT * FROM finance.ledger".into()), ..TableExtra::default() };
            let orders = DescribedTable {
                path: SchemaPath::new(None, Some("public")),
                info: TableInfo::new("orders", TableKind::View),
                columns: Some(Vec::new()),
                details: Some(TableDetails { extra: Some(extra), ..TableDetails::default() }),
            };
            let page = Described { tables: vec![orders], total: 7, ..Described::default() };
            hub.described(job, &if failed { Err(not_a_column()) } else { Ok(page) }, &p.conns);
            one_answer(&told)
        };
        let details = "mcp_details = true\n";
        let (_, line) = answer(details, &format!("{DEV}{details}"), false);
        assert!(line.contains("orders") && line.contains("finance.ledger"), "unchanged: {line}");
        let (_, line) = answer(details, DEV, false);
        assert!(line.contains("orders") && !line.contains("finance"), "without the details: {line}");
        for failed in [false, true] {
            let limited = format!("{DEV}{details}mcp_schemas = [\"public\"]\n");
            assert_eq!(answer(details, &limited, failed).0, Response::Refused(PROFILE_CHANGED), "the view names a schema hidden since");
            assert_eq!(answer(details, &DEV.replace("host = \"db\"", "host = \"other\""), failed).0, Response::Refused(PROFILE_CHANGED));
            assert_eq!(answer(details, &DEV.replace("\"run\"", "\"off\""), failed).0, Response::Refused(refusal::NOT_OPEN_TO_MCP));
            assert_eq!(answer(details, "", failed).0, Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
    }

    /// Where a run's answer goes out.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum End {
        /// At the pause of the last statement's result.
        Paused,
        /// At the run's end.
        Done,
        /// At the end of a run the user cancelled in its last statement.
        Cancelled,
    }

    /// What a run of two statements on "dev" is answered at `end`, when the profile, opened with
    /// `keys`, turns into `then` after the first statement ended and the second one's columns
    /// came. The user edited the SQL and keeps the edit with `kept`. Nothing told the hub of
    /// the change ([`Hub::follow_profiles`]).
    fn run_answer(keys: &str, then: &str, end: End, kept: bool) -> (Response, String) {
        let (mut hub, told) = hub();
        let mut p = Profiles::new(keys);
        let mut a = approved(1, 1, HistorySource::McpApproved);
        a.sql = "select one from t; select two from t".into();
        a.pending.sql = if kept { "select one from t".into() } else { a.sql.clone() };
        a.send_back = !kept;
        a.terms = p.terms();
        let run = Active::new(RunSpec::new(&a, 11, &p.dev(), vec![0..17, 19..36]));
        hub.lane(5, "dev").sent(run, a);
        let (now, schemas) = (Instant::now(), Schemas::default());
        let mut send = |conns: &Connections, ev: RunEvent| hub.run_event(5, 11, &ev, now, conns, &schemas);
        let rows = |n: i64| {
            let mut b = ChunkBuilder::new(1);
            (0..n).for_each(|v| {
                b.push_i64(v);
                b.end_row();
            });
            Arc::new(b.take().unwrap())
        };
        send(&p.conns, RunEvent::Started);
        send(&p.conns, RunEvent::StatementStarted { index: 0, range: 0..17 });
        send(&p.conns, RunEvent::Columns { set: 0, columns: money(&["one"]).into() });
        send(&p.conns, RunEvent::Rows { set: 0, chunk: rows(3) });
        send(&p.conns, RunEvent::ResultState { set: 0, state: ResultState::Truncated, note: None });
        send(&p.conns, RunEvent::StatementDone { index: 0, summary: Summary::default() });
        send(&p.conns, RunEvent::StatementStarted { index: 1, range: 19..36 });
        send(&p.conns, RunEvent::Columns { set: 1, columns: money(&["two"]).into() });
        p.set(then);
        send(&p.conns, RunEvent::Rows { set: 1, chunk: rows(4) });
        match end {
            End::Paused => send(&p.conns, RunEvent::ResultState { set: 1, state: ResultState::Paused, note: None }),
            End::Done | End::Cancelled => {
                let summary = Summary { cancelled: end == End::Cancelled, ..Summary::default() };
                send(&p.conns, RunEvent::StatementDone { index: 1, summary: summary.clone() });
                send(&p.conns, RunEvent::Done { summary, recorded: true });
            }
        }
        one_answer(&told)
    }

    const ENDS: [End; 3] = [End::Paused, End::Done, End::Cancelled];

    /// The first column's name and type, the rows and the more-rows flag of each statement of a
    /// run's answer, each with one result set.
    fn sets(r: &Response) -> Vec<(&str, &str, Option<u64>, Option<bool>)> {
        let Response::Ran(shape) = r else { panic!("{r:?}") };
        let first = shape.statements.iter().map(|s| (&s.sets[0], &s.sets[0].columns[0]));
        first.map(|(set, c)| (c.name.as_str(), c.type_name.as_str(), set.rows, set.more)).collect()
    }

    /// A run on an unchanged profile is answered with everything it lets the client see.
    #[test]
    fn a_run_on_an_unchanged_profile_shows_what_it_did() {
        for end in ENDS {
            let (r, line) = run_answer("", DEV, end, false);
            assert_eq!(sets(&r), [("one", "finance.money", Some(3), Some(true)), ("two", "finance.money", Some(4), Some(end == End::Paused))], "{end:?}");
            assert!(line.contains("finance.money") && line.contains("\"rows\":3") && line.contains("\"more_rows\":true"), "{line}");
            let keys = "mcp_schemas = [\"finance\"]\nmcp_counts = false\n";
            let (r, _) = run_answer(keys, &format!("{DEV}{keys}"), end, false);
            assert_eq!(sets(&r), [("one", "finance.money", None, None), ("two", "finance.money", None, None)], "{end:?}");
        }
    }

    /// Schemas hidden while a run is going are hidden in its whole answer: in the statement that
    /// ended before the change as in the one after it, at the last one's pause as at the end.
    #[test]
    fn schemas_hidden_during_a_run_are_hidden_in_its_answer() {
        for end in ENDS {
            let (r, line) = run_answer("", &format!("{DEV}mcp_schemas = [\"public\"]\n"), end, false);
            assert_eq!(sets(&r), [("one", "money", Some(3), Some(true)), ("two", "money", Some(4), Some(end == End::Paused))], "{end:?}");
            assert!(!line.contains("finance") && line.contains("\"rows\":3"), "{line}");
        }
    }

    /// So do counts turned off while it is going: neither the rows nor whether there are more.
    #[test]
    fn counts_turned_off_during_a_run_are_not_in_its_answer() {
        for end in ENDS {
            let (r, line) = run_answer("", &format!("{DEV}mcp_counts = false\n"), end, false);
            assert_eq!(sets(&r), [("one", "finance.money", None, None), ("two", "finance.money", None, None)], "{end:?}");
            assert!(!line.contains("\"rows\"") && !line.contains("more_rows"), "{line}");
        }
    }

    /// Settings loosened while a run is going change nothing in its answer: it was approved as
    /// the profile was.
    #[test]
    fn settings_loosened_during_a_run_show_nothing_more() {
        for end in ENDS {
            let (r, line) = run_answer("mcp_schemas = [\"public\"]\nmcp_counts = false\n", DEV, end, false);
            assert_eq!(sets(&r), [("one", "money", None, None), ("two", "money", None, None)], "{end:?}");
            assert!(!line.contains("finance") && !line.contains("\"rows\"") && !line.contains("more_rows"), "{line}");
            // One schema for another: neither list has what the other hides.
            let (r, _) = run_answer("mcp_schemas = [\"public\"]\n", &format!("{DEV}mcp_schemas = [\"finance\"]\n"), end, false);
            assert_eq!(sets(&r).iter().map(|s| s.1).collect::<Vec<_>>(), ["money", "money"], "{end:?}");
        }
    }

    /// The user's kept edit stays home whatever the profile does meanwhile: the names only it
    /// writes are withheld, and the types follow the profile.
    #[test]
    fn a_kept_edit_stays_home_under_a_changed_profile() {
        for end in ENDS {
            let (r, line) = run_answer("", &format!("{DEV}mcp_schemas = []\n"), end, true);
            assert_eq!(sets(&r).iter().map(|s| (s.0, s.1)).collect::<Vec<_>>(), [("one", "money"), ("(withheld)", "money")], "{end:?}");
            assert!(!line.contains("two") && !line.contains("finance"), "{line}");
        }
    }

    /// A run whose connection was closed or removed tells nothing it found, also when an event
    /// of it comes before the hub is told of the change.
    #[test]
    fn a_run_on_a_closed_connection_tells_nothing() {
        for end in ENDS {
            assert_eq!(run_answer("", &DEV.replace("\"run\"", "\"schema\""), end, false).0, Response::Refused(refusal::NEEDS_RUN), "{end:?}");
            assert_eq!(run_answer("", &DEV.replace("\"run\"", "\"off\""), end, false).0, Response::Refused(refusal::NOT_OPEN_TO_MCP), "{end:?}");
            assert_eq!(run_answer("", "", end, false).0, Response::Refused(refusal::NOT_OPEN_TO_MCP), "{end:?}");
        }
    }

    /// So does one whose connection was pointed at another server or login: what it found is of
    /// the old one, and the profile's limits are for the new one.
    #[test]
    fn a_run_on_a_moved_connection_tells_nothing() {
        for (was, then) in [("host = \"db\"", "host = \"other\""), ("host = \"db\"", "host = \"db\"\nuser = \"somebody\"")] {
            for end in ENDS {
                assert_eq!(run_answer("", &DEV.replace(was, then), end, false).0, Response::Refused(PROFILE_CHANGED), "{then}, {end:?}");
            }
        }
    }

    /// Everything under way on "dev" as it moves: what was approved for the old place, runs there
    /// or asks something of it is refused, once, and its run stopped. What waits for the user's
    /// card stays there, and what only a grant covered and has not started joins it. A result
    /// answered before stays the user's to read.
    #[test]
    fn what_is_under_way_ends_as_its_connection_moves() {
        let old = Profiles::new("").terms();
        let parked = |call: u64, target: u64| Parked {
            call: CallRef { bridge: 1, call },
            connection: "dev".into(),
            target,
            what: ParkedAsk::Check { sql: "T | take 1".into() },
            read: kql::gate("T | take 1").unwrap(),
        };
        // The lane of "dev" with run 11 for call 1, in `phase`, and what else is under way.
        let busy = |source: HistorySource, phase: Option<Phase>| {
            let (mut hub, told) = hub();
            hub.queue.push(pending(1, 2));
            let own = |call: u64, source: HistorySource| Approved { terms: old.clone(), ..approved(1, call, source) };
            let mut run = active(1, 11);
            run.spec.terms = old.clone();
            let lane = hub.lane(5, "dev");
            lane.sent(run, own(1, source));
            if let Some(phase) = phase {
                lane.active.as_mut().unwrap().phase = phase;
            }
            lane.approved(own(3, HistorySource::McpApproved));
            lane.approved(own(4, HistorySource::McpGranted));
            let (connection, target) = ("dev".to_string(), old.target);
            let asked = String::from("select 1");
            hub.job(Job::Check { call: CallRef { bridge: 1, call: 5 }, connection: connection.clone(), target, dialect: Engine::Postgres, asked, start: 0 });
            let scope = DescribeScope::new(&conn("dev", None), None, 0);
            hub.job(Job::Describe { call: CallRef { bridge: 1, call: 6 }, connection, target, scope });
            assert!(hub.park(parked(7, target)));
            (hub, told)
        };
        let refused = |told: &Told| {
            let mut calls: Vec<u64> =
                told.take().into_iter().map(|(call, r)| (r == Response::Refused(PROFILE_CHANGED), call)).map(|(ok, call)| call * u64::from(ok)).collect();
            calls.sort();
            calls
        };
        let queued = |hub: &Hub| {
            let mut calls: Vec<u64> = hub.queue.iter().map(|p| p.call.call).collect();
            calls.sort();
            calls
        };
        let mut p = Profiles::new("");

        // Only what the profile is called or shows: nothing ends.
        p.set(&format!("{}env = \"prod\"\nmcp_counts = false\n", DEV.replace("\"Dev\"", "\"Shop\"")));
        let (mut hub, told) = busy(HistorySource::McpApproved, None);
        assert_eq!(hub.end_outdated(&p.conns), []);
        assert!(told.take().is_empty() && queued(&hub) == [2] && hub.jobs.len() == 2 && hub.parked.len() == 1);

        p.set(&DEV.replace("host = \"db\"", "host = \"other\""));
        let stop = [Stop { tab: 5, run: 11 }];
        // Its run approved and not started, or started under either kind of approval.
        for (source, phase) in
            [(HistorySource::McpApproved, None), (HistorySource::McpApproved, Some(Phase::Running)), (HistorySource::McpGranted, Some(Phase::Running))]
        {
            let (mut hub, told) = busy(source, phase.clone());
            assert_eq!(hub.end_outdated(&p.conns), stop, "{source:?}, {phase:?}");
            assert_eq!(refused(&told), [1, 3, 5, 6, 7], "{source:?}, {phase:?}");
            assert_eq!(queued(&hub), [2, 4], "{source:?}, {phase:?}");
            assert!(hub.jobs.is_empty() && hub.parked.is_empty() && !hub.has_waiting(5));
            assert_eq!(hub.end_outdated(&p.conns), [], "ended once");
            assert!(told.take().is_empty());
        }
        // A grant covered it, and it has not started: nobody approved it for the new place.
        let (mut hub, told) = busy(HistorySource::McpGranted, None);
        assert_eq!(hub.end_outdated(&p.conns), stop);
        assert_eq!((refused(&told), queued(&hub)), (vec![3, 5, 6, 7], vec![1, 2, 4]));
        // Closed to runs in the same edit: no card could be shown for the granted ones either. A
        // check may go on where only runs may not, but not elsewhere.
        let elsewhere = DEV.replace("host = \"db\"", "host = \"other\"");
        for (level, run, check) in [("schema", refusal::NEEDS_RUN, PROFILE_CHANGED), ("off", refusal::NOT_OPEN_TO_MCP, refusal::NOT_OPEN_TO_MCP)] {
            let mut p = Profiles::new("");
            p.set(&elsewhere.replace("\"run\"", &format!("\"{level}\"")));
            for source in [HistorySource::McpApproved, HistorySource::McpGranted] {
                let (mut hub, told) = busy(source, None);
                assert_eq!(hub.end_outdated(&p.conns), stop, "{level}, {source:?}");
                let mut said = told.take();
                said.sort_by_key(|(call, _)| *call);
                let expected = [(1, run), (3, run), (4, run), (5, check), (6, check), (7, check)].map(|(call, why)| (call, Response::Refused(why)));
                assert_eq!(said, expected, "{level}, {source:?}");
                assert_eq!(queued(&hub), [2], "the one on the card is `follow_profiles`' to end");
            }
        }
        // Answered: its paused result is left alone.
        let (mut hub, told) = busy(HistorySource::McpApproved, Some(Phase::Answered));
        assert_eq!(hub.end_outdated(&p.conns), []);
        assert_eq!(refused(&told), [3, 5, 6, 7]);
    }

    /// A plan goes by the stricter of the profile when it was asked for and now, and by none
    /// once the connection is closed to runs. So does the error of a plan that failed.
    #[test]
    fn a_plan_follows_the_profile() {
        use kvero_core::assist::shape::PlanStep;
        let answer = |keys: &str, then: &str, failed: bool| {
            let (mut hub, told) = hub();
            let mut p = Profiles::new(keys);
            let mut a = approved(1, 1, HistorySource::McpApproved);
            a.pending.ask = Ask::Explain;
            a.terms = p.terms();
            let run = Active::new(RunSpec::new(&a, 11, &p.dev(), std::iter::once(0..8).collect()));
            hub.lane(5, "dev").sent(run, a);
            let (now, schemas) = (Instant::now(), Schemas::default());
            hub.run_event(5, 11, &RunEvent::Started, now, &p.conns, &schemas);
            let step =
                PlanStep { depth: 0, op: "Seq Scan", schema: Some("finance".into()), relation: Some("ledger".into()), index: None, rows: None, cost: None };
            hub.run_event(5, 11, &RunEvent::Explained(if failed { Err(not_a_column()) } else { Ok(vec![step]) }), now, &p.conns, &schemas);
            p.set(then);
            hub.run_event(5, 11, &RunEvent::Done { summary: Summary::default(), recorded: false }, now, &p.conns, &schemas);
            one_answer(&told)
        };
        let limited = "mcp_schemas = [\"public\"]\n";
        let (_, line) = answer("", DEV, false);
        assert!(line.contains("finance") && line.contains("ledger"), "unchanged: {line}");
        for (keys, then) in [("", format!("{DEV}{limited}")), (limited, DEV.to_string())] {
            let (r, line) = answer(keys, &then, false);
            assert!(matches!(r, Response::Plan(_)) && line.contains("hidden") && !line.contains("finance") && !line.contains("ledger"), "{line}");
        }
        assert!(matches!(answer("", DEV, true).0, Response::Error(_)));
        for failed in [false, true] {
            assert_eq!(answer("", &DEV.replace("\"run\"", "\"schema\""), failed).0, Response::Refused(refusal::NEEDS_RUN));
            assert_eq!(answer("", "", failed).0, Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
    }
}

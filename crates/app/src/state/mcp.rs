//! The window's side of MCP clients' requests (PLAN-MCP sections 3 and 6): requests from
//! the control socket, the request card, MCP tabs, and proposals opened as tabs. The hub
//! (`crate::mcp_hub`) keeps the requests and each MCP tab's lane, and builds the answers from
//! the engine's events; here the window opens the tabs, sends the runs and shows the card.
//!
//! What goes back to the client is always an `assist::Response`, built in `kvero_core::assist` from
//! schema parts, column metadata, counts and the app's own words, through the hub's link. The
//! grid's rows never pass through here: of a run only its events' counts are read.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use kvero_core::assist::check::{self, Purpose};
use kvero_core::assist::shape::{self, DescribeScope, LoadedTables, SchemaLimit};
use kvero_core::assist::{Request, Response, UserText, refusal};
use kvero_core::config::{Connection, Env, McpAccess};
use kvero_core::driver::{DbError, Engine, Language, TimeRange};
use kvero_core::kql;
use kvero_core::query::outline;
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_core::sql::Batch;
use kvero_engine::{Command, Event, HistorySource, TabId};
use kvero_ui::canvas::{Canvas, Rect};
use kvero_ui::metrics::{CHECKBOX_SIZE, GAP, PANE_PAD};
use kvero_ui::text::Face;
use kvero_ui::widgets::buttons::checkbox;
use kvero_ui::widgets::card::{Card, CardAction, Fact};
use kvero_ui::widgets::{ButtonKind, Host, Input, Ui};

use super::{AppState, Modal};
use crate::control::ControlLink;
use crate::mcp_hub::{Active, Approved, Ask, CallRef, GRANT_MINUTES, GrantFor, Job, Parked, ParkedAsk, Pending, RunSpec, Standing, Stop, grants_allowed};
use crate::tab::{QueryTab, RunText, TabKind};

/// The refusal of a request whose call number an earlier request still uses.
pub const CALL_IN_USE: &str = "this call number belongs to a request that is not answered yet; give each call a number of its own";

/// How long a card's answering buttons wait after it appears or the window comes back.
pub const ARM_DELAY: Duration = Duration::from_secs(1);

/// A request on screen.
pub struct RequestCard {
    pub card: Card<CardCmd>,
    pub call: CallRef,
    /// The connection's profile as the card shows it (its name, environment and grants).
    profile: Connection,
    session: Option<usize>,
    timed: Option<usize>,
}

/// What a button of the request card does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardCmd {
    /// The request is rejected, with the reason typed on the card.
    Reject,
    /// Every request waiting is rejected.
    RejectAll,
    /// The request's SQL goes into its MCP tab, to be edited and run from there.
    Edit,
    /// The request runs (or its plan is fetched), under the grant ticked on the card.
    Run,
}

impl AppState {
    /// Where answers to bridges go: the control socket's server.
    pub fn set_control(&mut self, link: Box<dyn ControlLink>) {
        self.mcp.set_link(link);
    }

    /// How a waiting request is said while the window is not in front (a desktop notification).
    pub fn set_notifier(&mut self, notify: Box<dyn Fn(&str)>) {
        self.mcp.set_notify(notify);
    }

    pub(super) fn mcp_request(&mut self, host: &mut dyn Host, call: CallRef, req: Request, now: Instant) {
        self.mcp.bridge(call.bridge);
        // A call number still in use by a request not answered yet: the card, a cancel and the
        // answer go by the number, so the user could approve one request and another one run.
        // The bridge never reuses a number; another peer on the socket may.
        if !matches!(req, Request::Hello { .. } | Request::Cancel { .. }) && self.mcp.call_in_use(call) {
            return self.mcp.answer(call, &Response::Refused(CALL_IN_USE));
        }
        // What a `run` or an `explain` asks for: the last arm takes both.
        let ask = if matches!(req, Request::Explain { .. }) { Ask::Explain } else { Ask::Run };
        // The time range a `run` names; `explain` takes none (no engine with time ranges has
        // plans).
        let timespan = match &req {
            Request::Run { timespan, .. } => *timespan,
            _ => None,
        };
        let (conn, what) = match req {
            Request::Hello { project, client } => {
                let bridge = self.mcp.bridge(call.bridge);
                // Shown on the card, in the MCP tab's bar and in a proposed tab's first line,
                // where a line break would start a line of SQL of the sender's.
                bridge.project = check::display_line(&project);
                bridge.client = client.as_deref().and_then(check::display_name);
                return self.mcp.answer(call, &Response::Welcome);
            }
            Request::Cancel { call: c } => return self.mcp_cancel(host, CallRef { bridge: call.bridge, call: c }, now),
            Request::ListConnections => return self.mcp.answer(call, &Response::Connections(shape::connections(self.conns.list()))),
            Request::Describe { connection, filter, page } => {
                let Some(conn) = self.mcp_connection(call, &connection) else { return };
                let scope = DescribeScope::new(&conn, filter.as_deref(), page);
                let job = self.mcp.job(Job::Describe { call, connection: conn.id.clone(), scope });
                return self.send(Command::Describe { job, connection: conn.id, filter, page });
            }
            Request::CheckSql { connection, sql } => {
                let Some(conn) = self.mcp_connection(call, &connection) else { return };
                (conn, ParkedAsk::Check { sql })
            }
            Request::Propose { connection, sql, note, timespan } => {
                let Some(conn) = self.mcp_connection(call, &connection) else { return };
                (conn, ParkedAsk::Propose { sql, note, timespan })
            }
            Request::Explain { connection, sql, note } | Request::Run { connection, sql, note, .. } => {
                let Some(conn) = self.mcp_connection(call, &connection) else { return };
                let project = self.mcp.project(call.bridge);
                let client = self.mcp.client(call.bridge);
                let range = self.mcp_range(&conn, timespan);
                let range_asked = range.is_some() && timespan.is_some();
                let pending =
                    Pending { call, ask, connection: conn.id.clone(), engine: conn.engine, sql, note, range, range_asked, project, client, arrived: now };
                (conn, ParkedAsk::Ask(pending))
            }
        };
        // Every request that checks, proposes or runs text goes through the one entry.
        if self.mcp_take(call, &conn, what, None, now) {
            self.refresh_card(host, now);
        }
    }

    /// The time range a request on `conn` runs with: the one the client named, else its MCP
    /// tab's, else the profile's (which a new MCP tab starts with). None on the engines without
    /// time ranges, whatever the client named.
    fn mcp_range(&self, conn: &Connection, asked: Option<TimeRange>) -> Option<TimeRange> {
        if conn.engine != Engine::AzureLogs {
            return None;
        }
        let tab = self.mcp.tab_of(&conn.id).and_then(|t| self.tabs.get(t)).and_then(QueryTab::time_range);
        Some(asked.or(tab).unwrap_or_else(|| conn.timespan()))
    }

    /// The connection a request names, among those open to MCP; `None` once `call` is refused
    /// for naming none of them.
    ///
    /// Names come first and the id only after them ([`shape::find_connection`]), unlike
    /// `kvero --exec`, where the id wins (`crate::exec`). The client is never shown an id
    /// (`list_connections` gives names only), so the name it was shown has to find its
    /// connection even when another connection's id happens to read the same.
    fn mcp_connection(&self, call: CallRef, name: &str) -> Option<Connection> {
        let conn = shape::find_connection(self.conns.list(), name).cloned();
        if conn.is_none() {
            self.mcp.answer(call, &Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
        conn
    }

    /// Every request that checks, proposes or runs text (`check_sql`, `propose`, `run` and
    /// `explain`), as it comes and again when it comes back from waiting for its tables
    /// ([`AppState::mcp_resume`]), in three steps, each refusal before the steps after it:
    ///
    /// 1. the checks of its kind that come before its text is read as a query: a `propose`
    ///    holds text, plain enough to read as it runs; a `run` or `explain` needs a connection
    ///    open to MCP runs;
    /// 2. for KQL, the same for every kind: the gate, which reads the text once
    ///    ([`check::check_kql`]; `read` is that reading, kept while the request waited for its
    ///    tables), then the names it reads tables by, which have to be the target's tables as
    ///    its metadata lists them ([`AppState::mcp_kql_tables`]): the request waits while they
    ///    load ([`Parked`]);
    /// 3. what its kind does: a `check_sql` goes to the engine to be prepared, a `propose`
    ///    opens as a tab, a `run` or `explain` runs under a grant or waits for the user. SQL's
    ///    statement check is its kind's own, and comes first here.
    ///
    /// A kind that comes in here cannot leave out the check of the tables. Whether the request
    /// now waits for the user, which an open card is to show.
    fn mcp_take(&mut self, call: CallRef, conn: &Connection, what: ParkedAsk, read: Option<kql::Analysis>, now: Instant) -> bool {
        let engine = conn.engine;
        let checked = match &what {
            ParkedAsk::Check { .. } => Ok(()),
            ParkedAsk::Propose { sql, .. } if sql.trim().is_empty() => Err(refusal::EMPTY),
            // The user reads it in the editor and runs it there, with the login's full rights:
            // it has to read as it runs, the note (comment lines above it) too.
            ParkedAsk::Propose { sql, note, .. } => check::plain_text(sql).and_then(|()| check::plain_text(note)),
            ParkedAsk::Ask(_) if conn.mcp != McpAccess::Run => Err(refusal::NEEDS_RUN),
            ParkedAsk::Ask(_) => Ok(()),
        };
        if let Err(why) = checked {
            return self.mcp_refuse(call, why);
        }
        let read = match engine.language() {
            Language::Sql => None,
            Language::Kql => {
                // A `check_sql` and a `propose` are held to what a run is: `check_sql` sends the
                // block with `getschema` after it, and a proposal has to be one query that stays
                // on the connection's target and reads only its tables, so the tab never offers
                // what the client could not run.
                let purpose = match &what {
                    ParkedAsk::Ask(p) => p.ask.purpose(),
                    ParkedAsk::Check { .. } | ParkedAsk::Propose { .. } => Purpose::Run,
                };
                // A reading kept from when the request came stands for the gate's: its text is
                // the same, and only a run's check gives one.
                let read = match read {
                    Some(read) if purpose == Purpose::Run => read,
                    _ => match check::check_kql(what.sql(), purpose) {
                        Ok(read) => read,
                        Err(why) => return self.mcp_refuse(call, why),
                    },
                };
                // The columns of the tables it names load first, on the same schema session, so
                // the answer can name them, and the check can tell a table from a saved function.
                self.mcp_kql_loads(conn, &read);
                match self.mcp_kql_tables(conn, &read) {
                    Ok(true) => Some(read),
                    Ok(false) => {
                        self.mcp_park(Parked { call, connection: conn.id.clone(), what, read });
                        return false;
                    }
                    Err(why) => return self.mcp_refuse(call, why),
                }
            }
        };
        match what {
            ParkedAsk::Check { sql } => {
                // Prepared alone: KQL's one block, which the gate found; SQL's one statement, of
                // any kind.
                let b = match &read {
                    Some(read) => Batch::whole(read.block()),
                    None => match check::one_statement(engine, &sql) {
                        Ok(b) => b,
                        Err(why) => return self.mcp_refuse(call, why),
                    },
                };
                // Sent without the mysql client's commands; the server gives MySQL's error
                // positions as lines, which leaving them out keeps.
                let stmt = b.text(&sql).into_owned();
                let limit = SchemaLimit::of(conn);
                let job = self.mcp.job(Job::Check { call, connection: conn.id.clone(), dialect: engine, asked: sql, start: b.sql.start, limit });
                self.send(Command::Check { job, connection: conn.id.clone(), sql: stmt });
                false
            }
            ParkedAsk::Propose { sql, note, timespan } => {
                let project = self.mcp.project(call.bridge);
                self.mcp_propose(conn.clone(), &sql, &note, &project, timespan);
                self.mcp.answer(call, &Response::Proposed);
                false
            }
            ParkedAsk::Ask(pending) => {
                // SQL's check for runs and plans; KQL's text went through the gate above.
                if read.is_none()
                    && let Err(why) = check::check(engine, &pending.sql, pending.ask.purpose())
                {
                    return self.mcp_refuse(call, why);
                }
                self.mcp_grant_or_queue(conn, pending, now)
            }
        }
    }

    /// Request `call` is refused, for `why`; it does not wait for the user.
    fn mcp_refuse(&self, call: CallRef, why: &'static str) -> bool {
        self.mcp.answer(call, &Response::Refused(why));
        false
    }

    /// A `run` or `explain` on `conn` that its checks took: it runs under a grant that covers
    /// it, or waits for the user. Whether it waits for the user.
    fn mcp_grant_or_queue(&mut self, conn: &Connection, pending: Pending, now: Instant) -> bool {
        let call = pending.call;
        let profile = self.mcp_profile(&conn.id).unwrap_or_else(|| conn.clone());
        if self.mcp.covers(call.bridge, &profile, now) {
            let sql = pending.sql.clone();
            let a = Approved { pending, source: HistorySource::McpGranted, sql, send_back: true };
            if let Some(tab) = self.mcp_to_lane(a) {
                self.mcp_next(tab);
            }
            return false;
        }
        if !self.mcp.ask_user(pending) {
            self.mcp.answer(call, &Response::Refused(refusal::QUEUE_FULL));
            return false;
        }
        if !self.window_focused {
            self.mcp.notify(&conn.name);
        }
        true
    }

    /// Whether every name the client's KQL reads a table by is a table of `conn`'s target, as
    /// its schema cache has the metadata ([`check::kql_tables`]): `Ok(false)` while one is
    /// still loading. `read` is the text as the gate took it. The text's own checks cannot tell
    /// a saved function called by its bare name (`PivotF | count`) from a table.
    fn mcp_kql_tables(&self, conn: &Connection, read: &kql::Analysis) -> Result<bool, &'static str> {
        check::kql_tables(read, &LoadedTables::new(self.schemas.get(&conn.id).map(|s| &s.cache)))
    }

    /// Request `p` waits for the tables its KQL reads, unless too many do.
    fn mcp_park(&mut self, p: Parked) {
        let call = p.call;
        if !self.mcp.park(p) {
            self.mcp.answer(call, &Response::Refused(refusal::QUEUE_FULL));
        }
    }

    /// A schema level of `connection` arrived, or failed: the requests parked on it go on, each
    /// as it came ([`AppState::mcp_resume`]). One that reads a table whose columns could not be
    /// loaded is refused: the check cannot tell that name from a saved function, and the cache
    /// does not ask for a level that failed again by itself. So is every one parked, when the
    /// target's functions could not be loaded, with a refusal that says so: every KQL check
    /// waits for them ([`check::kql_tables`]), whatever tables it reads.
    pub(super) fn mcp_tables_arrived(&mut self, connection: &str, request: &SchemaRequest, result: &Result<SchemaPart, DbError>, now: Instant) {
        let failed = match (request, result) {
            (SchemaRequest::Columns { table, .. }, Err(_)) => Some(Some(table.as_str())),
            (SchemaRequest::Routines { .. }, Err(_)) => Some(None),
            _ => None,
        };
        let mut queued = false;
        for p in self.mcp.unpark_where(|p| p.connection == connection) {
            let unread = match failed {
                Some(Some(t)) => p.read.sources().iter().any(|s| s == t).then_some(refusal::KQL_TABLES_UNREAD),
                Some(None) => Some(refusal::KQL_FUNCTIONS_UNREAD),
                None => None,
            };
            if let Some(why) = unread {
                self.mcp.answer(p.call, &Response::Refused(why));
                continue;
            }
            queued |= self.mcp_resume(p, now);
        }
        if queued {
            self.card_position();
        }
    }

    /// A parked request goes through its checks again ([`AppState::mcp_take`]), with the
    /// profiles as they are now and its text as the gate read it when it came: it is answered,
    /// parked again while a table still loads, or waits for the user. Whether it waits for the
    /// user.
    fn mcp_resume(&mut self, p: Parked, now: Instant) -> bool {
        let Some(conn) = self.conns.get(&p.connection).filter(|c| c.mcp != McpAccess::Off) else {
            return self.mcp_refuse(p.call, refusal::NOT_OPEN_TO_MCP);
        };
        self.mcp_take(p.call, &conn, p.what, Some(p.read), now)
    }

    /// The schema cache of `conn`, an Azure Monitor Logs connection, loads the columns of the
    /// tables the client's KQL names, unless they are there or on their way
    /// ([`shape::kql_loads`]): a KQL answer names a column only when it can tell the name came
    /// from the schema or the text ([`kvero_core::assist::KqlNames`]). `read` is the text as
    /// the gate took it.
    fn mcp_kql_loads(&mut self, conn: &Connection, read: &kql::Analysis) {
        let cs = Self::schema_of(&mut self.schemas, conn);
        let loads = shape::kql_loads(read, &cs.cache);
        let send = cs.want_for_completion(loads);
        self.send_schema(&conn.id, send);
    }

    /// The MCP client gave up on a call (Esc): a waiting request leaves the queue, a running one is
    /// cancelled. Either way the client hears `cancelled`.
    fn mcp_cancel(&mut self, host: &mut dyn Host, call: CallRef, now: Instant) {
        let c = self.mcp.cancel(call);
        if c.edited {
            self.note("The MCP client cancelled the request being edited", false, now);
        }
        self.mcp_stop(c.stops);
        self.refresh_card(host, now);
    }

    /// A bridge went: its waiting requests go, its runs are cancelled, its grants end.
    pub(super) fn mcp_bridge_gone(&mut self, host: &mut dyn Host, bridge: u64, now: Instant) {
        let stops = self.mcp.bridge_gone(bridge);
        self.mcp_stop(stops);
        self.refresh_card(host, now);
    }

    /// The engine stops these runs of MCP tabs, also before they start, and nothing else of the
    /// tabs'. What they answer was answered, or went with its bridge.
    fn mcp_stop(&self, stops: Vec<Stop>) {
        for Stop { tab, run } in stops {
            self.send(Command::CancelMcp { tab, run });
        }
    }

    /// The MCP tab of `conn`, opened (in the background) if it has none.
    fn mcp_tab(&mut self, conn: &Connection) -> TabId {
        if let Some(tab) = self.mcp.tab_of(&conn.id) {
            if self.tabs.get(tab).is_some() {
                return tab;
            }
            // Its tab is gone without closing it, which `close_tab` does not let happen: what
            // the lane held is cancelled as a closed tab's is.
            self.mcp_tab_closed(tab);
        }
        let id = self.open_tab(TabKind::Mcp, conn.clone()).id();
        self.mcp.lane(id, &conn.id);
        id
    }

    /// An approved request goes to its connection's MCP tab; `show` makes that tab the
    /// active one (the user just chose Run).
    fn mcp_approved(&mut self, host: &mut dyn Host, a: Approved, show: bool) {
        let Some(tab) = self.mcp_to_lane(a) else { return };
        if show {
            self.activate(host, tab);
        }
        self.mcp_next(tab);
    }

    /// An approved request joins the lane of its connection's MCP tab, which opens in the
    /// background if there is none: the tab, or `None` when the profile as it is now refuses
    /// the request (it is answered so).
    fn mcp_to_lane(&mut self, a: Approved) -> Option<TabId> {
        // The profile may have changed since the request came.
        if let Some(why) = self.mcp_closed_for_runs(&a.pending.connection) {
            self.mcp.answer(a.pending.call, &Response::Refused(why));
            return None;
        }
        let conn = self.conns.get(&a.pending.connection)?;
        let tab = self.mcp_tab(&conn);
        self.mcp.lane(tab, &conn.id).approved(a);
        Some(tab)
    }

    /// Starts the next approved run of an MCP tab, when its lane lets it start
    /// ([`crate::mcp_hub::Hub::may_start`]). Requests that may not run as the profiles are now
    /// are answered or go back to the card, and the next one is tried.
    pub(super) fn mcp_next(&mut self, tab: TabId) {
        let Some(t) = self.tabs.get(tab) else { return };
        if !self.mcp.may_start(tab, t.activity()) {
            return;
        }
        while let Some(next) = self.mcp.take_next(tab) {
            // The profile may have changed while the request waited for the tab.
            if let Some(why) = self.mcp_closed_for_runs(&next.pending.connection) {
                self.mcp.answer(next.pending.call, &Response::Refused(why));
                continue;
            }
            // A grant covered it when it came. On a profile moved to prod since (or a tab whose
            // session was opened on prod), grants do not count: it waits for the user's card.
            if next.source == HistorySource::McpGranted && !self.mcp_grants_allowed(&next.pending.connection) {
                if !self.window_focused
                    && let Some(c) = self.conns.get(&next.pending.connection)
                {
                    self.mcp.notify(&c.name);
                }
                self.mcp.put_back(next.pending);
                continue;
            }
            let Some(t) = self.tabs.get(tab) else { return };
            let conn = t.connection().clone();
            let purpose = next.pending.ask.purpose();
            let batches = match check::check(conn.engine, &next.sql, purpose) {
                Ok(b) => b,
                Err(why) => {
                    self.mcp.answer(next.pending.call, &Response::Refused(why));
                    continue;
                }
            };
            let run = self.new_id();
            let active = Active::new(RunSpec::new(&next, run, &conn, batches));
            let range = next.pending.range;
            self.clear_loading_note(tab);
            self.send(Command::McpRun { tab, run, sql: next.sql.clone(), purpose, source: next.source, range });
            if let Some(t) = self.tabs.get_mut(tab) {
                t.sent(run, RunText::internal(&next.sql));
            }
            self.mcp.lane(tab, &conn.id).sent(active, next);
            return;
        }
    }

    /// Why a request on connection `id` does not run with the profiles as they are now, if it
    /// does not.
    fn mcp_closed_for_runs(&self, id: &str) -> Option<&'static str> {
        match self.conns.get(id).map(|c| c.mcp) {
            Some(McpAccess::Run) => None,
            Some(McpAccess::Schema) => Some(refusal::NEEDS_RUN),
            Some(McpAccess::Off) | None => Some(refusal::NOT_OPEN_TO_MCP),
        }
    }

    /// Connection `id` as grants and the card take it: its profile, but production while its
    /// MCP tab still works on a session opened on production ([`QueryTab::is_protected`]). The
    /// profile may say dev by now, yet runs still go where the session was opened.
    fn mcp_profile(&self, id: &str) -> Option<Connection> {
        let mut c = self.conns.get(id)?;
        if !c.is_protected() && self.mcp_session_protected(id) {
            c.env = Some(Env::Prod);
        }
        Some(c)
    }

    /// Whether the MCP tab of connection `id` is protected: its profile says prod, or the
    /// session it works on was opened when it did.
    fn mcp_session_protected(&self, id: &str) -> bool {
        self.mcp.tab_of(id).and_then(|t| self.tabs.get(t)).is_some_and(QueryTab::is_protected)
    }

    /// Whether runs on connection `id` can be granted (and a grant covers them) now.
    fn mcp_grants_allowed(&self, id: &str) -> bool {
        self.mcp_profile(id).is_some_and(|c| grants_allowed(&c))
    }

    /// The profiles changed: the hub answers the requests on connections that are gone or no
    /// longer open for runs, and sends the granted ones on connections without grants now back
    /// to the card ([`crate::mcp_hub::Hub::follow_profiles`]), by what the profiles say now.
    pub(super) fn mcp_follow_profiles(&mut self, host: &mut dyn Host, now: Instant) {
        let standing: HashMap<String, Standing> = self
            .mcp
            .connections()
            .into_iter()
            .map(|id| {
                let s = Standing { closed: self.mcp_closed_for_runs(&id), grants: self.mcp_grants_allowed(&id) };
                (id, s)
            })
            .collect();
        let stops = self.mcp.follow_profiles(&standing);
        self.mcp_stop(stops);
        // Requests waiting for their tables on a connection no longer open to MCP: no schema
        // level may come for them.
        let conns = &self.conns;
        for p in self.mcp.unpark_where(|p| conns.get(&p.connection).is_none_or(|c| c.mcp == McpAccess::Off)) {
            self.mcp.answer(p.call, &Response::Refused(refusal::NOT_OPEN_TO_MCP));
        }
        // An open card shows the queue and the profiles as they are now: a card left on a
        // request answered here would close on Run and leave the next one waiting unseen.
        self.refresh_card(host, now);
    }

    /// The engine's events that answer the client, after the tabs saw them. A refused run is
    /// the hub's too ([`AppState::run_refused`]).
    pub(super) fn mcp_event(&mut self, ev: &Event, now: Instant) {
        match ev {
            Event::Schema { .. } => {}
            Event::Checked { job, result } => self.mcp.checked(*job, result, &self.schemas),
            Event::Described { job, result } => self.mcp.described(*job, result, &self.conns),
            Event::Estimated { job, result } => {
                if let Some(call) = self.mcp.estimated(*job, result) {
                    self.card_estimate(call);
                }
            }
            _ => {
                if let Some((tab, run, event)) = ev.run() {
                    self.mcp.run_event(tab, run, event, now, &self.conns, &self.schemas);
                }
            }
        }
    }

    /// A tab is closing: if it is an MCP tab, what it was doing for the client is cancelled.
    pub(super) fn mcp_tab_closed(&mut self, tab: TabId) {
        self.mcp.close_lane(tab);
    }

    /// The client's `propose`: a new tab on the connection with the note on top and the SQL under it,
    /// opened in the background. It never takes the focus: the user may be typing, and their next
    /// Ctrl+Enter would run the client's SQL. It is marked until the user opens it.
    /// On Azure Monitor Logs the tab takes the time range the client named, if it named one,
    /// and the note goes in KQL's `//` comments.
    fn mcp_propose(&mut self, conn: Connection, sql: &str, note: &str, project: &str, timespan: Option<TimeRange>) {
        let comment = conn.engine.language().line_comment();
        let mut text = format!("{comment} Proposed over MCP ({project})\n");
        for line in note.lines().filter(|l| !l.trim().is_empty()) {
            text.push_str(&format!("{comment} {line}\n"));
        }
        text.push_str(sql.trim_end());
        text.push('\n');
        let tab = self.open_tab(TabKind::User { proposed: true }, conn);
        tab.editor.set_text(&text);
        if let Some(r) = timespan {
            tab.set_time_range(r);
        }
    }

    // -----------------------------------------------------------------------------------------
    // The request card

    /// Ctrl+Shift+A or a click on the badge: the card of the first request waiting.
    pub(super) fn open_mcp_card(&mut self, host: &mut dyn Host, now: Instant) {
        self.mcp_follow_profiles(host, now);
        if self.mcp.queued().is_empty() {
            return self.note("No MCP request waits", false, now);
        }
        if let Some(card) = self.build_card(0, now) {
            self.push_modal(host, Modal::Card(Box::new(card)));
        }
        self.ask_estimate();
    }

    /// The user did something on the open card (a key, a click, the wheel): its estimate is asked
    /// for now, if it was not yet. That is the case for a card that came up by itself, because
    /// the client took back the request the card showed.
    pub(super) fn card_touched(&mut self, input: &Input) {
        let acted = matches!(input, Input::Key(_) | Input::Press { .. } | Input::WheelLines { .. } | Input::WheelPixels { .. });
        if acted && matches!(self.modals.last(), Some(Modal::Card(_))) {
            self.ask_estimate();
        }
    }

    /// Asks the engine what the run on the open card would read, once per request: a full scan
    /// of a large table shows before it runs. Only after something the user did (opened the card,
    /// answered the request before, touched the card): planning touches the server, and a client
    /// that could start it by asking would have a probe without approval. For the user only.
    fn ask_estimate(&mut self) {
        let Some(call) = self.modals.iter().find_map(|m| match m {
            Modal::Card(c) => Some(c.call),
            _ => None,
        }) else {
            return;
        };
        let Some(p) = self.mcp.queued().iter().find(|p| p.call == call).filter(|p| p.ask == Ask::Run) else { return };
        let (connection, sql) = (p.connection.clone(), p.sql.clone());
        if !self.mcp.want_estimate(call) {
            return;
        }
        let job = self.mcp.job(Job::Estimate { call });
        self.send(Command::Estimate { job, connection, sql });
    }

    /// An estimate came for a waiting request: its open card shows it.
    fn card_estimate(&mut self, call: CallRef) {
        let fact = self.mcp.estimate(call).map(estimate_fact);
        for m in &mut self.modals {
            if let Modal::Card(c) = m
                && c.call == call
                && let Some(f) = &fact
                && !c.card.facts.iter().any(|x| x.label == f.label)
            {
                c.card.facts.push(f.clone());
            }
        }
    }

    /// The card for request `i` of the queue.
    fn build_card(&self, i: usize, now: Instant) -> Option<RequestCard> {
        let p = self.mcp.queued().get(i)?;
        // Production while the MCP tab's session was opened there: no grants, and it says so.
        let conn = self.mcp_profile(&p.connection)?;
        let now_says = self.conns.get(&p.connection).map(|c| c.env).filter(|e| *e != conn.env);
        let dialect = conn.engine;
        let title = match p.ask {
            Ask::Run if dialect.language() == Language::Kql => format!("An MCP client asks to run a query on {}", conn.name),
            Ask::Run => format!("An MCP client asks to run SQL on {}", conn.name),
            Ask::Explain => format!("An MCP client asks for the plan of a statement on {}", conn.name),
        };
        let mut card = Card::new(&title, now);
        if p.ask == Ask::Explain {
            card.tag = Some("plan only".into());
        }
        // Where it runs, on the strip over the card; who asks, after the title.
        card.env = Some(crate::prompts::env_strip(&self.theme, &conn, conn.env));
        card.subtitle = asked_by(p.client.as_deref(), &p.project);
        if let Some(e) = now_says {
            let env = conn.env.map_or("no environment set", |e| e.key());
            let e = e.map_or("no environment", |e| e.key());
            let value = format!("{} · {env} (its MCP session was opened there; the profile says {e} now)", conn.name);
            card.facts.push(Fact { label: "On".into(), value, pill: None });
        }
        if let Some(e) = self.mcp.estimate(p.call) {
            card.facts.push(estimate_fact(e));
        }
        // The rows a KQL query reads depend on its time range as much as on its text.
        if let Some(r) = p.range {
            let whose = if p.range_asked { "asked by the client" } else { "the tab's" };
            card.facts.push(Fact { label: "Time range".into(), value: format!("{} ({whose})", r.label()), pill: None });
        }
        let batches = check::check(dialect, &p.sql, p.ask.purpose()).unwrap_or_default();
        card.code = crate::highlight::card_lines(dialect, &p.sql, &batches);
        // What it does: an MCP run only ever reads, and is rolled back. A KQL query API only
        // reads, so there is nothing to roll back.
        let mut verdict = crate::prompts::verdict(dialect, &outline(dialect, &p.sql), false, false);
        match (p.ask, batches.len()) {
            (Ask::Explain, _) => verdict.detail = format!("{}: its estimated plan is fetched, it does not run", verdict.detail),
            (_, _) if dialect.language() == Language::Kql => verdict.detail.push_str(", read-only"),
            (_, 1) => verdict.detail.push_str(", read-only, rolled back"),
            _ => verdict.detail.push_str(", each read-only and rolled back"),
        }
        card.verdict = Some(verdict);
        if !p.note.trim().is_empty() {
            card.note = Some(p.note.trim().to_string());
            card.note_label = "The client's note".into();
        }
        card.set_field("Reason if you reject: the client gets it as typed", "optional");
        let (mut session, mut timed) = (None, None);
        if grants_allowed(&conn) {
            session = Some(card.add_toggle(&format!("Also allow read-only runs on {} for this MCP session", conn.name), false));
            timed = Some(card.add_toggle(&format!("Also allow read-only runs on {} for {GRANT_MINUTES} minutes", conn.name), false));
        }
        let run_key = if p.ask == Ask::Explain { "gets the plan" } else { "runs" };
        card.keys = vec![("Esc".into(), "closes".into()), ("Ctrl+Enter".into(), run_key.into())];
        // The safe answer first and plain; the run is the one filled in.
        card.add_button("Reject", ButtonKind::Normal, true, CardCmd::Reject);
        if self.mcp.waiting() > 1 {
            card.add_button("Reject all", ButtonKind::Normal, true, CardCmd::RejectAll);
        }
        card.add_button("Edit", ButtonKind::Normal, false, CardCmd::Edit);
        card.add_button(if p.ask == Ask::Explain { "Get plan" } else { "Run" }, ButtonKind::Primary, true, CardCmd::Run);
        card.position = Some((i, self.mcp.waiting()));
        card.hint = Some(if grants_allowed(&conn) {
            "Grants run later requests of this session without a card, at most 60 a minute.".to_string()
        } else {
            "Every request on this connection gets a card: grants exist on dev and staging only.".to_string()
        });
        card.arm(now + ARM_DELAY);
        Some(RequestCard { card, call: p.call, profile: conn, session, timed })
    }

    /// The open card's place in the queue, after requests joined it without the window's doing
    /// (parked ones whose tables came): the rest of the card stays as it is, and the next
    /// [`AppState::refresh_card`] sees to the profiles.
    fn card_position(&mut self) {
        let queue = self.mcp.queued();
        for m in &mut self.modals {
            if let Modal::Card(rc) = m
                && let Some(i) = queue.position(rc.call)
            {
                rc.card.position = Some((i, queue.len()));
            }
        }
    }

    /// The card shows the queue as it is now: its request's new place, or the next one when
    /// its own went; it closes when nothing waits.
    pub(super) fn refresh_card(&mut self, host: &mut dyn Host, now: Instant) {
        let Some(at) = self.modals.iter().position(|m| matches!(m, Modal::Card(_))) else { return };
        let Modal::Card(rc) = &self.modals[at] else { return };
        let call = rc.call;
        let shown = rc.profile.clone();
        let queue = self.mcp.queued();
        match queue.position(call) {
            // Its connection's profile changed (its name, its environment and with it whether
            // grants are offered): the card is made again, and waits a moment again.
            Some(i) if queue.get(i).and_then(|p| self.mcp_profile(&p.connection)).is_some_and(|c| c != shown) => {
                let Some(fresh) = self.build_card(i, now) else { return };
                self.replace_modal(host, at, Modal::Card(Box::new(fresh)));
            }
            Some(i) => {
                // The same request: what the user typed and the arming stay.
                let n = queue.len();
                if let Modal::Card(rc) = &mut self.modals[at] {
                    rc.card.position = Some((i, n));
                }
            }
            None if queue.is_empty() => {
                if at + 1 == self.modals.len() {
                    self.pop_modal(host);
                } else {
                    self.modals.remove(at);
                }
            }
            None => {
                let Some(fresh) = self.build_card(0, now) else { return };
                self.replace_modal(host, at, Modal::Card(Box::new(fresh)));
            }
        }
        // No estimate is asked for here: what changed the queue was the client's doing (a new
        // request, a cancel, its bridge gone), and with a card left open it could have one
        // request after another planned by sending it and taking back the one before.
    }

    pub(super) fn card_action(&mut self, host: &mut dyn Host, a: CardAction<CardCmd>, now: Instant) {
        self.card_acted(host, a, now);
        // Whichever request shows now.
        self.ask_estimate();
    }

    fn card_acted(&mut self, host: &mut dyn Host, a: CardAction<CardCmd>, now: Instant) {
        let Some(Modal::Card(rc)) = self.modals.last() else { return };
        let call = rc.call;
        let at = self.mcp.queued().position(call);
        match a {
            CardAction::Close => {
                self.pop_modal(host);
            }
            CardAction::Toggled(_) => {}
            CardAction::Previous | CardAction::Next => {
                let n = self.mcp.waiting();
                let Some(i) = at else { return };
                let to = if a == CardAction::Next { (i + 1).min(n.saturating_sub(1)) } else { i.saturating_sub(1) };
                if to != i
                    && let Some(fresh) = self.build_card(to, now)
                {
                    self.replace_modal(host, self.modals.len() - 1, Modal::Card(Box::new(fresh)));
                }
            }
            CardAction::Pressed(cmd) => {
                let Some(Modal::Card(rc)) = self.modals.last() else { return };
                let reason = rc.card.field_text();
                let grant = match (rc.session.map(|i| rc.card.toggle(i)), rc.timed.map(|i| rc.card.toggle(i))) {
                    (Some(true), _) => Some(GrantFor::Session),
                    (_, Some(true)) => Some(GrantFor::Duration(Duration::from_secs(GRANT_MINUTES * 60))),
                    _ => None,
                };
                if cmd == CardCmd::RejectAll {
                    for p in self.mcp.take_all_queued() {
                        self.mcp_reject(&p, None);
                    }
                    self.pop_modal(host);
                    return self.note("Rejected every MCP request", false, now);
                }
                let Some(p) = self.mcp.take_queued(call) else {
                    self.pop_modal(host);
                    return;
                };
                self.pop_modal(host);
                match cmd {
                    CardCmd::Reject => {
                        let reason = reason.trim();
                        self.mcp_reject(&p, (!reason.is_empty()).then(|| UserText::typed_for_client(reason)));
                    }
                    CardCmd::Edit => return self.mcp_edit(host, p, now),
                    CardCmd::Run => {
                        if let Some(how) = grant
                            && let Some(conn) = self.mcp_profile(&p.connection)
                        {
                            self.mcp.grant(p.call.bridge, &conn, how, now);
                        }
                        let sql = p.sql.clone();
                        self.mcp_approved(host, Approved { pending: p, source: HistorySource::McpApproved, sql, send_back: true }, true);
                    }
                    // Answered above: every request went.
                    CardCmd::RejectAll => {}
                }
                // The next request, if one waits, shows at once (armed again).
                if !self.mcp.queued().is_empty()
                    && let Some(fresh) = self.build_card(0, now)
                {
                    self.push_modal(host, Modal::Card(Box::new(fresh)));
                }
            }
        }
    }

    /// Rejected: the client gets the reason as typed, and the history keeps the SQL that was asked.
    fn mcp_reject(&mut self, p: &Pending, reason: Option<UserText>) {
        self.mcp.answer(p.call, &Response::Rejected { reason });
        self.send(Command::RecordRejected { connection: p.connection.clone(), engine: p.engine, sql: p.sql.clone() });
    }

    /// Edit: the SQL goes into the connection's MCP tab; Ctrl+Enter there answers the request
    /// with the whole text.
    fn mcp_edit(&mut self, host: &mut dyn Host, p: Pending, now: Instant) {
        let Some(conn) = self.conns.get(&p.connection) else {
            return self.mcp.answer(p.call, &Response::Refused(refusal::NOT_OPEN_TO_MCP));
        };
        let tab = self.mcp_tab(&conn);
        let Some(t) = self.tabs.get_mut(tab) else { return };
        t.editor.set_text(&p.sql);
        // The request's time range shows in the tab's picker, where the user may change it too.
        if let Some(r) = p.range {
            t.set_time_range(r);
        }
        // One request is edited at a time per tab: the earlier one waits again.
        self.mcp.edit(tab, p);
        self.show_editor(host, tab);
        self.note("Edit the client's SQL; Ctrl+Enter runs the whole text for the client", false, now);
    }

    /// Ctrl+Enter in an MCP tab: answers the request its editor holds, with the whole text.
    pub(super) fn mcp_run_edited(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        let tab = t.id();
        let text = t.editor.text();
        let dialect = t.engine();
        let Some(e) = self.mcp.editing(tab) else {
            return self.note("This tab runs MCP requests only: Ctrl+Shift+A shows them; Edit puts one here", true, now);
        };
        if let Err(why) = check::check(dialect, &text, e.pending.ask.purpose()) {
            return self.note(format!("Not run: {why}"), true, now);
        }
        let range = t.time_range();
        let Some(mut e) = self.mcp.take_edit(tab) else { return };
        // What the picker says now is what runs: the request's range, or the user's change.
        if e.pending.range.is_some() {
            e.pending.range = range;
        }
        let edited = text.trim() != e.pending.sql.trim();
        let source = if edited { HistorySource::McpEdited } else { HistorySource::McpApproved };
        let a = Approved { sql: text, send_back: e.send_back, source, pending: e.pending };
        self.mcp_approved(host, a, false);
    }

    /// The switch next to an MCP tab's editor: whether the edited SQL goes back.
    pub(super) fn mcp_toggle_send_back(&mut self) {
        let tab = self.tabs.active().id();
        self.mcp.toggle_send_back(tab);
    }

    /// What the strip over the active MCP tab's editor shows, while it holds a request to
    /// answer: the asking project, and whether the edit goes back.
    pub(super) fn mcp_bar(&self) -> Option<(String, bool)> {
        let t = self.tabs.active();
        if !t.is_mcp() {
            return None;
        }
        self.mcp.editing(t.id()).map(|e| (e.pending.project.clone(), e.send_back))
    }
}

/// Who asks, as the card's subtitle says it: the MCP client's name (already made fit to show)
/// and the asking project, or the project alone where the client gave no name.
fn asked_by(client: Option<&str>, project: &str) -> String {
    match client {
        Some(name) => format!("{name} via MCP · {project}"),
        None => format!("{project} via MCP"),
    }
}

/// The planner's estimate as the card shows it.
fn estimate_fact(e: &kvero_engine::Estimate) -> Fact {
    let mut parts = Vec::new();
    if let Some(r) = e.rows {
        parts.push(format!("about {} rows", crate::fmt::thousands(r.round().max(0.0) as u64)));
    }
    if let Some(c) = e.cost {
        parts.push(format!("cost {}", crate::fmt::thousands(c.round().max(0.0) as u64)));
    }
    let value = if parts.is_empty() { "the planner gives none".to_string() } else { parts.join(" · ") };
    Fact { label: "Estimate".into(), value, pill: None }
}

/// The strip over an MCP tab's editor while it holds a request to answer, into `bar`: what
/// Ctrl+Enter does there, and at `switch` the switch for sending the edit back with its label
/// (both as [`crate::layout::compute`] placed them).
pub(super) fn draw_bar(c: &mut Canvas, ui: &mut Ui, bar: Rect, switch: Rect, project: &str, send_back: bool) {
    let t = ui.theme;
    c.fill(bar, t.accent_tint());
    c.fill(Rect::new(bar.x, bar.bottom() - 1, bar.w, 1), t.line);
    let pad = ui.px(PANE_PAD);
    let y = ui.text_y(bar, Face::Sans);
    let what = format!("Answering an MCP request ({project}): Ctrl+Enter runs the whole text for it");
    let bx = ui.px(CHECKBOX_SIZE);
    let check = Rect::new(switch.x, bar.y + (bar.h - bx) / 2, bx, bx);
    ui.text.draw(c, (bar.x + pad, y), &what, Face::Sans, t.fg, check.x - bar.x - 2 * pad);
    checkbox(c, ui, check, send_back, t.line);
    let label_x = check.right() + ui.px(GAP);
    ui.text.draw(c, (label_x, y), crate::layout::SEND_BACK, Face::Sans, t.fg_muted, switch.right() - pad - label_x + 1);
}

//! Requests from the control socket (PLAN-MCP sections 3 and 6): what each kind asks and
//! the checks it goes through, the requests that wait for their tables, grants, the MCP tabs
//! and their lanes, the profiles as they change under them, proposals opened as tabs, and
//! the request an MCP tab's editor answers. Which of them waits for the user is shown on the
//! card (`card`).

use std::collections::HashMap;
use std::time::Instant;

use kvero_core::assist::check::{self, Purpose};
use kvero_core::assist::shape::{self, DescribeScope, LoadedTables};
use kvero_core::assist::{NOTE_CHARS, Request, Response, refusal};
use kvero_core::config::azure::fingerprint;
use kvero_core::config::{Connection, Env, McpAccess};
use kvero_core::driver::{DbError, Engine, Language, TimeRange};
use kvero_core::kql;
use kvero_core::schema::{SchemaPart, SchemaRequest};
use kvero_core::sql::Batch;
use kvero_engine::{Command, Estimate, HistorySource, RunId, TabId};
use kvero_ui::widgets::Host;

use crate::control::ControlLink;
use crate::mcp_hub::{
    Active, Approved, Ask, CallRef, Job, PROFILE_CHANGED, Parked, ParkedAsk, Pending, RunSpec, Standing, Stop, answers_by, grants_allowed, open_for_runs,
    runs_by,
};
use crate::state::AppState;
use crate::state::mcp::card::asked_by;
use crate::tab::{QueryTab, RunText, TabKind};

/// The refusal of a request whose call number an earlier request still uses.
pub const CALL_IN_USE: &str = "this call number belongs to a request that is not answered yet; give each call a number of its own";

/// Whether a request's note is one to show beside its SQL: a few sentences, in characters that
/// read as they are.
fn fit_note(note: &str) -> Result<(), &'static str> {
    if note.chars().count() > NOTE_CHARS {
        return Err(refusal::NOTE_TOO_LONG);
    }
    check::plain_text(note)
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

    pub(in crate::state) fn mcp_request(&mut self, host: &mut dyn Host, call: CallRef, req: Request, now: Instant) {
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
            Request::ListConnections => {
                // The names it is shown, and what each stands for now.
                let shown = self.conns.all().iter().filter(|c| c.mcp != McpAccess::Off).map(|c| (c.name.clone(), c.id.clone()));
                self.mcp.bridge(call.bridge).showed(shown);
                return self.mcp.answer(call, &Response::Connections(shape::connections(self.conns.all())));
            }
            Request::Describe { connection, filter, page } => {
                let Some(conn) = self.mcp_connection(call, &connection) else { return };
                let scope = DescribeScope::new(&conn, filter.as_deref(), page);
                let target = fingerprint(&conn, self.conns.file.ssh_profiles());
                let job = self.mcp.job(Job::Describe { call, connection: conn.id.clone(), target, scope: scope.clone() });
                return self.send_for(call, Command::Describe { job, connection: conn.id, scope });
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
    fn mcp_connection(&mut self, call: CallRef, name: &str) -> Option<Connection> {
        // A name shown for another connection than the one it finds now (a listed resource's
        // name that passed to another): refused, and the client lists again.
        let conn = shape::find_connection(self.conns.all(), name).cloned().filter(|c| !self.mcp.bridge(call.bridge).name_moved(name, &c.id));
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
    ///    open to MCP runs; the note of either is short and reads as it is written;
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
            ParkedAsk::Propose { sql, note, .. } => check::plain_text(sql).and_then(|()| fit_note(note)),
            // Its SQL's check comes with the statements'.
            ParkedAsk::Ask(p) => open_for_runs(Some(conn)).and_then(|_| fit_note(&p.note)),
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
                self.mcp_kql_loads(call, conn, &read);
                match self.mcp_kql_tables(conn, &read) {
                    Ok(true) => Some(read),
                    Ok(false) => {
                        let target = fingerprint(conn, self.conns.file.ssh_profiles());
                        self.mcp_park(Parked { call, connection: conn.id.clone(), target, what, read });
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
                let target = fingerprint(conn, self.conns.file.ssh_profiles());
                let job = self.mcp.job(Job::Check { call, connection: conn.id.clone(), target, dialect: engine, asked: sql, start: b.sql.start });
                self.send_for(call, Command::Check { job, connection: conn.id.clone(), sql: stmt });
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
        if let Some(terms) = self.mcp.covers(call.bridge, &profile, self.conns.file.ssh_profiles(), now) {
            let sql = pending.sql.clone();
            let a = Approved { pending, source: HistorySource::McpGranted, sql, send_back: true, terms };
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
        check::kql_tables(read, &LoadedTables::new(self.schemas.cache(&conn.id)))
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
    pub(in crate::state) fn mcp_tables_arrived(&mut self, connection: &str, request: &SchemaRequest, result: &Result<SchemaPart, DbError>, now: Instant) {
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
    /// parked again while a table still loads, or waits for the user. The tables that came are
    /// those of the place it was asked at, so it ends when the connection goes elsewhere now.
    /// Whether it waits for the user.
    fn mcp_resume(&mut self, p: Parked, now: Instant) -> bool {
        let conn = match answers_by(&self.conns, &p.connection, p.target) {
            Ok(c) => c.clone(),
            Err(why) => return self.mcp_refuse(p.call, why),
        };
        self.mcp_take(p.call, &conn, p.what, Some(p.read), now)
    }

    /// The schema cache of `conn`, an Azure Monitor Logs connection, loads the columns of the
    /// tables the client's KQL names, unless they are there or on their way
    /// ([`shape::kql_loads`]): a KQL answer names a column only when it can tell the name came
    /// from the schema or the text ([`kvero_core::assist::KqlNames`]). `read` is the text as
    /// the gate took it.
    fn mcp_kql_loads(&mut self, call: CallRef, conn: &Connection, read: &kql::Analysis) {
        let cs = self.schemas.of(conn);
        let loads = shape::kql_loads(read, &cs.cache);
        let send = cs.want_for_completion(loads);
        for request in send {
            self.send_for(call, Command::LoadSchema { connection: conn.id.clone(), request });
        }
    }

    /// Sends the engine `command` for the client's request `call`. The schema session may have
    /// to connect for it, and a password, a host key or a script it asks the user about then
    /// says who caused the question ([`Command::ForClient`]).
    pub(super) fn send_for(&self, call: CallRef, command: Command) {
        let project = self.mcp.project(call.bridge);
        // The question says it in full, where the card's title line cuts it.
        let project = check::display_name(&project).unwrap_or(project);
        let client = asked_by(self.mcp.client(call.bridge).as_deref(), &project);
        self.send(Command::ForClient { client, command: Box::new(command) });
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
    pub(in crate::state) fn mcp_bridge_gone(&mut self, host: &mut dyn Host, bridge: u64, now: Instant) {
        let stops = self.mcp.bridge_gone(bridge);
        self.mcp_stop(stops);
        self.refresh_card(host, now);
    }

    /// The engine stops these runs of MCP tabs, also before they start, and nothing else of the
    /// tabs'. What they answer was answered, or went with its bridge. It hears of them before
    /// the profiles it was not told of yet ([`AppState::send`]): a run not started opens its
    /// session as the engine knows the profile then.
    fn mcp_stop(&self, stops: impl IntoIterator<Item = Stop>) {
        for Stop { tab, run } in stops {
            self.link.send(Command::CancelMcp { tab, run });
        }
    }

    /// The MCP tab of `conn`, opened (in the background) if it has none.
    pub(super) fn mcp_tab(&mut self, conn: &Connection) -> TabId {
        if let Some(tab) = self.mcp.tab_of(&conn.id) {
            if self.tabs.get(tab).is_some() {
                return tab;
            }
            // Its tab is gone without closing it, which `close_tab` does not let happen: what
            // the lane held is cancelled as a closed tab's is.
            self.mcp_tab_closed(tab);
        }
        let id = self.open_tab(TabKind::Mcp, conn.clone(), crate::state::tabs::Place::End).id();
        self.mcp.lane(id, &conn.id);
        id
    }

    /// An approved request goes to its connection's MCP tab; `show` makes that tab the
    /// active one (the user just chose Run).
    pub(super) fn mcp_approved(&mut self, host: &mut dyn Host, a: Approved, show: bool) {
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
    ///
    /// Nothing starts on a session the profile has left: the paused result that keeps it there
    /// is ended first, as the next run would end it anyway. The tab then connects as the profile
    /// is now, and this is called again.
    pub(in crate::state) fn mcp_next(&mut self, tab: TabId) {
        self.mcp_start_next(tab);
        self.mcp_tell_returned();
    }

    /// [`AppState::mcp_next`], without telling the user of what went back to the card.
    fn mcp_start_next(&mut self, tab: TabId) {
        if !self.tabs.get(tab).is_some_and(|t| self.mcp.may_start(tab, t.activity())) {
            return;
        }
        // While the Azure view lists, the profiles are ahead of the tabs for up to a second
        // (`AppState::azure_changed`). What the user approved for the new place would be refused
        // on a tab still at the old one.
        self.follow_profile(tab, None);
        let Some(t) = self.tabs.get(tab) else { return };
        if t.pending_profile().is_some()
            && let Some(stop) = self.mcp.end_paused(tab)
        {
            return self.mcp_stop([stop]);
        }
        while let Some(next) = self.mcp.take_next(tab) {
            // The profile may have changed while the request waited for the tab.
            if let Some(why) = self.mcp_closed_for_runs(&next.pending.connection) {
                self.mcp.answer(next.pending.call, &Response::Refused(why));
                continue;
            }
            let moved = !self.mcp_goes_to(tab, &next);
            // A grant covered it when it came. On a profile moved to prod or elsewhere since (or
            // a tab whose session was opened on prod), grants do not count: it waits for the
            // user's card.
            if next.source == HistorySource::McpGranted && (moved || !self.mcp_grants_allowed(&next.pending.connection)) {
                self.mcp.give_back(next.pending);
                continue;
            }
            // The user approved it for the place the card stood for, and no other.
            if moved {
                self.mcp.answer(next.pending.call, &Response::Refused(PROFILE_CHANGED));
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
            let range = next.pending.range_ask();
            self.clear_loading_note(tab);
            self.send(Command::McpRun { tab, run, sql: next.sql.clone(), purpose, source: next.source, range });
            if let Some(t) = self.tabs.get_mut(tab) {
                t.sent(run, RunText::internal(&next.sql));
            }
            self.mcp.lane(tab, &conn.id).sent(active, next);
            return;
        }
    }

    /// A user who looks at another window is told of the requests that wait for them after a
    /// grant covered them, once for a connection.
    pub(in crate::state) fn mcp_tell_returned(&mut self) {
        for id in self.mcp.take_returned() {
            if !self.window_focused
                && let Some(c) = self.conns.find(&id)
            {
                self.mcp.notify(&c.name);
            }
        }
    }

    /// The first statement of run `run` in MCP tab `tab` started: what the planner expects the run
    /// to read is asked for, for its messages, so that a full scan of a large table shows while it
    /// can still be stopped. Not before: it is planned on the connection's schema session, and
    /// while the run's own session still connects, a second one beside it would ask the user the
    /// same questions again, and send a wrong password twice.
    ///
    /// Planning can call functions (PostgreSQL's `IMMUTABLE` and `STABLE` ones, MySQL's in some
    /// subqueries), so this comes after the user approved the run and never for the card. Runs a
    /// grant covers are left out, as nobody looks at them one by one.
    pub(in crate::state) fn mcp_estimate(&mut self, tab: TabId, run: RunId) {
        let Some(a) = self.mcp.running(tab, run).filter(|s| s.ask == Ask::Run && s.source != HistorySource::McpGranted && s.dialect.plans_cheaply()) else {
            return;
        };
        let (call, connection, sql, target) = (a.call, a.connection.clone(), a.sql.clone(), a.terms.target);
        let job = self.mcp.job(Job::Estimate { call, tab, run });
        self.send_for(call, Command::Estimate { job, connection, sql, target });
    }

    /// The estimate of run `run` in tab `tab` came: its messages say it, if it still shows. For the
    /// user only.
    pub(in crate::state) fn mcp_estimated(&mut self, tab: TabId, run: RunId, e: &Estimate) {
        if let Some(t) = self.tabs.get_mut(tab).filter(|t| t.run_id() == Some(run))
            && let Some(text) = estimate_text(e)
        {
            t.run_note(text);
        }
    }

    /// Whether a run in MCP tab `tab` goes where approved request `a` may go. Both the profile and
    /// the tab have to say so: the tab follows the profile a little later while the Azure view
    /// lists, and the engine may connect by either then.
    fn mcp_goes_to(&self, tab: TabId, a: &Approved) -> bool {
        let Some(t) = self.tabs.get(tab) else { return false };
        let ssh = t.session_ssh().unwrap_or(self.conns.file.ssh_profiles());
        let target = a.terms.target;
        runs_by(&self.conns, &a.pending.connection, target).is_ok() && fingerprint(t.connection(), ssh) == target
    }

    /// Why a request on connection `id` does not run with the profiles as they are now, if it
    /// does not.
    fn mcp_closed_for_runs(&self, id: &str) -> Option<&'static str> {
        open_for_runs(self.conns.find(id)).err()
    }

    /// Connection `id` as grants and the card take it: its profile, but production while its
    /// MCP tab still works on a session opened on production ([`QueryTab::is_protected`]). The
    /// profile may say dev by now, yet the tab keeps that session until it connects anew.
    pub(super) fn mcp_profile(&self, id: &str) -> Option<Connection> {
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

    /// The profiles changed: what was approved or asked for a connection that now goes elsewhere
    /// or is closed ends ([`crate::mcp_hub::Hub::end_outdated`]). Before the engine is told of the
    /// new profiles. What goes back to the card is told after ([`AppState::mcp_tell_returned`]).
    pub(in crate::state) fn mcp_end_outdated(&mut self) {
        let stops = self.mcp.end_outdated(&self.conns);
        self.mcp_stop(stops);
    }

    /// The profiles changed: the hub answers the requests on connections that are gone or no
    /// longer open for runs, and sends the granted ones on connections without grants now back
    /// to the card ([`crate::mcp_hub::Hub::follow_profiles`]), by what the profiles say now.
    pub(in crate::state) fn mcp_follow_profiles(&mut self, host: &mut dyn Host, now: Instant) {
        // A grant ends with the target and login it was given for, and with what lets a
        // connection have grants, so it does not come back when a profile that was prod or
        // closed for a while is as it was; what it covered and had not started goes back to the
        // card. The profile decides, not a session the MCP tab still has open on prod.
        let prints: HashMap<String, u64> = self
            .mcp
            .granted()
            .into_iter()
            .filter_map(|id| {
                let c = self.conns.find(&id).filter(|c| grants_allowed(c))?;
                Some((id, fingerprint(c, self.conns.file.ssh_profiles())))
            })
            .collect();
        let changed = self.mcp.end_changed_grants(&|id| prints.get(id).copied());
        let standing: HashMap<String, Standing> = self
            .mcp
            .connections()
            .into_iter()
            .map(|id| {
                let s = Standing { closed: self.mcp_closed_for_runs(&id), grants: self.mcp_grants_allowed(&id) && !changed.contains(&id) };
                (id, s)
            })
            .collect();
        let stops = self.mcp.follow_profiles(&standing);
        self.mcp_stop(stops);
        self.mcp_tell_returned();
        // An open card shows the queue and the profiles as they are now: a card left on a
        // request answered here would close on Run and leave the next one waiting unseen.
        self.refresh_card(host, now);
    }

    /// A tab is closing: if it is an MCP tab, what it was doing for the client is cancelled.
    pub(in crate::state) fn mcp_tab_closed(&mut self, tab: TabId) {
        self.mcp.close_lane(tab);
    }

    /// The client's `propose`: a new tab on the connection with the note on top and the SQL
    /// under it, opened in the background. It never takes the focus: the user may be typing, and
    /// their next Ctrl+Enter would run the client's SQL. It is marked until the user opens it.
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
        let tab = self.open_tab(TabKind::User { proposed: true }, conn, crate::state::tabs::Place::End);
        tab.editor.set_text(&text);
        if let Some(r) = timespan {
            tab.set_time_range(r);
        }
    }

    /// Ctrl+Enter in an MCP tab: answers the request its editor holds, with the whole text.
    pub(in crate::state) fn mcp_run_edited(&mut self, host: &mut dyn Host, now: Instant) {
        let t = self.tabs.active();
        let tab = t.id();
        let text = t.editor.text();
        let dialect = t.engine();
        let Some(e) = self.mcp.editing(tab) else {
            return self.note("This tab runs MCP requests only: Ctrl+Shift+A shows them; Edit puts one here", true, now);
        };
        // Put here from a card that stood for another place: nothing on screen said that it
        // changed, so it does not run at the new one. A closed connection answers as any does.
        if runs_by(&self.conns, &e.pending.connection, e.terms.target).err() == Some(PROFILE_CHANGED) {
            let Some(e) = self.mcp.take_edit(tab) else { return };
            self.mcp.answer(e.pending.call, &Response::Refused(PROFILE_CHANGED));
            return self.note("Not run: the connection's account or target changed since the card. The client was told to ask again", true, now);
        }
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
        // Both moments count: the card the user chose Edit on, and the profile they run it under.
        let terms = self.conns.find(&e.pending.connection).map_or(e.terms.clone(), |c| e.terms.within(c));
        let a = Approved { sql: text, send_back: e.send_back, source, pending: e.pending, terms };
        self.mcp_approved(host, a, false);
    }

    /// The switch next to an MCP tab's editor: whether the edited SQL goes back.
    pub(in crate::state) fn mcp_toggle_send_back(&mut self) {
        let tab = self.tabs.active().id();
        self.mcp.toggle_send_back(tab);
    }

    /// What the strip over the active MCP tab's editor shows, while it holds a request to
    /// answer: the asking project, and whether the edit goes back.
    pub(in crate::state) fn mcp_bar(&self) -> Option<(String, bool)> {
        let t = self.tabs.active();
        if !t.is_mcp() {
            return None;
        }
        self.mcp.editing(t.id()).map(|e| (e.pending.project.clone(), e.send_back))
    }
}

/// The planner's estimate as a run's messages say it, unless the planner gave none.
fn estimate_text(e: &Estimate) -> Option<String> {
    let number = |n: f64| crate::fmt::thousands(n.round().max(0.0) as u64);
    let parts: Vec<String> = e.rows.map(|r| format!("about {} rows", number(r))).into_iter().chain(e.cost.map(|c| format!("cost {}", number(c)))).collect();
    (!parts.is_empty()).then(|| format!("The planner's estimate: {}", parts.join(" · ")))
}

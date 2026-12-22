//! Pins (PLAN section 9): a query's SQL run again into a Local table, on the session of the tab
//! it came from when that tab is free, else on a session of its own; refreshes run them again
//! from their sources; a pinned table can be dropped.
//!
//! A table is pinned by one job at a time, whatever the case its name is spelled in ([`PinName`]),
//! and only [`PinRegistry`]'s methods change what is pinned, being pinned and being dropped.

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::time::SystemTime;

use kvero_core::driver::{DbError, RunRange, SchemaSource, Stage};
use kvero_core::query_store::watch::texts_table;

use super::core::Core;
use super::job::{Halt, Throttle, Ticket, end};
#[cfg(doc)]
use super::protocol::Command;
use super::protocol::{Event, JobEnd, PinRequest, PinStage, RefreshId, TabId};
use super::run::rerun;
use super::schema::{SchemaAsks, late_failed};
use super::tab::{Seat, Tab, TabCmd, TabKind};
use crate::local::{PinInfo, Pinned, is_local};
use crate::session::DriverSession;

pub(super) use registry::PinRegistry;

/// A pin's table name, trimmed once as it comes in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PinName(String);

impl PinName {
    pub(super) fn new(name: &str) -> PinName {
        PinName(name.trim().to_string())
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    /// The table the name stands for. SQLite's names ignore the case of ASCII letters, so
    /// `Orders` and `orders` are one table: one pin, pinned by one job at a time.
    fn key(&self) -> String {
        self.0.to_ascii_lowercase()
    }

    /// Whether `other`, a name the engine keeps (a [`PinInfo`]'s), stands for the same table.
    fn is(&self, other: &str) -> bool {
        self.0.eq_ignore_ascii_case(other)
    }
}

impl fmt::Display for PinName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A pin as the engine carries it out.
pub(super) struct Pin {
    name: PinName,
    /// The source connection's id.
    connection: String,
    sql: String,
    trim_trailing_spaces: bool,
    /// The time range it is sent with (Azure Monitor Logs).
    range: Option<RunRange>,
}

impl From<PinRequest> for Pin {
    fn from(p: PinRequest) -> Pin {
        Pin { name: PinName::new(&p.name), connection: p.connection, sql: p.sql, trim_trailing_spaces: p.trim_trailing_spaces, range: p.range }
    }
}

/// A pin under way.
pub(super) struct PinJob {
    pin: Pin,
    connection_name: String,
    /// Stopped by a cancel, wherever the pin runs. On a tab it is the tab's command; until the
    /// tab takes that up it only waits, and the tab's work before it goes on.
    pub ticket: Ticket,
    /// A DropPin came while the job was under way: it is cancelled, and its table is dropped
    /// once it ended, so that it cannot put the table back.
    drop_after: Cell<bool>,
}

mod registry {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    use kvero_core::driver::{DbError, Stage};
    use kvero_core::query_store::watch::texts_table;

    use super::{PinJob, PinName};
    use crate::local::PinInfo;

    /// The pinned tables, the pins under way and the tables being dropped. These methods are
    /// the only way to change them.
    #[derive(Default)]
    pub(in crate::runtime) struct PinRegistry {
        pins: RefCell<Vec<PinInfo>>,
        /// The pins under way, by [`PinName::key`].
        pinning: RefCell<HashMap<String, Rc<PinJob>>>,
        /// The tables being dropped, by [`PinName::key`]: a refresh leaves them out.
        dropping: RefCell<HashSet<String>>,
    }

    impl PinRegistry {
        /// The pinned tables, for [`crate::runtime::Event::Pins`].
        pub(in crate::runtime) fn list(&self) -> Vec<PinInfo> {
            self.pins.borrow().clone()
        }

        /// The pinned tables `names` stand for; all of them when it is empty. A watch's are left
        /// out: there is no query to run again.
        pub(in crate::runtime) fn matching(&self, names: &[String]) -> Vec<PinInfo> {
            let names: Vec<PinName> = names.iter().map(|n| PinName::new(n)).collect();
            self.pins.borrow().iter().filter(|p| p.watch.is_none() && (names.is_empty() || names.iter().any(|n| n.is(&p.name)))).cloned().collect()
        }

        /// Whether the table is pinned and not being dropped.
        pub(in crate::runtime) fn is_pinned(&self, name: &PinName) -> bool {
            !self.dropping.borrow().contains(&name.key()) && self.pins.borrow().iter().any(|p| name.is(&p.name))
        }

        /// Whether `name` is one of a watch's two tables.
        pub(in crate::runtime) fn is_watch(&self, name: &PinName) -> bool {
            self.pins.borrow().iter().any(|p| p.watch.is_some() && (name.is(&p.name) || name.is(&texts_table(&p.name))))
        }

        /// The names a watch's tables may not take: those of the pins there are, which the tables
        /// in Local say as well, and of the pins that have no table yet.
        pub(in crate::runtime) fn under_way(&self) -> Vec<String> {
            self.pinning.borrow().keys().cloned().collect()
        }

        /// The pin of the table under way.
        pub(in crate::runtime) fn job(&self, name: &PinName) -> Option<Rc<PinJob>> {
            self.pinning.borrow().get(&name.key()).cloned()
        }

        /// Notes `job` as under way, unless its table is being pinned already.
        pub(in crate::runtime) fn begin(&self, job: PinJob) -> Result<Rc<PinJob>, DbError> {
            let key = job.pin.name.key();
            if self.pinning.borrow().contains_key(&key) {
                return Err(DbError::new(Stage::Query, format!("\"{}\" is being pinned already", job.pin.name)));
            }
            if self.is_watch(&job.pin.name) {
                return Err(DbError::new(Stage::Query, format!("\"{}\" holds what a watch saw: give the pin another name", job.pin.name)));
            }
            let job = Rc::new(job);
            self.pinning.borrow_mut().insert(key, job.clone());
            Ok(job)
        }

        /// The pin of the table ended.
        pub(in crate::runtime) fn end(&self, name: &PinName) {
            self.pinning.borrow_mut().remove(&name.key());
        }

        /// Keeps `info` as the table's pin. The table took the name as spelled now (`orders`
        /// replaced `Orders`).
        pub(in crate::runtime) fn put(&self, info: PinInfo) {
            let name = PinName::new(&info.name);
            let mut pins = self.pins.borrow_mut();
            match pins.iter_mut().find(|p| name.is(&p.name)) {
                Some(p) => *p = info,
                None => pins.push(info),
            }
        }

        /// The table is being dropped: a refresh leaves it out.
        pub(in crate::runtime) fn drop_begins(&self, name: &PinName) {
            self.dropping.borrow_mut().insert(name.key());
        }

        /// The drop of the table ended; `dropped` says the table is gone, and its pin with it.
        pub(in crate::runtime) fn drop_ends(&self, name: &PinName, dropped: bool) {
            self.dropping.borrow_mut().remove(&name.key());
            if dropped {
                self.pins.borrow_mut().retain(|p| !name.is(&p.name));
            }
        }
    }
}

impl Core {
    /// [`Command::Pin`]: on the tab's session when `tab` is the user's, shows that connection and
    /// is free, else on a session of its own. An MCP tab's session is the client's, read-only
    /// and rolled back after each statement: a pin never runs there, whatever tab it names.
    /// Refusals are told apart from a PinDone: a pin of that name may be under way, and goes on.
    pub(super) fn pin(self: &Rc<Self>, request: PinRequest, tab: Option<TabId>) {
        let pin = Pin::from(request);
        let name = pin.name.to_string();
        if is_local(&pin.connection) {
            let error = DbError::new(Stage::Query, "the result is already in Local; use CREATE TABLE … AS there");
            return self.ev.send(Event::PinRefused { name, error });
        }
        let on_tab = tab.and_then(|id| self.tab(id)).filter(|t| t.kind == TabKind::User && t.connection.borrow().id == pin.connection && t.is_idle());
        let job = match self.begin_pin(pin) {
            Ok(j) => j,
            Err(error) => return self.ev.send(Event::PinRefused { name, error }),
        };
        match on_tab {
            Some(t) => t.send(job.ticket.clone(), TabCmd::Pin(job)),
            None => {
                let core = self.clone();
                tokio::task::spawn_local(async move {
                    let r = core.pin_on_own_session(&job).await;
                    core.pin_finished(&job, r);
                });
            }
        }
    }

    /// [`Command::CancelPin`].
    pub(super) fn cancel_pin(&self, name: &str) {
        if let Some(job) = self.pins.job(&PinName::new(name)) {
            job.ticket.cancel();
        }
    }

    /// [`Command::DropPin`]: drops the table, and the pin with it.
    pub(super) fn drop_pin(self: &Rc<Self>, name: &str) {
        let name = PinName::new(name);
        // The watch that still writes into it ends first, and drops it then.
        if self.drop_watched(name.as_str()) {
            return;
        }
        match self.pins.job(&name) {
            // A pin or refresh of the table under way would put it back after the drop: it is
            // stopped, and the table dropped once it ended (see `pin_finished`).
            Some(job) => {
                job.drop_after.set(true);
                job.ticket.cancel();
            }
            None => self.drop_table(name),
        }
    }

    /// Notes the pin as under way and tells the UI, so it shows before its first row.
    fn begin_pin(&self, pin: Pin) -> Result<Rc<PinJob>, DbError> {
        let connection_name = self.connection(&pin.connection).map(|c| c.name).unwrap_or_default();
        let job = self.pins.begin(PinJob { pin, connection_name, ticket: Ticket::new(), drop_after: Cell::new(false) })?;
        self.progress(&job, PinStage::Connecting);
        Ok(job)
    }

    /// Drops a pinned table, and the pin with it. A refresh asked for meanwhile leaves it out.
    pub(super) fn drop_table(self: &Rc<Self>, name: PinName) {
        self.pins.drop_begins(&name);
        let mut tables = vec![name.to_string()];
        if self.pins.is_watch(&name) {
            tables.push(texts_table(name.as_str()));
        }
        let core = self.clone();
        tokio::task::spawn_local(async move {
            let r = match core.local() {
                Ok(l) => l.drop_tables(tables).await,
                Err(e) => Err(e),
            };
            core.pins.drop_ends(&name, r.is_ok());
            match r {
                Ok(()) => core.ev.send(Event::Pins(core.pins.list())),
                Err(e) => core.ev.send(Event::Error(e)),
            }
        });
    }

    fn progress(&self, job: &PinJob, stage: PinStage) {
        self.ev.send(Event::PinProgress { name: job.pin.name.to_string(), connection_name: job.connection_name.clone(), stage });
    }

    /// The tab's command for a pin on its session.
    pub(super) async fn pin_on_tab(self: &Rc<Self>, tab: &Tab, seat: &mut Seat, job: &PinJob) {
        let r = self.on_session(tab, seat, &job.ticket, async |s| self.pin_on(s, job).await).await;
        self.pin_finished(job, r.and_then(|r| r.map_err(Halt::from)));
    }

    async fn pin_on(self: &Rc<Self>, s: &mut DriverSession, job: &PinJob) -> Result<Pinned, DbError> {
        let pin = &job.pin;
        let mut sink = self.local()?.pin_sink(pin.name.as_str(), pin.trim_trailing_spaces)?;
        self.progress(job, PinStage::Running);
        let ev = self.ev.clone();
        let name = pin.name.to_string();
        let connection_name = job.connection_name.clone();
        let mut throttle = Throttle::progress();
        sink.on_progress(move |rows| {
            if throttle.due() {
                ev.send(Event::PinProgress { name: name.clone(), connection_name: connection_name.clone(), stage: PinStage::Rows(rows) });
            }
        });
        // What the result does not say of its columns (an enum's order, a MySQL column's own
        // collation) comes from the connection's schema session, as for a run's grid: while the
        // rows come, nothing but the pin's statement runs on its session, which may be in a
        // transaction.
        let asks = SchemaAsks::default();
        let (core, connection, asking) = (self.clone(), pin.connection.clone(), asks.clone());
        sink.ask_schema(move |columns| {
            let (tx, rx) = std::sync::mpsc::channel();
            asking.ask(&core, &connection, 0, columns, SchemaSource::serves_pin, move |found| drop(tx.send(found))).then_some(rx)
        });
        s.set_timespan(pin.range.and_then(|r| r.sent));
        s.set_limits(self.session_limits()).await;
        let mut summary = rerun(s, &pin.sql, &mut sink, &job.ticket).await;
        // A cancel that came too late to stop the query still keeps the old table.
        summary.cancelled |= job.ticket.cancelled();
        // Once the rows are in, what only the session the pin ran on can say: the orders of enum
        // types its own open transaction made, which the schema session cannot see. The table
        // takes them as it is put in place.
        if !summary.cancelled
            && summary.error.is_none()
            && let Some((_, late)) = asks.late(s).await.into_iter().next()
        {
            match late {
                Ok(found) => sink.late_schema(found),
                Err(e) => summary.error = Some(DbError::new(e.stage, late_failed(&e))),
            }
        }
        sink.finish(summary).await
    }

    async fn pin_on_own_session(self: &Rc<Self>, job: &PinJob) -> Result<Pinned, Halt> {
        let conn = self.connection(&job.pin.connection)?;
        let mut s = self.own_session(&conn, &job.ticket).await?;
        self.pin_on_session(&mut s, job).await
    }

    /// Pins on a session that is the job's own: the job can interrupt its query.
    async fn pin_on_session(self: &Rc<Self>, s: &mut DriverSession, job: &PinJob) -> Result<Pinned, Halt> {
        Ok(job.ticket.work_on(s, async |s| self.pin_on(s, job).await).await??)
    }

    /// The end of a pin: the list of pins when it put its table in place, and its PinDone, whose
    /// end it returns.
    pub(super) fn pin_finished(self: &Rc<Self>, job: &PinJob, result: Result<Pinned, Halt>) -> JobEnd<u64> {
        let pin = &job.pin;
        self.pins.end(&pin.name);
        let mut end = end(result, &job.ticket);
        if job.drop_after.get() {
            // A DropPin came while the job ran. It may have put its table in place before it
            // saw the cancel, so the drop comes now, after it.
            end = JobEnd::Failed(DbError::new(Stage::Query, "the pinned table was dropped"));
            self.drop_table(pin.name.clone());
        }
        let end = match end {
            JobEnd::Done(pinned) => {
                let connection_name = self.connection(&pin.connection).map(|c| c.name).unwrap_or_default();
                self.pins.put(PinInfo {
                    name: pin.name.to_string(),
                    connection: pin.connection.clone(),
                    connection_name,
                    sql: pin.sql.clone(),
                    rows: pinned.rows,
                    pinned_at: SystemTime::now(),
                    trim_trailing_spaces: pin.trim_trailing_spaces,
                    exact_columns: pinned.exact_columns,
                    range: pin.range,
                    columns: pinned.columns,
                    watch: None,
                });
                self.ev.send(Event::Pins(self.pins.list()));
                JobEnd::Done(pinned.rows)
            }
            JobEnd::Cancelled => JobEnd::Cancelled,
            JobEnd::Failed(e) => JobEnd::Failed(e),
        };
        self.ev.send(Event::PinDone { name: pin.name.to_string(), end: end.clone() });
        end
    }

    /// [`Command::RefreshPins`]: the pins named, one after the other on a session per source
    /// connection. The refresh ends as the first pin that did not refresh ended; a cancelled one
    /// ends it there.
    pub(super) async fn refresh(self: &Rc<Self>, refresh: RefreshId, names: Vec<String>) {
        let mut sessions: HashMap<String, DriverSession> = HashMap::new();
        let mut first: Option<JobEnd<()>> = None;
        for p in self.pins.matching(&names) {
            // A refresh is asked for fresh data: the range as chosen is made fixed anew.
            let range = p.range.map(|r| r.renewed(SystemTime::now()));
            let pin = Pin { name: PinName::new(&p.name), connection: p.connection, sql: p.sql, trim_trailing_spaces: p.trim_trailing_spaces, range };
            // A pin dropped since the refresh began, or being dropped, is not pinned again.
            if !self.pins.is_pinned(&pin.name) {
                continue;
            }
            let job = match self.begin_pin(pin) {
                Ok(j) => j,
                Err(e) => {
                    // Being pinned by something else right now: that one reports it.
                    first.get_or_insert(JobEnd::Failed(e));
                    continue;
                }
            };
            let connection = job.pin.connection.clone();
            let r = async {
                if !sessions.get(&connection).is_some_and(DriverSession::is_alive) {
                    let conn = self.connection(&connection)?;
                    let s = self.own_session(&conn, &job.ticket).await?;
                    sessions.insert(connection.clone(), s);
                }
                let s = sessions.get_mut(&connection).expect("just opened");
                self.pin_on_session(s, &job).await
            }
            .await;
            let dropped = job.drop_after.get();
            let end = self.pin_finished(&job, r);
            // Cancelling one pin of a refresh ends the refresh; dropping one leaves it out.
            match end {
                _ if dropped => {}
                JobEnd::Done(_) => {}
                JobEnd::Cancelled => {
                    first.get_or_insert(JobEnd::Cancelled);
                    break;
                }
                JobEnd::Failed(e) => {
                    first.get_or_insert(JobEnd::Failed(e));
                }
            }
        }
        drop(sessions);
        let end = first.unwrap_or(JobEnd::Done(()));
        self.ev.send(Event::RefreshDone { refresh, end });
    }
}

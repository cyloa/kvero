//! A query tab in the engine: the task that owns the tab's database session and carries out the
//! commands handed to it one after the other, and what the tab is doing ([`Activity`]), which
//! the commands that arrive meanwhile look at and stop.
//!
//! Every command gets a [`Ticket`], on a tab or not (a pin or an export on a session of its own),
//! and cancelling it stops the command wherever it is. A command cancelled while it waits ends as
//! soon as its turn comes, before anything reaches the server; one under way stops where it is.
//! The state the application sees ([`TabState`]) is derived from the activity and from what is
//! known of the session, and told whenever it changes.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use kvero_core::config::Connection;
use kvero_core::driver::{DbError, PauseGate, Stage};
use kvero_core::result::ResultState;
use tokio::sync::Notify;

use super::EventTx;
use super::core::Core;
use super::job::{Halt, Ticket};
use super::pins::PinJob;
use super::protocol::{Event, Refusal, RunEvent, RunId, SessionId, TabEvent, TabId, TabState, UploadSpec};
use super::run::{McpRun, UserRun};
use super::upload::{SourceServe, TempJob, UploadJob};
use crate::session::{DriverSession, SessionInfo, TxState};

/// What a tab's task is doing.
#[derive(Default)]
enum Activity {
    /// It waits for its next command.
    #[default]
    Idle,
    /// It works on the command between the steps below: it looks at its session, or records a
    /// run that ended. The tab shows what its session is.
    Busy { ticket: Ticket },
    /// The tab's session is being opened for the command.
    Connecting { ticket: Ticket },
    /// A run or a pin works on the session.
    Running { ticket: Ticket },
    /// A result of the run waits for [`super::Command::FetchMore`] at `pause`. Without one the
    /// pause was given up (for the next run, or by the paused timeout) or the result ended
    /// right at its page's end, and the run goes on without waiting; the tab shows the pause
    /// until it is over.
    Paused { ticket: Ticket, pause: Option<Pause> },
}

impl Activity {
    fn ticket(&self) -> Option<&Ticket> {
        match self {
            Activity::Idle => None,
            Activity::Busy { ticket } | Activity::Connecting { ticket } | Activity::Running { ticket } | Activity::Paused { ticket, .. } => Some(ticket),
        }
    }
}

/// A result that waits for the user.
pub(super) struct Pause {
    pub gate: PauseGate,
    pub run: RunId,
    pub set: u32,
    /// Gives the paused result up after the paused timeout. It goes with the pause, so a timer
    /// never reaches a later one, and a tab has one at most however often it pauses.
    pub _timer: Option<Timer>,
}

/// A task that is aborted when this is dropped.
pub(super) struct Timer(pub tokio::task::AbortHandle);

impl Drop for Timer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What the application is told of a tab's session while no step of a command says more.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    /// Not opened yet.
    Never,
    Open,
    /// Lost, or it could not be opened: the next run connects again.
    Down,
    /// The tab's task has ended.
    Closed,
}

/// A command for a tab's task.
pub(super) enum TabCmd {
    /// Opens the session ahead of the first run ([`super::Command::Open`] with `connect`).
    Connect,
    Run(UserRun),
    McpRun(McpRun),
    /// Pins on the tab's session; the job is the pin's.
    Pin(Rc<PinJob>),
    /// Uploads rows into a temporary table of the tab's session as the dialog decided; the job
    /// is the upload's.
    Upload(Rc<UploadJob>, UploadSpec),
    /// Serves an upload's source on a Local tab's session, until the upload lets go of it.
    UploadSource(Rc<SourceServe>),
    /// A small job for the temporary tables uploads made: a table's columns, a drop, which are
    /// still there.
    Temporary(TempJob),
}

/// What a tab runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TabKind {
    /// The user's runs, on a session as the profile has it.
    User,
    /// The MCP client's runs and nothing else, on sessions that are read-only on the server.
    Mcp,
}

pub(super) struct Tab {
    pub id: TabId,
    /// The application's number for this session of the tab, on every event of it.
    pub session: SessionId,
    pub kind: TabKind,
    pub connection: RefCell<Connection>,
    ev: EventTx,
    /// The commands handed to the task and not taken up yet, oldest first.
    queue: RefCell<VecDeque<(Ticket, TabCmd)>>,
    /// Told when a command is queued, or the tab is closed.
    queued: Notify,
    /// The tab was closed: its task takes nothing up any more.
    closed: Cell<bool>,
    activity: RefCell<Activity>,
    link: Cell<Link>,
    /// The state last told to the application.
    told: Cell<TabState>,
}

impl Tab {
    fn new(id: TabId, session: SessionId, connection: Connection, kind: TabKind, ev: EventTx) -> Rc<Tab> {
        Rc::new(Tab {
            id,
            session,
            kind,
            connection: RefCell::new(connection),
            ev,
            queue: RefCell::default(),
            queued: Notify::new(),
            closed: Cell::new(false),
            activity: RefCell::new(Activity::Idle),
            link: Cell::new(Link::Never),
            told: Cell::new(TabState::NotConnected),
        })
    }

    /// Tells the application something of the tab's session, under its number.
    pub(super) fn event(&self, event: TabEvent) {
        self.ev.send(Event::Tab { tab: self.id, session: self.session, event });
    }

    /// Tells the application something of run `run` of the tab.
    pub(super) fn run_event(&self, run: RunId, event: RunEvent) {
        self.event(TabEvent::Run { run, event });
    }

    fn state(&self) -> TabState {
        match &*self.activity.borrow() {
            Activity::Connecting { .. } => TabState::Connecting,
            Activity::Running { .. } => TabState::Running,
            Activity::Paused { .. } => TabState::Paused,
            Activity::Idle | Activity::Busy { .. } => match self.link.get() {
                Link::Never => TabState::NotConnected,
                Link::Open => TabState::Idle,
                Link::Down => TabState::Disconnected,
                Link::Closed => TabState::Closed,
            },
        }
    }

    /// Tells the tab's state if it changed.
    fn tell(&self) {
        let state = self.state();
        if self.told.replace(state) != state {
            self.event(TabEvent::State(state));
        }
    }

    fn set(&self, activity: Activity) {
        let old = self.activity.replace(activity);
        drop(old);
        self.tell();
    }

    fn set_link(&self, link: Link) {
        self.link.set(link);
        self.tell();
    }

    /// Hands a command to the task, behind what it has already.
    pub(super) fn send(&self, ticket: Ticket, cmd: TabCmd) {
        self.queue.borrow_mut().push_back((ticket, cmd));
        self.queued.notify_one();
    }

    /// The next command for the task, oldest first; `None` once the tab is closed.
    async fn next(&self) -> Option<(Ticket, TabCmd)> {
        loop {
            if self.closed.get() {
                return None;
            }
            if let Some(next) = self.queue.borrow_mut().pop_front() {
                return Some(next);
            }
            self.queued.notified().await;
        }
    }

    /// Ends the tab: what it does is stopped, and what waits never starts.
    pub(super) fn close(&self) {
        self.stop();
        self.closed.set(true);
        self.queued.notify_one();
    }

    /// Stops what the task does, and marks its command cancelled. A paused result is only given
    /// up: its driver then cancels the query itself, and a second cancel request could reach
    /// the server after that query ended, and hit the next one.
    pub(super) fn stop(&self) {
        match &mut *self.activity.borrow_mut() {
            Activity::Paused { ticket, pause } if pause.is_some() => {
                ticket.mark();
                if let Some(p) = pause.take() {
                    p.gate.stop();
                }
            }
            activity => {
                if let Some(ticket) = activity.ticket() {
                    ticket.cancel();
                }
            }
        }
    }

    /// Marks the waiting commands `which` accepts cancelled: each ends as its turn comes.
    pub(super) fn cancel_waiting(&self, which: impl Fn(&TabCmd) -> bool) {
        for (ticket, _) in self.queue.borrow().iter().filter(|(_, cmd)| which(cmd)) {
            ticket.cancel();
        }
    }

    /// The run the task works on now, if it works on one.
    pub(super) fn doing_run(&self) -> Option<RunId> {
        self.activity.borrow().ticket().and_then(Ticket::run)
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(*self.activity.borrow(), Activity::Idle)
    }

    /// Readies the tab for a run: a paused result in it is given up, as running something else
    /// in the tab does. A tab that still works on something refuses the run.
    pub(super) fn make_way(&self) -> Result<(), Refusal> {
        match &mut *self.activity.borrow_mut() {
            Activity::Idle => Ok(()),
            Activity::Paused { pause, .. } if pause.is_some() => {
                if let Some(p) = pause.take() {
                    p.gate.stop();
                }
                Ok(())
            }
            _ => Err(Refusal::Busy),
        }
    }

    /// Loads the next page of the paused result, if there is one.
    pub(super) fn fetch_more(&self) {
        match self.activity.take() {
            Activity::Paused { ticket, pause: Some(p) } => {
                self.set(Activity::Running { ticket });
                self.run_event(p.run, RunEvent::ResultState { set: p.set, state: ResultState::Loading, note: None });
                p.gate.resume();
            }
            other => {
                self.activity.replace(other);
            }
        }
    }

    /// The command of `ticket` waits at `pause` for the user.
    pub(super) fn pause(&self, ticket: &Ticket, pause: Pause) {
        let (run, set) = (pause.run, pause.set);
        self.set(Activity::Paused { ticket: ticket.clone(), pause: Some(pause) });
        self.run_event(run, RunEvent::ResultState { set, state: ResultState::Paused, note: None });
    }

    /// Takes the pause of `ticket`'s command, which goes on without it.
    pub(super) fn end_pause(&self, ticket: &Ticket) -> Option<Pause> {
        match &mut *self.activity.borrow_mut() {
            Activity::Paused { ticket: t, pause } if t.is(ticket) => pause.take(),
            _ => None,
        }
    }
}

/// What a tab's task keeps of its session: the session once it is open, and what it told of it.
pub(super) struct Seat {
    session: Option<DriverSession>,
    pub state: SeatState,
}

/// What a tab's task keeps alongside its session, split out so work running on the session can
/// borrow it at the same time.
pub(super) struct SeatState {
    pub told: Told,
    kind: SeatKind,
    /// A session was opened before: the next one replaces it ([`TabEvent::SessionReplaced`]).
    had: bool,
    /// The uploads' temporary tables of the session, each with the database that was current
    /// when it was made: MySQL's lives in that one, which a `USE` since may have left.
    pub temporary: Vec<(String, Option<String>)>,
}

/// What a tab keeps of its sessions by its kind.
enum SeatKind {
    /// A lost session that the next run on a new one has not told of yet. Only the user's tabs
    /// say so: an MCP tab's session holds nothing anyone set up there, as every statement of the
    /// client's runs in a read-only transaction that is rolled back and nothing else runs on it.
    User { lost: Lost },
    /// For SQL Server: the session's login can write, checked on connect.
    Mcp { can_write: bool },
}

/// What a lost session took with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Lost {
    #[default]
    Nothing,
    /// What a session holds: temporary tables, SET options, variables.
    Session,
    /// That, and an open transaction, which the server rolled back.
    Transaction,
}

impl Seat {
    fn new(kind: TabKind) -> Seat {
        Seat { session: None, state: SeatState::new(kind) }
    }
}

impl SeatState {
    fn new(kind: TabKind) -> SeatState {
        let kind = match kind {
            TabKind::User => SeatKind::User { lost: Lost::Nothing },
            TabKind::Mcp => SeatKind::Mcp { can_write: false },
        };
        SeatState { told: Told::default(), kind, had: false, temporary: Vec::new() }
    }

    /// For an MCP tab: whether its session's login can write.
    pub(super) fn can_write(&self) -> bool {
        matches!(self.kind, SeatKind::Mcp { can_write: true })
    }

    /// Notes that the session is gone, so the run on the next one says what was lost.
    fn note_lost(&mut self) {
        if let SeatKind::User { lost } = &mut self.kind {
            let now = if self.told.tx != TxState::Idle { Lost::Transaction } else { Lost::Session };
            *lost = (*lost).max(now);
        }
    }

    /// What the first run on a new session tells of the lost one, once.
    pub(super) fn lost_note(&mut self) -> Option<String> {
        let SeatKind::User { lost } = &mut self.kind else { return None };
        let tx = match std::mem::take(lost) {
            Lost::Nothing => return None,
            Lost::Session => "",
            Lost::Transaction => ", and the open transaction was rolled back by the server",
        };
        Some(format!(
            "The connection to the server was lost, so this run uses a new session. What the old \
             session held is gone: temporary tables, SET options and session variables{tx}."
        ))
    }
}

/// What the application was last told of a tab's session.
#[derive(Default)]
pub(super) struct Told {
    tx: TxState,
    /// The database the session works in, and the schema it looks unqualified names up in.
    place: (Option<String>, Option<String>),
}

impl Told {
    /// Tells the transaction state if it changed.
    pub(super) fn transaction(&mut self, tab: &Tab, tx: TxState) {
        if std::mem::replace(&mut self.tx, tx) != tx {
            tab.event(TabEvent::Transaction(tx));
        }
    }

    /// Tells the session's info again if a run changed its database (`USE` in SQL Server and
    /// MySQL) or its schema (`SET search_path` in PostgreSQL).
    pub(super) fn place(&mut self, tab: &Tab, info: SessionInfo) {
        if self.place != (info.database.clone(), info.schema.clone()) {
            self.connected(tab, info);
        }
    }

    fn connected(&mut self, tab: &Tab, info: SessionInfo) {
        self.place = (info.database.clone(), info.schema.clone());
        tab.event(TabEvent::Connected(info));
    }
}

impl Core {
    /// The query tab `tab` of `kind` on `connection` as session `session`, made and started; an
    /// old tab of that number goes, and its task ends after it under its own session. `None`
    /// when there is no such connection.
    pub(super) fn open_tab(self: &Rc<Self>, tab: TabId, session: SessionId, connection: &str, kind: TabKind) -> Option<Rc<Tab>> {
        let old = self.tabs.borrow_mut().remove(&tab);
        if let Some(old) = old {
            old.close();
        }
        let conn = match self.connection(connection) {
            Ok(c) => c,
            Err(e) => {
                self.ev.send(Event::Tab { tab, session, event: TabEvent::OpenFailed(e) });
                return None;
            }
        };
        let t = Tab::new(tab, session, conn, kind, self.ev.clone());
        self.tabs.borrow_mut().insert(tab, t.clone());
        // The new session's first state goes out while the Open is handled. The old task was
        // stopped above and runs again only after this, so whatever it still says (its run's
        // end, its Closed) comes after.
        t.event(TabEvent::State(TabState::NotConnected));
        let core = self.clone();
        let task = t.clone();
        tokio::task::spawn_local(async move { core.tab_task(task).await });
        Some(t)
    }

    /// Hands run `run` to tab `tab`, which is readied for it: a paused result in it is given up.
    /// No tab, a tab still working, or a tab of the other kind (an MCP tab for a user's run, and
    /// the other way round) refuses the run.
    pub(super) fn queue_run(&self, tab: TabId, run: RunId, cmd: TabCmd) {
        let refuse = |why| self.ev.send(Event::RunRefused { tab, run, why });
        let Some(t) = self.tab(tab) else { return refuse(Refusal::NoTab) };
        let kind = if matches!(cmd, TabCmd::McpRun(_)) { TabKind::Mcp } else { TabKind::User };
        if t.kind != kind {
            return refuse(if t.kind == TabKind::Mcp { Refusal::McpTab } else { Refusal::NotMcpTab });
        }
        if let Err(why) = t.make_way() {
            return refuse(why);
        }
        t.send(Ticket::of_run(run), cmd);
    }

    async fn tab_task(self: Rc<Self>, tab: Rc<Tab>) {
        let mut seat = Seat::new(tab.kind);
        while let Some((ticket, cmd)) = tab.next().await {
            if !self.tabs.borrow().get(&tab.id).is_some_and(|t| Rc::ptr_eq(t, &tab)) {
                self.never_ran(cmd);
                break;
            }
            tab.set(Activity::Busy { ticket: ticket.clone() });
            self.tab_job(&tab, &mut seat, &ticket, cmd).await;
            tab.set(Activity::Idle);
        }
        // Pins that waited behind what the tab was doing never ran.
        tab.closed.set(true);
        let waiting = std::mem::take(&mut *tab.queue.borrow_mut());
        for (_, cmd) in waiting {
            self.never_ran(cmd);
        }
        drop(seat);
        tab.set_link(Link::Closed);
    }

    /// The work of one tab command, boxed. Awaiting each command's future in place would make
    /// the task's poll keep a copy of every one of them on the core thread's stack in a debug
    /// build: one more command type was enough to overflow it while connecting. Behind one box
    /// the task's frame stays small, at one allocation per command.
    fn tab_job<'a>(self: &'a Rc<Self>, tab: &'a Rc<Tab>, seat: &'a mut Seat, ticket: &'a Ticket, cmd: TabCmd) -> Pin<Box<dyn Future<Output = ()> + 'a>> {
        match cmd {
            TabCmd::Connect => Box::pin(async move {
                let _ = self.ensure_session(tab, seat, ticket).await;
            }),
            TabCmd::Run(r) => Box::pin(self.run_user(tab, seat, ticket, r)),
            TabCmd::McpRun(r) => Box::pin(self.run_mcp(tab, seat, ticket, r)),
            TabCmd::Pin(job) => Box::pin(async move { self.pin_on_tab(tab, seat, &job).await }),
            TabCmd::Upload(job, spec) => Box::pin(async move { self.upload_on_tab(tab, seat, &job, spec).await }),
            TabCmd::UploadSource(serve) => Box::pin(async move { self.source_on_tab(tab, seat, &serve).await }),
            TabCmd::Temporary(job) => Box::pin(self.temporary_on_tab(tab, seat, ticket, job)),
        }
    }

    /// A command the tab ended before it started: a pin and an upload say so, a run says nothing.
    fn never_ran(self: &Rc<Self>, cmd: TabCmd) {
        match cmd {
            TabCmd::Pin(job) => {
                self.pin_finished(&job, Err(Halt::Failed(DbError::new(Stage::Query, "the tab was closed before the pin started"))));
            }
            cmd @ (TabCmd::Upload(..) | TabCmd::Temporary(_)) => self.upload_never_ran(cmd),
            _ => {}
        }
    }

    /// Runs a command's `work` on the tab's session, connected first unless it is alive. This
    /// is the one frame of every tab command's work: the looks at the cancel, the `Running`
    /// activity, the cancel's guard on the session and [`Self::after_work`] are here.
    pub(super) async fn on_session<T>(&self, tab: &Tab, seat: &mut Seat, ticket: &Ticket, work: impl AsyncFnOnce(&mut DriverSession) -> T) -> Result<T, Halt> {
        self.on_session_state(tab, seat, ticket, async |s, _| work(s).await).await
    }

    /// As [`Self::on_session`], also handing `work` the seat's state alongside the session.
    pub(super) async fn on_session_state<T>(
        &self,
        tab: &Tab,
        seat: &mut Seat,
        ticket: &Ticket,
        work: impl AsyncFnOnce(&mut DriverSession, &mut SeatState) -> T,
    ) -> Result<T, Halt> {
        ticket.check()?;
        self.ensure_session(tab, seat, ticket).await?;
        ticket.check()?;
        Ok(self.run_on_session(tab, seat, ticket, work).await)
    }

    /// As [`Self::on_session`] for work that needs the session the tab has, and no new one:
    /// `None` when the tab has no live session. Kept apart from [`Self::ensure_session`] so
    /// callers that never connect do not carry its future in their state machine.
    pub(super) async fn on_live_session<T>(
        &self,
        tab: &Tab,
        seat: &mut Seat,
        ticket: &Ticket,
        work: impl AsyncFnOnce(&mut DriverSession) -> T,
    ) -> Result<Option<T>, Halt> {
        ticket.check()?;
        if !seat.session.as_ref().is_some_and(DriverSession::is_alive) {
            return Ok(None);
        }
        Ok(Some(self.run_on_session(tab, seat, ticket, async |s, _| work(s).await).await))
    }

    /// Runs `work` on `seat`'s open session inside the `Running` activity and cancel guard, then
    /// updates the tab's state with [`Self::after_work`]. Callers ensure `seat.session` is `Some`.
    async fn run_on_session<T>(&self, tab: &Tab, seat: &mut Seat, ticket: &Ticket, work: impl AsyncFnOnce(&mut DriverSession, &mut SeatState) -> T) -> T {
        let s = seat.session.as_mut().expect("caller ensured a session is open");
        tab.set(Activity::Running { ticket: ticket.clone() });
        let running = ticket.running(s.cancel_handle());
        let r = work(s, &mut seat.state).await;
        drop(running);
        self.after_work(tab, seat, ticket);
        r
    }

    /// Connects the tab's session unless it is alive; a lost one is reported and replaced. This
    /// runs before anything is sent, so a connection the server closed while the tab was idle is
    /// replaced here rather than failing the batch (the drivers look at their streams for the
    /// end, see `crate::watch`); a batch that may have reached the server is never sent again.
    async fn ensure_session(&self, tab: &Tab, seat: &mut Seat, ticket: &Ticket) -> Result<(), Halt> {
        if let Some(s) = &seat.session {
            // Let the runtime take in what the network has delivered (a close, an SSH channel's
            // end) before the session is looked at.
            tokio::task::yield_now().await;
            if s.is_alive() {
                return Ok(());
            }
            seat.session = None;
            seat.state.note_lost();
            tab.set_link(Link::Down);
        }
        ticket.check()?;
        tab.set(Activity::Connecting { ticket: ticket.clone() });
        let conn = tab.connection.borrow().clone();
        let mut quiet = |_| {};
        let open = async {
            match tab.kind {
                TabKind::User => self.open_session(&conn, &mut quiet).await.map(|s| (s, false)),
                TabKind::Mcp => {
                    let mut s = self.open_mcp_session(&conn).await?;
                    let can_write = s.can_write().await;
                    Ok((s, can_write))
                }
            }
        };
        let r = match ticket.open(open).await {
            Some(Ok((s, can_write))) => {
                if let SeatKind::Mcp { can_write: c } = &mut seat.state.kind {
                    *c = can_write;
                }
                // What the lost session held is gone: the uploads' temporary tables among it.
                if std::mem::replace(&mut seat.state.had, true) {
                    tab.event(TabEvent::SessionReplaced);
                }
                seat.state.temporary.clear();
                seat.state.told.connected(tab, s.info());
                seat.state.told.transaction(tab, TxState::Idle);
                seat.session = Some(s);
                tab.link.set(Link::Open);
                Ok(())
            }
            Some(Err(_)) if ticket.cancelled() => {
                tab.link.set(Link::Down);
                Err(Halt::Cancelled)
            }
            Some(Err(e)) => {
                tab.link.set(Link::Down);
                Err(Halt::Failed(e))
            }
            None => {
                tab.link.set(Link::Down);
                Err(Halt::Cancelled)
            }
        };
        tab.set(Activity::Busy { ticket: ticket.clone() });
        r
    }

    /// After a run or pin: the tab's transaction state, and its state.
    fn after_work(&self, tab: &Tab, seat: &mut Seat, ticket: &Ticket) {
        match &seat.session {
            Some(s) if s.is_alive() => {
                let tx = s.transaction();
                seat.state.told.transaction(tab, tx);
            }
            _ => {
                if seat.session.take().is_some() {
                    seat.state.note_lost();
                }
                seat.state.told.transaction(tab, TxState::Idle);
                tab.link.set(Link::Down);
            }
        }
        tab.set(Activity::Busy { ticket: ticket.clone() });
    }
}

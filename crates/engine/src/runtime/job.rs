//! What every job of the engine has, whatever it is and wherever it runs: a run or a pin in a
//! tab, a pin, a refresh, an export or an upload on a session of its own.
//!
//! A job carries a [`Ticket`], which a cancel marks and which stops the step the job is at. A job
//! that stops short of its end says why as a [`Halt`]: cancelled, or failed with an error. That
//! is a value all the way to the protocol's edge, where [`end`] turns it into the [`JobEnd`] the
//! application reads, so nothing ever tells a cancel from a failure by its message. A job that
//! tells its progress does so through a [`Throttle`]; the jobs under way of one kind are kept in
//! a [`Registry`]; and a job that needs a session of its own opens it with
//! [`Core::own_session`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, Instant};

use kvero_core::config::Connection;
use kvero_core::driver::{CancelHandle, DbError};
use tokio::sync::Notify;

use super::core::Core;
use super::protocol::{JobEnd, RunId};
use crate::session::DriverSession;

/// One command, from the moment it is handed on until it ends. Clones are the same ticket: the
/// command's task, the tab's activity and a pin's or an export's job all look at one mark, and at
/// the step the command is at, which [`Ticket::cancel`] stops.
#[derive(Clone)]
pub(super) struct Ticket(Rc<Mark>);

struct Mark {
    /// The run the command is, for the cancels that name it.
    run: Option<RunId>,
    cancelled: Cell<bool>,
    step: RefCell<Step>,
}

/// Where a command is, for the cancel that stops it.
#[derive(Default)]
enum Step {
    /// It waits for its turn, or works between the steps below: a cancel only marks it.
    #[default]
    Waiting,
    /// Its session is being opened ([`Ticket::open`]), or it waits for its next time
    /// ([`Ticket::wait_until`]); this gives that up.
    Connecting(Rc<Notify>),
    /// It works on its session ([`Ticket::running`]); this interrupts what it sent.
    Running(CancelHandle),
}

impl Ticket {
    /// The ticket of a command that is no run: a pin, an export, the opening of a tab's session.
    pub(super) fn new() -> Ticket {
        Ticket::with(None)
    }

    /// The ticket of run `run`.
    pub(super) fn of_run(run: RunId) -> Ticket {
        Ticket::with(Some(run))
    }

    fn with(run: Option<RunId>) -> Ticket {
        Ticket(Rc::new(Mark { run, cancelled: Cell::new(false), step: RefCell::default() }))
    }

    /// The run the command is, if it is one.
    pub(super) fn run(&self) -> Option<RunId> {
        self.0.run
    }

    /// Marks the command cancelled and stops the step it is at: the opening of its session, or
    /// what it sent on it. The drivers do not pass a cancel that comes too late for one batch on
    /// to the next, so the command looks at its mark before each step.
    pub(super) fn cancel(&self) {
        self.mark();
        match &*self.0.step.borrow() {
            Step::Waiting => {}
            Step::Connecting(abort) => abort.notify_one(),
            Step::Running(cancel) => cancel.cancel(),
        }
    }

    /// Marks the command cancelled and leaves its step alone: for a paused result that is given
    /// up instead, whose driver then cancels the query itself.
    pub(super) fn mark(&self) {
        self.0.cancelled.set(true);
    }

    pub(super) fn cancelled(&self) -> bool {
        self.0.cancelled.get()
    }

    /// The look before a step: [`Halt::Cancelled`] once the command is cancelled, for `?`.
    pub(super) fn check(&self) -> Result<(), Halt> {
        if self.cancelled() { Err(Halt::Cancelled) } else { Ok(()) }
    }

    /// `open`, the opening of the command's session, unless the command is cancelled while it
    /// waits for it: `None` then.
    pub(super) async fn open<T>(&self, open: impl Future<Output = T>) -> Option<T> {
        let abort = Rc::new(Notify::new());
        let _connecting = self.at(Step::Connecting(abort.clone()));
        tokio::select! {
            biased;
            () = abort.notified() => None,
            r = open => Some(r),
        }
    }

    /// Waits until `at`, unless the command is cancelled before: [`Halt::Cancelled`] then.
    pub(super) async fn wait_until(&self, at: Instant) -> Result<(), Halt> {
        self.check()?;
        let woken = self.open(tokio::time::sleep_until(at.into())).await;
        woken.ok_or(Halt::Cancelled)?;
        self.check()
    }

    /// The command works on a session that `cancel` interrupts, until the guard is dropped.
    pub(super) fn running(&self, cancel: CancelHandle) -> AtStep<'_> {
        self.at(Step::Running(cancel))
    }

    /// `work` on `s`, a session that is the command's own, unless the command is cancelled
    /// first; a cancel while it works interrupts what it sent.
    pub(super) async fn work_on<T>(&self, s: &mut DriverSession, work: impl AsyncFnOnce(&mut DriverSession) -> T) -> Result<T, Halt> {
        self.check()?;
        let _running = self.running(s.cancel_handle());
        Ok(work(s).await)
    }

    fn at(&self, step: Step) -> AtStep<'_> {
        *self.0.step.borrow_mut() = step;
        AtStep(self)
    }

    /// Whether `other` is this same ticket.
    pub(super) fn is(&self, other: &Ticket) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// The command is at a step of its [`Ticket`] until this is dropped; then it waits again.
pub(super) struct AtStep<'a>(&'a Ticket);

impl Drop for AtStep<'_> {
    fn drop(&mut self) {
        *self.0.0.step.borrow_mut() = Step::Waiting;
    }
}

/// Why a job stopped short of its end.
#[derive(Clone, Debug)]
pub(super) enum Halt {
    /// Its ticket was cancelled, before a step or during one.
    Cancelled,
    /// It failed: its session could not be opened, or what it sent failed.
    Failed(DbError),
}

impl From<DbError> for Halt {
    fn from(e: DbError) -> Halt {
        Halt::Failed(e)
    }
}

/// How a job with `ticket` ended, as the application is told it. A job whose ticket was
/// cancelled and that did not get to its end was stopped by the cancel, whatever error it
/// stopped with: a cancel often surfaces as an error of the step it interrupted (a query the
/// server ended, a session given up). One that got to its end before it saw the cancel is done.
pub(super) fn end<T>(r: Result<T, Halt>, ticket: &Ticket) -> JobEnd<T> {
    match r {
        Ok(done) => JobEnd::Done(done),
        Err(_) if ticket.cancelled() => JobEnd::Cancelled,
        Err(Halt::Cancelled) => JobEnd::Cancelled,
        Err(Halt::Failed(e)) => JobEnd::Failed(e),
    }
}

/// How often a job's progress is told while it goes on: often enough to be seen moving, not once
/// per chunk of a few hundred rows.
pub(super) const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Lets something be told at most once a period: the first time at once, then once the period
/// has passed since the last time.
pub(super) struct Throttle {
    every: Duration,
    told: Option<Instant>,
}

impl Throttle {
    /// For a job's progress, every [`PROGRESS_EVERY`].
    pub(super) fn progress() -> Throttle {
        Throttle::every(PROGRESS_EVERY)
    }

    pub(super) fn every(every: Duration) -> Throttle {
        Throttle { every, told: None }
    }

    /// Whether it is time to tell again; if so, the period starts now.
    pub(super) fn due(&mut self) -> bool {
        let due = self.told.is_none_or(|t| t.elapsed() >= self.every);
        if due {
            self.told = Some(Instant::now());
        }
        due
    }

    /// The next look is due whatever the time: a new stage is told at once.
    pub(super) fn reset(&mut self) {
        self.told = None;
    }
}

/// The jobs of one kind under way, by the application's number for each. These methods are the
/// only way to change them.
pub(super) struct Registry<J> {
    jobs: RefCell<HashMap<u64, Rc<J>>>,
}

impl<J> Default for Registry<J> {
    fn default() -> Registry<J> {
        Registry { jobs: RefCell::default() }
    }
}

impl<J> Registry<J> {
    /// Notes `job` as under way under `id`.
    pub(super) fn insert(&self, id: u64, job: Rc<J>) {
        self.jobs.borrow_mut().insert(id, job);
    }

    pub(super) fn get(&self, id: u64) -> Option<Rc<J>> {
        self.jobs.borrow().get(&id).cloned()
    }

    pub(super) fn contains(&self, id: u64) -> bool {
        self.jobs.borrow().contains_key(&id)
    }

    /// `job` ended. A later job the application gave the same number stays.
    pub(super) fn remove(&self, id: u64, job: &Rc<J>) {
        let mut jobs = self.jobs.borrow_mut();
        if jobs.get(&id).is_some_and(|j| Rc::ptr_eq(j, job)) {
            jobs.remove(&id);
        }
    }

    /// Every job under way.
    pub(super) fn all(&self) -> Vec<Rc<J>> {
        self.jobs.borrow().values().cloned().collect()
    }
}

impl Core {
    /// A session of `conn` for a job with `ticket` alone, unless the job is cancelled before or
    /// while it is opened. A failure to open it while the job is cancelled counts as the cancel.
    pub(super) async fn own_session(&self, conn: &Connection, ticket: &Ticket) -> Result<DriverSession, Halt> {
        ticket.check()?;
        let mut quiet = |_| {};
        match ticket.open(self.open_session(conn, &mut quiet)).await {
            Some(Ok(s)) => ticket.check().map(|()| s),
            Some(Err(_)) if ticket.cancelled() => Err(Halt::Cancelled),
            Some(Err(e)) => Err(Halt::Failed(e)),
            None => Err(Halt::Cancelled),
        }
    }
}

#[cfg(test)]
mod tests {
    use kvero_core::driver::Stage;

    use super::*;

    #[test]
    fn a_throttle_tells_the_first_time_then_once_a_period() {
        let mut t = Throttle::every(Duration::from_secs(3600));
        assert!(t.due(), "the first time is told at once");
        assert!(!t.due(), "not again within the period");
        t.reset();
        assert!(t.due(), "a new stage is told at once");
        assert!(!t.due());
        let mut always = Throttle::every(Duration::ZERO);
        assert!(always.due() && always.due());
    }

    #[test]
    fn a_registry_removes_only_the_job_that_ended() {
        let r: Registry<&str> = Registry::default();
        let (first, second) = (Rc::new("first"), Rc::new("second"));
        r.insert(1, first.clone());
        assert!(r.contains(1));
        // The application reused the number for a job that started after the first one.
        r.insert(1, second.clone());
        r.remove(1, &first);
        assert!(r.get(1).is_some_and(|j| Rc::ptr_eq(&j, &second)), "the later job stays");
        r.remove(1, &second);
        assert!(!r.contains(1));
        assert!(r.all().is_empty());
    }

    #[test]
    fn a_cancelled_ticket_ends_its_job_cancelled_unless_it_was_done() {
        let failed = || Err::<u64, Halt>(Halt::Failed(DbError::new(Stage::Query, "canceling statement due to user request")));
        let t = Ticket::new();
        assert!(t.check().is_ok());
        assert_eq!(end(Ok(1), &t), JobEnd::Done(1));
        assert_eq!(end(Err::<u64, _>(Halt::Cancelled), &t), JobEnd::Cancelled);
        assert!(matches!(end(failed(), &t), JobEnd::Failed(e) if e.message.starts_with("canceling")));
        t.cancel();
        assert!(matches!(t.check(), Err(Halt::Cancelled)));
        // The error the cancel caused is not the job's failure.
        assert_eq!(end(failed(), &t), JobEnd::Cancelled);
        // A job that got to its end before it saw the cancel is done.
        assert_eq!(end(Ok(1), &t), JobEnd::Done(1));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn cancelling_a_ticket_wins_over_an_open_ready_at_the_same_time() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let t = Ticket::new();
                let ready = Rc::new(Notify::new());
                let open = {
                    let t = t.clone();
                    let ready = ready.clone();
                    tokio::task::spawn_local(async move { t.open(ready.notified()).await })
                };
                tokio::task::yield_now().await;
                // Both the open and the cancel become ready before the task is polled again.
                ready.notify_one();
                t.cancel();
                assert!(open.await.unwrap().is_none(), "cancel wins the tie");
            })
            .await;
    }
}

//! Cancelling over a second connection, as PostgreSQL (its cancel request) and MySQL
//! (`KILL QUERY`) do, without hitting the wrong statement.
//!
//! Such a cancel names the server process or thread, not the statement: one that arrives after
//! its statement ended stops whatever the session runs then. Opening the second connection takes
//! a new SSH channel and TLS, for MySQL a whole login, so a cancel can well arrive late: when a
//! paused result is given up for the next query, the rest of the result may already be on its way
//! and the old query end at once. So each cancel is meant for one run of the session ([`Runs`]).
//! While it is still connecting, it is given up as soon as its run ends. Once it goes out
//! ([`Runs::commit`]), the next run sends nothing until the server has carried it out, and both
//! servers ignore a cancel that finds the session waiting for its next statement.
//!
//! Whatever the server, a cancel may also never be answered: the network died under the session
//! without a reset, or the server hangs. Every network driver's cancel handle arms a [`Stall`]
//! for that, which [`crate::driver::counted`] watches over every run.
//!
//! A cancel that is carried out in this process instead (SQL Server's Attention, which the read
//! path sends; SQLite's interrupt; Azure Monitor Logs dropping its request) is a [`Flag`] the
//! run looks at or waits on.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kvero_core::driver::{CancelHandle, DbError};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

use crate::driver::Tally;

/// How long a cancel may take, from opening its connection until the server has carried it out.
/// It is also how long a cancelled run may go without a word from the server before its session
/// is given up ([`Stall`]).
pub(crate) const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// Notices a cancel the server does not answer, which would leave the run waiting for good.
///
/// Every cancel sent through the session's handle while a run is under way arms it
/// ([`Stall::handle`]), whoever sent it: the user, a paused result given up for its timeout or for
/// the next run, a result the sink cut short at its first page or at the memory budget.
/// Everything the server sends of the run after that starts the wait again ([`Stall::heard`]): over
/// a slow link the rest of a result can take a while to drain after a cancel, and such a session
/// is left alone. The run ends where it is once the server has said nothing for the wait, and its
/// session is given up.
pub(crate) struct Stall {
    /// How long a cancelled run may go without a word from the server.
    wait: Duration,
    state: Mutex<StallState>,
    /// Whether a cancel armed the watch: [`Stall::heard`] comes for every row, and looks at this
    /// before it takes the lock.
    armed: AtomicBool,
    /// Told when a cancel armed the watch.
    cancelled: Notify,
}

#[derive(Default)]
struct StallState {
    /// A run is under way ([`Stall::begin`]).
    running: bool,
    /// When the server last sent something of the run since it was cancelled; `None` while it
    /// was not.
    heard: Option<Instant>,
}

impl Default for Stall {
    fn default() -> Stall {
        Stall::new(CANCEL_TIMEOUT)
    }
}

impl Stall {
    /// A watch that gives a run up once it has gone `wait` without a word after a cancel.
    pub(crate) fn new(wait: Duration) -> Stall {
        Stall { wait, state: Mutex::default(), armed: AtomicBool::new(false), cancelled: Notify::new() }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, StallState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The session's cancel handle: `cancel`, as the driver sends it, and the watch armed first.
    pub(crate) fn handle(self: &Arc<Self>, cancel: CancelHandle) -> CancelHandle {
        let stall = self.clone();
        CancelHandle::new(move || {
            stall.sent();
            cancel.cancel();
        })
    }

    /// A cancel went out: the wait starts, unless no run is under way (there is nothing to
    /// answer) or an earlier cancel of the run started it already.
    fn sent(&self) {
        {
            let mut s = self.state();
            if !s.running || s.heard.is_some() {
                return;
            }
            s.heard = Some(Instant::now());
            self.armed.store(true, Ordering::SeqCst);
        }
        self.cancelled.notify_waiters();
    }

    /// The server sent something of the run, also what the driver drops after a cancel: once
    /// cancelled, the wait starts again.
    pub(crate) fn heard(&self) {
        if self.armed.load(Ordering::Relaxed)
            && let Some(h) = self.state().heard.as_mut()
        {
            *h = Instant::now();
        }
    }

    /// A run starts on the session, which the watch is for until the guard is dropped. `None`
    /// while one is under way already: a driver's own statement inside the run (an explain's
    /// session setting) is part of it.
    pub(crate) fn begin(&self) -> Option<Watching<'_>> {
        let mut s = self.state();
        if s.running {
            return None;
        }
        *s = StallState { running: true, heard: None };
        self.armed.store(false, Ordering::SeqCst);
        Some(Watching(self))
    }
}

/// The run [`Stall::begin`] started, until it is dropped.
pub(crate) struct Watching<'a>(&'a Stall);

impl Watching<'_> {
    /// How long the run may go without a word from the server once it was cancelled.
    pub(crate) fn wait(&self) -> Duration {
        self.0.wait
    }

    /// Resolves once the run has been cancelled and the server has said nothing of it for the
    /// watch's wait.
    pub(crate) async fn unanswered(&self) {
        let stall = self.0;
        let mut last = loop {
            let cancelled = stall.cancelled.notified();
            tokio::pin!(cancelled);
            cancelled.as_mut().enable();
            if let Some(heard) = stall.state().heard {
                break heard;
            }
            cancelled.await;
        };
        while last.elapsed() < stall.wait {
            tokio::time::sleep_until(last + stall.wait).await;
            last = stall.state().heard.unwrap_or(last);
        }
    }
}

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        *self.0.state() = StallState::default();
        self.0.armed.store(false, Ordering::SeqCst);
    }
}

/// A cancel asked for in this process: a flag the run looks at, and a wake-up for a run that
/// waits on it ([`Flag::wait`]). Each run starts by clearing it ([`Flag::reset`]), so a cancel
/// of the run before does not reach it.
#[derive(Default)]
pub(crate) struct Flag {
    asked: AtomicBool,
    wake: Notify,
}

impl Flag {
    /// The session's cancel: the flag set, then `also` (what the driver does besides, such as
    /// SQL Server's Attention or SQLite's interrupt), then the run woken. `also` comes after the
    /// flag, so what it stops finds the flag set, and the wake-up last, so a run that wakes finds
    /// `also` done.
    pub(crate) fn handle(self: &Arc<Self>, also: impl Fn() + Send + Sync + 'static) -> CancelHandle {
        let flag = self.clone();
        CancelHandle::new(move || {
            flag.asked.store(true, Ordering::SeqCst);
            also();
            flag.wake.notify_waiters();
        })
    }

    /// A run starts: a cancel of the one before it is over.
    pub(crate) fn reset(&self) {
        self.asked.store(false, Ordering::SeqCst);
    }

    /// Whether the cancel was asked for since the run started.
    pub(crate) fn asked(&self) -> bool {
        self.asked.load(Ordering::SeqCst)
    }

    /// The flag itself, for code on a thread of its own that only looks at it (SQLite's session
    /// thread, and the notices of Local's statements there).
    pub(crate) fn as_atomic(&self) -> &AtomicBool {
        &self.asked
    }

    /// Completes once the cancel is asked for, at once if it was already. The wake-up is armed
    /// before the flag is read, so a cancel that lands in between is not missed.
    pub(crate) async fn wait(&self) {
        loop {
            let woken = self.wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if self.asked() {
                return;
            }
            woken.await;
        }
    }
}

/// What sends a session's cancel over a second connection, for one run ([`Runs::start_with`]).
pub(crate) trait SendCancel {
    /// Sends the cancel for `run`, calling [`Runs::commit`] just before it goes out.
    async fn cancel(&self, run: u64) -> Result<(), DbError>;
}

/// The runs of a session and the cancels asked for them. A run is one call of the driver's run,
/// numbered from 1 here ([`Runs::begin`]).
#[derive(Default)]
pub(crate) struct Runs {
    /// The number of the last run begun.
    last: AtomicU64,
    /// The run under way; 0 while none runs.
    running: AtomicU64,
    /// The last run a cancel was asked for.
    requested: AtomicU64,
    /// The last run a cancel went out for.
    committed: AtomicU64,
    /// Cancels asked for and not finished yet.
    pending: AtomicUsize,
    /// Told whenever a cancel finished.
    finished: Notify,
    /// Told whenever a run starts or ends.
    changed: Notify,
}

/// One run of a session, from [`Runs::begin`] until it is dropped: a cancel asked for after
/// that has nothing to stop. Dropping it is the run's end, however the driver leaves the run.
pub(crate) struct Run {
    runs: Arc<Runs>,
    run: u64,
}

impl Run {
    /// A cancel was asked for during this run. Right after [`Runs::begin`] that means it came
    /// while the run waited to start, and the run must send nothing.
    pub(crate) fn cancelled(&self) -> bool {
        self.runs.cancelled(self.run)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.runs.end();
    }
}

impl Runs {
    /// The next run starts: waits until no cancel is on its way any more, for [`CANCEL_TIMEOUT`]
    /// at most (each is cut off after that long anyway).
    pub(crate) async fn begin(self: &Arc<Self>) -> Run {
        let run = self.last.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.store(run, Ordering::SeqCst);
        self.changed.notify_waiters();
        let until = tokio::time::Instant::now() + CANCEL_TIMEOUT;
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            if self.pending.load(Ordering::SeqCst) == 0 || tokio::time::timeout_at(until, finished).await.is_err() {
                break;
            }
        }
        Run { runs: self.clone(), run }
    }

    /// The run under way ended: a cancel asked for from now on has nothing to stop.
    fn end(&self) {
        self.running.store(0, Ordering::SeqCst);
        self.changed.notify_waiters();
    }

    fn running(&self, run: u64) -> bool {
        self.running.load(Ordering::SeqCst) == run
    }

    /// The cancel for `run` is about to go out: true if `run` is still under way, and from then
    /// on the next run waits for the cancel to finish. False: the cancel must not go out.
    pub(crate) fn commit(&self, run: u64) -> bool {
        // Runs start and end on the core thread, as this is called: nothing changes in between.
        let still = self.running(run);
        if still {
            self.committed.store(run, Ordering::SeqCst);
        }
        still
    }

    /// A cancel was asked for during `run`.
    fn cancelled(&self, run: u64) -> bool {
        self.requested.load(Ordering::SeqCst) == run
    }

    fn finish(&self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
        self.finished.notify_waiters();
    }

    /// Carries out the cancel for `run` with `send`, unless its run ends before it is committed.
    async fn carry_out<Fut: Future<Output = ()>>(&self, run: u64, send: Fut) {
        let send = tokio::time::timeout(CANCEL_TIMEOUT, send);
        tokio::pin!(send);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self.running(run) && self.committed.load(Ordering::SeqCst) != run {
                return;
            }
            tokio::select! {
                _ = &mut send => return,
                _ = changed => {}
            }
        }
    }

    /// The next run starts, as [`Runs::begin`] says; `None` when it was cancelled while it waited
    /// to start, which `out` is told. Then it must send nothing.
    pub(crate) async fn begin_run(self: &Arc<Self>, out: &mut Tally<'_>) -> Option<Run> {
        let run = self.begin().await;
        if run.cancelled() {
            out.cancelled();
            return None;
        }
        Some(run)
    }

    /// [`Runs::start`] with a sender that keeps what its cancels need (the second connection's
    /// way and login). What became of a cancel is not waited for: the run ends as the server
    /// answers, or the session's watch gives it up ([`Stall`]).
    pub(crate) fn start_with(self: &Arc<Self>, sender: Arc<impl SendCancel + 'static>) -> CancelHandle {
        self.start(move |run| {
            let sender = sender.clone();
            async move {
                let _ = sender.cancel(run).await;
            }
        })
    }

    /// The session's cancel handle, which may be used from any thread, and the task that sends
    /// its cancels with `send`, on the core thread (the SSH stream's future is not `Send`). The
    /// task ends with the session, when the last handle is dropped. `send` calls
    /// [`Runs::commit`] just before the cancel goes out.
    pub(crate) fn start<F, Fut>(self: &Arc<Self>, send: F) -> CancelHandle
    where
        F: Fn(u64) -> Fut + 'static,
        Fut: Future<Output = ()> + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<u64>();
        let runs = self.clone();
        tokio::task::spawn_local(async move {
            while let Some(run) = rx.recv().await {
                if runs.running(run) {
                    runs.carry_out(run, send(run)).await;
                }
                runs.finish();
            }
        });
        let runs = self.clone();
        CancelHandle::new(move || {
            let run = runs.running.load(Ordering::SeqCst);
            if run == 0 {
                return;
            }
            runs.requested.store(run, Ordering::SeqCst);
            runs.pending.fetch_add(1, Ordering::SeqCst);
            if tx.send(run).is_err() {
                runs.finish();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    /// A stand-in for the second connection: a cancel waits for `connected` (opening the
    /// connection), goes out if it may, and then waits for `carried_out` (the server closing it,
    /// or answering).
    struct Server {
        runs: Arc<Runs>,
        connected: Notify,
        carried_out: Notify,
        sent: RefCell<Vec<u64>>,
    }

    async fn yield_a_while() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    fn begin(runs: &Arc<Runs>) -> tokio::task::JoinHandle<Run> {
        let runs = runs.clone();
        tokio::task::spawn_local(async move { runs.begin().await })
    }

    /// A cancel in this process: the handle sets the flag before it does the driver's own part,
    /// and wakes a run that waits; a run that starts clears it, and one that waits after the
    /// cancel came finds it at once.
    #[tokio::test(flavor = "current_thread")]
    async fn a_flag_wakes_the_run_that_waits_on_it() {
        let flag = Arc::new(Flag::default());
        let seen = Arc::new(AtomicBool::new(false));
        let (f, s) = (flag.clone(), seen.clone());
        let cancel = flag.handle(move || s.store(f.asked(), Ordering::SeqCst));
        assert!(!flag.asked());
        assert!(tokio::time::timeout(Duration::from_millis(20), flag.wait()).await.is_err(), "no cancel asked for yet");

        let (waited, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(5), flag.wait()), async {
            tokio::task::yield_now().await;
            cancel.cancel();
        });
        assert!(waited.is_ok(), "the waiting run is woken");
        assert!(seen.load(Ordering::SeqCst), "the driver's own part found the flag set");
        assert!(flag.asked() && flag.as_atomic().load(Ordering::SeqCst));
        tokio::time::timeout(Duration::from_millis(100), flag.wait()).await.expect("asked already: no wait");

        flag.reset();
        assert!(!flag.asked(), "the next run starts without the cancel of the one before");
        assert!(tokio::time::timeout(Duration::from_millis(20), flag.wait()).await.is_err());
    }

    /// A cancel nobody waited for leaves no stored wake-up behind after `reset()`, and dropping
    /// `wait()` inside `tokio::select!` leaves the flag clean for a later wait and cancel.
    #[tokio::test(flavor = "current_thread")]
    async fn a_flag_does_not_keep_a_spurious_wakeup_or_break_when_wait_is_dropped() {
        let flag = Arc::new(Flag::default());
        let cancel = flag.handle(|| {});

        // Cancel with no waiter, then reset: the next run's wait must stay parked.
        cancel.cancel();
        assert!(flag.asked());
        flag.reset();
        assert!(!flag.asked());
        assert!(tokio::time::timeout(Duration::from_millis(20), flag.wait()).await.is_err(), "no spurious wake after reset");

        // Poll `wait()` so it registers with `Notify`, then drop it when the other branch wins.
        let winner = tokio::select! {
            biased;
            () = flag.wait() => "cancel",
            () = tokio::task::yield_now() => "other",
        };
        assert_eq!(winner, "other");
        assert!(!flag.asked());

        // A later wait still wakes promptly on cancel.
        let (waited, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(5), flag.wait()), async {
            tokio::task::yield_now().await;
            cancel.cancel();
        });
        assert!(waited.is_ok(), "a later cancel still wakes wait() after a dropped waiter");
        assert!(flag.asked());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_late_cancel_does_not_reach_the_next_run() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let runs = Arc::new(Runs::default());
                let server = Rc::new(Server { runs: runs.clone(), connected: Notify::new(), carried_out: Notify::new(), sent: RefCell::new(Vec::new()) });
                let s = server.clone();
                let cancel = runs.start(move |run| {
                    let s = s.clone();
                    async move {
                        s.connected.notified().await;
                        if s.runs.commit(run) {
                            s.sent.borrow_mut().push(run);
                            s.carried_out.notified().await;
                        }
                    }
                });

                // Between runs there is nothing to cancel.
                cancel.cancel();
                let run1 = runs.begin().await;
                assert!(!run1.cancelled());

                // Run 1 is cancelled but ends while the cancel still connects: the cancel is
                // given up, and run 2 starts at once.
                cancel.cancel();
                yield_a_while().await;
                drop(run1);
                let b = begin(&runs);
                yield_a_while().await;
                assert!(b.is_finished(), "run 2 does not wait for a cancel that never went out");
                let run2 = b.await.unwrap();
                assert!(!run2.cancelled());
                server.connected.notify_waiters();
                yield_a_while().await;
                assert!(server.sent.borrow().is_empty(), "the cancel for run 1 did not go out");

                // A cancel that went out during run 2: run 3 waits until the server has carried
                // it out.
                cancel.cancel();
                yield_a_while().await;
                server.connected.notify_waiters();
                yield_a_while().await;
                assert_eq!(*server.sent.borrow(), [2]);
                assert!(run2.cancelled());
                drop(run2);
                let b = begin(&runs);
                yield_a_while().await;
                assert!(!b.is_finished(), "run 3 waits for the cancel on its way");
                server.carried_out.notify_waiters();
                let run3 = b.await.unwrap();
                assert!(!run3.cancelled(), "run 3 itself was not cancelled");

                // Cancelled while it waited to start: run 4 must send nothing.
                cancel.cancel();
                yield_a_while().await;
                server.connected.notify_waiters();
                yield_a_while().await;
                drop(run3);
                let b = begin(&runs);
                yield_a_while().await;
                cancel.cancel();
                server.carried_out.notify_waiters();
                yield_a_while().await;
                server.connected.notify_waiters();
                yield_a_while().await;
                server.carried_out.notify_waiters();
                assert!(b.await.unwrap().cancelled(), "run 4 was cancelled before it began");
                assert_eq!(*server.sent.borrow(), [2, 3, 4]);
            })
            .await;
    }
}

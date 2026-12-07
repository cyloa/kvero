//! Work for the window done on a thread of its own, of which only the newest ask counts: the
//! cell viewer making a large value ready, the history palette looking through whole statements,
//! a large result sorted or filtered, or grouped into a chart, a chart's picture made into a PNG.
//! The window keeps drawing and taking keys meanwhile, and takes the answer when it next looks
//! ([`Latest::take`]).
//!
//! Each ask is numbered, and the newest is the one waited for. The job under way is told when it
//! is no longer wanted (a newer ask, [`Latest::forget`], the [`Latest`] dropped), so it can stop
//! early, and an answer no longer wanted when it is ready is dropped on its thread, not held
//! until the window next looks. A job hands its answer over in one place, which holds only the
//! answer waited for: the job looks whether it is still wanted and puts it there under one lock,
//! and the window changes what it waits for under the same lock, emptying the place. So an
//! answer is never left there once it is no longer wanted, however the two meet. A job that
//! ends without an answer (it gave up, or panicked)
//! ends the wait too. A panic is caught on the thread, so a kept thread lives on for the jobs
//! asked for after it; that is for debug builds and tests, as a release build aborts on a panic
//! (`panic = "abort"`). When no thread can be made, [`Latest::ask`] says so, and the caller does
//! the work on the window's thread.
//!
//! Two ways to run the jobs ([`Threads`]): one thread kept for all of them, made when first
//! asked for, for jobs that come often and stop early (the viewer's values as the cursor moves,
//! the history's queries as they are typed); or a thread for each ask, for jobs that may run
//! long without a way to stop (grouping a chart, encoding a PNG), so that the newest never waits
//! behind one no longer wanted.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// What a job does: its answer, or `None` for none. The second argument tells whether the job
/// is still wanted, for work that can stop early.
type Work<J, O> = dyn Fn(J, &dyn Fn() -> bool) -> Option<O> + Send + Sync;

/// The answer to the ask waited for, with its number, once it came; `None` inside for an ask
/// that ended without one. A job puts it here only while its ask is waited for, and what is
/// waited for changes only under this lock, which empties it (see the module).
type Slot<O> = Mutex<Option<(u64, Option<O>)>>;

/// How a [`Latest`]'s jobs get a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Threads {
    /// One thread, made when first asked for and kept while the [`Latest`] lives: it takes the
    /// newest job asked for and drops those asked for before it that it did not start.
    Kept,
    /// A thread for each ask, which ends with its job.
    EachAsk,
}

/// A thread for jobs of one kind, of which the newest asked for is the one waited for (see the
/// module).
pub struct Latest<J, O> {
    /// The threads' name.
    name: &'static str,
    threads: Threads,
    work: Arc<Work<J, O>>,
    /// Where the [`Threads::Kept`] thread takes its jobs, once it is made.
    jobs: Option<Sender<(u64, J)>>,
    /// Where the answer waited for comes back.
    answer: Arc<Slot<O>>,
    /// The number of the last ask.
    asked: u64,
    /// The number of the ask waited for, 0 for none; the threads read it too. It changes only
    /// under the lock of [`Latest::answer`], and a job reads it there before it answers.
    wanted: Arc<AtomicU64>,
}

impl<J: Send + 'static, O: Send + 'static> Latest<J, O> {
    /// Jobs done by `work` on threads named `name`, as `threads` says.
    pub fn new(name: &'static str, threads: Threads, work: impl Fn(J, &dyn Fn() -> bool) -> Option<O> + Send + Sync + 'static) -> Self {
        Latest { name, threads, work: Arc::new(work), jobs: None, answer: Arc::default(), asked: 0, wanted: Arc::new(AtomicU64::new(0)) }
    }

    /// Asks for `job` in place of what was asked for before, which is no longer wanted. False
    /// when no thread could be made: then nothing is waited for, and the caller does the work
    /// itself.
    pub fn ask(&mut self, job: J) -> bool {
        self.asked += 1;
        let id = self.asked;
        self.wait_for(id);
        let sent = match self.threads {
            Threads::EachAsk => self.spawn(move |work, wanted, answer| run(id, job, work, wanted, answer)),
            Threads::Kept => {
                let job = match &self.jobs {
                    Some(jobs) => match jobs.send((id, job)) {
                        Ok(()) => None,
                        // The thread is gone, which a job's panic does not do: another takes
                        // the job.
                        Err(mpsc::SendError((_, job))) => Some(job),
                    },
                    None => Some(job),
                };
                match job {
                    None => true,
                    Some(job) => {
                        let (jobs, rx) = mpsc::channel();
                        let spawned = self.spawn(move |work, wanted, answer| serve(&rx, work, wanted, answer));
                        self.jobs = spawned.then(|| jobs.clone());
                        spawned && jobs.send((id, job)).is_ok()
                    }
                }
            }
        };
        if !sent {
            self.forget();
        }
        sent
    }

    /// Runs `body` on a thread of its own. Whether the thread could be made.
    fn spawn(&self, body: impl FnOnce(&Work<J, O>, &AtomicU64, &Slot<O>) + Send + 'static) -> bool {
        let (work, wanted, answer) = (self.work.clone(), self.wanted.clone(), self.answer.clone());
        std::thread::Builder::new().name(self.name.into()).spawn(move || body(&*work, &wanted, &answer)).is_ok()
    }

    /// Waits for nothing: the job under way, if any, is no longer wanted, and an answer it gave
    /// while it still was is dropped now, not held until the next [`Latest::take`].
    pub fn forget(&self) {
        self.wait_for(0);
    }

    /// Whether an answer is waited for.
    pub fn waiting(&self) -> bool {
        self.wanted.load(Ordering::Relaxed) != 0
    }

    /// The answer waited for, once it is ready; what came for earlier asks is dropped. An ask
    /// that ended without an answer ends the wait too: then this is `None`, and
    /// [`Latest::waiting`] false.
    pub fn take(&mut self) -> Option<O> {
        let mut slot = lock(&self.answer);
        let (id, out) = slot.take()?;
        // Only the ask waited for answers here, and a newer one empties the place.
        if id == self.wanted.load(Ordering::Relaxed) {
            self.wanted.store(0, Ordering::Relaxed);
            return out;
        }
        None
    }

    /// Whether the ask waited for now is still wanted, for as long as it is: false once a newer
    /// ask, [`Latest::forget`] or the drop of this gives it up. For tests that see a job told to
    /// stop.
    pub fn probe(&self) -> Option<impl Fn() -> bool + use<J, O>> {
        let wanted = self.wanted.clone();
        let id = wanted.load(Ordering::Relaxed);
        (id != 0).then_some(move || wanted.load(Ordering::Relaxed) == id)
    }
}

impl<J, O> Latest<J, O> {
    /// Waits for ask `id`, or for nothing with 0, in place of the ask waited for before: an
    /// answer that one gave while it was still wanted is dropped now, not held until the next
    /// [`Latest::take`].
    fn wait_for(&self, id: u64) {
        let mut slot = lock(&self.answer);
        self.wanted.store(id, Ordering::Relaxed);
        let old = slot.take();
        // A large answer (a chart's picture, a sorted view) is let go of after the lock.
        drop(slot);
        drop(old);
    }
}

impl<J, O> Drop for Latest<J, O> {
    /// The job under way is given up; a kept thread ends with its sender.
    fn drop(&mut self) {
        self.wait_for(0);
    }
}

/// The place of the answer, locked. Nothing done under the lock panics, but were it to, what the
/// place holds is whole, so the lock is taken back rather than given up.
fn lock<O>(slot: &Slot<O>) -> MutexGuard<'_, Option<(u64, Option<O>)>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The [`Threads::Kept`] thread: the newest job asked for, done while it is still wanted, until
/// its [`Latest`] is gone.
fn serve<J, O>(jobs: &Receiver<(u64, J)>, work: &Work<J, O>, wanted: &AtomicU64, answer: &Slot<O>) {
    while let Ok(mut next) = jobs.recv() {
        while let Ok(newer) = jobs.try_recv() {
            next = newer;
        }
        let (id, job) = next;
        run(id, job, work, wanted, answer);
    }
}

/// Job `id`, done if it is still wanted, and answered if it still is once it is done: with what
/// it made, or with none. What it made is dropped here when it is no longer wanted. A job that
/// panics is answered with none, so the window stops waiting for it, and the thread goes on: a
/// kept one to the jobs asked for after it.
fn run<J, O>(id: u64, job: J, work: &Work<J, O>, wanted: &AtomicU64, answer: &Slot<O>) {
    let still_wanted = || wanted.load(Ordering::Relaxed) == id;
    // The work's state may be half changed by the panic; the next job finds out, and a job that
    // panics too is answered with none as well.
    let out = catch_unwind(AssertUnwindSafe(|| if still_wanted() { work(job, &still_wanted) } else { None })).unwrap_or(None);
    let mut slot = lock(answer);
    if still_wanted() {
        *slot = Some((id, out));
        return;
    }
    // Let go of the lock before what was made, which may be large.
    drop(slot);
    drop(out);
}

#[cfg(test)]
mod tests;

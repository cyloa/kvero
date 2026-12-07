//! What reading one statement's program for its notices may cost. The notices are read after
//! the statement is prepared and before its first row, so the user waits for them: every part
//! of the reading (the flow of the program, the walk back to each operand's columns, the
//! comparisons found, the catalog's queries) takes its work from one budget, and once that is
//! spent, or the run is cancelled, the reading stops and nothing is told.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

/// How much work the reading of one program may take, in units of about two nanoseconds' work
/// in a release build: some six milliseconds all together at most (some ten times that in a
/// debug build). A `UNION` of 30 arms that each join two columns of different rules takes about
/// half of it, one of 50 more than all.
pub(super) const WORK: u64 = 3_000_000;

/// What a query of the catalog costs, in the units of [`WORK`]: SQLite prepares and runs it.
pub(super) const QUERY: u64 = 20_000;

/// The work left for reading one program, and the run's cancel.
pub(super) struct Budget<'c> {
    left: Cell<u64>,
    spent: Cell<bool>,
    cancel: &'c AtomicBool,
}

impl<'c> Budget<'c> {
    /// A budget of `work` units, which a cancel of the run (`cancel` set) ends too.
    pub(super) fn new(work: u64, cancel: &'c AtomicBool) -> Budget<'c> {
        Budget { left: Cell::new(work), spent: Cell::new(false), cancel }
    }

    /// Takes `n` units: false once there are not that many left, or the run is cancelled, and
    /// from then on always.
    pub(super) fn spend(&self, n: u64) -> bool {
        if self.spent.get() {
            return false;
        }
        match self.left.get().checked_sub(n) {
            Some(left) if !self.cancel.load(Ordering::Relaxed) => {
                self.left.set(left);
                true
            }
            _ => {
                self.spent.set(true);
                false
            }
        }
    }

    /// Whether the reading ran out of work or was cancelled: what it found then is not told.
    pub(super) fn spent(&self) -> bool {
        self.spent.get()
    }
}

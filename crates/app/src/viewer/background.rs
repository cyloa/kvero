//! The cell viewer's thread: a value larger than [`super::IN_PLACE`] is made ready here
//! (pretty-printed, laid out in blocks, its lines' characters counted), so that the window keeps
//! drawing and taking keys while it is. The thread is made when first needed and lives as long
//! as the viewer.
//!
//! The pane waits for the value it asked for last ([`Latest`]): going down a column of large
//! values, the thread finishes the one it is on and then makes the one the cursor stopped on. A
//! value no longer waited for when it is ready (another cell shows, the pane closed) is dropped
//! on the thread, so it is not held until the window next looks. The window takes the value
//! when it next wakes (`AppState::wake_deadline` looks every 30 ms while the pane waits).

use kvero_core::result::ResultSet;

use super::{Ready, shown_as};
use crate::latest::{Latest, Threads};

/// A value to make ready: cell (`row`, `col`) of `set`, whole up to `show` bytes, and a plan's
/// XML as its plan where `plans` says so. The set is a copy of the result's, which shares its
/// rows rather than copying them.
pub(super) struct Job {
    pub set: ResultSet,
    pub row: u64,
    pub col: usize,
    pub show: usize,
    pub plans: bool,
}

/// The viewer's thread, made when first asked for.
pub(super) fn thread() -> Latest<Job, Ready> {
    Latest::new("kvero-viewer", Threads::Kept, |job: Job, still_wanted: &dyn Fn() -> bool| {
        // The window asked for a cell its result has, and the copy has it too.
        let (Some(column), Some(cell)) = (job.set.columns().get(job.col), job.set.cell(job.row, job.col)) else { return None };
        still_wanted().then(|| Ready::new(shown_as(column, cell, job.show, job.plans)))
    })
}

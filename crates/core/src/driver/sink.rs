//! Where a driver's output goes ([`Sink`]) and how a run is steered from there: the sink's
//! answer to each chunk ([`Flow`]), a pause it can hold the driver in ([`pause`]), the server's
//! messages, the summary a run ends with, and the cancel that stops it from outside.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use super::{Column, DbError, QueryStats};
use crate::result::Chunk;
use crate::result::chart::Render;

/// How serious a server message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageLevel {
    /// `PRINT`, `NOTICE`, "n rows affected".
    Info,
    Warning,
    /// An error the server reported without failing the batch, such as a MSSQL error below
    /// severity 11.
    Error,
}

/// A line for the messages pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub level: MessageLevel,
    pub text: String,
    /// Set for "n rows affected", so the status bar can add them up.
    pub rows_affected: Option<u64>,
}

impl Message {
    pub fn info(text: impl Into<String>) -> Message {
        Message { level: MessageLevel::Info, text: text.into(), rows_affected: None }
    }

    pub fn warning(text: impl Into<String>) -> Message {
        Message { level: MessageLevel::Warning, text: text.into(), rows_affected: None }
    }

    pub fn rows_affected(n: u64) -> Message {
        let text = if n == 1 { "1 row affected".to_string() } else { format!("{n} rows affected") };
        Message { level: MessageLevel::Info, text, rows_affected: Some(n) }
    }
}

/// How a batch ended: what a run of a driver returns, and what [`Sink::done`] is given once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub elapsed: Duration,
    /// Result sets started, i.e. calls to [`Sink::columns`].
    pub result_sets: u32,
    /// Rows delivered to the sink over all result sets.
    pub rows: u64,
    /// The sum of "rows affected" counts, if the server reported any.
    pub rows_affected: Option<u64>,
    /// The batch was cancelled, by the user or because the sink stopped it.
    pub cancelled: bool,
    /// The error that ended the batch.
    pub error: Option<DbError>,
    /// The server sent only a part of the result, though the batch did not fail (Azure
    /// Monitor's result cap): the warning that said so. The grid shows the rows that came; an
    /// export or a pin, which would put them in the place of a complete result, does not.
    pub incomplete: Option<String>,
}

/// The sink's answer to a chunk of rows.
#[derive(Debug)]
pub enum Flow {
    /// Keep sending.
    Continue,
    /// Stop reading from the server until the [`Resume`] future completes. This is how a result
    /// is paged: the server and the network buffers hold the rest, nothing is re-queried.
    Pause(Resume),
    /// Stop this batch: the memory budget is reached or the export file failed. The driver
    /// cancels the query and still calls [`Sink::done`].
    Stop,
}

/// What a paused driver does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resumed {
    /// Read more rows.
    Continue,
    /// Give up the result: cancel the query and finish the batch.
    Stop,
}

#[derive(Debug)]
struct GateState {
    signal: Option<Resumed>,
    waker: Option<Waker>,
}

/// The waiting half of a pause: a future the driver awaits after [`Flow::Pause`]. It completes
/// with [`Resumed::Stop`] when its [`PauseGate`] is dropped without a decision, so a forgotten
/// pause never hangs a session.
#[derive(Debug)]
pub struct Resume {
    state: Arc<Mutex<GateState>>,
}

/// The deciding half of a pause, kept by whoever handles "fetch more" for the result.
#[derive(Debug)]
pub struct PauseGate {
    state: Arc<Mutex<GateState>>,
}

/// A connected pair: the sink hands [`Resume`] to the driver inside [`Flow::Pause`] and keeps
/// the gate.
pub fn pause() -> (PauseGate, Resume) {
    let state = Arc::new(Mutex::new(GateState { signal: None, waker: None }));
    (PauseGate { state: state.clone() }, Resume { state })
}

impl PauseGate {
    /// Lets the driver read on (a `FetchMore`).
    pub fn resume(self) {
        self.signal(Resumed::Continue);
    }

    /// Tells the driver to drop the result.
    pub fn stop(self) {
        self.signal(Resumed::Stop);
    }

    fn signal(&self, r: Resumed) {
        let waker = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.signal.is_none() {
                s.signal = Some(r);
            }
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl Drop for PauseGate {
    fn drop(&mut self) {
        self.signal(Resumed::Stop);
    }
}

impl Future for Resume {
    type Output = Resumed;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Resumed> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match s.signal {
            Some(r) => Poll::Ready(r),
            None => {
                s.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// Where a driver's output goes: the grid store, a Local table, or an export file.
///
/// Call order per run of a driver: for each result set `columns` and then any number of `rows`;
/// `message` and `note` at any point; `done` exactly once at the end, also after an error.
pub trait Sink {
    /// A new result set starts with these columns.
    fn columns(&mut self, cols: &[Column]);
    /// Rows of the current result set; the answer applies backpressure.
    fn rows(&mut self, chunk: Chunk) -> Flow;
    /// `PRINT`, `NOTICE`, warnings, "n rows affected".
    fn message(&mut self, m: Message);
    /// The run ended with `summary`, which is also what the run returns. Only a sink that reacts
    /// to the end needs this. It may correct what the driver could not know: a result the sink
    /// stopped counts as cancelled, unless the sink says it only cut it short.
    fn done(&mut self, _summary: &mut Summary) {}
    /// What the driver says of the run besides its rows and messages. Only a sink that shows
    /// results or keeps a memory budget needs it; one that passes the output on to another
    /// passes this on with it.
    fn note(&mut self, _note: RunNote) {}
}

/// What a driver says of a run besides its rows and messages ([`Sink::note`]): what only some
/// engines say, and only some sinks need. So far only Azure Monitor Logs says any of them.
#[derive(Clone, Debug, PartialEq)]
pub enum RunNote {
    /// How the batch asks for its first result set to be drawn (KQL's `render`), which Azure
    /// Monitor Logs sends after the rows. Only a sink that shows results needs it, and shares it
    /// with the results it goes with.
    Render(Arc<Render>),
    /// What the server says the batch cost (Azure Monitor Logs' statistics), after its rows.
    Statistics(QueryStats),
    /// How much of the server's answer the driver holds besides the rows it handed over, in
    /// bytes: Azure Monitor Logs reads an answer whole before it parses it. Each one says the
    /// amount now, 0 once it let go. A sink that keeps a memory budget counts it.
    Holding(u64),
}

/// A cloneable handle that interrupts the query running on a session from outside it, usable
/// from any thread while the session is busy.
#[derive(Clone)]
pub struct CancelHandle(Arc<dyn Fn() + Send + Sync>);

impl CancelHandle {
    pub fn new(c: impl Fn() + Send + Sync + 'static) -> CancelHandle {
        CancelHandle(Arc::new(c))
    }

    /// Asks the server to stop. Returns at once; the running batch then ends with
    /// [`Summary::cancelled`] set.
    pub fn cancel(&self) {
        (self.0)()
    }
}

impl fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CancelHandle")
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_resumes_and_stops() {
        let mut cx = Context::from_waker(Waker::noop());

        let (gate, mut resume) = pause();
        assert!(Pin::new(&mut resume).poll(&mut cx).is_pending());
        gate.resume();
        assert_eq!(Pin::new(&mut resume).poll(&mut cx), Poll::Ready(Resumed::Continue));

        let (gate, mut resume) = pause();
        drop(gate);
        assert_eq!(Pin::new(&mut resume).poll(&mut cx), Poll::Ready(Resumed::Stop));
    }
}

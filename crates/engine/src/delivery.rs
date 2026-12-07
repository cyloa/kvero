//! Handing a network driver's rows to the run's sink, with the pause the sink asks for (paging),
//! and the protocol of a streamed result that PostgreSQL, MySQL and SQL Server share
//! ([`ResultWriter`]).
//!
//! A pause is plain backpressure on every route: the driver stops reading until the sink lets it
//! go on, so the server blocks once the network buffers are full and the rest of the result stays
//! on the server. Through the built-in SSH client only that session's channel stops: the patched
//! `russh` (`vendor/russh`) gives each channel its own window, widened as the reader takes data
//! out, so an unread channel never holds up the other channels of the SSH session (other tabs,
//! the schema session, a cancel request).

use kvero_core::driver::{CancelHandle, Column, Flow, Message, Resumed};
use kvero_core::result::{Chunk, ChunkBuilder};

use crate::driver::Tally;

/// Hands `chunk` to the sink and, if it pauses the result, waits until it lets the driver go on.
/// False: the sink stopped the result (memory budget, cancel, or the paused result was given up).
pub(crate) async fn deliver(chunk: Chunk, out: &mut Tally<'_>) -> bool {
    match out.rows(chunk) {
        Flow::Continue => true,
        Flow::Stop => false,
        Flow::Pause(resume) => resume.await == Resumed::Continue,
    }
}

/// Writes the result sets of a streamed response into the run: rows into chunks, full chunks to
/// the sink. When the sink stops a result, the query is cancelled and whatever the server still
/// sends is read and dropped ([`ResultWriter::stop`]), so the connection stays in step; nothing
/// of it reaches the sink, and so nothing of it is counted.
pub(crate) struct ResultWriter<'t, 'o> {
    out: &'t mut Tally<'o>,
    /// Cancels the running query, for a result the sink stopped.
    cancel: CancelHandle,
    /// The rows of the current result set not yet handed over.
    set: Option<ChunkBuilder>,
    /// The rest of the response is dropped.
    dropping: bool,
}

impl<'t, 'o> ResultWriter<'t, 'o> {
    pub fn new(out: &'t mut Tally<'o>, cancel: CancelHandle) -> ResultWriter<'t, 'o> {
        ResultWriter { out, cancel, set: None, dropping: false }
    }

    /// The run's tally, for what goes past the result sets (notices, the end of the run).
    pub fn out(&mut self) -> &mut Tally<'o> {
        self.out
    }

    /// Whether the rest of the response is dropped.
    pub fn dropping(&self) -> bool {
        self.dropping
    }

    /// A result set starts with `columns`: they go to the sink unless the response is dropped.
    /// The set before it has been ended ([`ResultWriter::end_set`]).
    pub fn start_set(&mut self, columns: &[Column]) {
        self.out.heard();
        if !self.dropping {
            self.out.columns(columns);
        }
        self.set = Some(ChunkBuilder::new(columns.len()));
    }

    /// Where the cells of the next row go; None while the response is dropped or no result set
    /// is open, and the row is skipped then.
    pub fn row(&mut self) -> Option<&mut ChunkBuilder> {
        // Every row is heard, also one dropped after a cancel: the server is still sending.
        self.out.heard();
        if self.dropping { None } else { self.set.as_mut() }
    }

    /// Ends the row whose cells went into [`ResultWriter::row`]; a full chunk goes to the sink.
    pub async fn end_row(&mut self) {
        let Some(b) = self.set.as_mut() else { return };
        b.end_row();
        if b.is_full()
            && let Some(chunk) = b.take()
            && !deliver(chunk, self.out).await
        {
            self.stop();
        }
    }

    /// Ends the current result set: its last rows go to the sink.
    pub async fn end_set(&mut self) {
        if let Some(mut b) = self.set.take()
            && !self.dropping
            && let Some(chunk) = b.take()
            && !deliver(chunk, self.out).await
        {
            self.stop();
        }
    }

    /// The response is complete: the last rows go to the sink, and a sink that stops at them
    /// only ends the run as cancelled. A cancel sent now would hit the next batch.
    pub async fn end(&mut self) {
        if let Some(mut b) = self.set.take()
            && !self.dropping
            && let Some(chunk) = b.take()
            && !deliver(chunk, self.out).await
        {
            self.out.cancelled();
        }
    }

    /// "n rows affected" of a statement, unless the response is dropped.
    pub fn affected(&mut self, n: u64) {
        if !self.dropping {
            self.out.message(Message::rows_affected(n));
        }
    }

    /// A message of the server's; it goes to the sink also while the response is dropped.
    pub fn message(&mut self, m: Message) {
        self.out.heard();
        self.out.message(m);
    }

    /// The sink stopped the result (or the user gave up a paused one): the query is cancelled
    /// once, and the rest of the response is read and dropped.
    pub fn stop(&mut self) {
        if !self.dropping {
            self.dropping = true;
            self.out.cancelled();
            self.cancel.cancel();
        }
    }

    /// The server ended the response for a cancel already on its way: the rows of the open set
    /// never reach the sink, and the rest of the response is dropped.
    pub fn drop_rest(&mut self) {
        self.set = None;
        self.dropping = true;
        self.out.cancelled();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kvero_core::driver::{ColumnKind, DbError, Sink};

    use super::*;
    use crate::driver::{Driver, Shell, Work, counted};

    /// Takes rows until it has `stop_after`, then stops the result.
    struct Budget {
        stop_after: u64,
        rows: u64,
        columns: usize,
        messages: Vec<String>,
    }

    impl Sink for Budget {
        fn columns(&mut self, _: &[Column]) {
            self.columns += 1;
        }
        fn rows(&mut self, chunk: Chunk) -> Flow {
            self.rows += chunk.rows() as u64;
            if self.rows >= self.stop_after { Flow::Stop } else { Flow::Continue }
        }
        fn message(&mut self, m: Message) {
            self.messages.push(m.text);
        }
    }

    /// Streams `sets` result sets of `rows` rows each through a writer, as a server would, and
    /// counts the cancels it sends.
    struct Stream {
        shell: Shell,
        sets: usize,
        rows: usize,
    }

    impl Stream {
        fn new(sets: usize, rows: usize, cancels: &Arc<AtomicUsize>) -> Stream {
            let c = cancels.clone();
            let cancel = CancelHandle::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            Stream { shell: Shell::local(cancel), sets, rows }
        }
    }

    impl Driver for Stream {
        const ENGINE: kvero_core::driver::Engine = kvero_core::driver::Engine::Postgres;

        fn shell(&self) -> &Shell {
            &self.shell
        }
        fn shell_mut(&mut self) -> &mut Shell {
            &mut self.shell
        }
        async fn run(&mut self, _: &str, out: &mut Tally<'_>) -> Result<(), DbError> {
            let mut w = ResultWriter::new(out, self.cancel_handle());
            for _ in 0..self.sets {
                w.start_set(&[Column::new("n", "int", ColumnKind::Integer)]);
                for i in 0..self.rows {
                    let Some(b) = w.row() else { continue };
                    b.push_i64(i as i64);
                    w.end_row().await;
                }
                w.end_set().await;
                w.affected(0);
            }
            w.message(Message::info("still said"));
            w.end().await;
            Ok(())
        }
        async fn check(&mut self, _: &str) -> Result<Vec<Column>, DbError> {
            unreachable!()
        }
        fn transaction(&self) -> crate::session::TxState {
            crate::session::TxState::Idle
        }
        fn info(&self) -> crate::session::SessionInfo {
            unreachable!()
        }
    }

    /// A sink that stops a result gets nothing more of the response but its messages; the
    /// query is cancelled once, and the run counts what the sink got.
    #[tokio::test(flavor = "current_thread")]
    async fn a_stopped_result_cancels_once_and_drops_the_rest() {
        let cancels = Arc::new(AtomicUsize::new(0));
        let mut d = Stream::new(3, 2000, &cancels);
        let mut sink = Budget { stop_after: 600, rows: 0, columns: 0, messages: Vec::new() };
        let s = counted(&mut d, Work::Run("x"), &mut sink).await;
        assert_eq!(s.error, None);
        assert_eq!(cancels.load(Ordering::SeqCst), 1);
        assert_eq!(sink.columns, 1, "the later sets are dropped");
        assert_eq!((s.rows, s.result_sets, s.cancelled), (sink.rows, 1, true));
        assert_eq!(sink.rows, 1024, "two chunks went out before the stop");
        assert_eq!(sink.messages, ["still said"], "no row count of a dropped statement");
        assert_eq!(s.rows_affected, None);

        // Without a stop every row arrives, and a set's last rows go out at its end.
        let mut d = Stream::new(2, 700, &cancels);
        let mut sink = Budget { stop_after: u64::MAX, rows: 0, columns: 0, messages: Vec::new() };
        let s = counted(&mut d, Work::Run("x"), &mut sink).await;
        assert_eq!(s.error, None);
        assert_eq!((s.rows, s.result_sets, s.cancelled, s.rows_affected), (1400, 2, false, Some(0)));
        assert_eq!(cancels.load(Ordering::SeqCst), 1, "no cancel without a stop");
    }
}

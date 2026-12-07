//! Exports (PLAN sections 6 and 10): a result written into a file by a job of its own, never on
//! a tab. The full result runs its query again on a session of its own, as a pin from no tab
//! does, and its rows go from the session to the file without reaching the grid's store; the
//! loaded rows are the grid's result set, in the grid's order. Either way a writer thread formats
//! and writes them ([`ExportSink`]) into the export's temporary file ([`ExportFile`]), which takes
//! the target's place only once the export is complete.
//!
//! The session waits for the writer at every chunk, as a pin waits for Local: a slow disk holds
//! the server back instead of filling the memory, and the core thread never waits for the disk.
//! Only the query's first result set is exported: once another one starts, the query is stopped,
//! and the batches after it do not run. A cancel stops the opening of the session, its query and
//! the writer; the temporary file goes, and the target stays as it was. The engine shutting down
//! during an export waits for its writer, so the temporary file is gone by then too.
//!
//! The full result's run is recorded in the history as a run of the user's, also when its session
//! could not be opened, as the run of the hidden tab that exported before did: it is the user's
//! SQL, run on the server again.

use std::io::{self, Write};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::thread::JoinHandle;

use kvero_core::driver::{Column, DbError, Flow, Message, PauseGate, RunRange, Sink, Stage, pause};
use kvero_core::export::{ExportFile, ExportSink, RowFormat};
use kvero_core::result::{Chunk, ResultSet};
use kvero_core::value::Cell;
use tokio::sync::oneshot;

use super::EventTx;
use super::core::Core;
use super::job::{Halt, Throttle, Ticket};
use super::protocol::{Event, ExportId, ExportSource, JobEnd};
use super::run::{RunRecord, rerun};
use crate::history::Source;

/// Loaded rows are written this many at a time between looks at the clock.
const LOADED_STEP: u64 = 512;

/// Why an export stopped whose file could not be written, or not put in place; the system's
/// reason follows it.
const NOT_WRITTEN: &str = "the file could not be written";

/// An export under way.
pub(super) struct ExportJob {
    /// Stops the full result's session: its opening, its query.
    ticket: Ticket,
    /// Shared with the writer thread: it writes no more.
    halt: Arc<AtomicBool>,
}

impl ExportJob {
    fn new() -> ExportJob {
        ExportJob { ticket: Ticket::new(), halt: Arc::new(AtomicBool::new(false)) }
    }

    /// Stops the export wherever it is: the opening of its session, its query, its writer.
    pub(super) fn stop(&self) {
        self.ticket.cancel();
        self.halt.store(true, Ordering::Relaxed);
    }
}

/// An export's own failure, the file's or the result's, said as it is: the user reads the
/// message alone, as for an error of the query.
fn failed(why: impl Into<String>) -> JobEnd<u64> {
    JobEnd::Failed(DbError::new(Stage::Query, why))
}

impl Core {
    /// [`super::Command::Export`].
    pub(super) fn export(self: &Rc<Self>, export: ExportId, source: ExportSource, format: RowFormat, file: ExportFile) {
        let job = Rc::new(ExportJob::new());
        self.exports.insert(export, job.clone());
        let core = self.clone();
        tokio::task::spawn_local(async move {
            let end = core.carry_out(export, &job, source, format, file).await;
            core.exports.remove(export, &job);
            core.ev.send(Event::ExportDone { export, end });
        });
    }

    /// [`super::Command::CancelExport`].
    pub(super) fn cancel_export(&self, export: ExportId) {
        if let Some(job) = self.exports.get(export) {
            job.stop();
        }
    }

    async fn carry_out(&self, export: ExportId, job: &ExportJob, source: ExportSource, format: RowFormat, file: ExportFile) -> JobEnd<u64> {
        let progress = Progress { ev: self.ev.clone(), export, throttle: Throttle::progress() };
        let halt = job.halt.clone();
        match source {
            ExportSource::Loaded { set, order } => match Writer::start(file, format, Rows::Loaded { set, order }, None, halt, progress) {
                Ok(mut writer) => writer.finish().await.into(),
                Err(e) => failed(e.to_string()),
            },
            ExportSource::Full { connection, sql, range } => {
                let (tx, rx) = std_mpsc::channel();
                match Writer::start(file, format, Rows::Stream(rx), Some(tx), halt, progress) {
                    Ok(writer) => self.export_full(job, &connection, &sql, range, writer).await,
                    Err(e) => failed(e.to_string()),
                }
            }
        }
    }

    /// The full result: `sql` run again on a session of its own, its first result set into the
    /// writer; with the result's time range, so it has the rows the grid shows.
    async fn export_full(&self, job: &ExportJob, connection: &str, sql: &str, range: Option<RunRange>, mut writer: Writer) -> JobEnd<u64> {
        let conn = match self.connection(connection) {
            Ok(c) => c,
            Err(e) => return JobEnd::Failed(e),
        };
        let mut record = RunRecord::start(&conn, sql, Source::User).with_range(range);
        let mut s = match self.own_session(&conn, &job.ticket).await {
            Ok(s) => s,
            Err(Halt::Cancelled) => return JobEnd::Cancelled,
            Err(Halt::Failed(e)) => {
                record.total.error = Some(e.clone());
                record.record(&self.history);
                return JobEnd::Failed(e);
            }
        };
        let later = {
            let tx = writer.tx.as_ref().expect("a full export's writer takes the query's rows");
            let mut sink = FileSink { tx, started: false, later: false, drain_later: s.answers_whole() };
            s.set_timespan(range.and_then(|r| r.sent));
            // The first result set is the export: what comes after it does not run.
            match job.ticket.work_on(&mut s, async |s| rerun(s, sql, &mut sink, &job.ticket).await).await {
                Ok(total) => record.total = total,
                Err(_) => record.total.cancelled = true,
            }
            sink.later
        };
        drop(s);
        let (total, _) = record.record(&self.history);
        // Once a later result set began, the first one was all there, whatever became of the
        // later one (the sink stopped it). A result the server sent only a part of (Azure's
        // result cap) is not, though no error ended it: the file it was would take the place of
        // one that may be complete.
        let complete = !job.ticket.cancelled() && total.incomplete.is_none() && (later || (total.error.is_none() && !total.cancelled));
        if complete {
            return writer.finish().await.into();
        }
        match writer.abandon().await {
            // The writer stopped the query: the file's failure is why it ended.
            Written::Failed(why) => failed(why),
            _ if job.ticket.cancelled() => JobEnd::Cancelled,
            _ => match (total.error, total.incomplete) {
                (Some(e), _) => JobEnd::Failed(e),
                (None, Some(why)) => failed(format!("the result is incomplete, so no file was written. {why}")),
                (None, None) => JobEnd::Cancelled,
            },
        }
    }
}

/// What the writer is handed while a query's rows come.
enum ToWriter {
    Columns(Vec<Column>),
    /// Rows of the first result set. `gate` lets the driver read on once they are written, or
    /// stops the query when they could not be.
    Rows {
        chunk: Chunk,
        gate: PauseGate,
    },
    /// The rows are all there: the file takes the target's place.
    Finish,
}

/// The sink of a full export's query: its first result set goes to the writer a chunk at a time,
/// and the driver waits until each one is written.
struct FileSink<'a> {
    /// The way to the writer.
    tx: &'a std_mpsc::Sender<ToWriter>,
    /// The first result set began.
    started: bool,
    /// A later result set began: the first one is complete.
    later: bool,
    /// Keep reading past a later result set without writing it, where the answer says only at
    /// its end whether it is complete ([`crate::driver::Driver::answers_whole`]: Azure Monitor
    /// Logs puts its top-level `PartialError` after all tables in the already-buffered JSON
    /// body).
    drain_later: bool,
}

impl Sink for FileSink<'_> {
    fn columns(&mut self, cols: &[Column]) {
        if self.started {
            self.later = true;
            return;
        }
        self.started = true;
        let _ = self.tx.send(ToWriter::Columns(cols.to_vec()));
    }

    fn rows(&mut self, chunk: Chunk) -> Flow {
        // A later result set is not exported: the query stops (unless draining to reach a
        // trailing partial-result error in an already-buffered response).
        if self.later {
            return if self.drain_later { Flow::Continue } else { Flow::Stop };
        }
        // The driver waits until the writer has the rows: backpressure from the disk.
        let (gate, resume) = pause();
        if self.tx.send(ToWriter::Rows { chunk, gate }).is_err() {
            return Flow::Stop;
        }
        Flow::Pause(resume)
    }

    fn message(&mut self, _: Message) {}
}

/// Where the writer's rows come from.
enum Rows {
    Loaded {
        set: ResultSet,
        order: Option<Vec<u32>>,
    },
    /// A query's, as they come.
    Stream(std_mpsc::Receiver<ToWriter>),
}

/// Why the writer gave the file up before the rows were all there.
enum GaveUp {
    /// It was stopped, or the rows did not all come.
    Stopped,
    /// A write failed: the sink keeps the error, and its finish gives it.
    Failed,
}

/// How the writer thread ended.
enum Written {
    /// The file took the target's place, with this many rows.
    Complete(u64),
    /// It was stopped, or the rows did not all come: the file is gone.
    Stopped,
    /// The file could not be written, or not put in place: why. It is gone.
    Failed(String),
}

impl From<Written> for JobEnd<u64> {
    fn from(w: Written) -> JobEnd<u64> {
        match w {
            Written::Complete(rows) => JobEnd::Done(rows),
            Written::Stopped => JobEnd::Cancelled,
            Written::Failed(why) => failed(why),
        }
    }
}

/// Tells the rows written, as often as its throttle lets it.
struct Progress {
    ev: EventTx,
    export: ExportId,
    throttle: Throttle,
}

impl Progress {
    fn rows(&mut self, rows: u64) {
        if self.throttle.due() {
            self.ev.send(Event::ExportProgress { export: self.export, rows });
        }
    }
}

/// An export's writer thread, and the way to it.
struct Writer {
    /// To the thread, while a query's rows come.
    tx: Option<std_mpsc::Sender<ToWriter>>,
    /// Shared with the thread and the job: it writes no more.
    halt: Arc<AtomicBool>,
    /// How the thread ended, once it has.
    outcome: Option<oneshot::Receiver<Written>>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// Starts the thread on `rows`; `tx` is the way to it for a query's rows. A thread that
    /// cannot be started takes the file with it.
    fn start(
        file: ExportFile,
        format: RowFormat,
        rows: Rows,
        tx: Option<std_mpsc::Sender<ToWriter>>,
        halt: Arc<AtomicBool>,
        mut progress: Progress,
    ) -> io::Result<Writer> {
        let (done, outcome) = oneshot::channel();
        let flag = halt.clone();
        let thread = std::thread::Builder::new().name("export".into()).spawn(move || {
            let _ = done.send(write(file, format, rows, &flag, &mut progress));
        })?;
        Ok(Writer { tx, halt, outcome: Some(outcome), thread: Some(thread) })
    }

    /// The rows are all there: the file is finished and takes the target's place.
    async fn finish(&mut self) -> Written {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(ToWriter::Finish);
        }
        self.ended().await
    }

    /// The rows did not all come: the file goes.
    async fn abandon(&mut self) -> Written {
        self.halt.store(true, Ordering::Relaxed);
        self.tx.take();
        self.ended().await
    }

    async fn ended(&mut self) -> Written {
        match self.outcome.take() {
            Some(rx) => rx.await.unwrap_or_else(|_| Written::Failed("the export's writer stopped".into())),
            None => Written::Stopped,
        }
    }
}

impl Drop for Writer {
    /// The thread stops and is waited for: when the engine shuts down during an export, its
    /// temporary file is gone before the engine has stopped.
    fn drop(&mut self) {
        self.halt.store(true, Ordering::Relaxed);
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the writer thread writes into: the export's file, which takes the target's place once
/// the rows are all there.
trait Output: Write {
    fn commit(self) -> io::Result<()>;
}

impl Output for ExportFile {
    fn commit(self) -> io::Result<()> {
        ExportFile::commit(self)
    }
}

/// The writer thread: the rows into `file` as `format`, and the file in the target's place once
/// they are all there.
///
/// A file that could not be written, or not put in place, says why with the system's reason
/// ("No space left on device"): an I/O error, which holds no value of the rows and no secret.
fn write<F: Output>(file: F, format: RowFormat, rows: Rows, halt: &AtomicBool, progress: &mut Progress) -> Written {
    let mut sink = ExportSink::new(file, format);
    let written = match rows {
        Rows::Loaded { set, order } => write_loaded(&mut sink, &set, order.as_deref(), halt, progress),
        Rows::Stream(rx) => write_stream(&mut sink, &rx, halt, progress),
    };
    match written {
        // The file goes with the sink.
        Err(GaveUp::Stopped) => Written::Stopped,
        // After a failed write the sink's finish gives that write's error, so the file goes with
        // the sink and never takes the target's place.
        Ok(()) | Err(GaveUp::Failed) => match sink.finish().and_then(|(file, rows)| file.commit().map(|()| rows)) {
            Ok(rows) => Written::Complete(rows),
            Err(e) => Written::Failed(format!("{NOT_WRITTEN}: {e}")),
        },
    }
}

/// The loaded rows in `order`, or as they are.
fn write_loaded<W: Write>(sink: &mut ExportSink<W>, set: &ResultSet, order: Option<&[u32]>, halt: &AtomicBool, progress: &mut Progress) -> Result<(), GaveUp> {
    sink.columns(set.columns());
    let columns = set.columns().len();
    let total = order.map_or(set.rows(), |o| o.len() as u64);
    for i in 0..total {
        if halt.load(Ordering::Relaxed) {
            return Err(GaveUp::Stopped);
        }
        let row = order.map_or(i, |o| u64::from(o[i as usize]));
        sink.row((0..columns).map(|c| set.cell(row, c).unwrap_or(Cell::Null)));
        if sink.failed() {
            return Err(GaveUp::Failed);
        }
        if (i + 1) % LOADED_STEP == 0 {
            progress.rows(sink.written());
        }
    }
    Ok(())
}

/// A query's rows as they come, until the job says they are all there or gives the file up.
fn write_stream<W: Write>(sink: &mut ExportSink<W>, rx: &std_mpsc::Receiver<ToWriter>, halt: &AtomicBool, progress: &mut Progress) -> Result<(), GaveUp> {
    loop {
        match rx.recv() {
            Ok(ToWriter::Columns(cols)) => sink.columns(&cols),
            Ok(ToWriter::Rows { chunk, gate }) => {
                if halt.load(Ordering::Relaxed) {
                    gate.stop();
                    return Err(GaveUp::Stopped);
                }
                if matches!(sink.rows(chunk), Flow::Stop) {
                    gate.stop();
                    return Err(GaveUp::Failed);
                }
                gate.resume();
                progress.rows(sink.written());
            }
            Ok(ToWriter::Finish) => return Ok(()),
            Err(_) => return Err(GaveUp::Stopped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::{ColumnKind, Resumed};
    use kvero_core::export::TsvOptions;
    use kvero_core::result::ChunkBuilder;

    fn one(v: i64) -> Chunk {
        let mut b = ChunkBuilder::new(1);
        b.push_i64(v);
        b.end_row();
        b.take().unwrap()
    }

    /// A later result set in the batch of the first one (SQL Server's `SELECT 1; SELECT 2` sent
    /// as one batch) is not exported: its rows stop the query, and the file holds the first set
    /// alone. The driver waits for the writer at every chunk of the first one.
    #[tokio::test(flavor = "current_thread")]
    async fn a_later_result_set_of_the_same_batch_stops_the_query() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("x.tsv");
        let (events, told) = std_mpsc::channel();
        let progress = Progress { ev: EventTx { tx: events, wake: Arc::new(|| {}) }, export: 1, throttle: Throttle::progress() };
        let (tx, rx) = std_mpsc::channel();
        let file = ExportFile::create(&target).unwrap();
        let format = RowFormat::Tsv(TsvOptions::default());
        let mut writer = Writer::start(file, format, Rows::Stream(rx), Some(tx), Arc::new(AtomicBool::new(false)), progress).unwrap();
        let mut sink = FileSink { tx: writer.tx.as_ref().unwrap(), started: false, later: false, drain_later: false };
        sink.columns(&[Column::new("a", "int", ColumnKind::Integer)]);
        let Flow::Pause(resume) = sink.rows(one(1)) else { panic!("the driver waits for the writer") };
        assert_eq!(resume.await, Resumed::Continue, "the writer has the rows");
        sink.columns(&[Column::new("b", "int", ColumnKind::Integer)]);
        assert!(matches!(sink.rows(one(2)), Flow::Stop));
        assert!(sink.later);
        assert!(matches!(writer.finish().await, Written::Complete(1)));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "a\n1\n");
        assert!(matches!(told.try_recv(), Ok(Event::ExportProgress { export: 1, rows: 1 })));
    }

    /// Progress that goes nowhere.
    fn progress() -> Progress {
        let (events, _) = std_mpsc::channel();
        Progress { ev: EventTx { tx: events, wake: Arc::new(|| {}) }, export: 1, throttle: Throttle::progress() }
    }

    /// Loaded rows: one column, `n` rows.
    fn loaded(n: i64) -> Rows {
        let mut set = ResultSet::new(vec![Column::new("a", "int", ColumnKind::Integer)]);
        for v in 0..n {
            set.push(one(v));
        }
        Rows::Loaded { set, order: None }
    }

    /// A disk that is full: every write fails, as the system says it.
    struct Full;

    const FULL: &str = "No space left on device (os error 28)";

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other(FULL))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Output for Full {
        fn commit(self) -> io::Result<()> {
            panic!("a file whose rows did not all go in never takes the target's place");
        }
    }

    /// A row that cannot be written ends the export with the system's reason after what failed,
    /// for the loaded rows and for a query's, whose query it stops.
    #[tokio::test(flavor = "current_thread")]
    async fn a_file_that_cannot_be_written_says_why() {
        let want = format!("the file could not be written: {FULL}");
        let format = || RowFormat::Tsv(TsvOptions::default());
        let end = write(Full, format(), loaded(3), &AtomicBool::new(false), &mut progress());
        assert!(matches!(&end, Written::Failed(why) if *why == want), "{:?}", JobEnd::from(end));

        let (tx, rx) = std_mpsc::channel();
        let (gate, resume) = pause();
        tx.send(ToWriter::Columns(vec![Column::new("a", "int", ColumnKind::Integer)])).unwrap();
        tx.send(ToWriter::Rows { chunk: one(1), gate }).unwrap();
        let end = write(Full, format(), Rows::Stream(rx), &AtomicBool::new(false), &mut progress());
        assert!(matches!(&end, Written::Failed(why) if *why == want), "{:?}", JobEnd::from(end));
        assert_eq!(resume.await, Resumed::Stop, "the query stops");
    }

    /// A file that cannot be put in place says why, as the system gave it, after what failed.
    /// Here its temporary file was removed under the export, so the rename finds nothing.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_put_in_place_says_why() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("x.tsv");
        std::fs::write(&target, "the old export\n").unwrap();
        let file = ExportFile::create(&target).unwrap();
        std::fs::remove_file(file.part()).unwrap();
        let reason = std::fs::rename(dir.path().join("missing"), dir.path().join("y")).unwrap_err();
        let end = write(file, RowFormat::Tsv(TsvOptions::default()), loaded(3), &AtomicBool::new(false), &mut progress());
        assert!(matches!(&end, Written::Failed(why) if *why == format!("the file could not be written: {reason}")), "{:?}", JobEnd::from(end));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "the old export\n");
    }
}

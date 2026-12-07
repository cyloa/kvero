//! An upload's source: the Local session that makes, measures, reads and drops the query's copy
//! in the scratch file, serving the upload's [`SourceOp`]s one after the other for as long as
//! the upload holds its [`SourceLink`]. It is the Local tab's session the query came from, or one
//! of the upload's own.

use std::cell::RefCell;
use std::rc::Rc;

use kvero_core::driver::{Column, DbError, Flow, Message, Sink, Stage, pause};
use kvero_core::result::Chunk;
use kvero_core::upload::{self as up, Measure, Refused, RowText, Rows};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

use super::sql::{ask, ended, plain};
use super::{AHEAD, UploadJob, refusal};
use crate::local::{is_local, local_connection};
use crate::runtime::core::Core;
use crate::runtime::job::{Halt, Ticket};
use crate::runtime::protocol::UploadPrepared;
use crate::runtime::tab::{Seat, Tab, TabCmd};
use crate::session::DriverSession;

/// What the source's session does for an upload, one after the other.
pub(super) enum SourceOp {
    /// Makes the copy of query `sql` and measures it.
    Prepare { sql: String, reply: oneshot::Sender<Result<UploadPrepared, Halt>> },
    /// Reads rows of the copy (see [`Read`]) into `to`.
    Read { read: Read, to: mpsc::Sender<Batch> },
    /// Drops the copy, replying whether the source's session ran the drop.
    Drop { reply: oneshot::Sender<bool> },
}

/// Rows of the copy to read: from row `from` (1 for the first) on, at most `limit`, each
/// written by `rows`; their text is sent along only with `text` (the second read; the first
/// only checks them).
pub(super) struct Read {
    pub rows: Rows,
    pub from: u64,
    pub limit: Option<u64>,
    pub text: bool,
}

/// What a [`Read`] sends.
pub(super) enum Batch {
    /// `n` more rows, checked, in order; with their text when the read asked for it.
    Rows { n: u64, rows: Vec<RowText> },
    /// Row `row` holds a value its column cannot hold; nothing more comes.
    Refused { row: u64, refused: Refused },
    /// The rows ended, or the read stopped; nothing more comes.
    End(Result<(), Halt>),
}

/// The upload's hold on its source's session, which serves its [`SourceOp`]s until this is
/// dropped.
pub(super) struct SourceLink {
    pub(super) ops: mpsc::UnboundedSender<SourceOp>,
}

/// A Local tab's command that serves an upload's source on its session.
pub(in crate::runtime) struct SourceServe {
    pub ticket: Ticket,
    copy: String,
    ops: RefCell<Option<mpsc::UnboundedReceiver<SourceOp>>>,
}

/// The source's session is gone: what the upload asks of it gets no answer.
pub(super) fn source_gone() -> DbError {
    DbError::new(Stage::Query, "the Local session of the upload ended")
}

impl SourceLink {
    pub(super) async fn prepare(&self, sql: &str) -> Result<UploadPrepared, Halt> {
        let (reply, answer) = oneshot::channel();
        self.ops.send(SourceOp::Prepare { sql: sql.to_string(), reply }).map_err(|_| source_gone())?;
        answer.await.map_err(|_| source_gone())?
    }

    /// The rows of `read`, batch by batch; the receiver ends without [`Batch::End`] when the
    /// source's session went.
    pub(super) fn read(&self, read: Read) -> mpsc::Receiver<Batch> {
        let (to, from) = mpsc::channel(AHEAD);
        let _ = self.ops.send(SourceOp::Read { read, to });
        from
    }

    /// Asks the source's session to drop the copy; returns whether it ran the drop.
    pub(super) async fn drop_copy(&self) -> bool {
        let (reply, done) = oneshot::channel();
        if self.ops.send(SourceOp::Drop { reply }).is_ok() { done.await.unwrap_or(false) } else { false }
    }
}

/// The sink of a [`Read`]: each chunk's rows written for the target and sent on, the driver
/// paused while the channel is full.
struct ReadSink {
    rows: Rows,
    text: bool,
    /// The number of the next row.
    next: u64,
    to: mpsc::Sender<Batch>,
    refused: Option<(u64, Refused)>,
}

impl Sink for ReadSink {
    fn columns(&mut self, _: &[Column]) {}

    fn rows(&mut self, chunk: Chunk) -> Flow {
        let n = chunk.rows();
        let mut batch = Vec::with_capacity(if self.text { n } else { 0 });
        let mut text = RowText::default();
        for r in 0..n {
            if let Err(e) = self.rows.write(|c| chunk.cell(r, c), &mut text) {
                self.refused = Some((self.next + r as u64, e));
                return Flow::Stop;
            }
            if self.text {
                batch.push(std::mem::take(&mut text));
            }
        }
        let item = Batch::Rows { n: n as u64, rows: batch };
        self.next += n as u64;
        match self.to.try_send(item) {
            Ok(()) => Flow::Continue,
            Err(TrySendError::Full(item)) => {
                // The target is behind: the driver waits until the batch is taken.
                let (gate, resume) = pause();
                let to = self.to.clone();
                tokio::task::spawn_local(async move {
                    if to.send(item).await.is_ok() {
                        gate.resume();
                    } else {
                        gate.stop();
                    }
                });
                Flow::Pause(resume)
            }
            Err(TrySendError::Closed(_)) => Flow::Stop,
        }
    }

    fn message(&mut self, _: Message) {}
}

/// Serves an upload's source on `s`, op by op, until the upload lets go of it.
async fn serve_source(s: &mut DriverSession, copy: &str, ops: &mut mpsc::UnboundedReceiver<SourceOp>) {
    while let Some(op) = ops.recv().await {
        match op {
            SourceOp::Prepare { sql, reply } => {
                let _ = reply.send(prepare_copy(s, copy, &sql).await);
            }
            SourceOp::Read { read, to } => read_copy(s, copy, read, to).await,
            SourceOp::Drop { reply } => {
                let dropped = s.quiet(&up::drop_copy_sql(copy)).await.is_ok();
                let _ = reply.send(dropped);
            }
        }
    }
}

/// Answers an upload's source ops with `h`: the source's session could not be had.
async fn fail_source(ops: &mut mpsc::UnboundedReceiver<SourceOp>, h: Halt) {
    while let Some(op) = ops.recv().await {
        match op {
            SourceOp::Prepare { reply, .. } => {
                let _ = reply.send(Err(h.clone()));
            }
            SourceOp::Read { to, .. } => {
                let _ = to.send(Batch::End(Err(h.clone()))).await;
            }
            SourceOp::Drop { reply } => {
                let _ = reply.send(false);
            }
        }
    }
}

/// Makes the copy of the Local query `sql` and measures it (PLAN-UPLOAD sections 2 and 4). Its
/// columns' kinds come from the query, prepared: the copy's columns have no declared type, so
/// that it keeps every value as the query returned it.
async fn prepare_copy(s: &mut DriverSession, copy: &str, sql: &str) -> Result<UploadPrepared, Halt> {
    let stmt = up::source_statement(sql).map_err(refusal)?;
    let columns = s.check(stmt).await.map_err(plain)?;
    if columns.is_empty() {
        return Err(refusal("The Local query returns no columns").into());
    }
    if columns.len() > up::MAX_COLUMNS {
        return Err(refusal(format!("The upload takes at most {} columns; the query has {}", up::MAX_COLUMNS, columns.len())).into());
    }
    let [create, insert] = up::make_copy_sql(copy, columns.len(), stmt);
    ask(s, &create).await?;
    let measured: Result<Measure, Halt> = async {
        ask(s, &insert).await?;
        let c = ask(s, &up::measure::measure_sql(copy, &up::copy_columns(columns.len()))).await?;
        let (chunk, row) = c.rows().next().ok_or_else(|| refusal("the copy could not be measured"))?;
        Ok(Measure::read(columns.len(), |i| chunk.cell(row, i)))
    }
    .await;
    match measured {
        Ok(measure) => Ok(UploadPrepared { columns, measure }),
        Err(e) => {
            let _ = s.quiet(&up::drop_copy_sql(copy)).await;
            Err(e)
        }
    }
}

/// Reads the rows `read` asks for into `to`, ending with a [`Batch::Refused`] or [`Batch::End`].
async fn read_copy(s: &mut DriverSession, copy: &str, read: Read, to: mpsc::Sender<Batch>) {
    let sql = up::read_copy_sql(copy, read.from, read.limit);
    let mut sink = ReadSink { rows: read.rows, text: read.text, next: read.from, to: to.clone(), refused: None };
    let summary = s.run(&sql, &mut sink).await;
    let last = match sink.refused {
        Some((row, refused)) => Batch::Refused { row, refused },
        None => Batch::End(ended(summary)),
    };
    let _ = to.send(last).await;
}

/// The key values of row `row` of the copy, read from it again, for the error that names the
/// row; empty when they cannot be read. The source must not be serving another read meanwhile.
pub(super) async fn refused_keys(link: &SourceLink, rows: &Rows, row: u64) -> String {
    let mut again = link.read(Read { rows: rows.clone(), from: row, limit: Some(1), text: true });
    match again.recv().await {
        Some(Batch::Rows { rows, .. }) => rows.into_iter().next().map(|r| r.keys).unwrap_or_default(),
        _ => String::new(),
    }
}

impl Core {
    /// Takes the source's session for `job`: the Local tab's, which is readied as for a run (a
    /// paused result in it is given up) when `ready`, else waited for; or one of the upload's
    /// own. Not `ready` is the copy's drop ([`Self::discard`]): when the Local tab was closed
    /// meanwhile, the copy, a table of the scratch file, outlived its session, and is dropped
    /// on one of the upload's own.
    pub(super) fn start_source(self: &Rc<Self>, job: &UploadJob, ready: bool) -> Result<SourceLink, DbError> {
        let ticket = Ticket::new();
        *job.source_ticket.borrow_mut() = ticket.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tab = job.source.tab.map(|id| self.tab(id).filter(|t| is_local(&t.connection.borrow().id)));
        match tab {
            Some(Some(t)) => {
                if ready && t.make_way().is_err() {
                    return Err(refusal("The Local tab is busy: wait for its query, or cancel it"));
                }
                let serve = SourceServe { ticket: ticket.clone(), copy: job.copy.clone(), ops: RefCell::new(Some(rx)) };
                t.send(ticket, TabCmd::UploadSource(Rc::new(serve)));
            }
            Some(None) if ready => return Err(refusal("The Local tab was closed")),
            Some(None) | None => {
                let core = self.clone();
                let copy = job.copy.clone();
                tokio::task::spawn_local(async move {
                    let served = match core.own_session(&local_connection(), &ticket).await {
                        Ok(mut s) => ticket.work_on(&mut s, async |s| serve_source(s, &copy, &mut rx).await).await,
                        Err(h) => Err(h),
                    };
                    if let Err(h) = served {
                        fail_source(&mut rx, h).await;
                    }
                });
            }
        }
        Ok(SourceLink { ops: tx })
    }

    /// The Local tab's command that serves an upload's source on its session.
    pub(in crate::runtime) async fn source_on_tab(self: &Rc<Self>, tab: &Tab, seat: &mut Seat, serve: &SourceServe) {
        let Some(mut ops) = serve.ops.borrow_mut().take() else { return };
        if let Err(h) = self.on_session(tab, seat, &serve.ticket, async |s| serve_source(s, &serve.copy, &mut ops).await).await {
            fail_source(&mut ops, h).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::*;
    use crate::sqlite::{OpenMode, SqliteSession};

    /// `drop_copy` reports whether the copy was actually dropped: `true` when `serve_source`
    /// dropped it, `false` when `fail_source` answered instead or the channel was closed.
    #[tokio::test(flavor = "current_thread")]
    async fn drop_copy_reports_whether_the_source_dropped_the_copy() {
        let copy = "_kvero_upload_test_drop";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scratch.sqlite");
        Connection::open(&path).unwrap().execute_batch(&format!("CREATE TABLE {copy} (c1)")).unwrap();

        // A failing source cannot drop the copy and reports false so `discard` cleans it up.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let link = SourceLink { ops: tx };
        let (dropped, ()) = tokio::join!(
            async {
                let d = link.drop_copy().await;
                drop(link);
                d
            },
            fail_source(&mut rx, Halt::Cancelled),
        );
        assert!(!dropped, "fail_source did not drop the copy");

        // A closed source channel also reports false.
        let (tx, rx) = mpsc::unbounded_channel();
        drop(rx);
        assert!(!SourceLink { ops: tx }.drop_copy().await);

        // `serve_source` runs the drop and reports true.
        let mut s = DriverSession::Sqlite(SqliteSession::open(path.clone(), OpenMode::Existing).await.unwrap());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let link = SourceLink { ops: tx };
        let (dropped, ()) = tokio::join!(
            async {
                let d = link.drop_copy().await;
                drop(link);
                d
            },
            serve_source(&mut s, copy, &mut rx),
        );
        assert!(dropped, "serve_source dropped the copy");
        let left: i64 = Connection::open(&path).unwrap().query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = ?1", [copy], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}

//! Uploads (PLAN-UPLOAD): the rows of a Local query sent into a temporary table of a server
//! tab's session, where the user's own statement joins them with the server's tables.
//!
//! An upload has two sides, each on its own session:
//!
//! - **The source** ([`source`]): the query's copy in the scratch file, made, measured, read and
//!   dropped on the session of the Local tab it came from (so it sees what that tab sees), or on
//!   a Local session of the upload's own. That session serves the upload's ops one after the
//!   other for as long as the upload holds its link to it; the Local tab is busy meanwhile.
//! - **The target** ([`fill`]): the tab's session, where the table is made, filled and given its
//!   key, in the tab's task ([`TabCmd::Upload`]) as any run of the tab's.
//!
//! The rows go from the source to the target already written for the target ([`Rows`]),
//! through a bounded channel: the source's driver pauses while the target catches up.
//!
//! The copy is read twice: once to check every value against its column before anything is
//! sent, then to send. What the first read refuses is refused with its row, and nothing is made;
//! the copy stays for another try with other types. Once the table is made, a failure or a
//! cancel drops it again. No statement of the upload runs in a transaction (PLAN-UPLOAD
//! section 5): a tab in one refuses the upload, and a statement that opened one by itself
//! (`autocommit = 0`, `IMPLICIT_TRANSACTIONS`) is committed at once.
//!
//! Where an upload is lives in one [`UploadState`], changed only by its methods. A cancel is the
//! job's [`Halt::Cancelled`], never an error to recognise; the upload's end is a [`JobEnd`].
//! The small jobs on the temporary tables uploads made are in [`temporary`].

mod fill;
mod source;
mod sql;
mod temporary;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use kvero_core::driver::{DbError, Stage};
use kvero_core::sql::Backslash;
use kvero_core::upload::{self as up, Dialect, Rows, table};

use super::EventTx;
use super::core::Core;
use super::job::{Halt, Throttle, Ticket, end};
use super::protocol::{Event, JobEnd, Refusal, TabId, UploadEvent, UploadId, UploadSource, UploadSpec, UploadStage, Uploaded};
use super::tab::{Seat, Tab, TabCmd, TabKind};
use crate::local::is_local;
use crate::session::{DriverSession, TxState};
use source::SourceLink;
pub(super) use source::SourceServe;
use sql::{ask, quiet, settle};
pub(super) use temporary::TempJob;

/// Numbers the copies in the scratch file, so each upload has its own.
static COPY_SEQ: AtomicU64 = AtomicU64::new(0);

/// How many batches of rows the source may be ahead of the target.
const AHEAD: usize = 4;

/// An upload, from [`super::Command::PrepareUpload`] to its end.
pub(super) struct UploadJob {
    id: UploadId,
    source: UploadSource,
    target: TabId,
    /// The copy in the scratch file.
    copy: String,
    /// The upload's work on the target tab; a cancel stops it.
    ticket: Ticket,
    /// The work of the source's session while the upload holds it, one ticket each time.
    source_ticket: RefCell<Ticket>,
    state: RefCell<UploadState>,
}

/// Where an upload is, and whether its copy is still there. Only its methods change it, and each
/// says what is to be done next.
struct UploadState {
    phase: Phase,
    copy: Copy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Its copy is being made and measured.
    Preparing,
    /// The copy waits for the dialog's [`super::Command::Upload`].
    Prepared,
    /// It is handed to the target tab, or runs there.
    Uploading,
    /// A cancel came; it ends as soon as it can, dropping what it made.
    Cancelled,
}

/// The upload's copy in the scratch file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copy {
    /// Being made, or made: the upload's end drops it.
    Kept,
    /// Dropped already, or never made: the upload's end has nothing left to drop.
    Dropped,
}

/// What a cancel does to an upload ([`UploadState::cancel`]).
enum OnCancel {
    /// Nothing of it runs: it ends now.
    End,
    /// Its work is stopped, and ends it.
    Stop,
    /// It was cancelled already.
    Nothing,
}

impl UploadState {
    fn new() -> UploadState {
        UploadState { phase: Phase::Preparing, copy: Copy::Kept }
    }

    /// The copy was made and measured: whether the upload waits for the dialog now. Not when a
    /// cancel came meanwhile.
    fn prepared(&mut self) -> bool {
        let waits = self.phase == Phase::Preparing;
        if waits {
            self.phase = Phase::Prepared;
        }
        waits
    }

    /// Whether the upload waits for the dialog's [`super::Command::Upload`].
    fn waits(&self) -> bool {
        self.phase == Phase::Prepared
    }

    /// The dialog's [`super::Command::Upload`] is handed to the target tab.
    fn begin(&mut self) {
        if self.phase == Phase::Prepared {
            self.phase = Phase::Uploading;
        }
    }

    fn cancel(&mut self) -> OnCancel {
        match std::mem::replace(&mut self.phase, Phase::Cancelled) {
            Phase::Prepared => OnCancel::End,
            Phase::Preparing | Phase::Uploading => OnCancel::Stop,
            Phase::Cancelled => OnCancel::Nothing,
        }
    }

    /// The work on the target was refused before it made anything: whether the upload waits
    /// for another try now. Not when a cancel came meanwhile, which ends it.
    fn refused(&mut self) -> bool {
        let again = self.phase == Phase::Uploading;
        if again {
            self.phase = Phase::Prepared;
        }
        again
    }

    /// Whether the copy is still there to be dropped.
    fn has_copy(&self) -> bool {
        self.copy == Copy::Kept
    }

    /// Takes the copy away to be dropped: whether it is still there, which the caller then
    /// drops. Once only.
    fn take_copy(&mut self) -> bool {
        std::mem::replace(&mut self.copy, Copy::Dropped) == Copy::Kept
    }
}

/// How an upload's work on the target stopped short of its end.
enum Stop {
    /// Refused before anything was made: the copy stays for another try.
    Refused(DbError),
    /// Cancelled or failed: what it made is dropped, and the upload is over.
    Halt(Halt),
}

impl From<Halt> for Stop {
    fn from(h: Halt) -> Stop {
        Stop::Halt(h)
    }
}

impl Stop {
    /// A step before anything was made stopped: a failure refuses the upload, a cancel ends it.
    fn refusing(h: Halt) -> Stop {
        match h {
            Halt::Failed(e) => Stop::Refused(e),
            Halt::Cancelled => Stop::Halt(Halt::Cancelled),
        }
    }
}

fn refusal(message: impl Into<String>) -> DbError {
    DbError::new(Stage::Query, message)
}

/// `n` with thousands separated, as the user reads row numbers.
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The error of row `row`, with its key values where it has a key.
fn row_error(row: u64, keys: &str, what: &str) -> DbError {
    let keys = if keys.is_empty() { String::new() } else { format!(" ({keys})") };
    refusal(format!("Row {}{keys}: {what}", thousands(row)))
}

/// Tells an upload's progress, as often as its throttle lets it.
struct Progress {
    ev: EventTx,
    upload: UploadId,
    throttle: Throttle,
}

impl Progress {
    fn tell(&mut self, stage: UploadStage) {
        if self.throttle.due() {
            self.ev.send(Event::Upload { upload: self.upload, event: UploadEvent::Progress(stage) });
        }
    }

    /// A new stage, told at once.
    fn stage(&mut self, stage: UploadStage) {
        self.throttle.reset();
        self.tell(stage);
    }
}

impl Core {
    pub(super) fn upload_event(&self, upload: UploadId, event: UploadEvent) {
        self.ev.send(Event::Upload { upload, event });
    }

    /// Why tab `target` takes no upload, or `None`.
    fn target_refuses(&self, target: TabId) -> Option<DbError> {
        let Some(t) = self.tab(target) else { return Some(refusal("The tab was closed")) };
        if t.kind == TabKind::Mcp {
            return Some(refusal("An MCP tab takes no upload: its session is the client's, and read-only"));
        }
        let conn = t.connection.borrow();
        if is_local(&conn.id) {
            return Some(refusal("The rows are in Local already"));
        }
        up::target_problem(conn.engine, conn.read_only).map(refusal)
    }

    /// [`super::Command::PrepareUpload`].
    pub(super) fn prepare_upload(self: &Rc<Self>, upload: UploadId, source: UploadSource, target: TabId) {
        if self.uploads.contains(upload) {
            return;
        }
        let refuse = |e: DbError| self.upload_event(upload, UploadEvent::Prepared(Err(e)));
        if let Some(e) = self.target_refuses(target) {
            return refuse(e);
        }
        if let Err(m) = up::source_statement(&source.sql) {
            return refuse(refusal(m));
        }
        if let Some(tab) = source.tab
            && !self.tab(tab).is_some_and(|t| is_local(&t.connection.borrow().id))
        {
            return refuse(refusal("The Local tab was closed"));
        }
        let copy = up::copy_name(COPY_SEQ.fetch_add(1, Ordering::Relaxed));
        let job = Rc::new(UploadJob {
            id: upload,
            source,
            target,
            copy,
            ticket: Ticket::new(),
            source_ticket: RefCell::new(Ticket::new()),
            state: RefCell::new(UploadState::new()),
        });
        self.uploads.insert(upload, job.clone());
        let core = self.clone();
        tokio::task::spawn_local(async move {
            let r = match core.start_source(&job, true) {
                Ok(link) => link.prepare(&job.source.sql).await,
                Err(e) => Err(Halt::Failed(e)),
            };
            let r = match r {
                Ok(p) if job.state.borrow_mut().prepared() => return core.upload_event(job.id, UploadEvent::Prepared(Ok(p))),
                // Made before the cancel came: the end below drops it.
                Ok(_) => Ok(()),
                // A copy that failed is dropped already.
                Err(h) => {
                    job.state.borrow_mut().take_copy();
                    Err(h)
                }
            };
            core.uploads.remove(job.id, &job);
            let then = match end(r, &job.ticket) {
                JobEnd::Failed(e) => UploadEvent::Prepared(Err(e)),
                // What got to its end here was cancelled all the same: only a cancel lets a
                // prepared copy end now.
                JobEnd::Done(()) | JobEnd::Cancelled => UploadEvent::Done(JobEnd::Cancelled),
            };
            core.discard(&job, then);
        });
    }

    /// [`super::Command::UploadTargetTable`]: asked on the target tab's session. A paused result
    /// there is given up, as the upload will give it up (the dialog says so); a query still
    /// running refuses the question.
    pub(super) fn upload_target_table(self: &Rc<Self>, upload: UploadId, table: String) {
        let target = self.uploads.get(upload).map(|j| j.target);
        let result = match target.and_then(|t| self.tab(t)) {
            Some(t) if t.make_way().is_ok() => return t.send(Ticket::new(), TabCmd::Temporary(TempJob::TargetTable { upload, table })),
            Some(_) => Err(Refusal::Busy.error()),
            None => Err(refusal("The tab was closed")),
        };
        self.upload_event(upload, UploadEvent::TargetTable { table, result });
    }

    /// [`super::Command::Upload`]: handed to the target tab, whose paused result is given up as
    /// a run gives it up.
    pub(super) fn upload(self: &Rc<Self>, upload: UploadId, spec: UploadSpec) {
        let Some(job) = self.uploads.get(upload) else { return };
        if !job.state.borrow().waits() {
            return;
        }
        let refuse = |e: DbError| self.upload_event(upload, UploadEvent::Refused(e));
        if let Some(e) = self.target_refuses(job.target) {
            return refuse(e);
        }
        let Some(t) = self.tab(job.target) else { return };
        if let Err(why) = t.make_way() {
            return refuse(why.error());
        }
        job.state.borrow_mut().begin();
        t.send(job.ticket.clone(), TabCmd::Upload(job.clone(), spec));
    }

    /// [`super::Command::CancelUpload`].
    pub(super) fn cancel_upload(self: &Rc<Self>, upload: UploadId) {
        let Some(job) = self.uploads.get(upload) else { return };
        let on_cancel = job.state.borrow_mut().cancel();
        match on_cancel {
            OnCancel::End => {
                self.uploads.remove(upload, &job);
                self.discard(&job, UploadEvent::Done(JobEnd::Cancelled));
            }
            OnCancel::Stop => {
                job.ticket.cancel();
                job.source_ticket.borrow().cancel();
            }
            OnCancel::Nothing => {}
        }
    }

    /// Drops `job`'s copy, on its source's session once that is free, then tells `then`: the
    /// application hears of the end once the copy is gone.
    fn discard(self: &Rc<Self>, job: &Rc<UploadJob>, then: UploadEvent) {
        if !job.state.borrow_mut().take_copy() {
            return self.upload_event(job.id, then);
        }
        let core = self.clone();
        let job = job.clone();
        tokio::task::spawn_local(async move {
            if let Ok(link) = core.start_source(&job, false) {
                let _ = link.drop_copy().await;
            }
            core.upload_event(job.id, then);
        });
    }

    /// A tab's command the tab ended before it started.
    pub(super) fn upload_never_ran(self: &Rc<Self>, cmd: TabCmd) {
        match cmd {
            TabCmd::Upload(job, _) => self.upload_ended(&job, Err(Halt::Failed(refusal("The tab was closed before the upload started")).into())),
            TabCmd::Temporary(TempJob::TargetTable { upload, table }) => {
                self.upload_event(upload, UploadEvent::TargetTable { table, result: Err(refusal("The tab was closed")) });
            }
            _ => {}
        }
    }

    /// The tab's command for an upload into its session.
    pub(super) async fn upload_on_tab(self: &Rc<Self>, tab: &Tab, seat: &mut Seat, job: &Rc<UploadJob>, spec: UploadSpec) {
        let r = self
            .on_session_state(tab, seat, &job.ticket, async |s, state| {
                let r = self.upload_into(s, job, &spec).await;
                if r.is_ok() {
                    state.temporary.retain(|(n, _)| *n != spec.name);
                    state.temporary.push((spec.name.clone(), s.info().database));
                }
                r
            })
            .await;
        // A session that could not be opened made nothing.
        self.upload_ended(job, r.unwrap_or_else(|h| Err(Stop::refusing(h))));
    }

    /// The end of an upload's work on the target: a refusal keeps the copy for another try,
    /// anything else ends the upload and drops it.
    fn upload_ended(self: &Rc<Self>, job: &Rc<UploadJob>, r: Result<Uploaded, Stop>) {
        let r = match r {
            // A refusal leaves the dialog open for another try; one that came of a cancel ends
            // the upload cancelled.
            Err(Stop::Refused(e)) if !job.ticket.cancelled() && job.state.borrow_mut().refused() => {
                return self.upload_event(job.id, UploadEvent::Refused(e));
            }
            Err(Stop::Refused(e)) => Err(Halt::Failed(e)),
            Err(Stop::Halt(h)) => Err(h),
            Ok(u) => Ok(u),
        };
        self.uploads.remove(job.id, job);
        self.discard(job, UploadEvent::Done(end(r, &job.ticket)));
    }

    /// The upload on the target's session `s`: the checks, the table, its rows, its key.
    async fn upload_into(self: &Rc<Self>, s: &mut DriverSession, job: &Rc<UploadJob>, spec: &UploadSpec) -> Result<Uploaded, Stop> {
        let engine = s.engine();
        let refused = |m: String| Stop::Refused(refusal(m));
        if s.transaction() != TxState::Idle {
            return Err(refused("This tab's session is in a transaction: commit or roll back first. The table stays for the transactions after it.".into()));
        }
        if let Some(p) = up::name_problem(engine, &spec.name) {
            return Err(refused(format!("The name {} will not do: {p}", spec.name)));
        }
        let Some(sql) = engine.sql_dialect() else {
            return Err(refused("This connection cannot hold a temporary table".into()));
        };
        // What changes how the values are written: MySQL's backslashes and packet size.
        let mut dialect = Dialect::for_server(sql, s.info().server_version.as_deref());
        let mut packet = None;
        if let Some(sql) = table::settings_sql(engine) {
            let row = ask(s, sql).await.map_err(Stop::refusing)?.first_row();
            settle(s).await.map_err(Stop::Refused)?;
            if row.first().is_some_and(Option::is_none) {
                return Err(refused("Choose a database first (USE …): MySQL makes a temporary table in the current database".into()));
            }
            let cells: Vec<kvero_core::value::Cell<'_>> =
                row.iter().map(|v| v.as_deref().map_or(kvero_core::value::Cell::Null, kvero_core::value::Cell::Text)).collect();
            let (escapes, p) = table::read_settings(&cells);
            dialect.backslash = if escapes { Backslash::Escape } else { Backslash::Literal };
            packet = p;
        }
        // Nothing of the session's may be hidden by the table, or meet it.
        let c = ask(s, &table::name_check_sql(engine, &spec.name)).await.map_err(Stop::refusing)?;
        settle(s).await.map_err(Stop::Refused)?;
        let row = c.rows().next().map(|(chunk, r)| (0..chunk.columns()).map(|i| chunk.cell(r, i)).collect::<Vec<_>>()).unwrap_or_default();
        if let Err(m) = table::name_taken(engine, &spec.name, &row) {
            return Err(refused(m));
        }
        job.ticket.check()?;
        let link = self.start_source(job, true).map_err(Stop::Refused)?;
        let r = self.send_rows(s, job, &link, spec, dialect, packet).await;
        // The copy is not needed any more unless the upload may be tried again; dropped here, it is
        // gone before the end is told. If the source could not drop it (for instance because its
        // session was cancelled before it started), leave it kept so `discard` drops it on a fresh
        // session.
        let drop_copy = !matches!(r, Err(Stop::Refused(_))) && job.state.borrow().has_copy();
        if drop_copy && link.drop_copy().await {
            job.state.borrow_mut().take_copy();
        }
        // A cancel that came while the upload finished: what it made goes, as the cancel says.
        if r.is_ok() && job.ticket.cancelled() {
            if s.is_alive() {
                let _ = quiet(s, &table::drop_sql(engine, &spec.name, None)).await;
            }
            return Err(Halt::Cancelled.into());
        }
        r
    }

    /// The upload's rows from `link` into its table on `s`: all checked, then the table made and
    /// filled, its key added. A failure after the table was made drops it.
    async fn send_rows(
        &self,
        s: &mut DriverSession,
        job: &UploadJob,
        link: &SourceLink,
        spec: &UploadSpec,
        dialect: Dialect,
        packet: Option<u64>,
    ) -> Result<Uploaded, Stop> {
        let engine = s.engine();
        let mut progress = Progress { ev: self.ev.clone(), upload: job.id, throttle: Throttle::progress() };
        progress.stage(UploadStage::Checking(0));
        // Written for the way the rows go in ([`Dialect::fill`]).
        let rows = Rows::new(dialect, &spec.columns);
        // Every value against its column, before anything is made.
        fill::check_rows(link, &rows, &job.ticket, &mut progress).await?;
        job.ticket.check()?;
        quiet(s, &table::create_sql(engine, &spec.name, &spec.columns)).await.map_err(Stop::Refused)?;
        match fill::fill(s, &job.ticket, link, &rows, spec, packet, &mut progress).await {
            Ok((n, key)) => Ok(Uploaded { table: up::shown_name(engine, &spec.name), rows: n, key }),
            Err(h) => {
                // Whatever went wrong, the table goes: it may hold some of the rows.
                if s.is_alive() {
                    let _ = quiet(s, &table::drop_sql(engine, &spec.name, None)).await;
                }
                Err(h.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phases an upload goes through, and what a cancel does in each.
    #[test]
    fn an_uploads_state_says_what_comes_next() {
        let mut s = UploadState::new();
        assert!(!s.waits(), "preparing");
        assert!(s.prepared());
        assert!(s.waits());
        s.begin();
        assert!(!s.waits(), "uploading");
        assert!(s.refused(), "a refusal waits for another try");
        assert!(s.waits());
        assert!(matches!(s.cancel(), OnCancel::End), "nothing runs while it waits");
        assert!(matches!(s.cancel(), OnCancel::Nothing));
        assert!(!s.refused(), "cancelled, a refusal ends it");

        let mut s = UploadState::new();
        assert!(matches!(s.cancel(), OnCancel::Stop), "the copy is being made");
        assert!(!s.prepared(), "a copy made after the cancel does not wait");

        let mut s = UploadState::new();
        s.prepared();
        s.begin();
        assert!(matches!(s.cancel(), OnCancel::Stop), "the upload runs");
    }

    #[test]
    fn the_copy_is_dropped_once() {
        let mut s = UploadState::new();
        assert!(s.take_copy());
        assert!(!s.take_copy());
    }

    #[test]
    fn row_numbers_have_their_thousands_separated() {
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(1234), "1,234");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(row_error(1234, "id = 7", "too long").message, "Row 1,234 (id = 7): too long");
        assert_eq!(row_error(3, "", "too long").message, "Row 3: too long");
    }
}

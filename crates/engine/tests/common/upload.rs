//! Uploads through the runtime (PLAN-UPLOAD), for the tests of every engine: the commands sent
//! and their events waited for, and the dialog's choices made as a user would make them.

use std::time::Duration;

use kvero_core::driver::{DbError, Engine as Kind};
use kvero_core::upload::{UploadColumn, choose};
use kvero_engine::{Command, Event, JobEnd, TabId, TargetColumn, UploadEvent, UploadId, UploadPrepared, UploadSource, UploadSpec, Uploaded};

use super::Harness;

const T: Duration = Duration::from_secs(120);

/// How [`Command::Upload`] ended: refused before anything was made (the upload may be tried
/// again), or done or failed (it is over).
#[derive(Debug)]
pub enum UploadEnd {
    Refused(DbError),
    Done(JobEnd<Uploaded>),
}

impl UploadEnd {
    /// The upload that went through.
    pub fn done(self) -> Uploaded {
        match self {
            UploadEnd::Done(JobEnd::Done(u)) => u,
            other => panic!("the upload did not go through: {other:?}"),
        }
    }

    /// The message of a refusal.
    pub fn refused(self) -> String {
        match self {
            UploadEnd::Refused(e) => e.message,
            other => panic!("the upload was not refused: {other:?}"),
        }
    }

    /// The message of a failure after the table was made.
    pub fn failed(self) -> String {
        match self {
            UploadEnd::Done(JobEnd::Failed(e)) => e.message,
            other => panic!("the upload did not fail: {other:?}"),
        }
    }
}

fn upload_event(h: &mut Harness, upload: UploadId, f: impl Fn(&UploadEvent) -> bool) -> UploadEvent {
    let e = h.wait_for(T, |e| matches!(e, Event::Upload { upload: u, event } if *u == upload && f(event)));
    let Event::Upload { event, .. } = e else { unreachable!() };
    event
}

/// Prepares upload `upload` of Local query `sql` (on Local tab `tab`'s session, or one of its
/// own) for tab `target`: its copy made and measured.
pub fn prepare(h: &mut Harness, upload: UploadId, tab: Option<TabId>, sql: &str, target: TabId) -> Result<UploadPrepared, DbError> {
    h.send(Command::PrepareUpload { upload, source: UploadSource { tab, sql: sql.into() }, target });
    let UploadEvent::Prepared(r) = upload_event(h, upload, |e| matches!(e, UploadEvent::Prepared(_))) else { unreachable!() };
    r
}

/// The columns of table `table` as the target tab's session sees them.
pub fn target_table(h: &mut Harness, upload: UploadId, table: &str) -> Result<Vec<TargetColumn>, DbError> {
    h.send(Command::UploadTargetTable { upload, table: table.into() });
    let UploadEvent::TargetTable { result, .. } = upload_event(h, upload, |e| matches!(e, UploadEvent::TargetTable { .. })) else { unreachable!() };
    result
}

/// Sends upload `upload` into table `name` and waits for its end.
pub fn upload(h: &mut Harness, upload: UploadId, name: &str, columns: Vec<UploadColumn>) -> UploadEnd {
    h.send(Command::Upload { upload, spec: UploadSpec { name: name.into(), columns } });
    match upload_event(h, upload, |e| matches!(e, UploadEvent::Refused(_) | UploadEvent::Done(_))) {
        UploadEvent::Refused(e) => UploadEnd::Refused(e),
        UploadEvent::Done(r) => UploadEnd::Done(r),
        _ => unreachable!(),
    }
}

/// The columns as the dialog makes them: each source column under its own name, declared as
/// the target table's column of that name, if `target` has one, or as chosen from what it
/// holds; the columns named in `keys` are the key.
pub fn columns(engine: Kind, prepared: &UploadPrepared, target: &[TargetColumn], keys: &[&str]) -> Vec<UploadColumn> {
    prepared
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let matched = target.iter().find(|t| t.name.eq_ignore_ascii_case(&c.name));
            let (type_sql, collation) = match matched {
                Some(t) => (t.type_sql.clone(), t.collation.clone()),
                None => (choose(engine, c.kind, &prepared.measure.columns[i]).type_sql, None),
            };
            UploadColumn { name: c.name.clone(), source: i, kind: c.kind, type_sql, collation, key: keys.contains(&c.name.as_str()) }
        })
        .collect()
}

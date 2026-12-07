//! The small jobs of a tab's session for the temporary tables uploads made in it: a table's
//! columns for an upload's dialog, a drop, and which of them are still there.

use std::rc::Rc;

use kvero_core::driver::{DbError, Stage};
use kvero_core::upload::table;

use super::refusal;
use super::sql::{ask, quiet, settle, text_of};
use crate::runtime::core::Core;
use crate::runtime::job::{Halt, Ticket};
use crate::runtime::protocol::{TabEvent, TabId, TargetColumn, TemporaryEvent, UploadEvent, UploadId};
use crate::runtime::tab::{Seat, Tab, TabCmd};
use crate::session::{DriverSession, TxState};

/// A small job of a tab's session for the uploads made in it.
pub(in crate::runtime) enum TempJob {
    /// The columns of a table, for an upload's dialog ([`crate::runtime::Command::UploadTargetTable`]).
    TargetTable { upload: UploadId, table: String },
    /// [`crate::runtime::Command::DropTemporary`].
    Drop { name: String },
    /// [`crate::runtime::Command::CheckTemporary`].
    Check { names: Vec<String> },
}

impl Core {
    /// [`crate::runtime::Command::DropTemporary`] and [`crate::runtime::Command::CheckTemporary`]:
    /// on the tab's session, behind what it does. A drop is the user's, as a run is: a paused
    /// result is given up for it.
    pub(in crate::runtime) fn temporary(&self, tab: TabId, job: TempJob) {
        if let Some(t) = self.tab(tab) {
            if matches!(job, TempJob::Drop { .. }) {
                let _ = t.make_way();
            }
            t.send(Ticket::new(), TabCmd::Temporary(job));
        }
    }

    /// The tab's command for a small job of the uploads made in its session.
    pub(in crate::runtime) async fn temporary_on_tab(self: &Rc<Self>, tab: &Tab, seat: &mut Seat, ticket: &Ticket, job: TempJob) {
        match job {
            TempJob::TargetTable { upload, table } => {
                let result = match self.on_session(tab, seat, ticket, async |s| target_columns(s, &table).await).await {
                    Ok(r) => r,
                    Err(h) => Err(answer(h, COLUMNS_CANCELLED)),
                };
                self.upload_event(upload, UploadEvent::TargetTable { table, result });
            }
            TempJob::Drop { name } => {
                let database = database_of(seat, &name);
                let result = match self
                    .on_live_session(tab, seat, ticket, async |s| {
                        // In the user's transaction the drop would be part of it, and its rollback
                        // would bring the table back unlisted.
                        if s.transaction() != TxState::Idle {
                            return Err(refusal("This tab's session is in a transaction: commit or roll back first, then drop the table"));
                        }
                        quiet(s, &table::drop_sql(s.engine(), &name, database.as_deref())).await
                    })
                    .await
                {
                    Ok(Some(r)) => r,
                    // A session that is gone took its tables with it.
                    Ok(None) => Ok(()),
                    Err(h) => Err(answer(h, "dropping the table was cancelled")),
                };
                if result.is_ok() {
                    seat.state.temporary.retain(|(n, _)| *n != name);
                }
                tab.event(TabEvent::Temporary(TemporaryEvent::Dropped { name, result }));
            }
            TempJob::Check { names } => {
                let tables: Vec<(String, Option<String>)> = names.iter().map(|n| (n.clone(), database_of(seat, n))).collect();
                let there = match self.on_live_session(tab, seat, ticket, async |s| still_there(s, &tables).await).await {
                    Ok(Some(r)) => r,
                    // The session that held them is gone, and they with it: not the same as a
                    // session that answers it has none of them.
                    Ok(None) => Err(DbError::new(Stage::Disconnected, "the tab's session is gone")),
                    Err(h) => Err(answer(h, CHECK_CANCELLED)),
                };
                tab.event(TabEvent::Temporary(TemporaryEvent::Still { asked: names, there }));
            }
        }
    }
}

/// The database that was current when the upload made table `name` on the seat's session.
fn database_of(seat: &Seat, name: &str) -> Option<String> {
    seat.state.temporary.iter().find(|(n, _)| n == name).and_then(|(_, d)| d.clone())
}

/// The columns of target table `typed` on the tab's session.
async fn target_columns(s: &mut DriverSession, typed: &str) -> Result<Vec<TargetColumn>, DbError> {
    let sql = table::target_columns_sql(s.engine(), typed).map_err(refusal)?;
    // Asked while the user's own transaction is open, it reads inside it and leaves it as it is.
    let idle = s.transaction() == TxState::Idle;
    let c = ask(s, &sql).await;
    if idle {
        let _ = settle(s).await;
    }
    let columns: Vec<TargetColumn> = c
        .map_err(|h| answer(h, COLUMNS_CANCELLED))?
        .rows()
        .map(|(chunk, r)| TargetColumn {
            name: text_of(chunk, r, 0).unwrap_or_default(),
            type_sql: text_of(chunk, r, 1).unwrap_or_default(),
            collation: text_of(chunk, r, 2).filter(|c| !c.is_empty()),
        })
        .collect();
    if columns.is_empty() {
        return Err(refusal(format!("This session sees no table {}", typed.trim())));
    }
    Ok(columns)
}

/// Which of `tables` (each with the database it was made in) the session still has. Asked while
/// the user's own transaction is open, it reads inside it and leaves it as it is.
async fn still_there(s: &mut DriverSession, tables: &[(String, Option<String>)]) -> Result<Vec<String>, DbError> {
    let idle = s.transaction() == TxState::Idle;
    let r = match table::still_there(s.engine(), tables) {
        None => Ok(Vec::new()),
        Some(table::StillThere::Query(sql)) => {
            ask(s, &sql).await.map(|c| c.rows().filter_map(|(chunk, r)| text_of(chunk, r, 0)).collect()).map_err(|h| answer(h, CHECK_CANCELLED))
        }
        Some(table::StillThere::Probes(probes)) => {
            let mut there = Vec::new();
            for (name, sql) in probes {
                if ask(s, &sql).await.is_ok() {
                    there.push(name);
                }
            }
            Ok(there)
        }
    };
    if idle {
        let _ = settle(s).await;
    }
    r
}

const COLUMNS_CANCELLED: &str = "reading the table's columns was cancelled";
const CHECK_CANCELLED: &str = "checking temporary tables was cancelled";

/// One of these jobs that stopped, as the answer the dialog or the tab shows: its error, or
/// `cancelled` saying that it was cancelled.
fn answer(h: Halt, cancelled: &str) -> DbError {
    match h {
        Halt::Failed(e) => e,
        Halt::Cancelled => refusal(cancelled),
    }
}

//! Reading what SQL Server answers: a batch's response into a run ([`Response`]), the rule by
//! which its messages fail the request and end the session ([`Verdict`]), and a `tiberius` error
//! in the driver interface's terms ([`tds_error`], [`failed`]).

use std::sync::Arc;

use futures_util::StreamExt;
use kvero_core::collate::Order;
use kvero_core::driver::{Column, ColumnKind, DbError, Engine, Message, MessageLevel, SqlPosition, Stage};
use tiberius::{BatchItem, BatchStream, ServerMessage};

use super::alias;
use super::values::{push_cell, text_rules_of, type_name};
use crate::cancel::Flag;
use crate::delivery::ResultWriter;
use crate::driver::Shell;

/// The `CurCmd` of a DONE token for a SELECT, which a variable assignment also reports.
const CUR_CMD_SELECT: u16 = 0xC1;

/// A driver error from a `tiberius` one, at `stage` unless it says where it failed: TLS, a
/// connection that dropped, a redirect at the login. What is not TLS at the login, the login
/// puts at its own stage ([`crate::login::at_login`]).
pub(super) fn tds_error(e: &tiberius::error::Error, stage: Stage) -> DbError {
    use tiberius::error::Error as E;
    match e {
        // From severity 20 on the server has ended the connection, as [`server_error`] reads it.
        E::Server(t) => DbError::new(if t.class() >= 20 { Stage::Disconnected } else { stage }, t.message()).with_number(i64::from(t.code())),
        E::Io { message, .. } => DbError::new(Stage::Disconnected, message.clone()),
        E::Tls(m) | E::TlsRefused(m) => DbError::new(Stage::Tls, m.clone()).with_obstacle(crate::tls::certificate_problem_in(m)),
        // The Windows login's security context failed on this side: its words say what Windows
        // could not do.
        E::Sspi(m) => DbError::new(Stage::Login, m.clone()),
        E::Protocol(m) if m.contains("encryption level") => DbError::new(Stage::Tls, format!("the server does not support the TLS mode of the profile: {m}")),
        E::Routing { host, port } => {
            DbError::new(Stage::Login, format!("the server redirects to {host}:{port}, which Kvero does not follow; connect there directly"))
        }
        other => DbError::new(stage, other.to_string()),
    }
}

/// The error of a request of the session's, which the session's shell takes in: one that ends
/// the connection, or leaves its protocol out of step, gives the session up, as a [`Verdict`]
/// does for a batch's messages (an RPC's server error of severity 20 or more comes here, not as
/// a message). A function of the shell, not of the session, so that it can be called while a
/// response borrows the client.
pub(super) fn failed(shell: &mut Shell, e: &tiberius::error::Error, stage: Stage) -> DbError {
    use tiberius::error::Error as E;
    let err = shell.error(tds_error(e, stage));
    if matches!(e, E::Protocol(_)) || matches!(e, E::Server(t) if t.class() >= 20) {
        shell.give_up();
    }
    err
}

/// A message of the server's that fails the request (severity 11 and up), at `stage`. From
/// severity 20 on the server also ends the connection.
fn server_error(m: &ServerMessage, stage: Stage) -> Option<DbError> {
    if !m.error || m.class < 11 {
        return None;
    }
    let stage = if m.class >= 20 { Stage::Disconnected } else { stage };
    Some(DbError::new(stage, m.message.clone()).with_number(i64::from(m.number)))
}

/// What the messages of one response say of the request, by one rule for a run and the driver's
/// own queries: the first message that fails it is its error, and any message of severity 20 or
/// more, the first or a later one, means the server has ended the connection, so the session is
/// given up.
#[derive(Default)]
pub(super) struct Verdict {
    /// The first message that failed the request.
    error: Option<DbError>,
    /// A message of severity 20 or more came.
    fatal: bool,
}

impl Verdict {
    /// Takes in message `m` of a request at `stage`. True when it is the request's error, which
    /// a run does not show as a message besides.
    pub(super) fn take(&mut self, m: &ServerMessage, stage: Stage) -> bool {
        self.fatal |= m.class >= 20;
        if self.error.is_some() {
            return false;
        }
        self.error = server_error(m, stage);
        self.error.is_some()
    }

    /// How the request ends: a fatal message gives the session up, cancelled or not, and the
    /// error of one that was not cancelled goes through the session's shell.
    pub(super) fn end(self, shell: &mut Shell, cancelled: bool) -> Result<(), DbError> {
        if self.fatal {
            shell.give_up();
        }
        match self.error {
            Some(e) if !cancelled => Err(shell.error(e)),
            _ => Ok(()),
        }
    }
}

/// A result column of the type SQL Server names `type_name`.
pub(super) fn column(name: String, type_name: String) -> Column {
    let kind = ColumnKind::from_type_name(Engine::Mssql, &type_name);
    // SQL Server sorts a `uniqueidentifier` by its own byte order, which its text does not
    // tell ([`Order::Guid`]).
    let order = (kind == ColumnKind::Uuid).then_some(Order::Guid);
    Column::new(name, type_name, kind).with_order(order)
}

/// Reads the response of one batch into the run: a [`ResultWriter`], and what SQL Server's
/// tokens need besides. What the response says of the session (its database, a connection the
/// server ended) is kept here for the session to take over once the response is read.
pub(super) struct Response<'t, 'o> {
    /// A result the sink stops (or a paused one the user cancels) asks the server to stop, and
    /// the response is read on, its rows dropped, until the server acknowledges.
    pub(super) w: ResultWriter<'t, 'o>,
    /// The columns of a result set that just started. They go to the sink with the first item
    /// after it, as the server may still say which of them are hidden.
    pending: Option<Vec<Column>>,
    /// The hidden columns of the current result set: a client does not show them.
    hidden: Vec<usize>,
    /// The statement now under way returned a result set.
    had_rows: bool,
    /// What the messages say of the batch: its error, unless the run was cancelled, and whether
    /// the server ended the connection.
    verdict: Verdict,
    /// The database a `USE` in the batch switched to.
    pub(super) database: Option<String>,
    /// Where the first result set's alias types may be named, for a batch that is one `SELECT`
    /// ([`alias::describable`]); taken by that result set.
    describable: Option<(String, Arc<str>)>,
}

impl<'t, 'o> Response<'t, 'o> {
    pub(super) fn new(w: ResultWriter<'t, 'o>, describable: Option<(String, Arc<str>)>) -> Response<'t, 'o> {
        Response { w, pending: None, hidden: Vec::new(), had_rows: false, verdict: Verdict::default(), database: None, describable }
    }

    /// Reads `stream` to its end. A cancel asked for in `cancel` is the read path's to send (the
    /// Attention), and the response is read on until the server acknowledges it. The error is
    /// that of a response that broke off.
    pub(super) async fn read(&mut self, stream: &mut BatchStream<'_>, cancel: &Flag) -> Result<(), tiberius::error::Error> {
        // A cancel was asked for: the read path sends the Attention, and the response is read on.
        let mut cancelling = false;
        loop {
            if !cancelling && cancel.asked() {
                cancelling = true;
            }
            let item = tokio::select! {
                biased;
                () = cancel.wait(), if !cancelling => continue,
                item = stream.next() => item,
            };
            if !matches!(item, Some(Ok(BatchItem::HiddenColumns(_)))) {
                self.show_columns();
            }
            match item {
                // The response is complete: a sink that stops at its last rows needs no
                // Attention (one sent now would hit the next batch).
                None => {
                    self.w.end().await;
                    return Ok(());
                }
                Some(Err(e)) => return Err(e),
                Some(Ok(item)) => self.take(item).await,
            }
        }
    }

    /// Hands the columns of the result set that just started to the sink, without the hidden
    /// ones: before any item that is not the list of those.
    fn show_columns(&mut self) {
        if let Some(columns) = self.pending.take() {
            let columns: Vec<Column> = columns.into_iter().enumerate().filter(|(i, _)| !self.hidden.contains(i)).map(|(_, c)| c).collect();
            self.w.start_set(&columns);
        }
    }

    /// Takes in one item of the response.
    async fn take(&mut self, item: BatchItem) {
        match item {
            BatchItem::ResultSet(meta) => {
                self.w.end_set().await;
                let describable = self.describable.take();
                let columns = meta
                    .iter()
                    .map(|c| {
                        let source = alias::source(c.base.user_type, describable.as_ref());
                        column(c.col_name.to_string(), type_name(c)).with_text(text_rules_of(c)).with_schema_source(source)
                    })
                    .collect();
                self.had_rows = true;
                self.hidden.clear();
                self.pending = Some(columns);
            }
            BatchItem::HiddenColumns(h) => {
                if self.pending.is_some() {
                    self.hidden = h;
                }
            }
            BatchItem::Row(row) => {
                let Some(b) = self.w.row() else { return };
                for (i, (_, d)) in row.cells().enumerate() {
                    if !self.hidden.contains(&i) {
                        push_cell(b, d);
                    }
                }
                self.w.end_row().await;
            }
            BatchItem::Done { rows, attention, cur_cmd, .. } => {
                if attention {
                    // The acknowledgement: what is left of the result goes with the cancel.
                    self.w.drop_rest();
                    return;
                }
                self.w.end_set().await;
                // A SELECT without a result set is a variable assignment (`SET @x = 1`,
                // `SELECT @x = …`, `DECLARE @x int = 1`): its count is not of rows, and
                // SqlClient and sqlcmd do not show it.
                if let Some(n) = rows
                    && !self.had_rows
                    && cur_cmd != CUR_CMD_SELECT
                {
                    self.w.affected(n);
                }
                self.had_rows = false;
            }
            BatchItem::Message(m) => self.message(m),
            BatchItem::Database(db) => self.database = Some(db),
            BatchItem::ReturnStatus(_) => {}
        }
    }

    /// A message of the server's: the first that fails the batch is the run's error (see
    /// [`Verdict`]), and every other goes to the run, as `sqlcmd` shows it.
    fn message(&mut self, m: ServerMessage) {
        if self.w.dropping() && m.error && m.number == 3980 {
            // "The request failed to run because the batch is aborted": our cancel.
            return;
        }
        if self.verdict.take(&m, Stage::Query) {
            if let Some(e) = self.verdict.error.as_mut() {
                if m.procedure.is_empty() && m.line > 0 {
                    e.position = Some(SqlPosition::Line(m.line));
                } else if !m.procedure.is_empty() {
                    e.message = format!("{} (in {}, line {})", e.message, m.procedure, m.line);
                }
            }
            return;
        }
        let level = if m.error { MessageLevel::Error } else { MessageLevel::Info };
        let text = if m.error { format!("Msg {}, Level {}: {}", m.number, m.class, m.message) } else { m.message };
        self.w.message(Message { level, text, rows_affected: None });
    }

    /// How the run ends once the whole response is read: with the first error, unless the run
    /// was cancelled, and with the session given up when the server ended the connection.
    pub(super) fn end(mut self, shell: &mut Shell) -> Result<(), DbError> {
        let cancelled = self.w.out().is_cancelled();
        self.verdict.end(shell, cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvero_core::driver::CancelHandle;

    /// A message of the server's of severity `class`; 11 and up are errors.
    fn message(class: u8, number: u32) -> ServerMessage {
        ServerMessage {
            error: class >= 11,
            number,
            state: 1,
            class,
            message: format!("message {number}"),
            server: String::new(),
            procedure: String::new(),
            line: 1,
        }
    }

    /// What the messages of severities `classes` (numbered from 50000 on) leave of a request,
    /// cancelled or not: its error's number, and whether the session was given up.
    fn verdict(classes: &[u8], cancelled: bool) -> (Option<String>, bool) {
        let mut v = Verdict::default();
        for (i, class) in (50000..).zip(classes) {
            v.take(&message(*class, i), Stage::Schema);
        }
        let mut shell = Shell::network(CancelHandle::new(|| {}));
        let error = v.end(&mut shell, cancelled).err().and_then(|e| e.server_code());
        (error, shell.gone())
    }

    /// One rule for a run and the driver's own queries: the first message that fails the
    /// request is its error, and any message of severity 20 or more, also one after that error,
    /// gives the session up, as the server has ended the connection. Messages below 20 leave it.
    #[test]
    fn a_message_of_severity_20_gives_the_session_up_wherever_it_comes() {
        let number = |n: &str| Some(n.to_string());
        assert_eq!(verdict(&[16, 20], false), (number("50000"), true), "a fatal message after the first error");
        assert_eq!(verdict(&[0, 21, 16], false), (number("50001"), true), "a fatal message first");
        assert_eq!(verdict(&[0, 10, 16, 16], false), (number("50002"), false), "errors below 20");
        assert_eq!(verdict(&[0, 10], false), (None, false), "information only");
        assert_eq!(verdict(&[16, 20], true), (None, true), "cancelled: no error, and the session still given up");
    }
}

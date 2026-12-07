//! Kvero: the whole response to a SQL batch, token by token, for a query tool. Unlike
//! [`QueryStream`](super::QueryStream) it keeps what a query tool shows besides rows: every
//! message (`PRINT`, `RAISERROR`, errors that do not end the batch), row counts with the kind
//! of statement they are for, database changes, and which columns are hidden. Cancelling goes
//! through an [`AttentionHandle`], usable from another task while the response is being read.

use super::ReceivedToken;
use crate::client::AttentionShared;
use crate::tds::codec::{MetaDataColumn, TokenEnvChange};
use crate::{row::ColumnType, Column, Row};
use futures_util::stream::{BoxStream, Stream, StreamExt};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

/// An `INFO` or `ERROR` token from the server.
#[derive(Debug, Clone)]
pub struct ServerMessage {
    /// An `ERROR` token (else `INFO`).
    pub error: bool,
    /// The message number.
    pub number: u32,
    /// The error state.
    pub state: u8,
    /// The severity: 0 to 10 informational, 11 and up errors.
    pub class: u8,
    /// The text.
    pub message: String,
    /// The server's name.
    pub server: String,
    /// The procedure the message came from, if any.
    pub procedure: String,
    /// The 1-based line in the batch (or in the procedure).
    pub line: u32,
}

/// One part of a batch's response.
#[derive(Debug)]
pub enum BatchItem {
    /// A result set starts with these columns.
    ResultSet(Arc<Vec<MetaDataColumn<'static>>>),
    /// A row of the current result set.
    Row(Row),
    /// A statement ended (`DONE`, `DONEPROC`, `DONEINPROC`).
    Done {
        /// The row count, when the server sent one.
        rows: Option<u64>,
        /// The statement failed.
        error: bool,
        /// This acknowledges an Attention: the batch was cancelled.
        attention: bool,
        /// From inside a procedure or trigger (`DONEINPROC`).
        in_proc: bool,
        /// The kind of statement that ended (`CurCmd`): 0xC1 for a SELECT, and also for a
        /// variable assignment (`SET @x = …`), whose count of 1 is no row count.
        cur_cmd: u16,
    },
    /// The columns of the current result set that the server added without being asked
    /// (`fHidden` in `COLINFO`), 0-based: a browse-mode key or a cursor's `ROWSTAT`. It comes
    /// after the [`BatchItem::ResultSet`] and before its rows.
    HiddenColumns(Vec<usize>),
    /// An `INFO` or `ERROR` token.
    Message(ServerMessage),
    /// The current database changed (`USE`).
    Database(String),
    /// A procedure's return status.
    ReturnStatus(u32),
}

/// The response of [`Client::batch`](crate::Client::batch).
pub struct BatchStream<'a> {
    inner: BoxStream<'a, crate::Result<ReceivedToken>>,
    columns: Option<Arc<Vec<Column>>>,
    index: Option<usize>,
}

impl std::fmt::Debug for BatchStream<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchStream").field("result_index", &self.index).finish()
    }
}

impl<'a> BatchStream<'a> {
    pub(crate) fn new(inner: BoxStream<'a, crate::Result<ReceivedToken>>) -> Self {
        Self { inner, columns: None, index: None }
    }
}

impl Stream for BatchStream<'_> {
    type Item = crate::Result<BatchItem>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            let token = match futures_util::ready!(this.inner.poll_next_unpin(cx)) {
                None => return Poll::Ready(None),
                Some(Err(e)) => return Poll::Ready(Some(Err(e))),
                Some(Ok(t)) => t,
            };
            let item = match token {
                ReceivedToken::NewResultset(meta) => {
                    let columns: Vec<Column> = meta
                        .columns
                        .iter()
                        .map(|c| Column { name: c.col_name.to_string(), column_type: ColumnType::from(&c.base.ty) })
                        .collect();
                    this.columns = Some(Arc::new(columns));
                    this.index = Some(this.index.map_or(0, |i| i + 1));
                    BatchItem::ResultSet(Arc::new(meta.columns.clone()))
                }
                ReceivedToken::Row(data) => {
                    let Some(columns) = this.columns.clone() else {
                        return Poll::Ready(Some(Err(crate::Error::Protocol(
                            "ROW token arrived before any column metadata".into(),
                        ))));
                    };
                    BatchItem::Row(Row { columns, data, result_index: this.index.unwrap_or(0) })
                }
                ReceivedToken::Done(d) | ReceivedToken::DoneProc(d) => BatchItem::Done {
                    rows: d.row_count(),
                    error: d.is_error(),
                    attention: d.is_attention(),
                    in_proc: false,
                    cur_cmd: d.cur_cmd(),
                },
                ReceivedToken::DoneInProc(d) => BatchItem::Done {
                    rows: d.row_count(),
                    error: d.is_error(),
                    attention: d.is_attention(),
                    in_proc: true,
                    cur_cmd: d.cur_cmd(),
                },
                ReceivedToken::Info(i) => BatchItem::Message(ServerMessage {
                    error: false,
                    number: i.number,
                    state: i.state,
                    class: i.class,
                    message: i.message,
                    server: i.server,
                    procedure: i.procedure,
                    line: i.line,
                }),
                ReceivedToken::Error(e) => BatchItem::Message(ServerMessage {
                    error: true,
                    number: e.code,
                    state: e.state,
                    class: e.class,
                    message: e.message,
                    server: e.server,
                    procedure: e.procedure,
                    line: e.line,
                }),
                ReceivedToken::ColInfo(info) => BatchItem::HiddenColumns(info.hidden_columns()),
                ReceivedToken::EnvChange(TokenEnvChange::Database { new, .. }) => BatchItem::Database(new),
                ReceivedToken::ReturnStatus(s) => BatchItem::ReturnStatus(s),
                _ => continue,
            };
            return Poll::Ready(Some(Ok(item)));
        }
    }
}

/// Asks the server to stop the batch running on a connection: sends a TDS Attention from the
/// task that reads the response, the next time it polls. Cloneable and usable from any thread.
/// The batch's [`BatchStream`] then ends with a [`BatchItem::Done`] whose `attention` is set.
/// Asking while nothing runs has no effect.
#[derive(Clone, Debug)]
pub struct AttentionHandle(pub(crate) Arc<AttentionShared>);

impl AttentionHandle {
    /// Requests the Attention.
    pub fn signal(&self) {
        self.0.signal();
    }
}

//! The statements an upload writes itself, on either side: run, read back, and their
//! transactions settled.

use kvero_core::driver::{Column, DbError, Flow, Message, MessageLevel, Sink, Summary};
use kvero_core::result::Chunk;
use kvero_core::upload::table;
use kvero_core::value::write_plain;

use crate::runtime::job::Halt;
use crate::session::{DriverSession, TxState};

/// A sink that keeps what a statement of the upload's own returns.
#[derive(Default)]
pub(super) struct Collect {
    chunks: Vec<Chunk>,
    messages: Vec<Message>,
}

impl Sink for Collect {
    fn columns(&mut self, _: &[Column]) {}
    fn rows(&mut self, chunk: Chunk) -> Flow {
        self.chunks.push(chunk);
        Flow::Continue
    }
    fn message(&mut self, m: Message) {
        self.messages.push(m);
    }
}

impl Collect {
    /// Every row, as its chunk and its place in it.
    pub(super) fn rows(&self) -> impl Iterator<Item = (&Chunk, usize)> {
        self.chunks.iter().flat_map(|c| (0..c.rows()).map(move |r| (c, r)))
    }

    /// The first row's values as text, NULL as `None`.
    pub(super) fn first_row(&self) -> Vec<Option<String>> {
        self.rows().next().map(|(c, r)| (0..c.columns()).map(|i| text_of(c, r, i)).collect()).unwrap_or_default()
    }

    /// What the server warned of: a value it changed to fit its column, where only a warning
    /// says so ([`kvero_core::upload::Dialect::warnings_fail`]).
    pub(super) fn warnings(&self) -> Vec<&str> {
        self.messages.iter().filter(|m| matches!(m.level, MessageLevel::Warning | MessageLevel::Error)).map(|m| m.text.as_str()).collect()
    }
}

/// A cell as text, NULL as `None`.
pub(super) fn text_of(c: &Chunk, r: usize, i: usize) -> Option<String> {
    let cell = c.cell(r, i);
    if cell.is_null() {
        return None;
    }
    let mut s = String::new();
    write_plain(cell, &mut s);
    Some(s)
}

/// An error of a statement the upload wrote: a position in it would point at nothing the user
/// wrote, so it goes.
pub(super) fn plain(mut e: DbError) -> DbError {
    e.position = None;
    e
}

/// How a run of the upload's own ended.
pub(super) fn ended(summary: Summary) -> Result<(), Halt> {
    match summary.error {
        Some(e) => Err(Halt::Failed(plain(e))),
        None if summary.cancelled => Err(Halt::Cancelled),
        None => Ok(()),
    }
}

/// Runs a statement of the upload's own and keeps what it returns.
pub(super) async fn ask(s: &mut DriverSession, sql: &str) -> Result<Collect, Halt> {
    let mut c = Collect::default();
    let summary = s.run(sql, &mut c).await;
    ended(summary).map(|()| c)
}

/// Commits or rolls back what a statement of the upload opened by itself, in a session that
/// opens transactions on its own: the tab was idle when the upload began, so such a transaction
/// can only be the upload's.
pub(super) async fn settle(s: &mut DriverSession) -> Result<(), DbError> {
    if !s.is_alive() {
        return Ok(());
    }
    match s.transaction() {
        TxState::Idle => Ok(()),
        TxState::Open => s.quiet(table::commit_sql(s.engine())).await.map_err(plain),
        TxState::Failed => s.quiet(table::rollback_sql(s.engine())).await.map_err(plain),
    }
}

/// Runs a statement of the upload's and settles its transaction.
pub(super) async fn quiet(s: &mut DriverSession, sql: &str) -> Result<(), DbError> {
    let r = s.quiet(sql).await.map_err(plain);
    settle(s).await?;
    r
}

//! "Show this operation", the item of the grid's menu on a row of a result on Azure Monitor Logs,
//! and of an open row's menu on the line of its operation's id: every telemetry item of the
//! operation the row belongs to, in time order, in a new tab on the same connection. The query
//! is core's (`kql::operation_query`), written in the target's names, for the time around the
//! row's own ([`kql::operation_window`]) and into the query itself, so the tab's range is "set
//! in query" and the text stands on its own in the history and when copied.

use std::time::{Instant, SystemTime};

use kvero_core::driver::{Engine, TimeRange};
use kvero_core::kql;
use kvero_core::value::Cell;
use kvero_ui::widgets::Host;

use crate::tab::{QueryTab, TabKind};

use super::AppState;
use super::tabs::Place;

/// Why "Show this operation" does nothing after the profile changed where it connects.
const FROM_BEFORE: &str = "This result came from where the connection's profile connected before it changed: run its query again to show an operation";

/// The query "Show this operation" runs for row `row` (of the result set) of the result tab `t`
/// shows, made at `now`, with the column of the operation's id: on a tab of the user's on Azure
/// Monitor Logs whose result has that column in the target's names (`operation_Id`,
/// `OperationId`) with a text in that row. The row's time, in the column of the time in those
/// names, says when to look; else the range the result was sent with, none where its run sent
/// none, and the tab's only where the result does not say. `None` where the item is not
/// offered: another engine, an MCP tab, a stale result, a result from where the profile
/// connected before it changed (the id is of that target's data, and the new tab goes where
/// the profile connects now), no such column, no id in the row.
pub(super) fn operation_query(t: &QueryTab, row: u64, now: SystemTime) -> Option<(usize, String)> {
    if t.is_mcp() || t.engine() != Engine::AzureLogs {
        return None;
    }
    let kind = t.connection().azure_target()?.kind();
    let r = t.current_result().filter(|r| !r.profile.changed())?;
    let column = |name: &str| r.set.columns().iter().position(|c| c.name == name);
    let id_col = column(kql::operation_column(kind))?;
    let id = match r.set.cell(row, id_col)? {
        Cell::Text(id) if !id.trim().is_empty() => id.to_string(),
        _ => return None,
    };
    let time = column(kql::time_column(kind)).and_then(|c| match r.set.cell(row, c)? {
        Cell::Text(t) => Some(t.to_string()),
        _ => None,
    });
    let window = kql::operation_window(time.as_deref(), r.range, t.time_range(), now);
    Some((id_col, kql::operation_query(kind, &id, window)))
}

impl AppState {
    /// "Show this operation": `query` (made when the menu opened, [`operation_query`]) in a new
    /// tab of the user's right after the one that shows, on its connection, its range "set in
    /// query", as the query has its own; run at once, as it only reads. Not when the profile
    /// changed where it connects while the menu was open: the id is of the old target's data.
    pub(super) fn show_operation(&mut self, host: &mut dyn Host, query: &str, now: Instant) {
        if self.tabs.active().current_result().is_none_or(|r| r.profile.changed()) {
            return self.note(FROM_BEFORE, true, now);
        }
        let conn = self.tabs.active().connection().clone();
        let t = self.open_tab(TabKind::User { proposed: false }, conn, Place::Beside);
        t.editor.set_text(query);
        let end = t.editor.field().end();
        t.editor.field_mut().set_cursor(end);
        t.set_time_range(TimeRange::Query);
        let tab = t.id();
        self.show_editor(host, tab);
        self.run(host, true, now);
    }
}

//! Whether a KQL block filters on its own time. Azure Monitor applies a request's `timespan` on
//! top of the query's own filters, so `where timestamp > ago(7d)` under "last 24 hours"
//! returns one day, and nothing says so. The portal switches its picker to "Set in query" when
//! the query filters on time; Kvero does the same: a tab's run of such a block sends no range
//! (`crate::driver::RangeAsk`), and the bar over the editor says why.
//!
//! The rule: a `where` or `filter` operator anywhere in the block (`let` statements, a `join`'s
//! right side and any other subquery included) compares one of the time columns of Azure
//! Monitor's tables, `TimeGenerated` (a workspace's) or `timestamp` (App Insights' classic
//! tables), with `>`, `>=`, `<`, `<=`, `==`, `between` or `!between`, the column on either side
//! of the comparison. The names keep their case, as KQL's do, and may be bracketed
//! (`['TimeGenerated']`). It reads tokens, so a name in a string or a comment is none.

use super::code::{Code, CodeBuf};
use super::names::name_at;
use crate::sql::TokenKind;

/// The time columns of Azure Monitor's tables: the workspace tables' and App Insights' classic
/// ones.
const TIME_COLUMNS: [&str; 2] = ["TimeGenerated", "timestamp"];

/// The comparisons that bound a time, written between their two sides.
const COMPARISONS: [&str; 5] = [">", ">=", "<", "<=", "=="];

/// The comparisons that bound a time, written after the column: `between (a .. b)`.
const RANGES: [&str; 2] = ["between", "!between"];

/// How deep groups and subqueries are looked into: far beyond what a query is written with,
/// short of the stack's end. The bar over the editor reads the text as it is drawn, so text
/// pasted with thousands of brackets must not overflow the stack; a filter deeper than this is
/// not seen.
const MAX_DEPTH: usize = 200;

/// The time column `block` filters on (the first one found), if it does by the rule above:
/// `TimeGenerated` or `timestamp`. The bar says it ("the query filters on TimeGenerated").
pub fn time_filter(block: &str) -> Option<&'static str> {
    let buf = CodeBuf::new(block);
    in_query(buf.code(), 0)
}

/// What the blocks of one run filter on ([`time_filters`]): a Run all, or a selection, may
/// hold blocks that filter on their own time and blocks that do not, and each is sent with its
/// own range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InQuery {
    /// The time column the first block that filters on its own time filters on.
    pub column: &'static str,
    /// How many of the run's blocks do (one at least), and how many it has.
    pub blocks: usize,
    pub of: usize,
}

impl InQuery {
    /// Whether every block of the run filters on its own time: the run sends no range at all.
    pub fn every(&self) -> bool {
        self.blocks == self.of
    }
}

/// What `blocks`, the blocks of a run as they are sent, filter on ([`time_filter`] of each);
/// `None` when none of them does.
pub fn time_filters<S: AsRef<str>>(blocks: impl IntoIterator<Item = S>) -> Option<InQuery> {
    let (mut column, mut filtering, mut of) = (None, 0, 0);
    for block in blocks {
        of += 1;
        if let Some(c) = time_filter(block.as_ref()) {
            filtering += 1;
            column = column.or(Some(c));
        }
    }
    column.map(|column| InQuery { column, blocks: filtering, of })
}

/// Whether token `t` cuts a query into its operators and statements: `|` or `;`.
fn cuts(src: &str, t: &crate::sql::Token) -> bool {
    t.kind == TokenKind::Delimiter || t.is_op(src, "|")
}

/// In a query, or a group that may hold one: each operator that is a `where` or `filter` has
/// its condition read; the groups of every other one are read as queries in turn, since a
/// subquery stands in one (a `join`'s right side, a `let` function's body, `toscalar(…)`).
/// `depth`: how many groups it is in, against [`MAX_DEPTH`].
fn in_query(code: Code, depth: usize) -> Option<&'static str> {
    if depth > MAX_DEPTH {
        return None;
    }
    for part in code.split(|t| cuts(code.src, t)) {
        if part.word(0, &["where", "filter"]) {
            if let Some(c) = in_condition(part.from(1), depth) {
                return Some(c);
            }
            continue;
        }
        let mut i = 0;
        while i < part.len() {
            if part.opens(i) {
                if let Some(c) = in_query(part.from(i).group().0, depth + 1) {
                    return Some(c);
                }
                i = part.past(i);
            } else {
                i += 1;
            }
        }
    }
    None
}

/// In the condition of a `where`: a time column compared at its top level, or in a group of
/// it. A group that holds a pipe or a `;` is a subquery (`x in (T | project x)`), read as one.
/// `depth` as for [`in_query`].
fn in_condition(code: Code, depth: usize) -> Option<&'static str> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut i = 0;
    while i < code.len() {
        if code.opens(i) && !bracketed_name(code, i) {
            let (inner, after) = code.from(i).group();
            let subquery = inner.find(|t| cuts(code.src, t)).is_some();
            let found = if subquery { in_query(inner, depth + 1) } else { in_condition(inner, depth + 1) };
            if found.is_some() {
                return found;
            }
            i += after;
            continue;
        }
        if let Some(c) = compared_column(code, i) {
            return Some(c);
        }
        i = name_at(code, i).map_or(i + 1, |n| n.next);
    }
    None
}

/// Whether the `[` at token `i` starts a bracketed name of strings (`[ 'x' ]`), which
/// [`name_at`] reads as one name, rather than a group.
fn bracketed_name(code: Code, i: usize) -> bool {
    code.op(i, "[") && name_at(code, i).is_some()
}

/// The time column a name at token `i` is, when it is one compared by the rule: a comparison
/// on either side of it, or `between` after it. A member of something (`d.timestamp`,
/// `d['timestamp']`) is not the column.
fn compared_column(code: Code, i: usize) -> Option<&'static str> {
    let name = name_at(code, i)?;
    let column = TIME_COLUMNS.iter().copied().find(|c| name.exact && name.text == *c)?;
    if i > 0 {
        let before = &code[i - 1];
        let joined = before.end == code[i].start;
        let member = before.kind == TokenKind::Dot
            || (!name.plain && joined && (matches!(before.kind, TokenKind::Word | TokenKind::QuotedIdent | TokenKind::CloseParen) || code.closes(i - 1)));
        if member {
            return None;
        }
        if before.kind == TokenKind::Operator && COMPARISONS.contains(&before.text(code.src)) {
            return Some(column);
        }
    }
    let after = name.next;
    let compared = code.get(after).is_some_and(|t| t.kind == TokenKind::Operator && COMPARISONS.contains(&t.text(code.src))) || code.word(after, &RANGES);
    compared.then_some(column)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blocks of a run, each read for itself: how many filter on their own time, and the
    /// column of the first that does.
    #[test]
    fn the_blocks_of_a_run() {
        let filtering = "AppRequests | where TimeGenerated > ago(1h)";
        assert_eq!(time_filters(["AppTraces | take 1", "AppRequests | take 1"]), None);
        assert_eq!(time_filters(Vec::<&str>::new()), None);
        let one = time_filters(["AppTraces | take 1", filtering, "requests | where timestamp > ago(1h)"]).unwrap();
        assert_eq!(one, InQuery { column: "TimeGenerated", blocks: 2, of: 3 });
        assert!(!one.every());
        assert!(time_filters([filtering]).unwrap().every());
    }

    #[test]
    fn a_where_on_the_time_column_filters() {
        for (kql, column) in [
            ("requests | where timestamp > ago(1h)", "timestamp"),
            ("AppRequests | where TimeGenerated between (datetime(2026-12-01) .. now())", "TimeGenerated"),
            ("AppRequests | where TimeGenerated !between (datetime(2026-12-01) .. now())", "TimeGenerated"),
            ("requests | where ago(1d) < timestamp", "timestamp"),
            ("requests | where timestamp >= ago(1d) and timestamp <= now()", "timestamp"),
            ("requests | where timestamp == datetime(2026-12-01)", "timestamp"),
            ("requests | filter timestamp > ago(1h)", "timestamp"),
            ("requests | where success == false and (timestamp > ago(1h) or duration > 100)", "timestamp"),
            ("requests | where ['timestamp'] > ago(1h)", "timestamp"),
            ("AppRequests | where [\"TimeGenerated\"] > ago(1h)", "TimeGenerated"),
            ("AppRequests | where [ 'TimeGenerated' ] > ago(1h)", "TimeGenerated"),
            // Inside a let, a join's right side, a let function's body, a subquery of a where.
            ("let recent = requests | where timestamp > ago(1h);\nrecent | count", "timestamp"),
            ("requests\n| join kind=inner (dependencies | where timestamp > ago(1h)) on operation_Id", "timestamp"),
            ("let f = (T:(timestamp:datetime)) { T | where timestamp > ago(1h) };\nf(requests)", "timestamp"),
            ("requests | where name in ((pageViews | where timestamp > ago(1h) | project name))", "timestamp"),
            ("requests | extend n = toscalar(traces | where timestamp > ago(1h) | count)", "timestamp"),
            ("requests | mv-apply d = customDimensions on (where timestamp > ago(1h))", "timestamp"),
            // Comments and strings around it do not matter.
            ("requests // recent ones\n| where timestamp > ago(1h) // and only those", "timestamp"),
        ] {
            assert_eq!(time_filter(kql), Some(column), "{kql}");
        }
    }

    #[test]
    fn other_uses_of_the_time_column_do_not() {
        for kql in [
            "requests | where name == 'timestamp > ago(1h)'",
            "requests | where name == \"x\" // timestamp > ago(1h)",
            "// requests | where timestamp > ago(1h)\nrequests | take 5",
            "requests | project timestamp",
            "requests | summarize count() by bin(timestamp, 1h)",
            "requests | extend t = timestamp",
            "requests | where timestampX > 1",
            "requests | where XTimeGenerated > 1",
            "requests | order by timestamp",
            "requests | sort by timestamp desc",
            "requests | where Timestamp > ago(1h)",
            "requests | where timegenerated > ago(1h)",
            "requests | where timestamp != datetime(2026-12-01)",
            "requests | where isnotnull(timestamp)",
            "requests | extend recent = timestamp > ago(1h)",
            "requests | summarize countif(timestamp > ago(1h))",
            "requests | where customDimensions.timestamp > 1",
            "requests | where customDimensions['timestamp'] > 1",
            "requests | where name in ((pageViews | extend t = timestamp > ago(1h) | project name))",
            "requests | take 5",
            "",
        ] {
            assert_eq!(time_filter(kql), None, "{kql}");
        }
    }

    /// Text nested past [`MAX_DEPTH`], its groups closed or still open as while typing, is read
    /// without overflowing the stack (a test's thread has less of it than the window's), and a
    /// filter that deep is not seen; one nested as deep as queries are is.
    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let nested =
            |n: usize, close: bool| format!("requests | where {}timestamp > ago(1h){}", "(".repeat(n), if close { ")".repeat(n) } else { String::new() });
        for close in [true, false] {
            assert_eq!(time_filter(&nested(50_000, close)), None, "closed: {close}");
            assert_eq!(time_filter(&nested(20, close)), Some("timestamp"), "closed: {close}");
        }
        let subqueries = format!("requests | where name in {}pageViews | where timestamp > ago(1h){}", "(".repeat(50_000), ")".repeat(50_000));
        assert_eq!(time_filter(&subqueries), None);
    }
}

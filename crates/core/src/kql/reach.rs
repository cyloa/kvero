//! What a KQL block reaches past the target it is sent to, or would carry out there besides a
//! query (PLAN-APPINSIGHTS section 9): the MCP client's KQL may do none of it, so that a client
//! reads the connection the user opened to it and nothing else, and learns of its data only
//! the shapes. The user's own runs may.
//!
//! Two readings, one after the other. First the block's tokens alone, whatever their place: a
//! management command, `externaldata`, a function that reads another resource, a plugin not
//! known to be safe. This scan knows no grammar on purpose: it is a second layer under the
//! walk of the grammar (`super::sources`), which finds the saved functions, the wildcards and
//! the places it cannot read.

use super::code::Code;
use super::gate::Refusal;
use super::names::{Name, name_at};
use super::sources::{Walk, walk};
use super::syntax::{Keys, options};
use crate::sql::TokenKind;

/// The functions that name another resource to read: Azure Monitor's cross-service ones, and
/// Azure Data Explorer's, which the proxy may pass on.
const OTHER_RESOURCES: &[&str] = &["workspace", "app", "resource", "adx", "arg", "cluster", "database"];

/// The operators that read the URLs the query names. `inline_external_table` is undocumented, but
/// the server has it, also after a `|` (Kustainer, 2026-12-22), where its groups would pass for
/// calls of the block's own functions.
const READS_URLS: &[&str] = &["externaldata", "external_data", "inline_external_table"];

/// The plugins of `evaluate` the MCP client's KQL may call: each makes no request, returns one
/// table, and names its columns only after the input's columns, the query's own arguments or
/// fixed words, never after values of the data. Read from Microsoft's list of plugins (the
/// "Plugins" part of the KQL reference, https://learn.microsoft.com/en-us/kusto/query/evaluate-operator,
/// and each plugin's page, "Returns"; all of these are documented for Azure Monitor), as of
/// 2026-12-03. Left out, besides what calls out (the `…_request` plugins, the `ai_…` ones,
/// `python`, `r`, `infer_storage_schema…`):
/// `pivot` and `bag_unpack`, whose columns are values of the data; `preview` and
/// `funnel_sequence`, which return several tables that one check cannot look at;
/// `rolling_percentile`, which builds its column's name from the values of two arguments that
/// the page does not say must be constants. Any plugin not named here is refused, so one added
/// later stays out until it is looked at.
///
/// In groups: fixed columns or the input's (`narrow` to `schema_merge`); machine learning, a
/// segment's counts and then the input's columns (`autocluster` to `diffpatterns_text`);
/// lookups, the input's columns and the lookup table's, a table of the query (`ipv4_lookup` to
/// `geo_polygon_lookup`); user analytics, fixed columns and the ones the arguments name (the
/// rest). `super::plugins` has the names each makes itself.
pub const SAFE_PLUGINS: &[&str] = &[
    "narrow", "dcount_intersect", "rows_near", "schema_merge", "autocluster", "basket", "diffpatterns", "diffpatterns_text", "ipv4_lookup", "ipv6_lookup",
    "geo_line_lookup", "geo_polygon_lookup", "active_users_count", "activity_counts_metrics", "activity_engagement", "activity_metrics",
    "new_activity_metrics", "funnel_sequence_completion", "sequence_detect", "session_count", "sliding_window_counts",
];

/// What `code` (a block) reaches past its target, read from its tokens: names in strings and
/// comments do not count. A name counts as the server reads it, bracketed too ([`name_at`]);
/// the words are compared without their case, so a spelling the server would refuse is refused
/// here as well rather than looked at twice. Then what the walk of its grammar refuses, and the
/// names it found in table places. A block the scan of its tokens refuses is not walked: its
/// walk has that refusal and no names.
pub(super) fn reach(code: Code) -> Walk {
    match scan(code) {
        Some(why) => Walk { refusal: Some(why), sources: Vec::new() },
        None => walk(code),
    }
}

/// The first of the block's tokens that reaches past its target, whatever its place.
fn scan(code: Code) -> Option<Refusal> {
    let starts_statement = |i: usize| i == 0 || code[i - 1].kind == TokenKind::Delimiter;
    for (i, t) in code.iter().enumerate() {
        if starts_statement(i) && code.text(i).starts_with('.') {
            return Some(Refusal::Management);
        }
        if let Some(n) = name_at(code, i) {
            if n.is(READS_URLS) {
                return Some(Refusal::ExternalData);
            }
            // A bracketed name with escapes the server reads otherwise than here could be any
            // function: called, it is refused.
            let called = code.kind_is(n.next, TokenKind::OpenParen);
            if called && (n.is(OTHER_RESOURCES) || !n.exact) {
                return Some(Refusal::OtherResource);
            }
        } else if code.op(i, "[") && code.close(i).is_some_and(|c| code.kind_is(c + 1, TokenKind::OpenParen)) {
            return Some(Refusal::OtherResource);
        }
        let evaluate = t.kind == TokenKind::Word && code.text(i).eq_ignore_ascii_case("evaluate");
        if evaluate && !plugin(code.from(i + 1)).is_some_and(|p| p.exact && SAFE_PLUGINS.contains(&p.text.to_ascii_lowercase().as_str())) {
            return Some(Refusal::Plugin);
        }
    }
    None
}

/// The plugin an `evaluate` calls, from the tokens after the word: the name followed by `(`
/// right after any `name = value` options (`evaluate hint.distribution = single narrow()`), as
/// the server reads it (`['narrow']` is `narrow`), with nothing after its `)` before `|`, `;`,
/// a closing bracket or the end. `None` when the options cannot be read or anything else stands
/// before or after the plugin call.
pub(super) fn plugin(after: Code) -> Option<Name> {
    let opts = options(after, Keys::Any).ok()?;
    let n = name_at(after, opts.end)?;
    if !after.kind_is(n.next, TokenKind::OpenParen) {
        return None;
    }
    let (_, call_len) = after.from(n.next).group();
    let end = n.next + call_len;
    let ends_clause = end == after.len() || after.op(end, "|") || after.kind_is(end, TokenKind::Delimiter) || after.closes(end);
    ends_clause.then_some(n)
}

#[cfg(test)]
mod tests;

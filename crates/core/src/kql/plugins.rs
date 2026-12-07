//! The column names the plugins the MCP client's KQL may evaluate ([`super::SAFE_PLUGINS`])
//! make themselves, for the names a KQL answer may give the client (`assist::KqlNames`): their
//! documentation's words, and names built from the query's own arguments, never values of the
//! data.

use super::code::{Code, CodeBuf};
use super::names::ident_text;
use super::reach::plugin;
use crate::sql::TokenKind;

/// The column names each plugin of [`SAFE_PLUGINS`] makes itself, as its page on Microsoft
/// Learn spells them under "Returns" or in its example's output (2026-12-03), and where the two
/// disagree or Kustainer spells one otherwise, each spelling: the names are the plugin's words,
/// never the data's. The other columns of their answers are the input's, the lookup table's,
/// the timeline and the dimensions the arguments name: all written in the query or known from
/// the schema. The names built from the arguments are in [`plugin_columns`].
const PLUGIN_COLUMNS: &[(&str, &[&str])] = &[
    // "three columns": the example's Row | Column | Value.
    ("narrow", &["Row", "Column", "Value"]),
    // "similar to what getschema operator returns".
    ("schema_merge", &["ColumnName", "ColumnOrdinal", "DataType", "ColumnType"]),
    // "the segment ID … the count and percentage": the example's SegmentId | Count | Percent.
    ("autocluster", &["SegmentId", "Count", "Percent"]),
    ("basket", &["SegmentId", "Count", "Percent"]),
    ("diffpatterns", &["SegmentId", "CountA", "CountB", "PercentA", "PercentB", "PercentDiffAB"]),
    ("diffpatterns_text", &["Count_of_True", "Count_of_False", "Percent_of_True", "Percent_of_False", "Pattern"]),
    // The schema says dcount_values, the example (and Kustainer) dcount.
    ("active_users_count", &["dcount_values", "dcount"]),
    ("activity_counts_metrics", &["count", "dcount", "new_dcount", "aggregated_dcount"]),
    ("activity_engagement", &["dcount_activities_inner", "dcount_activities_outer", "activity_ratio"]),
    ("activity_metrics", &["dcount_values", "dcount_newvalues", "retention_rate", "churn_rate"]),
    ("new_activity_metrics", &["dcount_new_values", "dcount_retained_values", "dcount_churn_values", "retention_rate", "churn_rate"]),
    ("funnel_sequence_completion", &["Period", "dcount"]),
    ("sequence_detect", &["Duration"]),
    ("session_count", &["count_sessions"]),
    // The schema says count and dcount, the example Count and dcount, Kustainer Count and Dcount.
    ("sliding_window_counts", &["count", "dcount", "Count", "Dcount"]),
];

/// The names of the columns the plugins `block` evaluates make themselves: the fixed ones
/// ([`PLUGIN_COLUMNS`]), and those its page builds from the arguments, as it builds them:
///
/// - `dcount_intersect`: "Column names are s0, s1, ... (until n-1)", one per argument;
/// - `new_activity_metrics`: `from_` and `to_` before the timeline column, its second argument;
/// - `sequence_detect`: each named step's name, `_` and the timeline column, its first argument
///   (the example's `heat_StartTime`); a step without a name stays out.
///
/// Only a plugin of [`SAFE_PLUGINS`] counts, read as the gate reads it.
pub fn plugin_columns(block: &str) -> Vec<String> {
    let buf = CodeBuf::new(block);
    let code = buf.code();
    let mut out = Vec::new();
    for i in 0..code.len() {
        if !code.kind_is(i, TokenKind::Word) || !code.text(i).eq_ignore_ascii_case("evaluate") {
            continue;
        }
        let after = code.from(i + 1);
        let Some(p) = plugin(after).filter(|p| p.exact) else { continue };
        let name = p.text.to_ascii_lowercase();
        if let Some((_, fixed)) = PLUGIN_COLUMNS.iter().find(|(n, _)| *n == name) {
            out.extend(fixed.iter().map(|c| c.to_string()));
        }
        let (inner, _) = after.from(p.next).group();
        let args = if inner.is_empty() { Vec::new() } else { inner.split(|t| t.kind == TokenKind::Comma) };
        let arg = |k: usize| args.get(k).and_then(|a| lone_name(*a));
        match name.as_str() {
            "dcount_intersect" => out.extend((0..args.len()).map(|k| format!("s{k}"))),
            "new_activity_metrics" => {
                if let Some(timeline) = arg(1) {
                    out.extend([format!("from_{timeline}"), format!("to_{timeline}")]);
                }
            }
            "sequence_detect" => {
                if let Some(timeline) = arg(0) {
                    out.extend(args.iter().skip(3).filter_map(|a| assigned_name(*a)).map(|step| format!("{step}_{timeline}")));
                }
            }
            _ => {}
        }
    }
    out
}

/// The name an argument is, when it is a name alone (`Timestamp`, `['Start Time']`) that the
/// gate reads for certain.
fn lone_name(arg: Code) -> Option<String> {
    match *arg {
        [t] if matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) && !t.text(arg.src).contains('\\') => Some(ident_text(arg.src, &t)),
        _ => None,
    }
}

/// The name an argument gives itself (`heat = State == 'x'`).
fn assigned_name(arg: Code) -> Option<String> {
    match *arg {
        [_, eq, _, ..] if eq.is_op(arg.src, "=") => lone_name(arg.to(1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::reach::SAFE_PLUGINS;
    use super::*;

    /// The names an allowed plugin makes itself, from its documentation: only for the plugins
    /// the text evaluates, also behind a hint or by a bracketed name; the ones built from the
    /// arguments as the page builds them; none for a plugin the check refuses.
    #[test]
    fn the_names_the_allowed_plugins_make() {
        assert!(PLUGIN_COLUMNS.iter().all(|(p, _)| SAFE_PLUGINS.contains(p)));
        let cases: &[(&str, &[&str])] = &[
            ("T | evaluate narrow()", &["Row", "Column", "Value"]),
            ("T | evaluate hint.distribution = single ['narrow']()", &["Row", "Column", "Value"]),
            ("T | evaluate autocluster(0.6) | evaluate session_count(Id, Ts, ago(1d), now(), 1h, 1d)", &["SegmentId", "Count", "Percent", "count_sessions"]),
            ("T | summarize a = hll(x), b = hll(y), c = hll(z) | evaluate dcount_intersect(a, b, c)", &["s0", "s1", "s2"]),
            (
                "T | evaluate new_activity_metrics(Id, Timestamp, ago(7d), now(), 1d, Region)",
                &["dcount_new_values", "dcount_retained_values", "dcount_churn_values", "retention_rate", "churn_rate", "from_Timestamp", "to_Timestamp"],
            ),
            (
                "T | evaluate sequence_detect(StartTime, 5h, 1d, heat = EventType == 'Heat', ['wild fire'] = EventType == 'Fire', State)",
                &["Duration", "heat_StartTime", "wild fire_StartTime"],
            ),
            ("T | evaluate sequence_detect(StartTime, 5h, 1d, EventType == 'Heat', State)", &["Duration"]),
            ("T | evaluate rows_near(x > 1, 2)", &[]),
            ("T | evaluate ipv4_lookup(R, ip, network)", &[]),
            ("T | evaluate pivot(Secret)", &[]),
            ("T | evaluate ['narr\\x6fw']()", &[]),
            ("T | project narrow = 1, Row = 2", &[]),
        ];
        for (text, want) in cases {
            assert_eq!(plugin_columns(text), *want, "{text}");
        }
    }
}

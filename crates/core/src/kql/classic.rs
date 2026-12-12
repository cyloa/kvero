//! App Insights' classic names beside a Log Analytics workspace's (PLAN-APPINSIGHTS section 1):
//! an App Insights resource answers with `requests`, `timestamp`, `customDimensions`, a
//! workspace holds the same data as `AppRequests`, `TimeGenerated`, `Properties`. Queries
//! pasted from the web or the portal are often written in the other naming, which the server
//! does not resolve; this module says what a name is called in the other one, and writes a block
//! in the target's names ([`rewrite`]).
//!
//! The mapping is Microsoft's table of the workspace-based resource's tables and columns
//! ("Migrate an Application Insights classic resource to a workspace-based resource", the
//! sections "Table structure" and "Table schemas", read 2026-12-10), checked against the
//! metadata A1 recorded of both kinds of target, which a test holds it to. Where the two
//! disagree the recorded metadata wins: `performanceBucket` and availabilityResults' `size`,
//! which the page maps, are in no workspace table recorded, so they are left out; the page
//! says performanceCounters' `counter` was removed, but the workspace has `Counter`. A column
//! the page marks removed (`appName`, `itemId`, customMetrics' `value`) has no counterpart.

use std::ops::Range;

use super::lexer::tokenize;
use super::names::ident_text;
use crate::sql::{Token, TokenKind};

/// Which names a target's tables and columns have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Naming {
    /// An App Insights resource: `requests`, `timestamp`, `customDimensions`.
    Classic,
    /// A Log Analytics workspace: `AppRequests`, `TimeGenerated`, `Properties`.
    Workspace,
}

impl Naming {
    pub fn other(self) -> Naming {
        match self {
            Naming::Classic => Naming::Workspace,
            Naming::Workspace => Naming::Classic,
        }
    }

    /// The name in this naming of a pair (classic, workspace).
    fn of(self, (classic, workspace): (&'static str, &'static str)) -> &'static str {
        match self {
            Naming::Classic => classic,
            Naming::Workspace => workspace,
        }
    }
}

/// A classic table, its workspace table, and the columns of its own whose names differ (a
/// change of case too: KQL's names are case sensitive), each as (classic, workspace).
struct Table {
    names: (&'static str, &'static str),
    columns: &'static [(&'static str, &'static str)],
}

/// The columns every one of the tables has, named alike in each.
const COMMON: &[(&str, &str)] = &[
    ("appId", "ResourceGUID"),
    ("application_Version", "AppVersion"),
    ("client_Browser", "ClientBrowser"),
    ("client_City", "ClientCity"),
    ("client_CountryOrRegion", "ClientCountryOrRegion"),
    ("client_IP", "ClientIP"),
    ("client_Model", "ClientModel"),
    ("client_OS", "ClientOS"),
    ("client_StateOrProvince", "ClientStateOrProvince"),
    ("client_Type", "ClientType"),
    ("cloud_RoleInstance", "AppRoleInstance"),
    ("cloud_RoleName", "AppRoleName"),
    ("customDimensions", "Properties"),
    ("iKey", "IKey"),
    ("itemType", "Type"),
    ("operation_Id", "OperationId"),
    ("operation_Name", "OperationName"),
    ("operation_ParentId", "ParentId"),
    ("operation_SyntheticSource", "SyntheticSource"),
    ("sdkVersion", "SDKVersion"),
    ("session_Id", "SessionId"),
    ("timestamp", "TimeGenerated"),
    ("user_AccountId", "UserAccountId"),
    ("user_AuthenticatedId", "UserAuthenticatedId"),
    ("user_Id", "UserId"),
];

const TABLES: &[Table] = &[
    Table {
        names: ("availabilityResults", "AppAvailabilityResults"),
        columns: &[
            ("customMeasurements", "Measurements"),
            ("duration", "DurationMs"),
            ("id", "Id"),
            ("itemCount", "ItemCount"),
            ("location", "Location"),
            ("message", "Message"),
            ("name", "Name"),
            ("success", "Success"),
        ],
    },
    Table {
        names: ("browserTimings", "AppBrowserTimings"),
        columns: &[
            ("customMeasurements", "Measurements"),
            ("itemCount", "ItemCount"),
            ("name", "Name"),
            ("networkDuration", "NetworkDurationMs"),
            ("processingDuration", "ProcessingDurationMs"),
            ("receiveDuration", "ReceiveDurationMs"),
            ("sendDuration", "SendDurationMs"),
            ("totalDuration", "TotalDurationMs"),
            ("url", "Url"),
        ],
    },
    Table {
        names: ("dependencies", "AppDependencies"),
        columns: &[
            ("customMeasurements", "Measurements"),
            ("data", "Data"),
            ("duration", "DurationMs"),
            ("id", "Id"),
            ("itemCount", "ItemCount"),
            ("name", "Name"),
            ("resultCode", "ResultCode"),
            ("success", "Success"),
            ("target", "Target"),
            ("type", "DependencyType"),
        ],
    },
    Table { names: ("customEvents", "AppEvents"), columns: &[("customMeasurements", "Measurements"), ("itemCount", "ItemCount"), ("name", "Name")] },
    Table {
        names: ("customMetrics", "AppMetrics"),
        columns: &[("name", "Name"), ("valueCount", "ItemCount"), ("valueMax", "Max"), ("valueMin", "Min"), ("valueSum", "Sum")],
    },
    Table {
        names: ("pageViews", "AppPageViews"),
        columns: &[
            ("customMeasurements", "Measurements"),
            ("duration", "DurationMs"),
            ("id", "Id"),
            ("itemCount", "ItemCount"),
            ("name", "Name"),
            ("url", "Url"),
        ],
    },
    Table {
        names: ("performanceCounters", "AppPerformanceCounters"),
        columns: &[("category", "Category"), ("counter", "Counter"), ("instance", "Instance"), ("name", "Name"), ("value", "Value")],
    },
    Table {
        names: ("requests", "AppRequests"),
        columns: &[
            ("customMeasurements", "Measurements"),
            ("duration", "DurationMs"),
            ("id", "Id"),
            ("itemCount", "ItemCount"),
            ("name", "Name"),
            ("resultCode", "ResultCode"),
            ("source", "Source"),
            ("success", "Success"),
            ("url", "Url"),
        ],
    },
    Table {
        names: ("exceptions", "AppExceptions"),
        columns: &[
            ("assembly", "Assembly"),
            ("customMeasurements", "Measurements"),
            ("details", "Details"),
            ("handledAt", "HandledAt"),
            ("innermostAssembly", "InnermostAssembly"),
            ("innermostMessage", "InnermostMessage"),
            ("innermostMethod", "InnermostMethod"),
            ("innermostType", "InnermostType"),
            ("itemCount", "ItemCount"),
            ("message", "Message"),
            ("method", "Method"),
            ("outerAssembly", "OuterAssembly"),
            ("outerMessage", "OuterMessage"),
            ("outerMethod", "OuterMethod"),
            ("outerType", "OuterType"),
            ("problemId", "ProblemId"),
            ("severityLevel", "SeverityLevel"),
            ("type", "ExceptionType"),
        ],
    },
    Table {
        names: ("traces", "AppTraces"),
        columns: &[("customMeasurements", "Measurements"), ("itemCount", "ItemCount"), ("message", "Message"), ("severityLevel", "SeverityLevel")],
    },
];

impl Table {
    /// Its columns that differ, the common ones first.
    fn pairs(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        COMMON.iter().chain(self.columns).copied()
    }

    /// Whether `name` is this table's name in either naming.
    fn is(&self, name: &str) -> bool {
        self.names.0 == name || self.names.1 == name
    }

    /// Column `name` of `from`'s naming as `from.other()` names it, if it differs.
    fn column(&self, name: &str, from: Naming) -> Option<&'static str> {
        self.pairs().find(|p| from.of(*p) == name).map(|p| from.other().of(p))
    }
}

/// Table `name` of the naming other than `to`, as `to` calls it: `requests` is `AppRequests`
/// on a workspace. `None` for a name that is no such table.
pub fn table_in(name: &str, to: Naming) -> Option<&'static str> {
    TABLES.iter().find(|t| to.other().of(t.names) == name).map(|t| to.of(t.names))
}

/// Column `name` of the naming other than `to`, as `to` calls it in tables `of` (in either
/// naming; all of the tables when none of them is one): `timestamp` is `TimeGenerated` in every
/// one, `type` is `DependencyType` in `dependencies` and `ExceptionType` in `exceptions`.
/// `None` where the tables call it differently, or have no such column.
pub fn column_in(name: &str, of: &[&str], to: Naming) -> Option<&'static str> {
    let named: Vec<&Table> = TABLES.iter().filter(|t| of.iter().any(|n| t.is(n))).collect();
    let tables: Vec<&Table> = if named.is_empty() { TABLES.iter().collect() } else { named };
    let mut found = tables.iter().filter_map(|t| t.column(name, to.other()));
    let first = found.next()?;
    found.all(|f| f == first).then_some(first)
}

/// The tables of either naming that `block` names, as it writes them.
pub fn tables_named(block: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in name_tokens(block).into_iter().filter(|n| !n.called) {
        if TABLES.iter().any(|t| t.is(&n.name)) && !out.contains(&n.name) {
            out.push(n.name);
        }
    }
    out
}

/// A name `block` writes that may stand for a table or a column ([`name_tokens`]).
pub(super) struct NameToken {
    pub range: Range<usize>,
    /// As the server reads it: a bracketed name without its brackets and quotes.
    pub name: String,
    /// Its index among the block's significant tokens (no white space or comments).
    pub index: usize,
    /// Called: `name(…)`.
    pub called: bool,
    /// Given a value: `name = …` (a `let`, a column `extend` or `summarize` makes).
    pub assigned: bool,
}

/// The names of `block` that may stand for a table or a column, with their bytes: words and
/// bracketed names, never inside a string or a comment, which are tokens of their own. Not
/// those after a `.` (a key of a `dynamic` column, `Properties.name`; `$left.` and `$right.`
/// are a side's columns), nor a bracketed key right after what it indexes
/// (`Properties['name']`).
pub(super) fn name_tokens(block: &str) -> Vec<NameToken> {
    let toks: Vec<Token> = tokenize(block).into_iter().filter(|t| !t.kind.is_trivia()).collect();
    let mut out = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let before = i.checked_sub(1).map(|p| toks[p]);
        let name = match t.kind {
            TokenKind::Word => t.text(block).to_string(),
            TokenKind::QuotedIdent => {
                let indexes = before.is_some_and(|b| {
                    b.end == t.start && (matches!(b.kind, TokenKind::Word | TokenKind::QuotedIdent | TokenKind::CloseParen) || b.is_op(block, "]"))
                });
                if indexes {
                    continue;
                }
                ident_text(block, t)
            }
            _ => continue,
        };
        let member = before.is_some_and(|b| b.kind == TokenKind::Dot) && !i.checked_sub(2).is_some_and(|p| matches!(toks[p].text(block), "$left" | "$right"));
        if !member {
            let next = toks.get(i + 1);
            let called = next.is_some_and(|n| n.kind == TokenKind::OpenParen);
            let assigned = next.is_some_and(|n| n.is_op(block, "="));
            out.push(NameToken { range: t.start..t.end, name, index: i, called, assigned });
        }
    }
    out
}

/// `block` with `to`'s names for the tables and columns it writes in the other naming, as one
/// edit: the bytes it replaces and what goes there. Names are rewritten by their tokens, never
/// inside a string or a comment; a column is rewritten where the tables the block names agree
/// on what `to` calls it (`type` only where they are `dependencies` or `exceptions` alone). A
/// name the block gives a value itself (`extend duration = DurationMs / 1000`) is its own, and
/// stays wherever it is written. `None` when nothing is in the other naming.
pub fn rewrite(block: &str, to: Naming) -> Option<(Range<usize>, String)> {
    let named = tables_named(block);
    let of: Vec<&str> = named.iter().map(String::as_str).collect();
    let tokens = name_tokens(block);
    let own: Vec<String> = tokens.iter().filter(|n| n.assigned).map(|n| n.name.clone()).collect();
    let edits: Vec<(Range<usize>, &str)> = tokens
        .into_iter()
        .filter(|n| !n.called && !own.contains(&n.name))
        .filter_map(|n| Some((n.range, table_in(&n.name, to).or_else(|| column_in(&n.name, &of, to))?)))
        .collect();
    let (first, last) = (edits.first()?.0.start, edits.last()?.0.end);
    let mut text = String::new();
    let mut at = first;
    for (r, name) in edits {
        text.push_str(&block[at..r.start]);
        text.push_str(name);
        at = r.end;
    }
    Some((first..last, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    /// The tables and their columns of recorded metadata.
    fn recorded(file: &str) -> HashMap<String, HashSet<String>> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs").join(file);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let name = |e: &serde_json::Value| e["name"].as_str().unwrap().to_string();
        v["tables"].as_array().unwrap().iter().map(|t| (name(t), t["columns"].as_array().unwrap().iter().map(name).collect())).collect()
    }

    /// Every name of the mapping is a table or column of its side in the metadata A1 recorded:
    /// the classic ones of the App Insights resource, the workspace's of the workspace.
    #[test]
    fn every_name_is_in_the_recorded_metadata() {
        let (ai, la) = (recorded("meta-ai.json"), recorded("meta-la-cut.json"));
        for t in TABLES {
            let (classic, workspace) = t.names;
            let (Some(ai_cols), Some(la_cols)) = (ai.get(classic), la.get(workspace)) else { panic!("{classic} or {workspace} is not recorded") };
            for (c, w) in t.pairs() {
                assert!(ai_cols.contains(c), "{classic}.{c}");
                assert!(la_cols.contains(w), "{workspace}.{w}");
            }
            // Each name maps one way only in its table.
            let mut seen = (HashSet::new(), HashSet::new());
            assert!(t.pairs().all(|(c, w)| seen.0.insert(c) && seen.1.insert(w)), "{classic}");
        }
        assert_eq!(TABLES.len(), 10);
    }

    #[test]
    fn tables_and_columns_in_the_other_naming() {
        assert_eq!(table_in("requests", Naming::Workspace), Some("AppRequests"));
        assert_eq!(table_in("AppRequests", Naming::Classic), Some("requests"));
        assert_eq!(table_in("AppRequests", Naming::Workspace), None, "already the workspace's");
        assert_eq!(table_in("Heartbeat", Naming::Workspace), None);
        assert_eq!(column_in("timestamp", &[], Naming::Workspace), Some("TimeGenerated"));
        assert_eq!(column_in("customDimensions", &["requests"], Naming::Workspace), Some("Properties"));
        // Per table where the tables differ; none where the block's tables do not tell.
        assert_eq!(column_in("type", &["dependencies"], Naming::Workspace), Some("DependencyType"));
        assert_eq!(column_in("type", &["AppExceptions"], Naming::Workspace), Some("ExceptionType"));
        assert_eq!(column_in("type", &["dependencies", "exceptions"], Naming::Workspace), None);
        assert_eq!(column_in("type", &[], Naming::Workspace), None);
        assert_eq!(column_in("duration", &["requests", "dependencies"], Naming::Workspace), Some("DurationMs"));
        assert_eq!(column_in("valueSum", &["customMetrics"], Naming::Workspace), Some("Sum"));
        // The other way.
        assert_eq!(column_in("TimeGenerated", &["AppRequests"], Naming::Classic), Some("timestamp"));
        assert_eq!(column_in("ItemCount", &["AppMetrics"], Naming::Classic), Some("valueCount"));
        assert_eq!(column_in("ItemCount", &[], Naming::Classic), None, "itemCount or valueCount");
        assert_eq!(column_in("Type", &["requests"], Naming::Classic), Some("itemType"));
        assert_eq!(column_in("timestamp", &[], Naming::Classic), None, "already classic");
    }

    fn rewritten(block: &str, to: Naming) -> String {
        match rewrite(block, to) {
            Some((r, text)) => format!("{}{text}{}", &block[..r.start], &block[r.end..]),
            None => block.to_string(),
        }
    }

    /// A portal query on a workspace: the table and its columns, per table, by their tokens;
    /// strings, comments, keys of `dynamic` columns and calls stay as they are.
    #[test]
    fn a_block_is_rewritten_to_the_targets_names() {
        let q = "// requests that failed: timestamp, name\nrequests\n| where timestamp > ago(1h) and success == false and name != 'timestamp'\n| extend role = cloud_RoleName, k = customDimensions.name, n = tostring(customDimensions['operation_Id'])\n| summarize count() by bin(timestamp, 5m), resultCode";
        let want = "// requests that failed: timestamp, name\nAppRequests\n| where TimeGenerated > ago(1h) and Success == false and Name != 'timestamp'\n| extend role = AppRoleName, k = Properties.name, n = tostring(Properties['operation_Id'])\n| summarize count() by bin(TimeGenerated, 5m), ResultCode";
        assert_eq!(rewritten(q, Naming::Workspace), want);
        // The edit covers the first name to the last, no more.
        let (r, _) = rewrite(q, Naming::Workspace).unwrap();
        assert_eq!(&q[r.start..r.start + 8], "requests");
        assert!(q[..r.end].ends_with("resultCode"));
        // And back, on an App Insights resource.
        assert_eq!(
            rewritten(want, Naming::Classic).replace("// requests that failed: timestamp, name\n", ""),
            q.replace("// requests that failed: timestamp, name\n", "")
        );
        // A column each table calls differently: by the table the block names.
        assert_eq!(rewritten("dependencies | where type == 'SQL'", Naming::Workspace), "AppDependencies | where DependencyType == 'SQL'");
        assert_eq!(rewritten("exceptions | summarize count() by type", Naming::Workspace), "AppExceptions | summarize count() by ExceptionType");
        assert_eq!(
            rewritten("union dependencies, exceptions | where type != '' and itemType != ''", Naming::Workspace),
            "union AppDependencies, AppExceptions | where type != '' and Type != ''",
            "the two tables call `type` differently"
        );
        // A join's right side, and its `$left.` and `$right.` columns.
        assert_eq!(
            rewritten("requests | join (dependencies) on $left.operation_Id == $right.operation_Id", Naming::Workspace),
            "AppRequests | join (AppDependencies) on $left.OperationId == $right.OperationId"
        );
        assert_eq!(rewritten("['requests'] | take 5", Naming::Workspace), "AppRequests | take 5");
        // A name the block gives a value is its own.
        assert_eq!(
            rewritten("requests | extend duration = duration / 1000 | where duration > 1 and timestamp > ago(1h)", Naming::Workspace),
            "AppRequests | extend duration = duration / 1000 | where duration > 1 and TimeGenerated > ago(1h)"
        );
        assert_eq!(rewritten("let name = 'x';\nrequests | where name == url", Naming::Workspace), "let name = 'x';\nAppRequests | where name == Url");
        assert_eq!(rewrite("AppRequests | take 5", Naming::Workspace), None, "nothing in the other naming");
        assert_eq!(rewrite("print timestamp = 'x'", Naming::Classic), None);
    }
}

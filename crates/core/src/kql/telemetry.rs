//! KQL that Kvero writes itself for the telemetry of Azure Monitor Logs, in the names of the
//! target it goes to (PLAN-APPINSIGHTS section 1): an App Insights resource has the classic
//! names (`requests`, `timestamp`, `operation_Id`), a workspace its own (`AppRequests`,
//! `TimeGenerated`, `OperationId`). Two kinds of it: the query that lists every item of one
//! operation in time order ("Show this operation" on a row of a result), and the starter
//! queries an empty editor offers. Each is literal text; the tests check every name in it
//! against the metadata A1 recorded of each kind of target.

use std::time::SystemTime;

use super::literal::string_literal;
use crate::config::AzureTargetKind;
use crate::driver::{AbsoluteRange, RunRange, TimeRange, UtcTime};

/// A day in seconds: how far either side of a row's own time its operation is looked for.
const DAY: i64 = 24 * 60 * 60;

/// The names the query of an operation uses, in one naming.
struct Names {
    /// The tables an operation's items are in: requests, dependencies, exceptions, traces,
    /// custom events, page views and availability results.
    tables: [&'static str; 7],
    /// The time of an item.
    time: &'static str,
    /// The id of the operation an item belongs to.
    operation: &'static str,
    /// The columns that tell an operation's story, in the order they show: the time, the kind
    /// of item, its name and message, duration, success and result code, a trace's severity, an
    /// exception's type and message, the parent's id and its own, the role that sent it, and
    /// its custom properties.
    story: [Column; 14],
}

/// A column of an operation's story, and what it is in the rows of a table that lacks it.
struct Column {
    name: &'static str,
    /// The value of the column where no table of the union has it, as a KQL literal of its
    /// type; `None` for a column every one of them has. A workspace gets a telemetry table only
    /// with its first item (`AppExceptions` with the first exception), so a column that only
    /// some tables have may be missing from the union altogether, and `project` would fail on
    /// it: such a column goes through `column_ifexists` there. An App Insights resource always
    /// has all its tables, so its columns need none.
    absent: Option<&'static str>,
}

/// A column every table of the union has, or that is always there.
const fn always(name: &'static str) -> Column {
    Column { name, absent: None }
}

/// A column only some tables of a workspace's union have, `absent` where none of them does.
const fn some(name: &'static str, absent: &'static str) -> Column {
    Column { name, absent: Some(absent) }
}

const CLASSIC: Names = Names {
    tables: ["requests", "dependencies", "exceptions", "traces", "customEvents", "pageViews", "availabilityResults"],
    time: "timestamp",
    operation: "operation_Id",
    story: [
        always("timestamp"),
        always("itemType"),
        always("name"),
        always("message"),
        always("duration"),
        always("success"),
        always("resultCode"),
        always("severityLevel"),
        always("type"),
        always("outerMessage"),
        always("operation_ParentId"),
        always("id"),
        always("cloud_RoleName"),
        always("customDimensions"),
    ],
};

const WORKSPACE: Names = Names {
    tables: ["AppRequests", "AppDependencies", "AppExceptions", "AppTraces", "AppEvents", "AppPageViews", "AppAvailabilityResults"],
    time: "TimeGenerated",
    operation: "OperationId",
    story: [
        always("TimeGenerated"),
        always("Type"),
        some("Name", "''"),
        some("Message", "''"),
        some("DurationMs", "real(null)"),
        some("Success", "bool(null)"),
        some("ResultCode", "''"),
        some("SeverityLevel", "int(null)"),
        some("ExceptionType", "''"),
        some("OuterMessage", "''"),
        always("ParentId"),
        some("Id", "''"),
        always("AppRoleName"),
        always("Properties"),
    ],
};

fn names(kind: AzureTargetKind) -> &'static Names {
    match kind {
        AzureTargetKind::App => &CLASSIC,
        AzureTargetKind::Workspace => &WORKSPACE,
    }
}

/// The column that names the operation an item belongs to: `operation_Id` on an App Insights
/// resource, `OperationId` on a workspace.
pub fn operation_column(kind: AzureTargetKind) -> &'static str {
    names(kind).operation
}

/// The column of an item's time: `timestamp` on an App Insights resource, `TimeGenerated` on a
/// workspace.
pub fn time_column(kind: AzureTargetKind) -> &'static str {
    names(kind).time
}

/// Where in time the items of an operation are looked for: a day either side of the row's own
/// time (`row_time`, as the result has it) when it has one; else the range its result was sent
/// with (`result`, the range of the result's run), which is none when its run sent none ("set
/// in query", or a query that filters on its own time); only where the result's run range is
/// not known, the tab's range (`tab`) made absolute at `now`. `None` when there is none: the
/// query then looks through all the data the target keeps, which finds the operation wherever
/// it is. The tab's range does not stand in for a run that sent none, as its rows may be from
/// any time.
pub fn operation_window(row_time: Option<&str>, result: Option<RunRange>, tab: Option<TimeRange>, now: SystemTime) -> Option<AbsoluteRange> {
    if let Some(t) = row_time.and_then(UtcTime::parse_iso) {
        let start = UtcTime(t.0.saturating_sub(DAY)).max(UtcTime::MIN);
        let end = UtcTime(t.0.saturating_add(DAY)).min(UtcTime::MAX);
        return Some(AbsoluteRange { start, end });
    }
    match result {
        Some(run) => run.sent,
        None => tab?.absolute(now),
    }
}

/// The query that lists every telemetry item of operation `id` in time order, in the names of a
/// `kind` target: the telemetry tables together (`union isfuzzy=true`, so a table the target
/// lacks is left out rather than failing the query), within `window` when there is one (written
/// into the query, so the text stands on its own in the history and when copied), the
/// operation's items only, the columns that tell its story, oldest first. The id is a string
/// literal, whatever it holds.
pub fn operation_query(kind: AzureTargetKind, id: &str, window: Option<AbsoluteRange>) -> String {
    let n = names(kind);
    let mut q = format!("union isfuzzy=true {}", n.tables.join(", "));
    if let Some(w) = window {
        q.push_str(&format!("\n| where {} between (datetime({}) .. datetime({}))", n.time, w.start.iso(), w.end.iso()));
    }
    q.push_str(&format!("\n| where {} == {}", n.operation, string_literal(id)));
    let story: Vec<String> = n
        .story
        .iter()
        .map(|c| match c.absent {
            Some(absent) => format!("{0} = column_ifexists('{0}', {absent})", c.name),
            None => c.name.to_string(),
        })
        .collect();
    q.push_str(&format!("\n| project {}", story.join(", ")));
    q.push_str(&format!("\n| order by {} asc", n.time));
    q
}

/// The query that finds the calls of a SQL statement in an application's telemetry, by a piece
/// of its text ([`crate::query_store::fragment`]): which operation sent it, for which signed-in
/// user, from which role, over the last `ago` (`24h`). The SQL SDKs send the statement's text
/// only when they are told to; without it this finds nothing. The piece is a string literal,
/// whatever it holds.
pub fn dependencies_query(kind: AzureTargetKind, piece: &str, ago: &str) -> String {
    let piece = string_literal(piece);
    match kind {
        AzureTargetKind::App => format!(
            "dependencies\n| where timestamp > ago({ago})\n| where type contains \"SQL\" and data contains {piece}\n\
             | summarize calls = count(), avg_ms = avg(duration), max_ms = max(duration), last_call = max(timestamp) \
             by cloud_RoleName, operation_Name, user_AuthenticatedId, target\n| order by max_ms desc"
        ),
        AzureTargetKind::Workspace => format!(
            "AppDependencies\n| where TimeGenerated > ago({ago})\n| where DependencyType contains \"SQL\" and Data contains {piece}\n\
             | summarize calls = count(), avg_ms = avg(DurationMs), max_ms = max(DurationMs), last_call = max(TimeGenerated) \
             by AppRoleName, OperationName, UserAuthenticatedId, Target\n| order by max_ms desc"
        ),
    }
}

/// A query an empty editor offers to start from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Starter {
    /// What the list says it shows.
    pub title: &'static str,
    /// The query, as it goes into the editor. None filters on time: the tab's range applies.
    pub text: &'static str,
    /// The tables it reads: a workspace offers it only when it has them.
    pub tables: &'static [&'static str],
}

/// The starters of an App Insights resource, in its classic names. `success` is a string there
/// (`"True"`, `"False"`), as the metadata says.
const CLASSIC_STARTERS: &[Starter] = &[
    Starter {
        title: "Failed requests by name and result code",
        text: "requests\n| where success == \"False\"\n| summarize failed = count() by name, resultCode\n| order by failed desc",
        tables: &["requests"],
    },
    Starter {
        title: "Slowest requests by name",
        text: "requests\n| summarize calls = count(), p50 = percentile(duration, 50), p95 = percentile(duration, 95), p99 = percentile(duration, 99) by name\n| order by p95 desc",
        tables: &["requests"],
    },
    Starter {
        title: "Exceptions by type and message",
        text: "exceptions\n| summarize count() by type, outerMessage\n| order by count_ desc",
        tables: &["exceptions"],
    },
    Starter {
        title: "Failing dependencies by target, type and result code",
        text: "dependencies\n| where success == \"False\"\n| summarize failed = count() by target, type, resultCode\n| order by failed desc",
        tables: &["dependencies"],
    },
    Starter {
        title: "Requests and failures over time",
        text: "requests\n| summarize total = count(), failed = countif(success == \"False\") by bin(timestamp, 5m)\n| render timechart",
        tables: &["requests"],
    },
    Starter { title: "Traces by severity", text: "traces\n| summarize count() by severityLevel\n| order by severityLevel asc", tables: &["traces"] },
];

/// The starters of a workspace, in its names: the same as an App Insights resource's, and the
/// volume of data each table took in, from the workspace's `Usage`.
const WORKSPACE_STARTERS: &[Starter] = &[
    Starter {
        title: "Failed requests by name and result code",
        text: "AppRequests\n| where Success == false\n| summarize failed = count() by Name, ResultCode\n| order by failed desc",
        tables: &["AppRequests"],
    },
    Starter {
        title: "Slowest requests by name",
        text: "AppRequests\n| summarize calls = count(), p50 = percentile(DurationMs, 50), p95 = percentile(DurationMs, 95), p99 = percentile(DurationMs, 99) by Name\n| order by p95 desc",
        tables: &["AppRequests"],
    },
    Starter {
        title: "Exceptions by type and message",
        text: "AppExceptions\n| summarize count() by ExceptionType, OuterMessage\n| order by count_ desc",
        tables: &["AppExceptions"],
    },
    Starter {
        title: "Failing dependencies by target, type and result code",
        text: "AppDependencies\n| where Success == false\n| summarize failed = count() by Target, DependencyType, ResultCode\n| order by failed desc",
        tables: &["AppDependencies"],
    },
    Starter {
        title: "Requests and failures over time",
        text: "AppRequests\n| summarize total = count(), failed = countif(Success == false) by bin(TimeGenerated, 5m)\n| render timechart",
        tables: &["AppRequests"],
    },
    Starter { title: "Traces by severity", text: "AppTraces\n| summarize count() by SeverityLevel\n| order by SeverityLevel asc", tables: &["AppTraces"] },
    Starter { title: "Data volume by table", text: "Usage\n| summarize MB = sum(Quantity) by DataType\n| order by MB desc", tables: &["Usage"] },
];

/// Every starter of a `kind` target, in the order the list shows them.
pub fn starters(kind: AzureTargetKind) -> &'static [Starter] {
    match kind {
        AzureTargetKind::App => CLASSIC_STARTERS,
        AzureTargetKind::Workspace => WORKSPACE_STARTERS,
    }
}

/// The starters a tab on a `kind` target offers: on an App Insights resource all of them, as its
/// tables are always the same; on a workspace those whose tables it has, as `has_table` says
/// (from the schema cache), and all of them while its table list is not loaded (`None`). The
/// list does not wait for the tables, and a workspace that turns out to have no App Insights
/// tables then offers only what it has.
pub fn offered_starters(kind: AzureTargetKind, has_table: Option<&dyn Fn(&str) -> bool>) -> Vec<&'static Starter> {
    let all = starters(kind).iter();
    match (kind, has_table) {
        (AzureTargetKind::Workspace, Some(has)) => all.filter(|s| s.tables.iter().all(|t| has(t))).collect(),
        _ => all.collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::kql::{Catalog, Column, TableColumns, batches, block_shape, blocks, first_table, is_keyword, tokenize};
    use crate::sql::TokenKind;

    /// The tables of a target as A1 recorded its metadata, as completion's catalog sees them.
    struct Fixture(HashMap<String, Vec<Column>>);

    impl Fixture {
        /// `meta-ai.json` (an App Insights resource) or `meta-la-cut.json` (a workspace).
        fn read(file: &str) -> Fixture {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testkit/fixtures/azure-logs").join(file);
            let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            let mut tables = HashMap::new();
            for t in meta["tables"].as_array().unwrap() {
                let cols = t["columns"].as_array().unwrap().iter().map(|c| Column::new(c["name"].as_str().unwrap(), c["type"].as_str()));
                tables.insert(t["name"].as_str().unwrap().to_string(), cols.collect());
            }
            Fixture(tables)
        }

        fn of(kind: AzureTargetKind) -> Fixture {
            Fixture::read(match kind {
                AzureTargetKind::App => "meta-ai.json",
                AzureTargetKind::Workspace => "meta-la-cut.json",
            })
        }

        /// Whether table `table` of the target has column `name`.
        fn has(&self, table: &str, name: &str) -> bool {
            self.0.get(table).is_some_and(|cols| cols.iter().any(|c| c.name == name))
        }
    }

    impl Catalog for Fixture {
        fn columns(&self, name: &str) -> TableColumns {
            match self.0.get(name) {
                Some(cols) => TableColumns::Known(cols.clone()),
                None => TableColumns::NotATable,
            }
        }

        fn table_names(&self) -> Option<Vec<String>> {
            Some(self.0.keys().cloned().collect())
        }
    }

    const KINDS: [AzureTargetKind; 2] = [AzureTargetKind::App, AzureTargetKind::Workspace];

    /// `text` is one block, the whole of it, which Run sends as it is; its columns are all known
    /// with their types in `fx`; and every name it writes is a word of KQL's, one of `tables`,
    /// a column of one of them, or a column the text itself makes (`failed = count()`, and the
    /// `count_` that `count()` makes).
    fn check(text: &str, fx: &Fixture, tables: &[&str]) {
        assert_eq!(blocks(text), vec![(0..text.len())], "one block: {text}");
        assert_eq!(batches(text).len(), 1, "{text}");
        let shape = block_shape(text, fx);
        assert!(shape.exact, "the shape is exact: {text}");
        assert!(!shape.columns.is_empty(), "{text}");
        for c in &shape.columns {
            assert!(c.ty.is_some(), "column {} of {text} has a type", c.name);
        }
        let made: HashSet<&str> = shape.columns.iter().map(|c| c.name.as_str()).collect();
        for t in tokenize(text).iter().filter(|t| t.kind == TokenKind::Word) {
            let w = t.text(text);
            let rest = text[t.end..].trim_start();
            let alias = rest.starts_with('=') && !rest.starts_with("==") && !rest.starts_with("=~");
            let known = is_keyword(w) || tables.contains(&w) || tables.iter().any(|tb| fx.has(tb, w)) || alias || made.contains(w);
            assert!(known, "{w:?} in {text} is no column of {tables:?}");
        }
    }

    /// The check above is no formality: a name the target does not have fails it, in a
    /// filter, a key or a projection, and so does a second block.
    #[test]
    fn the_check_catches_a_wrong_name() {
        let fx = Fixture::of(AzureTargetKind::App);
        for bad in [
            "requests\n| summarize count() by nme",
            "requests\n| where sucess == \"False\"\n| count",
            "requests\n| project timestamp, Name",
            "requests\n| take 1\n\ntraces\n| take 1",
        ] {
            assert!(std::panic::catch_unwind(|| check(bad, &fx, &["requests", "traces"])).is_err(), "{bad}");
        }
    }

    /// The query of an operation, in either naming: one block, every name of it a column of one
    /// of the tables it unions, the id a string literal, the window written in.
    #[test]
    fn the_query_of_an_operation_names_what_the_target_has() {
        let window = AbsoluteRange { start: UtcTime::parse_iso("2026-12-02T10:00:00Z").unwrap(), end: UtcTime::parse_iso("2026-12-04T10:00:00Z").unwrap() };
        for kind in KINDS {
            let fx = Fixture::of(kind);
            let n = names(kind);
            for t in n.tables {
                assert!(fx.0.contains_key(t), "{t} is a table of the {kind:?} target");
                assert!(fx.has(t, n.time) && fx.has(t, n.operation), "{t} has the time and the operation");
            }
            for c in &n.story {
                assert!(n.tables.iter().any(|t| fx.has(t, c.name)), "{} is a column of a table of the union ({kind:?})", c.name);
                // On a workspace, exactly the columns that some tables lack go through
                // `column_ifexists`; an App Insights resource has all its tables.
                let everywhere = n.tables.iter().all(|t| fx.has(t, c.name));
                if kind == AzureTargetKind::Workspace {
                    assert_eq!(c.absent.is_none(), everywhere, "{} is guarded where it may be missing", c.name);
                } else {
                    assert!(c.absent.is_none(), "{} needs no guard on an App Insights resource", c.name);
                }
            }
            let story: Vec<&str> = n.story.iter().map(|c| c.name).collect();
            for w in [Some(window), None] {
                let q = operation_query(kind, "4bf92f3577b34da6a3ce929d0e0e4736", w);
                check(&q, &fx, &n.tables);
                let shape = block_shape(&q, &fx);
                let cols: Vec<&str> = shape.columns.iter().map(|c| c.name.as_str()).collect();
                assert_eq!(cols, story, "{q}");
            }
        }
    }

    #[test]
    fn the_query_of_an_operation_as_written() {
        let window = AbsoluteRange { start: UtcTime::parse_iso("2026-12-02T10:00:03Z").unwrap(), end: UtcTime::parse_iso("2026-12-04T10:00:03Z").unwrap() };
        assert_eq!(
            operation_query(AzureTargetKind::App, "abc", Some(window)),
            "union isfuzzy=true requests, dependencies, exceptions, traces, customEvents, pageViews, availabilityResults\n\
             | where timestamp between (datetime(2026-12-02T10:00:03Z) .. datetime(2026-12-04T10:00:03Z))\n\
             | where operation_Id == 'abc'\n\
             | project timestamp, itemType, name, message, duration, success, resultCode, severityLevel, type, outerMessage, operation_ParentId, id, cloud_RoleName, customDimensions\n\
             | order by timestamp asc"
        );
        assert_eq!(
            operation_query(AzureTargetKind::Workspace, "abc", None),
            "union isfuzzy=true AppRequests, AppDependencies, AppExceptions, AppTraces, AppEvents, AppPageViews, AppAvailabilityResults\n\
             | where OperationId == 'abc'\n\
             | project TimeGenerated, Type, Name = column_ifexists('Name', ''), Message = column_ifexists('Message', ''), \
             DurationMs = column_ifexists('DurationMs', real(null)), Success = column_ifexists('Success', bool(null)), \
             ResultCode = column_ifexists('ResultCode', ''), SeverityLevel = column_ifexists('SeverityLevel', int(null)), \
             ExceptionType = column_ifexists('ExceptionType', ''), OuterMessage = column_ifexists('OuterMessage', ''), ParentId, \
             Id = column_ifexists('Id', ''), AppRoleName, Properties\n\
             | order by TimeGenerated asc"
        );
        assert_eq!((operation_column(AzureTargetKind::App), time_column(AzureTargetKind::App)), ("operation_Id", "timestamp"));
        assert_eq!((operation_column(AzureTargetKind::Workspace), time_column(AzureTargetKind::Workspace)), ("OperationId", "TimeGenerated"));
    }

    /// An id is a string literal whatever it holds: a quote, a backslash, a line break or a
    /// `//` do not end it, nor make the query two blocks, nor a comment of the rest.
    #[test]
    fn an_id_is_quoted() {
        for id in ["it's", "a\\b", "x\n\ny", "a // b", "' | take 1 | where '' == '"] {
            for kind in KINDS {
                let q = operation_query(kind, id, None);
                assert_eq!(blocks(&q), vec![(0..q.len())], "{q}");
                let toks = tokenize(&q);
                let lit = toks.iter().find(|t| t.kind == TokenKind::String).expect("the id's literal");
                let s = crate::kql::literal::StringToken::parse(lit.text(&q)).unwrap();
                assert_eq!(s.value(), id);
                // The id is the one string before the `project`, whose `column_ifexists` names
                // are strings of their own.
                let project = q.find("\n| project").expect("a project");
                assert_eq!(toks.iter().filter(|t| t.kind == TokenKind::String && t.start < project).count(), 1, "{q}");
                assert!(q.ends_with(&format!("\n| order by {} asc", time_column(kind))), "{q}");
            }
        }
        assert!(operation_query(AzureTargetKind::App, "o'b", None).contains("| where operation_Id == 'o\\'b'\n"));
    }

    /// The window: a day either side of the row's time, else the range the result was sent
    /// with, which may be none; only without a run range of the result, the tab's range made
    /// absolute now; else none.
    #[test]
    fn the_window_of_an_operation() {
        let at = |s: &str| UtcTime::parse_iso(s).unwrap();
        let range = |a: &str, b: &str| AbsoluteRange { start: at(a), end: at(b) };
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_292_000); // 2026-12-03 10:00 UTC
        let day = TimeRange::Last(Duration::from_secs(86_400));
        let sent = range("2026-12-01T00:00:00Z", "2026-12-02T00:00:00Z");
        let result = RunRange { chosen: day, sent: Some(sent) };
        let hour = TimeRange::Last(Duration::from_secs(3600));

        // The row's time, as Azure writes it, its fraction dropped.
        let w = operation_window(Some("2026-12-03T09:14:03.1253102Z"), Some(result), Some(hour), now);
        assert_eq!(w, Some(range("2026-12-02T09:14:03Z", "2026-12-04T09:14:03Z")));
        // A time that is no time, or none: the result's range.
        assert_eq!(operation_window(Some("yesterday"), Some(result), Some(hour), now), Some(sent));
        assert_eq!(operation_window(None, Some(result), Some(hour), now), Some(sent));
        // A run that sent no range (its query filters on its own time, or "set in query"): none,
        // not the tab's range, which its rows need not be in.
        let own = RunRange { chosen: day, sent: None };
        assert_eq!(operation_window(None, Some(own), Some(hour), now), None);
        assert_eq!(operation_window(None, Some(RunRange { chosen: TimeRange::Query, sent: None }), Some(hour), now), None);
        // A result whose run range is not known: the tab's, made absolute now.
        assert_eq!(operation_window(None, None, Some(hour), now), Some(range("2026-12-03T09:00:00Z", "2026-12-03T10:00:00Z")));
        let fixed = range("2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
        assert_eq!(operation_window(None, None, Some(TimeRange::Between(fixed)), now), Some(fixed));
        // None at all.
        assert_eq!(operation_window(None, None, Some(TimeRange::Query), now), None);
        assert_eq!(operation_window(None, None, None, now), None);
        // At the ends of time, the window stays within the years a range can have.
        let w = operation_window(Some("0001-01-01T10:00:00Z"), None, None, now).unwrap();
        assert_eq!(w.start, UtcTime::MIN);
    }

    /// Every starter of either naming is one block whose names the target has, reading the
    /// one table it says it reads; none filters on time; the two lists offer the same queries
    /// in the same order, and a workspace one more.
    #[test]
    fn starters_name_what_the_target_has() {
        for kind in KINDS {
            let fx = Fixture::of(kind);
            for s in starters(kind) {
                assert_eq!(s.tables.len(), 1, "{}", s.title);
                assert_eq!(first_table(s.text).as_deref(), Some(s.tables[0]), "{}", s.text);
                check(s.text, &fx, s.tables);
                assert!(!s.text.contains(time_column(kind)) || s.text.contains(&format!("bin({}", time_column(kind))), "no filter on time: {}", s.text);
                assert!(!s.text.contains("ago("), "{}", s.text);
            }
        }
        let titles = |k| starters(k).iter().map(|s| s.title).collect::<Vec<_>>();
        let (app, ws) = (titles(AzureTargetKind::App), titles(AzureTargetKind::Workspace));
        assert_eq!(app[..], ws[..app.len()]);
        assert_eq!(ws[app.len()..], ["Data volume by table"]);
    }

    /// An App Insights resource offers every starter; a workspace those whose table it has, and
    /// every one while its tables are not known.
    /// The search for a statement's calls names what each kind of target has, its piece is a
    /// literal whatever it holds, and it filters on its own time, so the tab's range is not sent.
    #[test]
    fn the_calls_of_a_statement_name_what_the_target_has() {
        for kind in KINDS {
            let fx = Fixture::of(kind);
            let table = match kind {
                AzureTargetKind::App => "dependencies",
                AzureTargetKind::Workspace => "AppDependencies",
            };
            for piece in ["FROM dbo.orders WHERE id =", "it's", "a\\b | take 1"] {
                let q = dependencies_query(kind, piece, "7d");
                check(&q, &fx, &[table]);
                assert!(q.contains(&string_literal(piece)), "{q}");
                assert!(q.contains(&format!("{} > ago(7d)", time_column(kind))), "{q}");
            }
        }
    }

    #[test]
    fn a_workspace_offers_what_it_has() {
        let titles = |v: Vec<&Starter>| v.into_iter().map(|s| s.title).collect::<Vec<_>>();
        assert_eq!(offered_starters(AzureTargetKind::App, None).len(), 6);
        let none = |_: &str| false;
        assert_eq!(offered_starters(AzureTargetKind::App, Some(&none)).len(), 6, "an App Insights resource has its tables");
        assert_eq!(offered_starters(AzureTargetKind::Workspace, None).len(), 7);
        let usage_only = |t: &str| t == "Usage";
        assert_eq!(titles(offered_starters(AzureTargetKind::Workspace, Some(&usage_only))), ["Data volume by table"]);
        let fx = Fixture::of(AzureTargetKind::Workspace);
        let has = |t: &str| fx.0.contains_key(t);
        assert_eq!(offered_starters(AzureTargetKind::Workspace, Some(&has)).len(), 7);
        let no_traces = |t: &str| t != "AppTraces";
        assert!(!titles(offered_starters(AzureTargetKind::Workspace, Some(&no_traces))).contains(&"Traces by severity"));
    }
}

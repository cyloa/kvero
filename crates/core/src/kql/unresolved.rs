//! A name the server could not resolve, in the block that ran (PLAN-APPINSIGHTS section 6,
//! "Errors in place"). A semantic error (400 `SemanticError`, `SEM0100`) gives no position, but
//! its message quotes the name and often the operator it was in: "'where' operator: Failed to
//! resolve column or scalar expression named 'X'" (A1), "… table or column expression named
//! 'X'" for a table that is not there. This module reads that message ([`unresolved`]), finds
//! the name in the block ([`place`]), and what the user may have meant ([`help`]): a name of the
//! target's that differs in case only, or by a small edit, among the columns the query has at
//! that place (completion's reading of the pipes, [`super::complete()`]) or the target's tables;
//! or, for a name of App Insights' other naming, what this target calls it
//! ([`super::classic`]), with the block rewritten to this target's names.
//!
//! The MCP client's answer reads the same name ([`unresolved_name`]), and nothing more.

use std::ops::Range;

use super::classic::{self, Naming};
use super::complete::{Want, complete};
use super::lexer::tokenize;
use super::shape::Catalog;
use crate::sql::{Token, TokenKind};

/// What a semantic error says it could not resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unresolved<'m> {
    /// The name, as the message quotes it.
    pub name: &'m str,
    /// The operator the message says it was in (`where`), if it says.
    pub operator: Option<&'m str>,
    /// What the server looked for: a table, a column (or a scalar), or either.
    pub table: bool,
    pub column: bool,
}

/// The name a semantic error's message quotes after `named '`: the operator it quotes first is
/// not the name.
pub fn unresolved_name(message: &str) -> Option<&str> {
    let (_, rest) = message.split_once("named '")?;
    rest.split('\'').next().filter(|n| !n.is_empty())
}

/// What a semantic error's `message` says could not be resolved: "'where' operator: Failed to
/// resolve column or scalar expression named 'X'", with or without what the app put before it
/// ("Semantic error: "). `None` for a message that quotes no name so.
pub fn unresolved(message: &str) -> Option<Unresolved<'_>> {
    let name = unresolved_name(message)?;
    let head = &message[..message.find("named '")?];
    let what = head.rsplit_once("resolve ").map_or("", |(_, w)| w);
    let operator = head.find("' operator:").and_then(|end| {
        let start = head[..end].rfind('\'')? + 1;
        Some(&head[start..end]).filter(|o| !o.is_empty())
    });
    let table = what.contains("table");
    let column = what.contains("column") || what.contains("scalar");
    Some(Unresolved { name, operator, table: table || !column, column: column || !table })
}

/// The significant tokens of `block` that write `name` as a name, in order, by their indexes:
/// as [`classic::name_tokens`] reads names, so never in a string or a comment, nor a key of a
/// `dynamic` column (`$left.` and `$right.` are a side's columns).
fn occurrences(block: &str, name: &str) -> Vec<usize> {
    classic::name_tokens(block).into_iter().filter(|n| n.name == name).map(|n| n.index).collect()
}

/// The significant tokens of each pipe segment whose operator is `operator`, by their indexes
/// (from the `|` to before the next `|` or `;` at its depth, or the bracket that closes it):
/// the segments of a query inside brackets (`join (T | where …)`) too.
fn segments(block: &str, toks: &[Token], operator: &str) -> Vec<Range<usize>> {
    let opens = |t: &Token| t.kind == TokenKind::OpenParen || (t.kind == TokenKind::Operator && matches!(t.text(block), "[" | "{"));
    let closes = |t: &Token| t.kind == TokenKind::CloseParen || (t.kind == TokenKind::Operator && matches!(t.text(block), "]" | "}"));
    let mut depth = vec![0usize; toks.len()];
    let mut d = 0usize;
    for (i, t) in toks.iter().enumerate() {
        if closes(t) {
            d = d.saturating_sub(1);
        }
        depth[i] = d;
        if opens(t) {
            d += 1;
        }
    }
    let mut out = Vec::new();
    for (p, t) in toks.iter().enumerate() {
        if !(t.kind == TokenKind::Operator && t.text(block) == "|") || toks.get(p + 1).is_none_or(|o| o.text(block) != operator) {
            continue;
        }
        let end = (p + 1..toks.len())
            .find(|&q| depth[q] < depth[p] || (depth[q] == depth[p] && (toks[q].text(block) == "|" || toks[q].kind == TokenKind::Delimiter)))
            .unwrap_or(toks.len());
        out.push(p..end);
    }
    out
}

/// Where in `block` the name `u` names stands, by its bytes: its first occurrence inside the
/// operator the message names, where that can be found, else its first occurrence as a name.
pub fn place(block: &str, u: &Unresolved) -> Option<Range<usize>> {
    let toks: Vec<Token> = tokenize(block).into_iter().filter(|t| !t.kind.is_trivia()).collect();
    let all = occurrences(block, u.name);
    let inside = u.operator.and_then(|op| segments(block, &toks, op).into_iter().find_map(|s| all.iter().copied().find(|i| s.contains(i))));
    let i = inside.or_else(|| all.first().copied())?;
    Some(toks[i].start..toks[i].end)
}

/// What the app can tell about a name the server could not resolve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hint {
    /// A name of the target's that differs from it in case only (KQL's names are case
    /// sensitive: `timegenerated`), else by a small edit, and is the only one that close.
    DidYouMean(String),
    /// The name is the other naming's (App Insights' classic names on a workspace, or the
    /// reverse): this target, of `naming`, calls it `name`.
    Called { name: String, naming: Naming },
}

impl Hint {
    /// The hint as one line for the user, about `unresolved`.
    pub fn line(&self, unresolved: &str) -> String {
        match self {
            Hint::DidYouMean(name) => format!("Did you mean {name}?"),
            Hint::Called { name, naming: Naming::Workspace } => {
                format!("{unresolved} is App Insights' classic name: this workspace calls it {name}.")
            }
            Hint::Called { name, naming: Naming::Classic } => {
                format!("{unresolved} is a Log Analytics workspace's name: this App Insights resource calls it {name}.")
            }
        }
    }
}

/// What a semantic error says of the block that ran, with the target at hand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Help {
    /// The name, as the message quotes it.
    pub name: String,
    /// Where it stands in the block, by its bytes.
    pub place: Option<Range<usize>>,
    pub hint: Option<Hint>,
    /// For a name of the other naming: the bytes of the block to replace, and what with, to
    /// write it in the target's names ([`classic::rewrite`]).
    pub rewrite: Option<(Range<usize>, String)>,
}

/// What `message`, a semantic error's, says of `block`, the block that ran, on a target whose
/// tables `catalog` knows and whose names are `naming`'s (`None`: not known). `None` when the
/// message quotes no name.
pub fn help(block: &str, message: &str, catalog: &dyn Catalog, naming: Option<Naming>) -> Option<Help> {
    let u = unresolved(message)?;
    let place = place(block, &u);
    // What fits where the name stands, as completion reads it there: from before a bracketed
    // name, from the end of a word (which is the name being typed).
    let want = place.as_ref().map(|r| {
        let cursor = if block[r.clone()].starts_with('[') { r.start } else { r.end };
        complete(block, cursor, catalog)
    });
    let tables = || catalog.table_names().unwrap_or_default();
    let (mut candidates, columns): (Vec<String>, Vec<super::Column>) = match want.as_ref().map(|c| &c.want) {
        Some(Want::Sources { .. }) => (tables(), Vec::new()),
        Some(Want::Columns { columns, .. }) => (columns.iter().map(|c| c.name.clone()).collect(), columns.clone()),
        _ if u.table => (tables(), Vec::new()),
        _ => (Vec::new(), Vec::new()),
    };
    candidates.extend(want.iter().flat_map(|c| c.lets.iter().cloned()));
    let at_source = matches!(want.as_ref().map(|c| &c.want), Some(Want::Sources { .. })) || (want.is_none() && u.table);
    let hint = naming
        .and_then(|naming| called(block, u.name, at_source, &columns, catalog, naming).map(|name| Hint::Called { name: name.to_string(), naming }))
        .or_else(|| did_you_mean(u.name, &candidates).map(|c| Hint::DidYouMean(c.to_string())));
    let rewrite = match (&hint, naming) {
        (Some(Hint::Called { .. }), Some(naming)) => classic::rewrite(block, naming),
        _ => None,
    };
    Some(Help { name: u.name.to_string(), place, hint, rewrite })
}

/// What a target of `naming` calls `name` when it is the other naming's: a table where a table
/// goes (`at_source`), else a column of the tables the columns at that place come from (or
/// those the block names, while those columns are not known). A name the target does not have
/// as far as the catalog knows is no answer.
fn called(block: &str, name: &str, at_source: bool, columns: &[super::Column], catalog: &dyn Catalog, naming: Naming) -> Option<&'static str> {
    if (at_source || columns.is_empty())
        && let Some(t) = classic::table_in(name, naming)
    {
        return catalog.table_names().is_none_or(|names| names.iter().any(|n| n == t)).then_some(t);
    }
    if at_source {
        return None;
    }
    let mut from: Vec<&str> = columns.iter().filter_map(|c| c.table.as_deref()).collect();
    from.dedup();
    let named = classic::tables_named(block);
    if from.is_empty() {
        from = named.iter().map(String::as_str).collect();
    }
    let c = classic::column_in(name, &from, naming)?;
    (columns.is_empty() || columns.iter().any(|k| k.name == c)).then_some(c)
}

/// The one of `candidates` that `name` is a slip of: the only one that differs in case alone,
/// else the only one at the least edit distance (a letter added, dropped, changed or two
/// swapped, case aside) if that is small for the name's length. None when two are as close.
fn did_you_mean<'c>(name: &str, candidates: &'c [String]) -> Option<&'c str> {
    let lower = name.to_lowercase();
    let mut others: Vec<&str> = candidates.iter().map(String::as_str).filter(|c| *c != name).collect();
    others.sort_unstable();
    others.dedup();
    let case: Vec<&str> = others.iter().copied().filter(|c| c.to_lowercase() == lower).collect();
    match case[..] {
        [one] => return Some(one),
        [] => {}
        _ => return None,
    }
    let most = match name.chars().count() {
        0..=3 => return None,
        4..=6 => 1,
        7..=10 => 2,
        _ => 3,
    };
    let mut best: Option<(usize, &str)> = None;
    let mut tied = false;
    for c in others {
        let d = distance(&lower, &c.to_lowercase());
        match best {
            Some((b, _)) if d == b => tied = true,
            Some((b, _)) if d > b => {}
            _ => {
                best = Some((d, c));
                tied = false;
            }
        }
    }
    best.filter(|(d, _)| *d <= most && !tied).map(|(_, c)| c)
}

/// The edit distance of `a` and `b` in characters, a swap of two neighbours counted as one edit.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in rows[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (rows[i - 1][j] + 1).min(rows[i][j - 1] + 1).min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = d;
        }
    }
    rows[a.len()][b.len()]
}

#[cfg(test)]
mod tests {
    use super::super::shape::{Column, TableColumns};
    use super::*;

    const SEM: &str = "Semantic error: 'where' operator: Failed to resolve column or scalar expression named 'NoSuchColumn'";

    /// A workspace's tables, with a part of their columns; `Loading`'s are not here yet.
    struct Workspace;

    impl Catalog for Workspace {
        fn columns(&self, name: &str) -> TableColumns {
            let cols: &[&str] = match name {
                "AppRequests" => &["TimeGenerated", "Name", "DurationMs", "Success", "Properties", "OperationId", "ResultCode"],
                "AppDependencies" => &["TimeGenerated", "Name", "Target", "DependencyType", "DurationMs", "OperationId"],
                "AppExceptions" => &["TimeGenerated", "ExceptionType", "OperationId"],
                "Loading" => return TableColumns::Pending,
                _ => return TableColumns::NotATable,
            };
            TableColumns::Known(cols.iter().map(|n| Column::new(*n, Some("string"))).collect())
        }

        fn table_names(&self) -> Option<Vec<String>> {
            Some(["AppRequests", "AppDependencies", "AppExceptions", "Loading"].map(String::from).to_vec())
        }
    }

    /// An App Insights resource's tables, by their classic names.
    struct Classic;

    impl Catalog for Classic {
        fn columns(&self, name: &str) -> TableColumns {
            match name {
                "requests" => TableColumns::Known(["timestamp", "name", "duration", "operation_Id"].iter().map(|n| Column::new(*n, None)).collect()),
                _ => TableColumns::NotATable,
            }
        }

        fn table_names(&self) -> Option<Vec<String>> {
            Some(vec!["requests".into()])
        }
    }

    #[test]
    fn the_message_says_the_name_and_the_operator() {
        let u = unresolved(SEM).unwrap();
        assert_eq!((u.name, u.operator, u.table, u.column), ("NoSuchColumn", Some("where"), false, true));
        let u = unresolved("'take' operator: Failed to resolve table or column expression named 'requests'").unwrap();
        assert_eq!((u.name, u.operator, u.table, u.column), ("requests", Some("take"), true, true));
        let u = unresolved("Failed to resolve table expression named 'Okta_CL'").unwrap();
        assert_eq!((u.name, u.operator, u.table, u.column), ("Okta_CL", None, true, false));
        let u = unresolved("'project-away' operator: Failed to resolve scalar expression named 'x'").unwrap();
        assert_eq!(u.operator, Some("project-away"));
        assert_eq!(unresolved("Syntax error: Query could not be parsed at 'by' on line [1,19]"), None);
        assert_eq!(unresolved_name("named ''"), None);
    }

    fn placed<'b>(block: &'b str, message: &str) -> Option<&'b str> {
        place(block, &unresolved(message).unwrap()).map(|r| &block[r])
    }

    /// The name in the operator the message names, else the first occurrence as a name; never
    /// in a string, a comment or a key of a `dynamic` column.
    #[test]
    fn the_name_is_placed_in_its_operator() {
        let block = "// NoSuchColumn is not here\nAppRequests\n| extend s = 'NoSuchColumn', k = Properties.NoSuchColumn\n| project NoSuchColumn\n| where NoSuchColumn > 1";
        let r = place(block, &unresolved(SEM).unwrap()).unwrap();
        assert_eq!(&block[r.clone()], "NoSuchColumn");
        assert_eq!(r.start, block.rfind("NoSuchColumn").unwrap(), "the one in the where, not the project's");
        // Without the operator's segment: the first occurrence as a name.
        let other = "'summarize' operator: Failed to resolve column or scalar expression named 'NoSuchColumn'";
        let r = place(block, &unresolved(other).unwrap()).unwrap();
        assert_eq!(r.start, block.find("| project NoSuchColumn").unwrap() + 10);
        // A bracketed name, and one in a join's inner query.
        let block = "AppRequests | where ['My Col'] > 1";
        assert_eq!(placed(block, "'where' operator: Failed to resolve column or scalar expression named 'My Col'"), Some("['My Col']"));
        let block = "AppRequests | where x == 1 | join (AppDependencies | where x > 2) on OperationId";
        let r = place(block, &unresolved("'where' operator: Failed to resolve scalar expression named 'x'").unwrap()).unwrap();
        assert_eq!(r.start, block.find("x ==").unwrap(), "the first where's, which comes first");
        // A table, named by the operator after it.
        let block = "requests\n| where timestamp > ago(1h)\n| take 10";
        let r = place(block, &unresolved("'take' operator: Failed to resolve table or column expression named 'requests'").unwrap()).unwrap();
        assert_eq!(r, 0..8);
        // Nowhere to be found: no place.
        assert_eq!(placed("AppRequests | take 1 // NoSuchColumn", SEM), None);
        assert_eq!(placed("AppRequests | where Properties.NoSuchColumn > 1", SEM), None);
        let block = "AppRequests | where Properties['NoSuchColumn'] == 1 or ['NoSuchColumn'] > 1";
        assert_eq!(place(block, &unresolved(SEM).unwrap()).map(|r| r.start), block.find("['NoSuchColumn'] >"), "not the key it indexes by");
        assert_eq!(placed("A | join B on $left.NoSuchColumn == $right.Id", SEM), Some("NoSuchColumn"));
    }

    fn hint(block: &str, message: &str, catalog: &dyn Catalog, naming: Option<Naming>) -> Option<Hint> {
        help(block, message, catalog, naming).unwrap().hint
    }

    fn sem(name: &str, op: &str) -> String {
        format!("Semantic error: '{op}' operator: Failed to resolve column or scalar expression named '{name}'")
    }

    /// A column that differs in case only comes first, then a small edit, among the columns the
    /// query has at that place; a table among the target's tables. Nothing without a clear
    /// candidate.
    #[test]
    fn did_you_mean_among_the_columns_at_that_place() {
        let ws = Some(Naming::Workspace);
        let dym = |n: &str| Some(Hint::DidYouMean(n.to_string()));
        assert_eq!(hint("AppRequests | where timegenerated > ago(1h)", &sem("timegenerated", "where"), &Workspace, ws), dym("TimeGenerated"));
        assert_eq!(hint("AppRequests | where TimeGenrated > ago(1h)", &sem("TimeGenrated", "where"), &Workspace, ws), dym("TimeGenerated"));
        assert_eq!(hint("AppRequests | where DuratoinMs > 1", &sem("DuratoinMs", "where"), &Workspace, ws), dym("DurationMs"));
        // The columns at that place: after a project, only those it kept.
        assert_eq!(hint("AppRequests | project Name | where Sucess", &sem("Sucess", "where"), &Workspace, ws), None);
        assert_eq!(hint("AppRequests | project Name, n = 1 | where nme == ''", &sem("nme", "where"), &Workspace, ws), None, "too short");
        assert_eq!(hint("AppRequests | project Names = Name | where names == ''", &sem("names", "where"), &Workspace, ws), dym("Names"));
        // A table where a table goes.
        let table = "Semantic error: 'take' operator: Failed to resolve table or column expression named 'AppRequest'";
        assert_eq!(hint("AppRequest | take 5", table, &Workspace, ws), dym("AppRequests"));
        // Nothing close, or two as close.
        assert_eq!(hint("AppRequests | where Zebra > 1", &sem("Zebra", "where"), &Workspace, ws), None);
        assert_eq!(hint("AppRequests | extend Abcd = 1, Abce = 2 | where Abcf > 1", &sem("Abcf", "where"), &Workspace, ws), None);
    }

    /// A classic name on a workspace (and the reverse): what this target calls it, and the
    /// block in this target's names.
    #[test]
    fn a_name_of_the_other_naming() {
        let ws = Some(Naming::Workspace);
        let called = |n: &str, naming| Some(Hint::Called { name: n.to_string(), naming });
        let table = "Semantic error: 'where' operator: Failed to resolve table or column expression named 'requests'";
        let block = "requests\n| where timestamp > ago(1h) and success == false";
        let h = help(block, table, &Workspace, ws).unwrap();
        assert_eq!((h.place, h.hint.clone()), (Some(0..8), called("AppRequests", Naming::Workspace)));
        assert_eq!(h.hint.unwrap().line("requests"), "requests is App Insights' classic name: this workspace calls it AppRequests.");
        let (r, text) = h.rewrite.unwrap();
        assert_eq!(format!("{}{text}{}", &block[..r.start], &block[r.end..]), "AppRequests\n| where TimeGenerated > ago(1h) and Success == false");
        // A column, by the table its columns come from at that place.
        assert_eq!(hint("AppRequests | where timestamp > ago(1h)", &sem("timestamp", "where"), &Workspace, ws), called("TimeGenerated", Naming::Workspace));
        assert_eq!(hint("AppDependencies | where type == 'SQL'", &sem("type", "where"), &Workspace, ws), called("DependencyType", Naming::Workspace));
        assert_eq!(hint("AppExceptions | summarize count() by type", &sem("type", "summarize"), &Workspace, ws), called("ExceptionType", Naming::Workspace));
        // Its columns not loaded yet: by the tables the block names.
        assert_eq!(hint("Loading | where timestamp > ago(1h)", &sem("timestamp", "where"), &Workspace, ws), called("TimeGenerated", Naming::Workspace));
        // A case slip that is also a classic name: the classic name, which offers the rewrite.
        let h = help("AppRequests | where name == 'x'", &sem("name", "where"), &Workspace, ws).unwrap();
        assert_eq!(h.hint, called("Name", Naming::Workspace));
        assert!(h.rewrite.is_some());
        // Without the naming of the target, a case slip is still one.
        assert_eq!(hint("AppRequests | where name == 'x'", &sem("name", "where"), &Workspace, None), Some(Hint::DidYouMean("Name".into())));
        // On an App Insights resource, the workspace's names.
        let ai = Some(Naming::Classic);
        let table = "Semantic error: 'take' operator: Failed to resolve table or column expression named 'AppRequests'";
        let h = help("AppRequests | where TimeGenerated > ago(1h) | take 5", table, &Classic, ai).unwrap();
        assert_eq!(h.hint, called("requests", Naming::Classic));
        assert_eq!(h.hint.unwrap().line("AppRequests"), "AppRequests is a Log Analytics workspace's name: this App Insights resource calls it requests.");
        assert_eq!(h.rewrite.map(|(_, t)| t).as_deref(), Some("requests | where timestamp"));
        assert_eq!(hint("requests | where TimeGenerated > ago(1h)", &sem("TimeGenerated", "where"), &Classic, ai), called("timestamp", Naming::Classic));
        // A table this workspace does not have: not "called" so; a column it has not either.
        assert_eq!(hint("traces | take 5", "Failed to resolve table expression named 'traces'", &Workspace, ws), None);
        assert_eq!(hint("AppRequests | where target == ''", &sem("target", "where"), &Workspace, ws), None);
    }
}

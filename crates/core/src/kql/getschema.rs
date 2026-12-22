//! The query that checks a KQL block without running it (PLAN-APPINSIGHTS section 6, "Check"):
//! the block with `| getschema` after its tabular statement. `getschema` reads no data and
//! gives the columns the query would return, or the syntax and semantic errors running it
//! would give, so the Azure Monitor Logs driver's `check` (and the MCP `check_sql`) sends this
//! instead of the block.
//!
//! It is built from the block's tokens, never by pasting text on the end: a `//` comment at the
//! end would swallow it, a `;` would make it a statement of its own, and a `render` must stay
//! the last operator. A block that would run something in full before the `getschema` (several
//! tabular statements, `fork`, `facet`) is refused: the KQL counterpart of the SQL checks'
//! "one statement only".

use super::code::{Code, CodeBuf};
use super::gate::Refusal;
use super::names::name_at;
use super::syntax::{Statement, Unreadable, statement_kind, statements, subquery_group};
use crate::sql::TokenKind;

/// The query the Azure Monitor Logs driver's `check` sends for `block` (one query block, as
/// [`super::block_at`] finds it): everything up to the end of its tabular statement, without a
/// trailing `| render …`, then `| getschema` on a line of its own. What follows the tabular
/// statement (a `;`, comments, a later `let`) is left out, as it changes nothing of its
/// columns. Refused for a block that holds no tabular statement ([`Refusal::Empty`]), more than
/// one ([`Refusal::Batch`]), or `fork` or `facet` ([`Refusal::ForkOrFacet`]).
pub fn getschema_query(block: &str) -> Result<String, Refusal> {
    let buf = CodeBuf::new(block);
    let statement = query_statement(buf.code())?;
    // `render` must be the last operator, so the first `| render` outside groups starts what
    // is cut.
    let kept = statement.find_index(|i| statement.op(i, "|") && statement.word(i + 1, &["render"])).unwrap_or(statement.len());
    let end = match kept {
        0 => statement[0].start,
        n => statement[n - 1].end,
    };
    Ok(format!("{}\n| getschema", &block[..end]))
}

/// The one tabular statement of `code` (a block), which `getschema` checks without running
/// anything else: refused when there is none, more than one, or a `fork` or `facet` anywhere
/// ([`branches`]), whose branches would run in full.
pub(super) fn query_statement(code: Code) -> Result<Code, Refusal> {
    let all = statements(code);
    let mut tabular = all.into_iter().filter(|s| statement_kind(*s) == Statement::Query);
    let statement = tabular.next().ok_or(Refusal::Empty)?;
    if tabular.next().is_some() {
        return Err(Refusal::Batch);
    }
    if branches(code) {
        return Err(Refusal::ForkOrFacet);
    }
    Ok(statement)
}

/// The operators that give several tables.
const BRANCHING: &[&str] = &["fork", "facet"];

/// Whether `fork` or `facet` stands anywhere in `code` as an operator: after a `|`, or first in
/// a subquery without a source (`partition by a (facet by b)`, `mv-apply … on (fork (take 1))`),
/// where no `|` goes before it. Both words are names too (a column, a table, a `let` function,
/// `sum(fork)`, `join (fork) on a`), so a group counts only when it is an operator's subquery
/// ([`subquery_group`]), or when what follows the word tells ([`branching_form`]).
fn branches(code: Code) -> bool {
    (0..code.len()).any(|i| {
        if i > 0 && code.op(i - 1, "|") && code.word(i, BRANCHING) {
            return true;
        }
        let opened = i > 0 && code.opens(i - 1);
        if opened && branching_form(code, i) {
            return true;
        }
        let starts = i == 0 || opened || code.op(i - 1, "|") || code.kind_is(i - 1, TokenKind::Delimiter);
        starts && code.kind_is(i, TokenKind::Word) && branching_subquery(segment(code, i))
    })
}

/// Whether the word at `i` is followed as only the operator is, never a name: `facet by`,
/// `fork name = (`. So it is told in any group, also one of an operator not known here.
fn branching_form(code: Code, i: usize) -> bool {
    if code.word(i, &["facet"]) {
        return code.word(i + 1, &["by"]);
    }
    code.word(i, &["fork"]) && name_at(code, i + 1).is_some_and(|n| code.op(n.next, "=") && code.kind_is(n.next + 1, TokenKind::OpenParen))
}

/// Whether the subquery of `seg`, an operator up to the next `|`, starts with `fork` or `facet`.
/// In parentheses an operator has to stand there, so the word is one whatever follows it. In
/// braces (`partition by a { … }`) a query with its own source does, so the word is a table's or
/// a function's name (Kustainer, 2026-12-22). Where the subquery cannot be told from the
/// operator's other groups, each of them counts when it starts `fork (`.
fn branching_subquery(seg: Code) -> bool {
    match subquery_group(seg) {
        Ok(None) => false,
        Ok(Some(open)) => seg.kind_is(open, TokenKind::OpenParen) && seg.word(open + 1, BRANCHING),
        Err(Unreadable) => {
            let mut i = 0;
            while i < seg.len() {
                if seg.opens(i) && seg.word(i + 1, &["fork"]) && seg.kind_is(i + 2, TokenKind::OpenParen) {
                    return true;
                }
                i = seg.past(i);
            }
            false
        }
    }
}

/// The operator that starts at `i` with what follows it: up to the next `|` or `;`, or the end
/// of the group it is in.
fn segment(code: Code, i: usize) -> Code {
    let mut end = i;
    while end < code.len() && !code.op(end, "|") && !code.kind_is(end, TokenKind::Delimiter) && !code.closes(end) {
        end = code.past(end);
    }
    code.slice(i..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn getschema_goes_after_the_query() {
        let cases = [
            ("requests | take 5", "requests | take 5\n| getschema"),
            ("requests | summarize count() by bin(timestamp, 1h) | render timechart", "requests | summarize count() by bin(timestamp, 1h)\n| getschema"),
            ("requests\n| render piechart with (title='x | render')", "requests\n| getschema"),
            ("requests | take 5;", "requests | take 5\n| getschema"),
            ("requests | take 5 // last words", "requests | take 5\n| getschema"),
            ("let n = 5;\nset truncationmaxrecords = 10;\nrequests | take n;\n", "let n = 5;\nset truncationmaxrecords = 10;\nrequests | take n\n| getschema"),
            ("T | take 1; let x = 1", "T | take 1\n| getschema"),
            ("union (T | render table), U", "union (T | render table), U\n| getschema"),
            ("// c\nT // x\n| where a == 1 // y", "// c\nT // x\n| where a == 1\n| getschema"),
            ("print x = ```a\n\nb```", "print x = ```a\n\nb```\n| getschema"),
            // A `render` in a group of another kind is no last operator either.
            ("T | partition by a { T | render table } | render timechart", "T | partition by a { T | render table }\n| getschema"),
        ];
        for (block, want) in cases {
            assert_eq!(getschema_query(block).as_deref(), Ok(want), "{block}");
        }
    }

    #[test]
    fn what_would_run_in_full_is_refused() {
        assert_eq!(getschema_query("T | take 1; U | take 1"), Err(Refusal::Batch));
        assert_eq!(getschema_query("let a = 1; T; U"), Err(Refusal::Batch));
        assert_eq!(getschema_query("T | fork (take 1) (take 2)"), Err(Refusal::ForkOrFacet));
        assert_eq!(getschema_query("T | facet by a"), Err(Refusal::ForkOrFacet));
        assert_eq!(getschema_query("let x = 1;"), Err(Refusal::Empty));
        assert_eq!(getschema_query("// only\n"), Err(Refusal::Empty));
        assert_eq!(getschema_query(""), Err(Refusal::Empty));
        assert_eq!(getschema_query("T | where fork == 1").as_deref(), Ok("T | where fork == 1\n| getschema"), "a column named fork");
        assert_eq!(getschema_query("Let x = 1; T"), Err(Refusal::Batch), "KQL is case sensitive: `Let` is no statement");
        assert!(!Refusal::Batch.to_string().is_empty());
    }

    /// `fork` and `facet` are refused wherever an operator stands, also first in a subquery that
    /// has no source, where no `|` goes before them; whatever lies between the operator's word
    /// and its subquery.
    #[test]
    fn branches_in_a_subquery_are_refused() {
        for block in [
            "T | partition by a (facet by b)",
            "T | partition by a (fork (take 1))",
            "T | partition by a (fork (take 1) (count))",
            "T | partition by a (fork x = (take 1))",
            "T | partition by a (fork ['x y'] = (take 1))",
            "T | partition by a(facet by b)",
            "T | partition by a (facet by b with (take 1))",
            "T | partition by ['a b'] (facet by b)",
            "T | partition by [ 'a' ] (fork (take 1))",
            "T | partition by a (fork)",
            "T | partition hint.strategy=native by a (facet by b)",
            "T | partition hint.strategy = shuffle hint.shufflekey = a by a (fork (take 1))",
            "T | partition kind=dynamic([1]) by a (fork (take 1))",
            "T | partition // c\n hint.strategy=native // (\n by // c\n a // c\n ( // c\n fork // c\n (take 1))",
            "T |\u{a0}partition\u{3000}by\ta\r\n(\u{2003}facet\u{a0}by b)",
            "T | partition by a (take 1 | facet by b)",
            "T | partition by a (mv-apply x = b on (facet by b))",
            // In braces the subquery has a source of its own, and the operator stands nowhere.
            "T | partition by a { facet by b }",
            "T | partition by a { fork x = (take 1) }",
            "T | partition by a { U | facet by b }",
            "T | mv-apply x = dynamic([1]) on (facet by b)",
            "T | mv-apply x = dynamic([1]) on (fork (take 1))",
            "T | mv-apply with_itemindex=i x = b to typeof(long), y = c limit 2 on (fork (take 1))",
            "T | mv-apply x = b id guid(74be27de-1e4e-49d9-b579-fe0b331d3642) on (facet by b)",
            "T | mv-apply on = b on (facet by on)",
            "let on = (x:long) { x }; T | mv-apply x = on(1) on (fork (take 1))",
            "T | mv-apply x = b // on (\n on // c\n ( // c\n facet // c\n by b)",
            "T | mvapply x = b on (fork (take 1))",
            "T | make-graph a --> b with U on c partitioned-by d (fork (graph-to-table nodes))",
            "T | __partitionby a (fork (take 1))",
            "T | __partitionby a id 1 (facet by b)",
            // Inside other groups.
            "union (T | partition by a (fork (take 1))), U",
            "T | join kind=inner (U | mv-apply x = b on (facet by b)) on a",
            "print x = toscalar(T | partition by a (facet by b) | count)",
            "let f = () { T | partition by a (fork (take 1)) }; f()",
            "macro-expand entity_group [T] as X (X | partition by a (facet by b))",
            // Where the subquery cannot be told, what follows the word tells.
            "T | partition by a in (b) (fork (take 1))",
            "T | partition hint.x=(1) by a (fork (take 1))",
            "T | partition by tostring(a) (facet by b)",
            "T | someday by a (facet by b)",
            "T | someday by a (fork x = (take 1))",
        ] {
            assert_eq!(getschema_query(block), Err(Refusal::ForkOrFacet), "{block}");
        }
    }

    /// Both words are names too: of columns, tables, functions and parameters, in any group
    /// where an operator does not go. `kql_kustainer_mcp.rs` runs such queries on the server.
    #[test]
    fn a_name_that_reads_like_a_branching_operator_passes() {
        for block in [
            "print fork = 1 | summarize sum(fork)",
            "print facet = 1 | project x = tostring(facet)",
            "T | where (fork == 1)",
            "T | where (facet)",
            "T | extend y = (facet)",
            "T | where a in (fork, 2)",
            "T | where a in (facet)",
            "T | summarize count() by fork, bin(facet, 1)",
            "T | top 1 by (facet)",
            "let fork = 5; print x = (fork)",
            "let fork = T; fork | take 1",
            "let fork = (x:long) { x + 1 }; print x = toint(fork(1))",
            "let fork = (x:long) { x + 1 }; T | where (fork(a) > 2)",
            "let f = (facet:long, fork:long) { facet + fork }; print x = f(1, 2)",
            "T | join (fork) on a",
            "T | join kind=inner (fork | take 1) on a",
            "T | lookup (facet) on a",
            "union (fork), (facet)",
            "(fork | take 1)",
            "T | as fork | join (fork | take 1) on a",
            "print x = toscalar(fork | count)",
            "let t = materialize(facet); t",
            // In the operators that take a subquery, everywhere but at its start.
            "T | partition by fork (take 1)",
            "T | partition by facet (summarize fork = count())",
            "T | partition by a (where fork == 1 and (facet == 1))",
            "let fork = (x:long) { x }; T | partition by a (where (fork(b) == 1))",
            "T | mv-apply fork = pack_array(facet) on (where fork == 1)",
            "let fork = (x:long) { x }; T | mv-apply y = pack_array(fork(1)) on (take 1)",
            "T | make-graph fork --> facet with (fork) on a",
            // In braces a query with its own source goes: a table, or a function's call.
            "T | partition by a { fork | take 1 }",
            "T | partition by a { facet }",
            "let fork = (n:long) { U | take n }; T | partition by a { fork(1) }",
            // `partition` a name itself.
            "let fork = (x:long) { x }; T | where (partition == (fork(1)))",
            "print x = 'partition by a (fork (take 1))' // (facet by b)",
        ] {
            assert!(getschema_query(block).is_ok(), "{block}");
        }
    }

    /// The second review of 2026-12-03: a statement is a query unless its grammar says it is
    /// another, so a `let` named `pattern` and a statement of that name are two queries; and a
    /// `;` inside a `let` function's braces ends no statement.
    #[test]
    fn statements_are_told_by_their_grammar() {
        let hidden = "let pattern = AppRequests | project ColumnName = 'TimeGenerated', ColumnType = Url;\npattern;\nprint x = 1";
        assert_eq!(getschema_query(hidden), Err(Refusal::Batch));
        assert_eq!(getschema_query("let restrict = T;\nrestrict | take 1").as_deref(), Ok("let restrict = T;\nrestrict | take 1\n| getschema"));
        let body = "let f = (x:long) { let y = x * 2; y + 1 };\nLogins | extend z = f(N)";
        assert_eq!(getschema_query(body).as_deref(), Ok("let f = (x:long) { let y = x * 2; y + 1 };\nLogins | extend z = f(N)\n| getschema"));
        let view = "let v = view () { T | take 1; };\nv";
        assert_eq!(getschema_query(view).as_deref(), Ok("let v = view () { T | take 1; };\nv\n| getschema"));
        assert_eq!(getschema_query("let f = () { T; U };\nf()"), Ok("let f = () { T; U };\nf()\n| getschema".to_string()), "the server's to refuse");
    }

    /// The server ends a comment at `\r`, U+2028 and U+2029 too, reads `~~~…~~~` as a string,
    /// and takes U+00A0 and its kin for white space: what follows them is code, so a `;` or a
    /// `fork` there is refused as on a line of its own.
    #[test]
    fn what_the_server_reads_as_code_is_checked_as_code() {
        for end in ["\u{2028}", "\u{2029}", "\r"] {
            assert_eq!(getschema_query(&format!("T // note{end}; U\n| take 1")), Err(Refusal::Batch), "{end:?}");
            assert_eq!(getschema_query(&format!("T // note{end}| fork (take 1)")), Err(Refusal::ForkOrFacet), "{end:?}");
        }
        assert_eq!(getschema_query("T | where a == ~~~'~~~; U //'\n| take 1"), Err(Refusal::Batch));
        assert_eq!(getschema_query("T | where a == ~~~'~~~ | fork (take 1) (take 2) //'\n| take 1"), Err(Refusal::ForkOrFacet));
        assert_eq!(getschema_query("T |\u{a0}fork (take 1)"), Err(Refusal::ForkOrFacet));
        assert_eq!(getschema_query("T\u{3000}|\u{200b}facet by a"), Err(Refusal::ForkOrFacet));
        assert_eq!(getschema_query("print x = ~~~a; b\n\n|~~~").as_deref(), Ok("print x = ~~~a; b\n\n|~~~\n| getschema"));
        assert_eq!(getschema_query("print 'a\u{2028}; b'").as_deref(), Ok("print 'a\u{2028}; b'\n| getschema"), "a string goes on past U+2028");
    }
}

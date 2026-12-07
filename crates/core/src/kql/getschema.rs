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
use super::syntax::{Statement, statement_kind, statements};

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
/// anything else: refused when there is none, more than one, or a `fork` or `facet` anywhere,
/// whose branches would run in full.
pub(super) fn query_statement(code: Code) -> Result<Code, Refusal> {
    let all = statements(code);
    let mut tabular = all.into_iter().filter(|s| statement_kind(*s) == Statement::Query);
    let statement = tabular.next().ok_or(Refusal::Empty)?;
    if tabular.next().is_some() {
        return Err(Refusal::Batch);
    }
    if (1..code.len()).any(|i| code.op(i - 1, "|") && code.word(i, &["fork", "facet"])) {
        return Err(Refusal::ForkOrFacet);
    }
    Ok(statement)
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

//! A KQL block with one more operator at the end of its query: what the grid's "Add | where …"
//! and "Add | extend …" write into the block a result came from ([`crate::query::refine`]).
//!
//! It is built from the block's tokens, as `getschema` is ([`super::getschema_query`]), never by
//! pasting text on the end: a `//` comment at the end would swallow it, a `;` would make it a
//! statement of its own, and a `render` must stay the last operator. The operator works on the
//! columns the query gives, the result's, so it goes after the query's last operator whatever
//! that is.

use super::code::CodeBuf;
use super::gate::Refusal;
use super::getschema::query_statement;

/// `block` with `| operator` after its tabular statement, on a line of its own: after the
/// statement's last operator, or before a trailing `| render …`, which then starts a line of its
/// own too. What follows the statement (a `;`, comments, a later `let`) stays as it is. Refused
/// as [`super::getschema_query`] refuses: for a block with no tabular statement, more than one,
/// or `fork` or `facet`, whose results the operator would not all reach.
pub fn append_operator(block: &str, operator: &str) -> Result<String, Refusal> {
    let buf = CodeBuf::new(block);
    let statement = query_statement(buf.code())?;
    let render = statement.find_index(|i| statement.op(i, "|") && statement.word(i + 1, &["render"]));
    let line = format!("\n| {operator}");
    let (end, after) = match render {
        // A statement that starts with `| render` is none the server takes.
        Some(0) => return Err(Refusal::Empty),
        Some(k) => {
            let (end, pipe) = (statement[k - 1].end, statement[k].start);
            // The blank between them gives way to a line break, so `render` starts its own
            // line; a comment there stays, after the new operator.
            if block[end..pipe].trim().is_empty() { (end, Some(pipe)) } else { (end, None) }
        }
        None => (statement[statement.len() - 1].end, None),
    };
    let mut out = String::with_capacity(block.len() + line.len() + 1);
    out.push_str(&block[..end]);
    out.push_str(&line);
    match after {
        Some(pipe) => {
            out.push('\n');
            out.push_str(&block[pipe..]);
        }
        None => out.push_str(&block[end..]),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operator_goes_after_the_query() {
        let cases = [
            ("requests", "requests\n| where a == 1"),
            ("requests | take 10", "requests | take 10\n| where a == 1"),
            ("requests\n| take 10\n", "requests\n| take 10\n| where a == 1\n"),
            ("requests | take 10 // the last ten", "requests | take 10\n| where a == 1 // the last ten"),
            ("requests | take 10;", "requests | take 10\n| where a == 1;"),
            ("let n = 10;\nrequests | take n", "let n = 10;\nrequests | take n\n| where a == 1"),
            ("requests | summarize count() by b | render piechart", "requests | summarize count() by b\n| where a == 1\n| render piechart"),
            ("requests\n| summarize count() by b\n| render piechart", "requests\n| summarize count() by b\n| where a == 1\n| render piechart"),
            ("requests | take 1 // c\n| render table", "requests | take 1\n| where a == 1 // c\n| render table"),
            ("T | partition by a { T | render table }", "T | partition by a { T | render table }\n| where a == 1"),
            ("requests | where m == 'a | render'", "requests | where m == 'a | render'\n| where a == 1"),
        ];
        for (block, want) in cases {
            assert_eq!(append_operator(block, "where a == 1").as_deref(), Ok(want), "{block}");
        }
    }

    #[test]
    fn a_block_the_operator_would_not_reach_whole_is_refused() {
        assert_eq!(append_operator("T | take 1; U | take 1", "where a == 1"), Err(Refusal::Batch));
        assert_eq!(append_operator("T | fork (take 1) (take 2)", "where a == 1"), Err(Refusal::ForkOrFacet));
        assert_eq!(append_operator("let x = 1;", "where a == 1"), Err(Refusal::Empty));
        assert_eq!(append_operator("", "where a == 1"), Err(Refusal::Empty));
    }
}

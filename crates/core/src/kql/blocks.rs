//! The query blocks of a KQL text. As in Azure's portal, blank lines separate queries: the run
//! of non-blank lines around the cursor is what Run sends, whole, and Run all sends each block
//! in turn. A blank line inside a multi-line string is part of the string, so it does not
//! split. `let` and `set` statements belong to the block they are in, and a block with several
//! statements separated by `;` goes to the server as one request, which answers each of them.

use std::ops::Range;

use super::lexer::tokenize;
use crate::sql::{Batch, TokenKind};

/// A block and whether it holds anything but comments.
struct Block {
    range: Range<usize>,
    code: bool,
}

/// The blocks of `text`, comment-only ones included.
fn cut(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut open: Option<Block> = None;
    for t in tokenize(text) {
        if t.kind == TokenKind::Whitespace {
            // White space is never inside a string, so a blank line in it ends the block.
            if blank_line(t.text(text)) {
                out.extend(open.take());
            }
            continue;
        }
        let code = t.kind != TokenKind::LineComment;
        match &mut open {
            Some(b) => {
                b.range.end = t.end;
                b.code |= code;
            }
            None => open = Some(Block { range: t.start..t.end, code }),
        }
    }
    out.extend(open);
    out
}

/// Whether white space between two tokens holds a blank line: two line breaks.
fn blank_line(space: &str) -> bool {
    space.bytes().filter(|&b| b == b'\n').count() >= 2
}

/// Every block of `text` in order, from its first character that is not white space to the end
/// of its last token, comment-only blocks included.
pub fn blocks(text: &str) -> Vec<Range<usize>> {
    cut(text).into_iter().map(|b| b.range).collect()
}

/// The blocks of `text` that hold a query, not only comments: what runs.
fn runnable(text: &str) -> Vec<Range<usize>> {
    cut(text).into_iter().filter(|b| b.code).map(|b| b.range).collect()
}

/// The block Run sends for a cursor at byte `cursor`: among the blocks that hold a query, the
/// one the cursor is in or right after on its line, else the one that starts later on the
/// cursor's line, else the nearest one before it, else the first one after it. So a cursor in
/// the indentation before a block runs that one, and a cursor on a blank line between two runs
/// the one before, as for SQL ([`crate::sql::statement_at`]).
pub fn block_at(text: &str, cursor: usize) -> Option<Range<usize>> {
    let cursor = cursor.min(text.len());
    let mut blocks = runnable(text);
    let same_line = |a: usize, b: usize| !text.get(a..b).unwrap_or("").contains('\n');
    let within = blocks.iter().position(|b| b.start <= cursor && cursor <= b.end);
    let chosen = within.or_else(|| {
        let prev = blocks.iter().rposition(|b| b.end <= cursor);
        let next = blocks.iter().position(|b| b.start >= cursor);
        let on_line = |i: usize, a: usize, b: usize| same_line(a, b).then_some(i);
        prev.and_then(|p| on_line(p, blocks[p].end, cursor)).or_else(|| next.and_then(|n| on_line(n, cursor, blocks[n].start))).or(prev).or(next)
    });
    chosen.map(|i| blocks.swap_remove(i))
}

/// What Run all sends: each block that holds a query, whole, in order.
pub fn batches(text: &str) -> Vec<Batch> {
    runnable(text).into_iter().map(Batch::whole).collect()
}

/// What Run sends for a cursor at byte `cursor`: the block [`block_at`] finds, whole, or
/// nothing when the text holds no query.
pub fn run_at(text: &str, cursor: usize) -> Vec<Batch> {
    block_at(text, cursor).map(Batch::whole).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(text: &str) -> Vec<&str> {
        blocks(text).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn blank_lines_separate_blocks() {
        let text = "  requests\n| take 5\n\n\n// only a comment\n\nlet x = 1;\ntraces | take x\n  \t\n\ndependencies";
        assert_eq!(texts(text), ["requests\n| take 5", "// only a comment", "let x = 1;\ntraces | take x", "dependencies"]);
        assert_eq!(
            batches(text).iter().map(|b| &text[b.sql.clone()]).collect::<Vec<_>>(),
            ["requests\n| take 5", "let x = 1;\ntraces | take x", "dependencies"]
        );
        assert!(texts("").is_empty() && texts(" \n\n ").is_empty());
        assert_eq!(texts("a\r\n\r\nb"), ["a", "b"]);
        assert_eq!(texts("a\n// c\nb"), ["a\n// c\nb"]);
    }

    /// A blank line inside a multi-line string does not end the block; one inside a single-line
    /// string cannot be, as such a string ends at its line.
    #[test]
    fn a_blank_line_in_a_multi_line_string_does_not_split() {
        let text = "print x = ```first\n\nthird```\n| take 1\n\nnext";
        assert_eq!(texts(text), ["print x = ```first\n\nthird```\n| take 1", "next"]);
        assert_eq!(texts("print 'a\n\nb'"), ["print 'a", "b'"]);
        assert_eq!(texts("print ```open\n\nnever closed"), ["print ```open\n\nnever closed"]);
        assert_eq!(texts("print x = ~~~a\n\nb~~~\n| take 1\n\nnext"), ["print x = ~~~a\n\nb~~~\n| take 1", "next"]);
        assert_eq!(texts("print ~~~a ```\n\n``` b~~~"), ["print ~~~a ```\n\n``` b~~~"], "``` does not close ~~~");
        // White space of other kinds on an otherwise empty line still leaves it blank.
        assert_eq!(texts("T\n\u{a0}\u{3000}\nU"), ["T", "U"]);
    }

    #[test]
    fn the_block_under_the_cursor() {
        let text = "T1\n| take 1\n\n// c\n\n   T2 | take 2\n\n\nT3";
        let at = |cursor: usize| block_at(text, cursor).map(|r| &text[r]);
        assert_eq!(at(0), Some("T1\n| take 1"));
        assert_eq!(at(4), Some("T1\n| take 1"));
        assert_eq!(at(text.find("1\n\n").unwrap() + 1), Some("T1\n| take 1"), "right after a block on its line");
        assert_eq!(at(text.find("\n\n").unwrap() + 1), Some("T1\n| take 1"), "a blank line runs the block before");
        assert_eq!(at(text.find("// c").unwrap() + 2), Some("T1\n| take 1"), "a comment-only block runs none of its own");
        assert_eq!(at(text.find("   T2").unwrap() + 1), Some("T2 | take 2"), "the indentation before a block runs it");
        assert_eq!(at(text.len()), Some("T3"));
        assert_eq!(block_at("\n\nT", 0).map(|r| r.start), Some(2), "before the first block, the first");
        assert_eq!(block_at("// only\n", 3), None);
        assert_eq!(run_at(text, 0), [Batch::whole(0..11)]);
        assert!(run_at("  ", 1).is_empty());
    }
}

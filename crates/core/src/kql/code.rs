//! A KQL text read once: the tokens that say something (no white space or comments), and for
//! each group (`(…)`, `[…]`, `{…}`) where it closes. Every pass over a text (the MCP client's
//! gate, the predicted shape, completion) reads it through [`Code`], so all of them see the
//! same groups: where one ends is looked up, never counted again.
//!
//! The groups are paired as the brackets come, whatever their kind: a closing bracket closes
//! the innermost group still open. That is what counting the depth from an opening bracket
//! gives, so a group ends where any reading of the text that counts would end it. The MCP
//! client's text is refused first when its brackets do not pair kind by kind
//! (`gate::unclear`), so for it every pair is the one the server reads. In other text (the
//! editor's, completion's up to the cursor) a closing bracket that closes nothing is passed
//! over, and a group that does not close runs to the end.

use std::ops::{Bound, Deref, RangeBounds};

use super::lexer::tokenize;
use crate::sql::{Token, TokenKind};

/// The significant tokens of a text, with its groups paired: what [`Code`] reads.
pub(crate) struct CodeBuf<'s> {
    src: &'s str,
    toks: Vec<Token>,
    /// For each token that opens a group, how many tokens on the one that closes it is; for
    /// each that closes one, how many back the one that opened it is, negative; else 0.
    pairs: Vec<isize>,
}

impl<'s> CodeBuf<'s> {
    /// `src` read once: its tokens but white space and comments.
    pub(crate) fn new(src: &'s str) -> CodeBuf<'s> {
        CodeBuf::of(src, tokenize(src).into_iter().filter(|t| !t.kind.is_trivia()).collect())
    }

    /// `toks`, significant tokens of `src` in their order (those before a cursor), with their
    /// groups paired.
    pub(crate) fn of(src: &'s str, toks: Vec<Token>) -> CodeBuf<'s> {
        let mut pairs = vec![0isize; toks.len()];
        let mut open = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            if opens(src, t) {
                open.push(i);
            } else if closes(src, t)
                && let Some(o) = open.pop()
            {
                let d = (i - o) as isize;
                pairs[o] = d;
                pairs[i] = -d;
            }
        }
        CodeBuf { src, toks, pairs }
    }

    /// All of it, to read.
    pub(crate) fn code(&self) -> Code<'_> {
        Code { src: self.src, toks: &self.toks, pairs: &self.pairs }
    }
}

/// Whether `t` opens a group: `(`, `[` or `{`.
fn opens(src: &str, t: &Token) -> bool {
    t.kind == TokenKind::OpenParen || (t.kind == TokenKind::Operator && matches!(t.text(src), "[" | "{"))
}

/// Whether `t` closes a group: `)`, `]` or `}`.
fn closes(src: &str, t: &Token) -> bool {
    t.kind == TokenKind::CloseParen || (t.kind == TokenKind::Operator && matches!(t.text(src), "]" | "}"))
}

/// A run of a [`CodeBuf`]'s tokens, read by index: a statement, a pipe's segment, what a group
/// holds. A part of it ([`Code::slice`]) keeps the pairs, so the groups of any part are found
/// at once; a group that closes past the part's end is one still open in it. As a slice of
/// tokens it can be indexed, iterated and matched (`[t]`); a part of it is taken with
/// [`Code::slice`], never by slicing the tokens, which would lose the pairs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Code<'a> {
    pub(crate) src: &'a str,
    toks: &'a [Token],
    pairs: &'a [isize],
}

impl<'a> Deref for Code<'a> {
    type Target = [Token];

    fn deref(&self) -> &[Token] {
        self.toks
    }
}

impl<'a> Code<'a> {
    /// The tokens `range` of this run, with their pairs.
    pub(crate) fn slice(self, range: impl RangeBounds<usize>) -> Code<'a> {
        let start = match range.start_bound() {
            Bound::Included(&s) => s,
            Bound::Excluded(&s) => s + 1,
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&e) => e + 1,
            Bound::Excluded(&e) => e,
            Bound::Unbounded => self.toks.len(),
        };
        Code { src: self.src, toks: &self.toks[start..end], pairs: &self.pairs[start..end] }
    }

    /// The tokens from `i` on.
    pub(crate) fn from(self, i: usize) -> Code<'a> {
        self.slice(i..)
    }

    /// The tokens before `i`.
    pub(crate) fn to(self, i: usize) -> Code<'a> {
        self.slice(..i)
    }

    /// Token `i`'s text.
    pub(crate) fn text(self, i: usize) -> &'a str {
        self.toks[i].text(self.src)
    }

    /// Whether token `i` is one of `words`, with its case: KQL is case sensitive.
    pub(crate) fn word(self, i: usize, words: &[&str]) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == TokenKind::Word && words.contains(&t.text(self.src)))
    }

    /// Whether token `i` is the operator `op`.
    pub(crate) fn op(self, i: usize, op: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.is_op(self.src, op))
    }

    /// Whether token `i` is of `kind`.
    pub(crate) fn kind_is(self, i: usize, kind: TokenKind) -> bool {
        self.toks.get(i).is_some_and(|t| t.kind == kind)
    }

    /// Whether token `i` opens a group: `(`, `[` or `{`.
    pub(crate) fn opens(self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| opens(self.src, t))
    }

    /// Whether token `i` closes a group: `)`, `]` or `}`.
    pub(crate) fn closes(self, i: usize) -> bool {
        self.toks.get(i).is_some_and(|t| closes(self.src, t))
    }

    /// Where the group that opens at token `i` closes, if it does in this run.
    pub(crate) fn close(self, i: usize) -> Option<usize> {
        let d = *self.pairs.get(i)?;
        let c = i + usize::try_from(d).ok().filter(|&d| d > 0)?;
        (c < self.toks.len()).then_some(c)
    }

    /// Where the group that closes at token `i` opened, if it did in this run.
    pub(crate) fn open_of(self, i: usize) -> Option<usize> {
        let d = *self.pairs.get(i)?;
        if d >= 0 {
            return None;
        }
        i.checked_sub(d.unsigned_abs())
    }

    /// The index after the group that opens at token `i`: after its closing token, or the end
    /// for a group still open; `i + 1` for a token that opens none.
    pub(crate) fn past(self, i: usize) -> usize {
        if self.opens(i) { self.close(i).map_or(self.toks.len(), |c| c + 1) } else { i + 1 }
    }

    /// For a group that opens at token 0: the tokens inside it and the index after its
    /// closing token, or the rest and the end for a group still open.
    pub(crate) fn group(self) -> (Code<'a>, usize) {
        debug_assert!(self.toks.is_empty() || self.opens(0), "a group starts with its opening bracket");
        match self.close(0) {
            Some(c) => (self.slice(1..c), c + 1),
            None => (self.slice(self.toks.len().min(1)..), self.toks.len()),
        }
    }

    /// The indexes of the tokens outside groups, the groups' brackets left out; a closing
    /// bracket of no group in this run is left out too.
    pub(crate) fn outside(self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.toks.len() {
            if self.opens(i) {
                i = self.past(i);
                continue;
            }
            if !self.closes(i) {
                out.push(i);
            }
            i += 1;
        }
        out
    }

    /// The index of the first token outside groups that `at` takes, by its index.
    pub(crate) fn find_index(self, at: impl Fn(usize) -> bool) -> Option<usize> {
        let mut i = 0;
        while i < self.toks.len() {
            if self.opens(i) {
                i = self.past(i);
                continue;
            }
            if !self.closes(i) && at(i) {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// The index of the first token outside groups that `at` takes.
    pub(crate) fn find(self, at: impl Fn(&Token) -> bool) -> Option<usize> {
        self.find_index(|i| at(&self.toks[i]))
    }

    /// The run cut at the tokens outside groups that `at` takes; the cutting tokens are left
    /// out. One part at least, empty ones included.
    pub(crate) fn split(self, at: impl Fn(&Token) -> bool) -> Vec<Code<'a>> {
        let mut out = Vec::new();
        let mut from = 0;
        let mut i = 0;
        while i < self.toks.len() {
            if self.opens(i) {
                i = self.past(i);
                continue;
            }
            if !self.closes(i) && at(&self.toks[i]) {
                out.push(self.slice(from..i));
                from = i + 1;
            }
            i += 1;
        }
        out.push(self.from(from));
        out
    }

    /// Whether every group that opens in this run closes in it, and no bracket closes one that
    /// did not open in it.
    pub(crate) fn balanced(self) -> bool {
        let mut i = 0;
        while i < self.toks.len() {
            if self.opens(i) {
                if self.close(i).is_none() {
                    return false;
                }
                i = self.past(i);
                continue;
            }
            if self.closes(i) {
                return false;
            }
            i += 1;
        }
        true
    }

    /// The groups still open at the end of this run: the indexes of their opening tokens,
    /// outermost first.
    pub(crate) fn open_groups(self) -> Vec<usize> {
        (0..self.toks.len()).filter(|&i| self.opens(i) && self.close(i).is_none()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(c: Code<'_>) -> Vec<&str> {
        c.iter().map(|t| t.text(c.src)).collect()
    }

    #[test]
    fn groups_close_where_their_depth_ends() {
        let src = "f(a, [b, (c)], {d}) | g";
        let buf = CodeBuf::new(src);
        let code = buf.code();
        assert_eq!(code.close(1), Some(15));
        assert_eq!(code.open_of(15), Some(1));
        assert_eq!(code.open_of(1), None);
        let (inner, after) = code.from(1).group();
        assert_eq!(texts(inner), ["a", ",", "[", "b", ",", "(", "c", ")", "]", ",", "{", "d", "}"]);
        assert_eq!(after, 15);
        let parts = inner.split(|t| t.kind == TokenKind::Comma);
        assert_eq!(parts.iter().map(|p| texts(*p).concat()).collect::<Vec<_>>(), ["a", "[b,(c)]", "{d}"]);
        assert_eq!(code.find(|t| t.is_op(src, "|")), Some(16));
        assert_eq!(code.find_index(|i| code.word(i, &["g"])), Some(17));
        assert_eq!(code.outside(), [0, 16, 17]);
        assert!(code.balanced());
    }

    /// A part keeps the pairs: a group that closes past its end is open in it.
    #[test]
    fn a_part_sees_its_own_groups() {
        let src = "a (b (c) d) e";
        let buf = CodeBuf::new(src);
        let part = buf.code().to(5);
        assert_eq!(texts(part), ["a", "(", "b", "(", "c"]);
        assert_eq!(part.close(1), None);
        assert_eq!(part.open_groups(), [1, 3]);
        let (inner, after) = part.from(1).group();
        assert_eq!((texts(inner), after), (vec!["b", "(", "c"], 4));
        assert!(!part.balanced());
        assert_eq!(buf.code().slice(3..6).close(0), Some(2));
    }

    /// Brackets of any kind pair as they come; a closing one of no group is passed over.
    #[test]
    fn unpaired_brackets() {
        let src = "a ) , ( b , c ] , d";
        let buf = CodeBuf::new(src);
        let code = buf.code();
        assert!(!code.balanced());
        assert_eq!(code.close(3), Some(7));
        assert_eq!(code.split(|t| t.kind == TokenKind::Comma).len(), 3);
        assert_eq!(code.outside(), [0, 2, 8, 9]);
        assert_eq!(code.open_of(1), None);
        let open = CodeBuf::new("( a");
        assert_eq!(open.code().group().1, 2);
        assert!(CodeBuf::new("").code().group().0.is_empty());
    }

    #[test]
    fn words_keep_their_case() {
        let buf = CodeBuf::new("Let x = 1 | where");
        let code = buf.code();
        assert!(!code.word(0, &["let"]) && code.word(5, &["where"]) && code.op(4, "|") && !code.word(9, &["x"]));
    }
}

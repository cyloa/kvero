//! A statement's tokens read by index, for the passes that look at the tokens around one: the
//! head, Protect, redaction, the T-SQL rule, completion and the client's check. Asking about an
//! index past the end answers no, so a pass can look ahead without counting first.
//!
//! A pass that asks about parentheses (where a group closes, what lies at its own level, how
//! deep a token is) reads a [`Code`] whose parentheses were paired once: a statement's
//! ([`Stmt::code`](super::Stmt::code), paired when the [`Script`](super::Script) was cut) or a
//! [`CodeBuf`]'s. The parentheses pair as they come: a `)` closes the innermost `(` still open.
//! A `)` that closes nothing has no partner and is passed over, and a `(` that never closes has
//! none and holds everything after it, which is what counting the depth from the start of the
//! run gives. A part of a run ([`Code::slice`]) keeps the pairs, and pairs as the part would
//! alone: a group that closes past its end is one still open in it, and a `)` whose `(` is
//! before its start closes nothing in it.
//!
//! Names are read the same way everywhere ([`Code::name_at`]): a name or quoted name, then as
//! many `.` and another as follow.

use std::iter::StepBy;
use std::ops::{Bound, Range, RangeBounds};

use super::lexer::{Token, TokenKind};

/// The parentheses of `toks` paired: for each token that opens a group, how many tokens on the
/// one that closes it is; for each that closes one, how many back the one that opened it is,
/// negative; else 0. What [`Code`]'s questions about groups read.
pub(super) fn pairs(toks: &[Token]) -> Vec<isize> {
    let mut pairs = vec![0isize; toks.len()];
    let mut open = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        match t.kind {
            TokenKind::OpenParen => open.push(i),
            TokenKind::CloseParen => {
                if let Some(o) = open.pop() {
                    let d = (i - o) as isize;
                    pairs[o] = d;
                    pairs[i] = -d;
                }
            }
            _ => {}
        }
    }
    pairs
}

/// Tokens of a text with their parentheses paired, for a pass whose tokens are not a
/// statement's: what its [`Code`] reads.
pub(crate) struct CodeBuf<'a> {
    src: &'a str,
    toks: &'a [Token],
    pairs: Vec<isize>,
}

impl<'a> CodeBuf<'a> {
    /// `toks`, tokens of `src` without whitespace and comments, with their parentheses paired.
    pub(crate) fn new(src: &'a str, toks: &'a [Token]) -> CodeBuf<'a> {
        CodeBuf { src, toks, pairs: pairs(toks) }
    }

    /// All of it, to read.
    pub(crate) fn code(&self) -> Code<'_> {
        Code { src: self.src, toks: self.toks, pairs: &self.pairs }
    }
}

/// Tokens of `src` without whitespace and comments, asked by index. One made by [`Code::new`]
/// reads words and operators only; one from a [`CodeBuf`] or a statement also knows its
/// parentheses.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Code<'a> {
    pub(crate) src: &'a str,
    pub(crate) toks: &'a [Token],
    /// One entry per token ([`pairs`]); empty for a [`Code::new`].
    pairs: &'a [isize],
}

/// A dotted name among the tokens of a [`Code`] ([`Code::name_at`]): `t`, `dbo.t`, `"s"."t"`,
/// `[db].[dbo].[t]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Name {
    /// The index of its first part.
    pub(crate) first: usize,
    /// The index after its last part.
    pub(crate) next: usize,
}

impl Name {
    /// The indexes of its parts, in order: every other token from the first, a `.` between.
    pub(crate) fn parts(self) -> StepBy<Range<usize>> {
        (self.first..self.next).step_by(2)
    }
}

impl<'a> Code<'a> {
    /// `toks` read by index, for their words and operators: a pass that asks about their
    /// parentheses reads a [`CodeBuf`]'s or a statement's.
    pub(crate) fn new(src: &'a str, toks: &'a [Token]) -> Code<'a> {
        Code { src, toks, pairs: &[] }
    }

    /// The tokens `toks` with their pairs, [`pairs`] of exactly these tokens.
    pub(super) fn paired(src: &'a str, toks: &'a [Token], pairs: &'a [isize]) -> Code<'a> {
        debug_assert_eq!(toks.len(), pairs.len());
        Code { src, toks, pairs }
    }

    /// Token `i`'s kind, if there is one.
    pub(crate) fn kind(&self, i: usize) -> Option<TokenKind> {
        self.toks.get(i).map(|t| t.kind)
    }

    /// Whether token `i` is one of `words` (written in upper case), its case ignored.
    pub(crate) fn word(&self, i: usize, words: &[&str]) -> bool {
        self.toks.get(i).is_some_and(|t| t.is_word(self.src, words))
    }

    /// Whether token `i` is the operator `op`, one character.
    pub(crate) fn op(&self, i: usize, op: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.is_op(self.src, op))
    }

    /// Whether the tokens from `i` on spell the operator `ops` (`:=`, `+=`, `::`) with nothing
    /// between them: the lexer gives an operator one character at a time.
    pub(crate) fn ops(&self, i: usize, ops: &str) -> bool {
        let mut end = None;
        for (n, (at, c)) in ops.char_indices().enumerate() {
            match self.toks.get(i + n) {
                Some(t) if t.is_op(self.src, &ops[at..at + c.len_utf8()]) && end.is_none_or(|e| e == t.start) => end = Some(t.end),
                _ => return false,
            }
        }
        true
    }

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
        let pairs = if self.pairs.is_empty() { self.pairs } else { &self.pairs[start..end] };
        Code { src: self.src, toks: &self.toks[start..end], pairs }
    }

    /// The tokens from `i` on.
    pub(crate) fn from(self, i: usize) -> Code<'a> {
        self.slice(i..)
    }

    /// Token `i`'s entry among the pairs. Only a run whose parentheses were paired has them;
    /// one from [`Code::new`] asked about them is a pass taking the wrong [`Code`].
    fn pair(self, i: usize) -> isize {
        assert!(self.pairs.len() == self.toks.len(), "a Code from Code::new has no pairs: read a CodeBuf's or a statement's");
        self.pairs.get(i).copied().unwrap_or(0)
    }

    /// Where the group that opens at token `i` closes, if it does in this run.
    pub(crate) fn close(self, i: usize) -> Option<usize> {
        let d = usize::try_from(self.pair(i)).ok().filter(|&d| d > 0)?;
        Some(i + d).filter(|&c| c < self.toks.len())
    }

    /// Where the group that closes at token `i` opened, if it did in this run.
    pub(crate) fn open_of(self, i: usize) -> Option<usize> {
        let d = self.pair(i);
        if d >= 0 {
            return None;
        }
        i.checked_sub(d.unsigned_abs())
    }

    /// The index after the group that opens at token `i`: after its closing token, or the end
    /// for a group still open; `i + 1` for a token that opens none.
    pub(crate) fn past(self, i: usize) -> usize {
        if self.kind(i) == Some(TokenKind::OpenParen) { self.close(i).map_or(self.toks.len(), |c| c + 1) } else { i + 1 }
    }

    /// Each token's index with its depth: how many groups that opened in this run hold it. A
    /// group's parentheses stand at the depth outside it, a `)` that closes none of this run's
    /// groups at the depth where it stands, and a group still open at the end holds the rest.
    pub(crate) fn depths(self) -> impl Iterator<Item = (usize, u32)> + use<'a> {
        let mut depth = 0u32;
        (0..self.toks.len()).map(move |i| {
            if self.open_of(i).is_some() {
                depth -= 1;
            }
            let at = depth;
            if self.kind(i) == Some(TokenKind::OpenParen) {
                depth += 1;
            }
            (i, at)
        })
    }

    /// The indexes of the tokens at the level where this run ends, from its last back: a group
    /// that closes before the end is passed over whole, its parentheses with it. The level ends
    /// at the `(` of a group still open at the end, and at a `)` that closes none of this run's
    /// groups: what comes before either stands at another level.
    pub(crate) fn back(self) -> impl Iterator<Item = usize> + use<'a> {
        let mut j = self.toks.len();
        std::iter::from_fn(move || {
            loop {
                let i = j.checked_sub(1)?;
                match self.kind(i) {
                    Some(TokenKind::OpenParen) => return None,
                    Some(TokenKind::CloseParen) => j = self.open_of(i)?,
                    _ => {
                        j = i;
                        return Some(i);
                    }
                }
            }
        })
    }

    /// Whether token `i` can be a part of a name: a word or a quoted name.
    fn name_part(self, i: usize) -> bool {
        matches!(self.kind(i), Some(TokenKind::Word | TokenKind::QuotedIdent))
    }

    /// The dotted name that starts at token `i`: a word or a quoted name, then as many `.` and
    /// another as follow (`Word|QuotedIdent (. Word|QuotedIdent)*`). A `.` with no name after it
    /// ends the name before it. None when token `i` is no word or quoted name; whether a
    /// reserved word may start a name is the caller's to say.
    pub(crate) fn name_at(self, i: usize) -> Option<Name> {
        if !self.name_part(i) {
            return None;
        }
        let mut next = i + 1;
        while self.kind(next) == Some(TokenKind::Dot) && self.name_part(next + 1) {
            next += 2;
        }
        Some(Name { first: i, next })
    }

    /// The dotted name that ends just before token `end`, read back from its last part as
    /// [`Code::name_at`] reads it forward; None when token `end - 1` is no word or quoted name.
    pub(crate) fn name_before(self, end: usize) -> Option<Name> {
        let last = end.checked_sub(1).filter(|&l| self.name_part(l))?;
        let mut first = last;
        while first >= 2 && self.kind(first - 1) == Some(TokenKind::Dot) && self.name_part(first - 2) {
            first -= 2;
        }
        Some(Name { first, next: end })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::{Dialect, tokenize};

    fn significant(d: Dialect, sql: &str) -> Vec<Token> {
        tokenize(d, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect()
    }

    fn texts<'a>(c: Code<'a>, at: impl IntoIterator<Item = usize>) -> Vec<&'a str> {
        at.into_iter().map(|i| c.toks[i].text(c.src)).collect()
    }

    #[test]
    fn groups_close_where_their_depth_ends() {
        let src = "f(a, (b, (c)), d) + g";
        let toks = significant(Dialect::Postgres, src);
        let buf = CodeBuf::new(src, &toks);
        let c = buf.code();
        assert_eq!((c.close(1), c.open_of(13), c.close(4), c.close(7)), (Some(13), Some(1), Some(10), Some(9)));
        assert_eq!((c.open_of(1), c.close(13), c.close(0), c.open_of(0)), (None, None, None, None));
        assert_eq!((c.past(1), c.past(0)), (14, 1));
        let depths: Vec<u32> = c.depths().map(|(_, d)| d).collect();
        assert_eq!(depths, [0, 0, 1, 1, 1, 2, 2, 2, 3, 2, 1, 1, 1, 0, 0, 0]);
        assert_eq!(texts(c, c.back()), ["g", "+", "f"]);
        // Inside the first group, after its inner one closed.
        assert_eq!(texts(c, c.slice(..11).back()), [",", "a"]);
    }

    /// A part keeps the pairs, and pairs as it would alone: a group that closes past its end
    /// is open in it, a `)` whose `(` is before its start closes nothing in it.
    #[test]
    fn a_part_pairs_as_it_would_alone() {
        let src = "f(a, (b, (c)), d) + g";
        let toks = significant(Dialect::Postgres, src);
        let buf = CodeBuf::new(src, &toks);
        let head = buf.code().slice(..5);
        assert_eq!((head.close(1), head.close(4), head.past(4)), (None, None, 5));
        let tail = buf.code().from(5);
        assert_eq!(texts(tail, 0..tail.toks.len()), ["b", ",", "(", "c", ")", ")", ",", "d", ")", "+", "g"]);
        assert_eq!((tail.close(2), tail.open_of(4), tail.open_of(5), tail.open_of(8)), (Some(4), Some(2), None, None));
        let depths: Vec<u32> = tail.depths().map(|(_, d)| d).collect();
        assert_eq!(depths, [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(texts(tail, tail.back()), ["g", "+"]);

        // The same for every part of random text as for that part paired alone.
        let pieces = ["(", ")", "(", ")", "a", ",", "."];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..300 {
            let src: String = (0..next(30)).map(|_| pieces[next(pieces.len())]).collect::<Vec<_>>().join(" ");
            let toks = significant(Dialect::Postgres, &src);
            let buf = CodeBuf::new(&src, &toks);
            let (a, b) = (next(toks.len() + 1), next(toks.len() + 1));
            let (from, to) = (a.min(b), a.max(b));
            let part = buf.code().slice(from..to);
            let alone_buf = CodeBuf::new(&src, &toks[from..to]);
            let alone = alone_buf.code();
            for i in 0..to - from {
                assert_eq!((part.close(i), part.open_of(i), part.past(i)), (alone.close(i), alone.open_of(i), alone.past(i)), "{src:?} {from}..{to} at {i}");
            }
            assert!(part.depths().eq(alone.depths()), "{src:?} {from}..{to}");
            assert!(part.back().eq(alone.back()), "{src:?} {from}..{to}");
        }
    }

    /// A `)` that closes nothing is passed over, a `(` that never closes holds the rest.
    #[test]
    fn unpaired_parentheses() {
        let src = "a ) ( b ( c";
        let toks = significant(Dialect::Postgres, src);
        let buf = CodeBuf::new(src, &toks);
        let c = buf.code();
        assert_eq!((c.open_of(1), c.close(2), c.close(4), c.past(2)), (None, None, None, 6));
        let depths: Vec<u32> = c.depths().map(|(_, d)| d).collect();
        assert_eq!(depths, [0, 0, 0, 1, 1, 2]);
        assert_eq!(texts(c, c.back()), ["c"]);
        // The level that ends after `)` stops there: that `)` closes nothing.
        assert_eq!(texts(c, c.slice(..2).back()), Vec::<&str>::new());
        assert_eq!(texts(c, c.slice(..1).back()), ["a"]);
    }

    #[test]
    #[should_panic(expected = "no pairs")]
    fn a_code_for_words_has_no_pairs() {
        let src = "f(a)";
        let toks = significant(Dialect::Postgres, src);
        let _ = Code::new(src, &toks).close(1);
    }

    #[test]
    fn dotted_names() {
        let src = "SELECT dbo.t, [db].[dbo].[u], a. , b..c FROM x";
        let toks = significant(Dialect::Mssql, src);
        let c = Code::new(src, &toks);
        let parts = |n: Option<Name>| n.map(|n| texts(c, n.parts()));
        assert_eq!(c.name_at(1), Some(Name { first: 1, next: 4 }));
        assert_eq!(parts(c.name_at(1)), Some(vec!["dbo", "t"]));
        assert_eq!(parts(c.name_at(5)), Some(vec!["[db]", "[dbo]", "[u]"]));
        // A `.` with no name after it ends the name before it.
        assert_eq!(c.name_at(11), Some(Name { first: 11, next: 12 }));
        assert_eq!(c.name_at(14), Some(Name { first: 14, next: 15 }));
        // A reserved word reads as a name too; whether it may be one is the caller's to say.
        assert_eq!(c.name_at(0), Some(Name { first: 0, next: 1 }));
        assert_eq!((c.name_at(4), c.name_at(2), c.name_at(toks.len())), (None, None, None));

        assert_eq!(c.name_before(4), Some(Name { first: 1, next: 4 }));
        assert_eq!(c.name_before(10), Some(Name { first: 5, next: 10 }));
        assert_eq!(c.name_before(12), Some(Name { first: 11, next: 12 }));
        assert_eq!(c.name_before(18), Some(Name { first: 17, next: 18 }));
        assert_eq!((c.name_before(17), c.name_before(0), c.name_before(5)), (None, None, None));
    }
}

//! Words and graphemes in a line: what word motion, deleting a word and a double click go by.
//! Words are runs of letters, digits and `_`, or of other punctuation; whitespace between them
//! is skipped.

use unicode_segmentation::UnicodeSegmentation;

/// What a character is, for words: a run of one class is a word, except one of whitespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class {
    Space,
    /// Punctuation and other non-space characters that are not word characters.
    Other,
    /// Letters, digits and `_`.
    Word,
}

pub(super) fn class(c: char) -> Class {
    if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Other
    }
}

/// The class of a grapheme: its first character's, so a letter keeps its combining marks.
fn gclass(g: &str) -> Class {
    g.chars().next().map_or(Class::Space, class)
}

/// The start of the word before byte `i` of `t`: back over whitespace, then over graphemes of
/// the class found.
pub fn word_left(t: &str, i: usize) -> usize {
    let mut gs = t[..i].grapheme_indices(true).rev().skip_while(|&(_, g)| gclass(g) == Class::Space).peekable();
    let Some(&(mut start, first)) = gs.peek() else { return 0 };
    let k = gclass(first);
    for (j, g) in gs {
        if gclass(g) != k {
            break;
        }
        start = j;
    }
    start
}

/// The end of the word after byte `i` of `t`.
pub fn word_right(t: &str, i: usize) -> usize {
    let rest = &t[i..];
    let Some((skip, first)) = rest.grapheme_indices(true).find(|&(_, g)| gclass(g) != Class::Space) else { return t.len() };
    let k = gclass(first);
    i + rest[skip..].grapheme_indices(true).find(|&(_, g)| gclass(g) != k).map_or(rest.len(), |(e, _)| skip + e)
}

/// The run of one class around byte `i` of `t` (the grapheme at `i`, or before it at the
/// end): what a double click selects.
pub fn word_at(t: &str, i: usize) -> (usize, usize) {
    let i = i.min(t.len());
    let probe = if i < t.len() { t[i..].graphemes(true).next() } else { t[..i].graphemes(true).next_back() };
    let Some(g) = probe else { return (i, i) };
    let k = gclass(g);
    let at = if i < t.len() { i } else { i - g.len() };
    let start = t[..at].grapheme_indices(true).rev().take_while(|&(_, g)| gclass(g) == k).last().map_or(at, |(j, _)| j);
    let end = t[at..].grapheme_indices(true).find(|&(_, g)| gclass(g) != k).map_or(t.len(), |(e, _)| at + e);
    (start, end)
}

pub(super) fn prev_grapheme(t: &str, i: usize) -> usize {
    t[..i].grapheme_indices(true).next_back().map_or(0, |(j, _)| j)
}

pub(super) fn next_grapheme(t: &str, i: usize) -> usize {
    t[i..].graphemes(true).next().map_or(i, |g| i + g.len())
}

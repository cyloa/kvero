//! Secrets in comments. A statement commented out holds its password as well as one that runs,
//! so comments are read as the SQL they may hold: those with nothing but white space between them
//! together, as a statement commented out line by line is one, with their markers blanked. Text
//! that is no SQL may note a password too (`-- password=hunter2`), so the value after such a key
//! is masked wherever it stands in a comment.
//!
//! What is masked stays inside its comment, whose markers and line breaks are kept: the code
//! around it is the same code as before.

use std::collections::HashSet;
use std::ops::Range;

use super::rules::{may_hold_secret, written_secrets};
use super::{Carrier, Context, Edit, MASK, Redactor, Scan, scan_in};
use crate::sql::Dialect;
use crate::sql::lexer::{Token, TokenKind};

/// Comments with nothing but white space between them.
pub(super) struct Comments {
    /// What each holds, without its markers.
    parts: Vec<Range<usize>>,
    /// The first reading, if they may hold a secret at all.
    scan: Option<Scan>,
}

/// The comments among `tokens`, all of `src`'s. MySQL's executable comments are code, and their
/// markers end the comments before them.
pub(super) fn comments(src: &str, tokens: &[Token]) -> Vec<Comments> {
    let mut out = Vec::new();
    let mut parts = Vec::new();
    for t in tokens {
        match t.kind {
            TokenKind::Whitespace | TokenKind::CommandEnd => continue,
            TokenKind::LineComment | TokenKind::BlockComment => {
                if let Some(part) = content(src, t) {
                    parts.push(part);
                    continue;
                }
            }
            _ => {}
        }
        if !parts.is_empty() {
            out.push(Comments { parts: std::mem::take(&mut parts), scan: None });
        }
    }
    if !parts.is_empty() {
        out.push(Comments { parts, scan: None });
    }
    out
}

/// Where what the comment `t` holds is, or None for a marker of an executable comment.
fn content(src: &str, t: &Token) -> Option<Range<usize>> {
    let text = t.text(src);
    let (start, inner) = if t.kind == TokenKind::LineComment {
        let marker = if text.starts_with('#') { 1 } else { 2 };
        (marker, text.get(marker..)?.trim_end_matches(['\r', '\n']))
    } else {
        let inner = text.strip_prefix("/*").filter(|i| !i.starts_with('!') && !i.starts_with("M!"))?;
        (2, inner.strip_suffix("*/").unwrap_or(inner))
    };
    Some(t.start + start..t.start + start + inner.len())
}

impl Comments {
    fn range(&self) -> Range<usize> {
        self.parts[0].start..self.parts[self.parts.len() - 1].end
    }

    /// What they hold as SQL, each character where it stands in `src`, from the first one's
    /// content on: everything between them is blank, and so are the markers and the apostrophes
    /// in them, which would hide what follows from the lexer.
    fn sql(&self, dialect: Dialect, src: &str) -> String {
        let mut out = String::new();
        let mut at = self.range().start;
        for part in &self.parts {
            out.extend(src[at..part.start].bytes().map(|b| if matches!(b, b'\n' | b'\r') { b as char } else { ' ' }));
            out.push_str(&plain(dialect, &src[part.clone()]));
            at = part.end;
        }
        out
    }

    /// What is masked in them, as places in `src`, given what reading them as SQL found.
    fn edits(&self, dialect: Dialect, src: &str, scan: &Scan) -> Vec<Edit> {
        let mut out = Vec::new();
        let start = self.range().start;
        let sql = if scan.edits.is_empty() { String::new() } else { self.sql(dialect, src) };
        for e in &scan.edits {
            let range = start + e.range.start..start + e.range.end;
            // SQL in a literal is written back only as it stood there.
            let kept = |part: &Range<usize>| part.start <= range.start && range.end <= part.end && sql[e.range.clone()] == src[range.clone()];
            let first = self.parts.partition_point(|p| p.end <= range.start);
            for part in self.parts[first..].iter().take_while(|p| p.start < range.end) {
                let sql = e.sql && kept(part);
                let with = if sql { e.with.clone() } else { String::new() };
                out.push(Edit { range: part.start.max(range.start)..part.end.min(range.end), with, sql });
            }
        }
        for part in &self.parts {
            let text = &src[part.clone()];
            for value in written_secrets(text) {
                // In a sentence the value is one word.
                let written = &text[value.clone()];
                let word = if written.starts_with(['\'', '"']) { written } else { written.split([' ', '\t', ',', ')']).next().unwrap_or_default() };
                if word.is_empty() || word.starts_with(['@', '$', ':', '?', '(']) || word.eq_ignore_ascii_case("null") {
                    continue;
                }
                let from = part.start + value.start;
                out.push(Edit { range: from..from + word.len(), with: String::new(), sql: false });
            }
        }
        let mut out = merged(out);
        for e in out.iter_mut().filter(|e| !e.sql) {
            e.with = MASK.to_string() + &markers(dialect, &src[e.range.clone()]);
        }
        out
    }
}

/// The markers of nested comments in `masked`, a part of a comment that is masked: they stay,
/// so that the comment around them ends where it did.
fn markers(dialect: Dialect, masked: &str) -> String {
    let mut out = String::new();
    let mut rest = if dialect.facts().nested_comments { masked.as_bytes() } else { &[] };
    while let [a, b, ..] = rest {
        let marker = match (a, b) {
            (b'/', b'*') => "/*",
            (b'*', b'/') => "*/",
            _ => "",
        };
        out.push_str(marker);
        rest = &rest[marker.len().max(1)..];
    }
    out
}

/// `edits` in the order of the text, those that overlap as one.
fn merged(mut edits: Vec<Edit>) -> Vec<Edit> {
    edits.sort_by_key(|e| (e.range.start, e.range.end));
    let mut out: Vec<Edit> = Vec::with_capacity(edits.len());
    for e in edits {
        match out.last_mut() {
            Some(last) if e.range.start < last.range.end => {
                *last = Edit { range: last.range.start..last.range.end.max(e.range.end), with: String::new(), sql: false };
            }
            _ => out.push(e),
        }
    }
    out
}

/// The text of a comment with what would hide the rest of it from the lexer blanked: the markers
/// of comments, and the apostrophes that open no literal (`Bob's`, `'tis`). As long as `text`.
fn plain(dialect: Dialect, text: &str) -> String {
    let mut out = text.as_bytes().to_vec();
    // Beside a word the mark is a character that goes on with it.
    let blank = |before: Option<&u8>| if before.is_none_or(u8::is_ascii_whitespace) { b' ' } else { b'~' };
    for i in 0..out.len() {
        if [b"--", b"/*", b"*/"].iter().any(|m| out[i..].starts_with(*m)) {
            let with = blank(i.checked_sub(1).map(|b| &out[b]));
            out[i..i + 2].fill(with);
        } else if out[i] == b'#' && dialect == Dialect::Mysql {
            out[i] = blank(i.checked_sub(1).map(|b| &out[b]));
        }
    }
    let mut open = None;
    for i in 0..out.len() {
        if out[i] != b'\'' {
            continue;
        }
        if open.take().is_none() {
            if opens_literal(&text[..i], false) {
                open = Some(i);
            } else {
                out[i] = b' ';
            }
        }
    }
    // One that never closes is a literal only where a value is expected.
    if let Some(i) = open.filter(|&i| !opens_literal(text[..i].trim_end(), true)) {
        out[i] = b' ';
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Whether an apostrophe after `before` opens a string literal. Right after a word it does only
/// after a literal's prefix or a word that a value follows; `value`: one has to follow.
fn opens_literal(before: &str, value: bool) -> bool {
    let word = &before[before.rfind(|c: char| !c.is_alphanumeric() && c != '_').map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8))..];
    if word.is_empty() {
        return !value || before.ends_with(['=', '(', ',', '+', '&']);
    }
    const BEFORE: &[&str] = &["N", "E", "X", "B", "AS", "BY", "FROM", "KEY", "LIKE", "PASSWORD", "SECRET", "TO", "USING"];
    word.starts_with('_') || BEFORE.iter().any(|w| word.eq_ignore_ascii_case(w))
}

impl Redactor<'_> {
    /// Reads `comments` for the first time, those that hold a word a secret goes with: a
    /// variable that only commented out code hands to a secret function carries a secret all the
    /// same.
    pub(super) fn read_comments(&mut self, comments: &mut [Comments]) {
        for c in comments {
            if may_hold_secret(&self.src[c.range()]) {
                let scan = scan_in(self.dialect, &c.sql(self.dialect, self.src), &Context::default());
                self.carriers.extend(scan.carriers.iter().filter(|c| matches!(c, Carrier::Variable(_) | Carrier::Setting(_))).cloned());
                c.scan = Some(scan);
            }
        }
    }

    /// Masks the secrets of `comments`, once every carrier of the text is known: what commented
    /// out code gives one of them is masked too.
    pub(super) fn mask_comments(&mut self, comments: Vec<Comments>) {
        for mut c in comments {
            let carriers = self.carriers_in(&self.src[c.range()]);
            if !carriers.is_empty() {
                c.scan = Some(scan_in(self.dialect, &c.sql(self.dialect, self.src), &Context { carriers, ..Context::default() }));
            }
            let Some(scan) = c.scan.take() else { continue };
            for e in c.edits(self.dialect, self.src, &scan) {
                if !e.sql {
                    let text = &self.src[e.range.clone()];
                    self.inner.push(text.to_string());
                    // Without its quotes, or without the one that a part of a literal has.
                    self.inner.push(text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\'' | '"')).to_string());
                    if let (Some(open), Some(close)) = (text.find(['\'', '"']), text.rfind(['\'', '"'])) {
                        self.inner.extend(text.get(open + 1..close).map(str::to_string));
                    }
                }
                self.comments.push(e);
            }
            self.inner.extend(scan.secrets);
        }
    }

    /// The variables and settings among the carriers that `text` names.
    fn carriers_in(&self, text: &str) -> HashSet<Carrier> {
        if self.carriers.is_empty() {
            return HashSet::new();
        }
        text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '@' | '_' | '.' | '$' | '#'))
            .filter(|w| w.contains(['@', '.']))
            .flat_map(|w| [Carrier::Variable(w.to_ascii_lowercase()), Carrier::setting(w)])
            .filter(|c| self.carriers.contains(c))
            .collect()
    }
}

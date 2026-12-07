//! Highlight classes for KQL in the editor, one line at a time from the state the line before
//! ended in, as [`crate::sql::highlight_line`] gives them for SQL: the same classes and spans,
//! so the editor draws both languages alike.

use super::lexer::{LexState, Lexer};
use super::words::is_keyword;
use crate::sql::{Class, Span, TokenKind};

/// The class a KQL token is drawn as: KQL's words ([`super::words`]) as keywords, the literals
/// `datetime(…)` and the timespans as numbers, hidden strings as strings.
pub fn class_of(kind: TokenKind, text: &str) -> Class {
    match kind {
        TokenKind::Whitespace | TokenKind::CommandEnd => Class::Plain,
        TokenKind::LineComment | TokenKind::BlockComment => Class::Comment,
        TokenKind::String => Class::String,
        TokenKind::QuotedIdent => Class::Identifier,
        TokenKind::Word if is_keyword(text) => Class::Keyword,
        TokenKind::Word => Class::Identifier,
        TokenKind::Number => Class::Number,
        TokenKind::Variable => Class::Variable,
        TokenKind::Operator => Class::Operator,
        TokenKind::OpenParen | TokenKind::CloseParen | TokenKind::Comma | TokenKind::Dot | TokenKind::Delimiter => Class::Punctuation,
        // The SQL clients' commands and their arguments, drawn as SQL draws them; the KQL lexer
        // gives none of them.
        TokenKind::BatchSeparator
        | TokenKind::DelimiterCommand
        | TokenKind::ClearCommand
        | TokenKind::ClientCommand
        | TokenKind::QuitCommand
        | TokenKind::CommandName => Class::Command,
        TokenKind::CommandArgument => Class::String,
    }
}

/// Lexes one line (without its line break) from `state`, appending spans relative to the line
/// start to `out`, and returns the state at the end of the line.
pub fn highlight_line(line: &str, state: LexState, out: &mut Vec<Span>) -> LexState {
    let mut lx = Lexer::with_state(line, state);
    for t in lx.by_ref() {
        let class = class_of(t.kind, t.text(line));
        // Neighbouring tokens of one class become one span: fewer attribute runs to shape.
        match out.last_mut() {
            Some(last) if last.class == class && last.end == t.start => last.end = t.end,
            _ => out.push(Span { start: t.start, end: t.end, class }),
        }
    }
    lx.into_state()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(line: &str) -> Vec<(Class, &str)> {
        let mut spans = Vec::new();
        highlight_line(line, LexState::default(), &mut spans);
        spans.iter().filter(|s| s.class != Class::Plain).map(|s| (s.class, &line[s.start..s.end])).collect()
    }

    #[test]
    fn classes_per_token() {
        use Class::*;
        assert_eq!(
            classes("requests | where timestamp > ago(1h) and name has h'k' // c"),
            [
                (Identifier, "requests"),
                (Operator, "|"),
                (Keyword, "where"),
                (Identifier, "timestamp"),
                (Operator, ">"),
                (Keyword, "ago"),
                (Punctuation, "("),
                (Number, "1h"),
                (Punctuation, ")"),
                (Keyword, "and"),
                (Identifier, "name"),
                (Keyword, "has"),
                (String, "h'k'"),
                (Comment, "// c")
            ]
        );
        assert_eq!(
            classes("T | project-away ['a b']; datetime(2026-12-01)"),
            [(Identifier, "T"), (Operator, "|"), (Keyword, "project-away"), (Identifier, "['a b']"), (Punctuation, ";"), (Number, "datetime(2026-12-01)")]
        );
        assert_eq!(classes("Where"), [(Identifier, "Where")], "KQL is case sensitive");
    }

    /// A multi-line string carries its state to the next line, which starts inside it, and the
    /// line after its end starts normal again.
    #[test]
    fn states_carry_over_lines() {
        let mut spans = Vec::new();
        let s1 = highlight_line("print ```a // not a comment", LexState::default(), &mut spans);
        assert_eq!(spans.last().map(|s| s.class), Some(Class::String));
        assert!(!s1.is_normal());
        spans.clear();
        let s2 = highlight_line("b``` // c", s1, &mut spans);
        assert_eq!(s2, LexState::default());
        assert_eq!(spans.iter().map(|s| s.class).collect::<Vec<_>>(), [Class::String, Class::Plain, Class::Comment]);
    }
}

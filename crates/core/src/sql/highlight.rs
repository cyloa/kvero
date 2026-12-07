//! Highlight classes for the editor, one line at a time from the lexer state the line before
//! ended in, so the editor can relex an edit from the edited line until the state is the same
//! as before.

use super::Dialect;
use super::keywords::is_keyword;
use super::lexer::{LexState, Lexer, TokenKind};

/// What a span of editor text is drawn as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Whitespace.
    Plain,
    Keyword,
    Identifier,
    String,
    Number,
    Comment,
    Operator,
    /// `,`, `;`, parentheses, `.` and the statement end `DELIMITER` set: drawn quieter than
    /// operators.
    Punctuation,
    /// `@x`, `$1`, `?`.
    Variable,
    /// `GO`, `DELIMITER`, `\c`, `\u db`: client commands.
    Command,
}

/// A classified byte range of one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub class: Class,
}

pub fn class_of(dialect: Dialect, kind: TokenKind, text: &str) -> Class {
    match kind {
        TokenKind::Whitespace | TokenKind::CommandEnd => Class::Plain,
        TokenKind::LineComment | TokenKind::BlockComment => Class::Comment,
        // A client command's argument (a database, a file) is drawn as the text it is.
        TokenKind::String | TokenKind::CommandArgument => Class::String,
        TokenKind::QuotedIdent => Class::Identifier,
        TokenKind::Word if is_keyword(dialect, text) => Class::Keyword,
        TokenKind::Word => Class::Identifier,
        TokenKind::Number => Class::Number,
        TokenKind::Variable => Class::Variable,
        // Inside a `DELIMITER` block a `;` does not end the statement, but it is still punctuation.
        TokenKind::Operator if text == ";" => Class::Punctuation,
        TokenKind::Operator => Class::Operator,
        TokenKind::OpenParen | TokenKind::CloseParen | TokenKind::Comma | TokenKind::Dot | TokenKind::Delimiter => Class::Punctuation,
        TokenKind::BatchSeparator | TokenKind::DelimiterCommand | TokenKind::ClearCommand | TokenKind::ClientCommand | TokenKind::QuitCommand => Class::Command,
        TokenKind::CommandName => Class::Command,
    }
}

/// Lexes one line (without its line break) from `state`, appending spans relative to the line
/// start to `out`, and returns the state at the end of the line.
pub fn highlight_line(dialect: Dialect, line: &str, state: LexState, out: &mut Vec<Span>) -> LexState {
    let mut lx = Lexer::with_state(dialect, line, state);
    for t in lx.by_ref() {
        let class = class_of(dialect, t.kind, t.text(line));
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

    fn classes(d: Dialect, line: &str) -> Vec<(Class, &str)> {
        let mut spans = Vec::new();
        highlight_line(d, line, LexState::default(), &mut spans);
        spans.iter().filter(|s| s.class != Class::Plain).map(|s| (s.class, &line[s.start..s.end])).collect()
    }

    #[test]
    fn classes_per_token() {
        use Class::*;
        assert_eq!(
            classes(Dialect::Postgres, "SELECT id, 'x' FROM t -- c"),
            [(Keyword, "SELECT"), (Identifier, "id"), (Punctuation, ","), (String, "'x'"), (Keyword, "FROM"), (Identifier, "t"), (Comment, "-- c")]
        );
        assert_eq!(classes(Dialect::Mssql, "go"), [(Command, "go")]);
        assert_eq!(classes(Dialect::Mysql, "source it's.sql"), [(Command, "source"), (String, "it's.sql")]);
        assert_eq!(classes(Dialect::Mssql, "select @v = 1.5"), [(Keyword, "select"), (Variable, "@v"), (Operator, "="), (Number, "1.5")]);
        assert_eq!(
            classes(Dialect::Postgres, "count(*)"),
            [(Keyword, "count"), (Punctuation, "("), (Operator, "*"), (Punctuation, ")")],
            "an operator between parentheses stays apart from them"
        );
    }

    /// The statement end `DELIMITER` sets, and the mysql client's `\g`, are punctuation like `;`,
    /// and so is a `;` inside the block, though it does not end the statement there.
    #[test]
    fn statement_ends_are_punctuation() {
        use Class::*;
        let mut spans = Vec::new();
        let lines = ["DELIMITER //", "BEGIN SELECT 1; END//", "SELECT 2\\g"];
        let mut state = LexState::default();
        let mut punctuation = Vec::new();
        for line in lines {
            spans.clear();
            state = highlight_line(Dialect::Mysql, line, state, &mut spans);
            punctuation.extend(spans.iter().filter(|s| s.class == Punctuation).map(|s| &line[s.start..s.end]));
        }
        assert_eq!(punctuation, [";", "//", "\\g"]);
    }
}

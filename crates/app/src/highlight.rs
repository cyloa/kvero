//! SQL and KQL highlighting in the editor through core's lexers.
//!
//! The editor's [`Highlighter`] wants a lexer that reads one line at a time and carries a `u32`
//! state from line to line. Core's lexers carry a [`LineState`] (inside a comment, a string, a
//! dollar quote, the MySQL delimiter in effect, a KQL multi-line string), SQL's or KQL's as
//! [`query::highlight_line`] chooses between them by the engine. The few distinct states a
//! script runs through are interned here, so the `u32` is an index into them and equal states
//! compare equal, which is what lets the editor stop relexing at the first line that ends as it
//! did before an edit.

use std::collections::HashMap;

use kvero_core::driver::Engine;
use kvero_core::query::{self, LineState};
use kvero_core::sql;
use kvero_ui::widgets::editor::{Class, Highlighter, LineLexer, Span};

/// Core's lexer as a [`LineLexer`] for one dialect, SQL's or KQL's.
pub struct SqlLexer {
    dialect: Engine,
    /// Interned states; index 0 is the start state.
    states: Vec<LineState>,
    index: HashMap<LineState, u32>,
    spans: Vec<sql::Span>,
}

impl SqlLexer {
    pub fn new(dialect: Engine) -> SqlLexer {
        let start = LineState::start(dialect);
        let mut index = HashMap::new();
        index.insert(start.clone(), 0);
        SqlLexer { dialect, states: vec![start], index, spans: Vec::new() }
    }

    fn intern(&mut self, s: LineState) -> u32 {
        if let Some(&i) = self.index.get(&s) {
            return i;
        }
        let i = self.states.len() as u32;
        self.states.push(s.clone());
        self.index.insert(s, i);
        i
    }
}

/// The editor's class for core's.
fn class_for(class: sql::Class) -> Class {
    match class {
        sql::Class::Plain => Class::Plain,
        sql::Class::Keyword => Class::Keyword,
        sql::Class::Identifier => Class::Identifier,
        sql::Class::String => Class::String,
        sql::Class::Number => Class::Number,
        sql::Class::Comment => Class::Comment,
        sql::Class::Operator => Class::Operator,
        sql::Class::Punctuation => Class::Punctuation,
        sql::Class::Variable | sql::Class::Command => Class::Type,
    }
}

impl LineLexer for SqlLexer {
    fn lex(&mut self, line: &str, state: u32, out: &mut Vec<Span>) -> u32 {
        let start = self.states.get(state as usize).unwrap_or(&self.states[0]).clone();
        self.spans.clear();
        let end = query::highlight_line(self.dialect, line, start, &mut self.spans);
        out.extend(self.spans.iter().map(|s| Span { start: s.start, end: s.end, class: class_for(s.class) }));
        self.intern(end)
    }
}

/// The lines of `sql` with their highlighting, for a request card: lexed line by line as the
/// editor does, the statements starting at `statements` numbered.
pub fn card_lines(dialect: Engine, sql: &str, statements: &[std::ops::Range<usize>]) -> Vec<kvero_ui::widgets::code_box::CodeLine> {
    let mut lexer = SqlLexer::new(dialect);
    let mut state = 0;
    let mut spans_of = Vec::new();
    for line in sql.split('\n') {
        let mut out = Vec::new();
        state = lexer.lex(line, state, &mut out);
        spans_of.push(out);
    }
    let mut lines = spans_of.into_iter();
    kvero_ui::widgets::code_box::code_lines(sql, statements, |_| lines.next().unwrap_or_default())
}

/// The highlighting of line `line` (from 0) of `sql`, lexed from the start as the editor does,
/// so a comment or string opened above it is known.
pub fn line_spans(dialect: Engine, sql: &str, line: usize) -> Vec<Span> {
    let mut lexer = SqlLexer::new(dialect);
    let (mut state, mut out) = (0, Vec::new());
    for (i, l) in sql.split('\n').enumerate() {
        out.clear();
        state = lexer.lex(l, state, &mut out);
        if i == line {
            return out;
        }
    }
    Vec::new()
}

/// The editor highlighter for `dialect`.
pub fn highlighter(dialect: Engine) -> Highlighter {
    Highlighter::new(SqlLexer::new(dialect))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block comment over two lines carries its state; the line after it starts normal again;
    /// keywords, strings and punctuation get their classes.
    #[test]
    fn states_carry_over_lines() {
        let mut lx = SqlLexer::new(Engine::Postgres);
        let mut out = Vec::new();
        let s1 = lx.lex("SELECT 'a', 1 /* open", 0, &mut out);
        assert_ne!(s1, 0);
        let classes: Vec<Class> = out.iter().map(|s| s.class).collect();
        assert!(classes.contains(&Class::Keyword) && classes.contains(&Class::String) && classes.contains(&Class::Punctuation));
        assert!(classes.contains(&Class::Number) && classes.contains(&Class::Comment));
        out.clear();
        let s2 = lx.lex("still comment */ FROM t", s1, &mut out);
        assert_eq!(s2, 0, "back to the start state, interned as 0");
        assert_eq!(out[0].class, Class::Comment);
        out.clear();
        assert_eq!(lx.lex("more /* again", 0, &mut out), s1, "the same state, the same number");
    }

    /// A KQL tab is lexed as KQL: `//` is a comment, not two operators, and a multi-line string
    /// carries its state to the next line and ends there.
    #[test]
    fn kql_tabs_lex_kql() {
        let mut lx = SqlLexer::new(Engine::AzureLogs);
        let mut out = Vec::new();
        assert_eq!(lx.lex("AppRequests // all of them", 0, &mut out), 0);
        assert_eq!(out.last().map(|s| s.class), Some(Class::Comment));
        out.clear();
        let open = lx.lex("print s = ```one", 0, &mut out);
        assert_ne!(open, 0);
        assert_eq!(out.last().map(|s| s.class), Some(Class::String));
        out.clear();
        assert_eq!(lx.lex("two``` | take 1", open, &mut out), 0);
        assert_eq!(out[0].class, Class::String);
    }
}

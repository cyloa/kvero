//! Errors as the user reads them: where in the SQL a server said it went wrong
//! ([`ErrorPlace`]), the bytes of the editor it marks, and the line the messages pane shows.
//! `--exec` words an error the same way on the terminal.

use std::ops::Range;

use kvero_core::config::Connection;
use kvero_core::driver::{DbError, Engine, MessageLevel, SqlPosition};

use crate::results::{Excerpt, MessageLine};

/// Where in its SQL an error is, as the user counts: lines and columns from 1, a column in
/// characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorPlace {
    At {
        line: usize,
        column: usize,
    },
    Line(usize),
    /// The server did not say.
    Nowhere,
}

impl ErrorPlace {
    /// Where `e` is in `sql`, the SQL it was sent with.
    pub fn of(e: &DbError, sql: &str) -> ErrorPlace {
        match e.position {
            Some(SqlPosition::Offset(o)) => {
                let (line, column) = line_col(sql, o);
                ErrorPlace::At { line, column }
            }
            Some(SqlPosition::Line(l)) => ErrorPlace::Line(l as usize),
            None => ErrorPlace::Nowhere,
        }
    }

    /// The place as the words after "Error": " at line 2, column 8", " at line 2", or none.
    pub fn words(self) -> String {
        match self {
            ErrorPlace::At { line, column } => format!(" at line {line}, column {column}"),
            ErrorPlace::Line(line) => format!(" at line {line}"),
            ErrorPlace::Nowhere => String::new(),
        }
    }
}

/// Line and column (1-based, in characters) of byte `offset` in `text`.
pub fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..floor_boundary(text, offset)];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The bytes an error at `pos` marks in `sql`: the word at an offset, the text of a line, or
/// `statement` when the server gave no position.
pub fn error_range(sql: &str, pos: Option<SqlPosition>, statement: Option<Range<usize>>) -> Option<Range<usize>> {
    match pos {
        Some(SqlPosition::Offset(o)) => {
            let o = floor_boundary(sql, o);
            let word_len: usize = sql[o..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').map(char::len_utf8).sum();
            let len = if word_len > 0 { word_len } else { sql[o..].chars().next().map_or(0, char::len_utf8) };
            if len == 0 && o > 0 {
                // At the very end ("unexpected end of input"): the last character.
                let start = floor_boundary(sql, o - 1);
                return Some(start..o);
            }
            Some(o..o + len)
        }
        Some(SqlPosition::Line(l)) => {
            let mut start = 0;
            for (i, line) in sql.split('\n').enumerate() {
                if i + 1 == l as usize {
                    let lead = line.len() - line.trim_start().len();
                    let body = line.trim();
                    return Some(start + lead..start + lead + body.len().max(1).min(line.len() - lead));
                }
                start += line.len() + 1;
            }
            None
        }
        None => statement.map(|r| {
            // Leading blank lines and comments are part of the range; mark from the first word.
            let text = &sql[r.clone()];
            let lead = text.len() - text.trim_start().len();
            r.start + lead..r.end
        }),
    }
}

/// An error as the messages pane shows it: what it was in the first line, and when the server
/// says where, that place in `sql` (the line and the column, the line itself with marks under
/// the word at the column). The message's text is [`error_text`]'s.
pub fn error_message(e: &DbError, sql: &str, dialect: Engine) -> MessageLine {
    let text = error_text(e, sql, dialect);
    if crate::prompts::host_key_note(e).is_some() {
        let note = text.clone();
        return MessageLine::error(text, &note, None);
    }
    let what = e.describe(dialect);
    let excerpt = match ErrorPlace::of(e, sql) {
        ErrorPlace::At { line, column } => excerpt(dialect, sql, line, Some(column)),
        ErrorPlace::Line(line) => excerpt(dialect, sql, line, None),
        ErrorPlace::Nowhere => None,
    };
    MessageLine::error(text, &what, excerpt.as_ref())
}

/// What to check after a connect of `c` that failed ([`DbError::advice`]), as a message of its
/// own under the error, whose own text stays as the driver gave it.
pub fn advice(e: &DbError, c: &Connection) -> Option<MessageLine> {
    e.advice(c).map(|a| MessageLine::new(MessageLevel::Info, a.to_string()))
}

/// What a script before connecting that failed printed (PLAN-CONNECT-SCRIPT section 6): its last
/// lines, as a message of their own under the error. On the screen only.
pub fn script_output(e: &DbError) -> Option<MessageLine> {
    let output = e.script_output.as_deref()?;
    let shown = output.last_lines(crate::state::SCRIPT_OUTPUT_LINES);
    let all = shown.len() == output.text().trim_end().len();
    let head = if all { "Script output:".to_string() } else { format!("Script output, its last {} lines:", crate::state::SCRIPT_OUTPUT_LINES) };
    Some(MessageLine::new(MessageLevel::Info, format!("{head}\n{shown}")))
}

/// Line `line` (from 1) of `sql`, highlighted, with the column (from 1) an error points at and
/// the length of the word there; `None` when the SQL has no such line.
fn excerpt(dialect: Engine, sql: &str, line: usize, column: Option<usize>) -> Option<Excerpt> {
    let source = sql.split('\n').nth(line.checked_sub(1)?)?.trim_end_matches('\r').to_string();
    let spans = crate::highlight::line_spans(dialect, sql, line - 1);
    let width = column.map_or(0, |c| source.chars().skip(c.saturating_sub(1)).take_while(|ch| ch.is_alphanumeric() || *ch == '_').count().max(1));
    Some(Excerpt { line, column, source, spans, width })
}

/// How an error reads in the messages pane: where it was, then what it was, as a server of
/// `dialect` puts it (see [`DbError::describe`]). A host key failure is one line saying so; its
/// dialog has the fingerprint and what to do.
pub fn error_text(e: &DbError, sql: &str, dialect: Engine) -> String {
    if let Some(note) = crate::prompts::host_key_note(e) {
        return note;
    }
    format!("Error{}: {}", ErrorPlace::of(e, sql).words(), e.describe(dialect))
}

//! Where a SQL statement's chart hint stands (`-- render columnchart …`): in the statement, or
//! on the comment lines right after it, which are its own and not the next statement's
//! ([`Hints::read`]); and where "Write the chart into the query" puts it ([`Hints::write`]).
//! Both read the same tokens and the same lines, so a hint written replaces the one a run
//! reads, and the next run reads it back.
//!
//! The text is lexed once, from its start, in the engine's dialect, and the [`Splitter`] says
//! what each token is to the statements, as it does for a run. So a line is a comment line as
//! the lexer reads it, as [`Render::from_sql`] reads the hint itself: `#` starts a comment in
//! MySQL only (in SQL Server `#t` is a temporary table), MySQL's `--` wants a blank after it,
//! `--` inside a string is none, and a MySQL executable comment (`/*!40101 … */`) is code. A
//! terminator is the one in effect where it stands (`;`, `\g`, the one a `DELIMITER` line above
//! set), and a batch separator (`GO`, `DELIMITER`, `\d`) or a mysql client command line is one
//! only where the client takes it for one: not inside a string, a comment or a statement left
//! open. A `/* */` may span lines; its lines count once it closes on a line of nothing but
//! comments, while one that closes beside code goes with that code, the next statement's.
//!
//! What the lines around a statement are depends on all of the text before it (a string left
//! open, a `DELIMITER` line), so a run cuts it once ([`Hints::new`]) and reads the hints of
//! every statement it can give a result for from that cut: lexing the text again for each of
//! them would take time in the square of its length. It keeps only the hints read, not the
//! cut, whose tokens take many times the text's size.

use std::ops::Range;

use super::Render;
use crate::driver::Engine;
use crate::sql::{Dialect, Lexer, Role, Splitter, Token, TokenKind};

/// The blanks a line broken for a comment loses where it is broken: spaces, tabs, carriage
/// returns, vertical tabs and form feeds.
const LINE_BLANKS: [char; 5] = [' ', '\t', '\r', '\u{b}', '\u{c}'];

/// A SQL text cut once for the chart hints of its statements: every token of it, and what each
/// is to the statements. A run cuts its text once and reads the hints of all its results from
/// it, then drops it: it holds a token for about every two bytes of the text, which is no size
/// to keep while a run's rows page in.
#[derive(Clone, Debug)]
pub struct Hints<'a> {
    text: &'a str,
    dialect: Dialect,
    /// The dialect has MySQL's executable comments, whose content is code.
    exec: bool,
    /// Every token of the text, lexed from its start; they tile it.
    tokens: Vec<Token>,
    /// What each token is to the statements, as the [`Splitter`] says.
    roles: Vec<Role>,
}

/// What follows a statement's last token ([`Hints::tail`]).
struct Tail {
    /// Where the statement ends with its terminator.
    cut: usize,
    /// The next statement goes on on the statement's last line: its code stands there, or a
    /// comment opens there that closes beside its code.
    shared: bool,
    /// Where a line after the statement's last one goes, when not `shared`: the end of that
    /// line, or of the line the comment that opens on it closes on.
    after: usize,
    /// Where the statement ends with the comment lines right after it: the end of the last one,
    /// or `after` where it takes none (`cut` where `shared`).
    end: usize,
}

impl<'a> Hints<'a> {
    /// `text` cut in `engine`'s dialect. None for KQL, whose `render` the service reads.
    pub fn new(engine: Engine, text: &'a str) -> Option<Hints<'a>> {
        let dialect = engine.sql_dialect()?;
        let mut splitter = Splitter::new(dialect);
        let (mut tokens, mut roles) = (Vec::new(), Vec::new());
        for t in Lexer::new(dialect, text) {
            roles.push(splitter.feed(text, &t));
            tokens.push(t);
        }
        Some(Hints { text, dialect, exec: dialect.facts().executable_comments, tokens, roles })
    }

    /// The text it was cut from.
    pub fn text(&self) -> &'a str {
        self.text
    }

    /// The chart hint of the statement at `stmt`, as a run reads it: the last comment that reads
    /// as one ([`Render::from_sql`] says how) in the statement or on the comment lines right
    /// after it, but not on the comment lines before it that stand right after the statement
    /// before, which are that one's; so a hint between two statements is read by one of them
    /// only. A comment after a batch separator's line (`GO`, `DELIMITER`), a mysql client
    /// command line or a blank line is the statement's own. `stmt` is a statement as the text's
    /// splitter cuts it (or several, as a SQL Server batch), from its first token to its last,
    /// its terminator in it or not. None without a hint, and for a range that starts or ends
    /// inside a string, a comment or a quoted name, which is no statement's.
    pub fn read(&self, stmt: Range<usize>) -> Option<Render> {
        let (first, last) = self.bounds(stmt)?;
        let tail = self.tail(last);
        self.hint(self.hint_start(first)..tail.end).map(|(_, render)| render)
    }

    /// What "Write the chart into the query" does to the text for the statement at `stmt`: the
    /// range it replaces and what goes there, `render` as its comment ([`Render::to_comment`]).
    /// The comment takes the place of the hint the statement reads ([`Hints::read`]); without
    /// one, it goes on a line of its own after the statement's last line (after the comment that
    /// opens on that line, where one goes on past it), which only this statement reads. Where
    /// the next statement goes on on that line (`select 1; select 2`), a comment line after the
    /// line would be the next one's: the line is broken after this statement and its terminator,
    /// the comment on a line of its own between the two.
    ///
    /// None where the comment would change what runs: where breaking the line puts a word at a
    /// line's start that the client reads as its own there (SQL Server's `GO`; the mysql
    /// client's `source f`, `use db`, `delimiter`), and where the text ends inside a string or a
    /// comment that the line written after it would go into. Writing the comment after the
    /// whole line instead would make it the hint of the statement whose code stands last on
    /// it. None as well for a range that starts or ends inside a string, a comment or a quoted
    /// name, which is no statement's.
    pub fn write(&self, render: &Render, stmt: Range<usize>) -> Option<(Range<usize>, String)> {
        let text = self.text;
        let (first, last) = self.bounds(stmt)?;
        let tail = self.tail(last);
        let comment = render.to_comment();
        let (place, insert) = if let Some((t, _)) = self.hint(self.hint_start(first)..tail.end) {
            (t.start..line_end(text, t.end), comment.clone())
        } else if tail.shared {
            let rest = &text[tail.cut..];
            let gap = rest.len() - rest.trim_start_matches(LINE_BLANKS).len();
            (tail.cut..tail.cut + gap, format!("\n{comment}\n"))
        } else if tail.after < text.len() {
            // On the next line, after the line break: the break stays where it was, as it ends
            // a mysql client command line (`USE db`) that stands last on the line.
            (tail.after + 1..tail.after + 1, format!("{comment}\n"))
        } else {
            (text.len()..text.len(), format!("\n{comment}"))
        };
        self.keeps_what_runs(&place, &insert, &comment).then_some((place, insert))
    }

    /// The statement at `stmt` as tokens: its first and its last that are no blank. None where
    /// it holds nothing else, or where it starts or ends inside a token other than a blank (a
    /// string, a comment, a quoted name): no statement does.
    fn bounds(&self, stmt: Range<usize>) -> Option<(usize, usize)> {
        let (text, toks) = (self.text, &self.tokens);
        let (start, end) = (floor_char(text, stmt.start.min(stmt.end)), floor_char(text, stmt.end));
        let inside = |at: usize| toks.get(toks.partition_point(|t| t.end <= at)).is_some_and(|t| t.start < at && !blank(t));
        if inside(start) || inside(end) {
            return None;
        }
        let mut first = toks.partition_point(|t| t.end <= start);
        let mut past = toks.partition_point(|t| t.start < end);
        while first < past && blank(&toks[first]) {
            first += 1;
        }
        while past > first && blank(&toks[past - 1]) {
            past -= 1;
        }
        (first < past).then(|| (first, past - 1))
    }

    /// What follows the statement whose last token is `last`: its terminator, the rest of its
    /// last line (a comment beside it), then each line that holds nothing but comments, up to a
    /// blank line or code; a statement's chart hint stands on such a line. The lines of a `/*
    /// */` that goes on past its line count once it closes on such a line: one that closes
    /// beside code goes with that code. Where the next statement goes on on the statement's
    /// last line, the comment lines after it are that one's: none are taken.
    fn tail(&self, last: usize) -> Tail {
        let text = self.text;
        let cut = self.tokens[self.terminated(last)].end;
        let Some((after, _)) = self.line(cut, true) else { return Tail { cut, shared: true, after: cut, end: cut } };
        let mut end = after;
        while end < text.len() {
            match self.line(end + 1, false) {
                Some((line_end, true)) => end = line_end,
                _ => break,
            }
        }
        Tail { cut, shared: false, after, end }
    }

    /// The last token of the statement whose last token is `last`, with its terminator: the
    /// terminator that follows it (`;`, `\g`, the one a `DELIMITER` set), with nothing but
    /// blanks, comments and the mysql client's commands taken out of a statement between (as the
    /// splitter ends a statement there), and any more right after it on its line (an empty
    /// statement). `last` itself where none follows, as where a line break ends a mysql client
    /// command line, a separator or the next statement's code comes first.
    fn terminated(&self, last: usize) -> usize {
        let toks = &self.tokens;
        let terminator = |i: usize| self.roles.get(i) == Some(&Role::Terminator);
        let mut end = last;
        if !terminator(last) {
            let mut i = last + 1;
            while toks.get(i).is_some_and(|t| t.kind == TokenKind::Whitespace || t.kind == TokenKind::ClientCommand || self.is_comment(t)) {
                i += 1;
            }
            if !terminator(i) {
                return last;
            }
            end = i;
        }
        loop {
            let mut i = end + 1;
            while toks.get(i).is_some_and(|t| t.kind == TokenKind::Whitespace && !t.text(self.text).contains('\n')) {
                i += 1;
            }
            if !terminator(i) {
                return end;
            }
            end = i;
        }
    }

    /// Reads the line that byte `from` is on, from there: where it ends (its line break, or the
    /// text's end) if it holds nothing but blanks and comments, and whether a comment stood on
    /// it. A comment that goes on past the line ends it where it closes, on the line it closes
    /// on. None where it holds anything else: code, a separator, a mysql client command, or a
    /// terminator but where `terminators` (after a statement's own, an empty statement is no
    /// code).
    fn line(&self, from: usize, terminators: bool) -> Option<(usize, bool)> {
        let text = self.text;
        let mut i = self.tokens.partition_point(|t| t.end <= from);
        let mut comment = false;
        while let Some(t) = self.tokens.get(i) {
            if blank(t) {
                let start = t.start.max(from);
                if let Some(k) = text[start..t.end].find('\n') {
                    return Some((start + k, comment));
                }
            } else if self.is_comment(t) {
                comment = true;
            } else if !(terminators && self.roles[i] == Role::Terminator) {
                return None;
            }
            i += 1;
        }
        Some((text.len(), comment))
    }

    /// Where the text a statement whose first token is `first` reads its chart hint from
    /// begins: at the statement, but past the comment lines at its start that are the
    /// statement's before, which [`Hints::tail`] gives that one. Those after a batch separator's
    /// line (`GO`, `DELIMITER`), a mysql client command line (`source f`, `status;`), the mysql
    /// client's `\c`, or at the text's start are the statement's own: nothing before them reads
    /// a hint.
    fn hint_start(&self, first: usize) -> usize {
        let start = self.tokens[first].start;
        // What stands before the statement, past blanks, comments and terminators: the last
        // token of the statement before it, or a separator.
        let before = (0..first).rev().find(|&i| {
            let t = &self.tokens[i];
            !(blank(t) || t.kind == TokenKind::ClientCommand || self.is_comment(t) || self.roles[i] == Role::Terminator)
        });
        let Some(p) = before else { return start };
        let separator =
            matches!(self.roles[p], Role::Separator | Role::Clear) || matches!(self.tokens[p].kind, TokenKind::CommandName | TokenKind::CommandArgument);
        if separator {
            return start;
        }
        self.tail(p).end.max(start)
    }

    /// The hint read from `region`: the last comment wholly inside it that reads as one, on a
    /// line of its own in the text ([`Render::from_comment`]), with its token.
    fn hint(&self, region: Range<usize>) -> Option<(Token, Render)> {
        let first = self.tokens.partition_point(|t| t.start < region.start);
        let past = self.tokens.partition_point(|t| t.end <= region.end);
        self.tokens[first..past.max(first)].iter().rev().filter(|t| self.is_comment(t)).find_map(|t| Some((*t, Render::from_comment(self.text, t)?)))
    }

    /// Whether the text with `insert` in the place of `place` reads as it did, but for
    /// `comment` written: that is a comment of its own where it was put, and every other token
    /// but whitespace is what it was, in the same place and order (the line break that ends a
    /// mysql client command line counts: it moved, the command would take more). So the comment
    /// went into no string or comment, and no word that a line break put at a line's start is
    /// read otherwise there (as SQL Server's `GO` or a mysql client command), which would change
    /// what runs.
    fn keeps_what_runs(&self, place: &Range<usize>, insert: &str, comment: &str) -> bool {
        let text = self.text;
        let written = format!("{}{insert}{}", &text[..place.start], &text[place.end..]);
        let at = place.start + insert.find(comment).unwrap_or(0);
        let shift = place.start + insert.len();
        // What it replaces is blanks, or the hint comment the statement reads and the blanks
        // after it.
        let replaced = |t: &Token| place.start <= t.start && t.end <= place.end && self.is_comment(t);
        let was = self
            .tokens
            .iter()
            .filter(|t| t.kind != TokenKind::Whitespace && !replaced(t))
            .map(|t| if t.start >= place.end { (t.kind, t.start - place.end + shift, t.end - place.end + shift) } else { (t.kind, t.start, t.end) });
        let mut written_comment = false;
        let is = Lexer::new(self.dialect, &written).filter(|t| {
            let ours = t.kind == TokenKind::LineComment && t.start == at && t.end == at + comment.len();
            written_comment |= ours;
            !ours && t.kind != TokenKind::Whitespace
        });
        was.eq(is.map(|t| (t.kind, t.start, t.end))) && written_comment
    }

    /// Whether token `t` is a comment to the statements around it: a `--` (or MySQL `#`)
    /// comment, or a `/* */` other than the opening (`/*!40101`) or the closing `*/` of a MySQL
    /// executable comment, which the lexer gives as comment tokens around SQL that runs.
    fn is_comment(&self, t: &Token) -> bool {
        match t.kind {
            TokenKind::LineComment => true,
            TokenKind::BlockComment => {
                let s = t.text(self.text);
                let executable = s == "*/" || ((s.starts_with("/*!") || s.starts_with("/*M!")) && !s.ends_with("*/"));
                !(self.exec && executable)
            }
            _ => false,
        }
    }
}

impl Render {
    /// The chart hint of the statement at `stmt` in `text`, as a run reads it
    /// ([`Hints::read`]). It cuts the text for this one statement: a run that reads the hints
    /// of many cuts it once ([`Hints::new`]). None for KQL, whose `render` the service reads.
    pub fn for_statement(engine: Engine, text: &str, stmt: Range<usize>) -> Option<Render> {
        Hints::new(engine, text)?.read(stmt)
    }

    /// What "Write the chart into the query" does to `text` for the statement at `stmt`
    /// ([`Hints::write`]). None for KQL, which asks for its chart with `| render`, and where
    /// writing the comment would change what runs.
    pub fn write_into(&self, engine: Engine, text: &str, stmt: Range<usize>) -> Option<(Range<usize>, String)> {
        Hints::new(engine, text)?.write(self, stmt)
    }
}

/// Whether token `t` is blanks: spaces, tabs, line breaks, byte order marks, or the line break
/// that ends a mysql client command line.
fn blank(t: &Token) -> bool {
    matches!(t.kind, TokenKind::Whitespace | TokenKind::CommandEnd)
}

/// Where the line that byte `from` of `text` is on ends: at its line break, or the text's end.
fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |i| from + i)
}

/// `at` within `text`, moved back to the start of the character it falls in.
fn floor_char(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

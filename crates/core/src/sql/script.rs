//! The statements of a text: where each begins and ends, decided in one place for every pass
//! that works statement by statement (splitting and Ctrl+Enter, Protect, redaction, the MCP
//! check, completion and the drivers), so that none of them cuts the same text differently.
//!
//! The lexer's tokens tile the text. The [`Splitter`] takes them in order and says what each is
//! to the statements: part of one, the terminator that ends one, or a separator line. A
//! [`Script`] is a text cut that way once into [`Piece`]s, the units that are sent, with a
//! [`Stmt`] view of each statement and its [`Head`].
//!
//! A piece and a statement are the same thing but in SQL Server. T-SQL needs no `;` between
//! statements, so one piece may hold several (`UPDATE a SET n = 1` and a `DELETE` on the next
//! line), and a block holds the `;` of the statements in it: there the statements are the ones
//! [`super::tsql`] finds in each `GO` batch, and every pass that judges a statement reads those.
//!
//! A terminator ends its statement unless the statement holds it:
//!
//! - the body of a SQLite trigger, up to its `; END` (also behind `EXPLAIN [QUERY PLAN]`);
//! - a PostgreSQL `BEGIN ATOMIC … END`, with any `CASE … END` inside it;
//! - a parenthesis in PostgreSQL, which psql does not split inside either (`CREATE RULE … DO
//!   (…; …)`), and in SQL Server, where `OPENROWSET('…', 'server';'user';'password', …)` takes
//!   its arguments that way and a `;` can end no statement.
//!
//! MySQL and SQLite cut at every terminator outside strings and comments, as their own clients
//! do. A `GO` line (SQL Server) and a `DELIMITER` line (MySQL) end the statement before them and
//! are pieces of their own. A line the mysql client runs as its own command (`USE db`, `source f`,
//! `\u db`) ends at its line break. The client's `\g` and `\G` end a statement wherever they
//! stand, `\c` drops the statement before it, `\d x` sets the delimiter there, and `\q` ends
//! it. Its other backslash commands inside a statement (`\u db;`, `\W`) are no part of what is
//! sent ([`Stmt::left_out`]): the statement's range in the text holds them, the text sent does
//! not. Every client command but `DELIMITER`, `\d`, `\c` and `\g`, a line of its own or inside a
//! statement, is also a [`Command`] of the script, with what the app does for it
//! ([`ClientCommand`]); a line of its own is a piece of its own and no statement.

use std::ops::Range;

use super::Dialect;
use super::code::{self, Code};
use super::command::ClientCommand;
use super::head::Head;
use super::lexer::{Lexer, Token, TokenKind};
use super::{protect, tsql};

/// What a piece of the text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceKind {
    /// SQL to run.
    Statement,
    /// Only whitespace, comments or a lone terminator, or a MySQL statement up to the mysql
    /// client's `\c`, which drops it: nothing to run.
    Empty,
    /// An MSSQL `GO` line; the batch before it runs `repeat` times.
    BatchSeparator { repeat: u32 },
    /// A MySQL `DELIMITER` line, handled by the client and never sent.
    DelimiterCommand,
    /// Any other mysql client command that is a line of its own (`\u db`, `status`, `source
    /// f`), or the client's `\q` wherever it stands: never sent as written; the script's
    /// [`Command`] at the same place says what the app does instead.
    ClientCommand,
}

/// One piece of the text. The pieces of a text are contiguous and together are the whole text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    /// The whole piece: leading whitespace, the statement, its terminator.
    pub range: Range<usize>,
    /// What to send: the statement from its first token (comments included) to its last, without
    /// the terminator. For separators, the separator line itself.
    pub sql: Range<usize>,
    /// The `;` or custom delimiter that ended the statement, if any.
    pub terminator: Option<Range<usize>>,
    pub kind: PieceKind,
}

impl Piece {
    /// The end of the statement including its terminator.
    pub fn reach(&self) -> usize {
        self.terminator.as_ref().map_or(self.sql.end, |t| t.end)
    }
}

/// What a token is to the statements around it, as the [`Splitter`] decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Whitespace or a comment.
    Trivia,
    /// Part of the open statement, a terminator its body or a parenthesis holds included.
    Code,
    /// A terminator (`;`, the delimiter `DELIMITER` set, MySQL's `\g`) that ends the open
    /// statement.
    Terminator,
    /// The line break that ends a mysql client command line ([`TokenKind::CommandEnd`]): the
    /// open statement ends after it, without a terminator.
    LineEnd,
    /// A `GO` or `DELIMITER` line, or the mysql client's `\q`: it ends the open statement
    /// before it and stands alone.
    Separator,
    /// The mysql client's `\c` ([`TokenKind::ClearCommand`]): the open statement is dropped,
    /// never sent, and the next one starts after it.
    Clear,
}

/// How many significant tokens of a statement the splitter reads its head from: enough for
/// `EXPLAIN QUERY PLAN CREATE TEMP TRIGGER`.
const LEAD: usize = 6;

/// Where a SQLite `CREATE TRIGGER` is: the body holds its terminators until a terminator, then
/// `END`, has come (SQLite's own `sqlite3_complete` reads it so). No statement of a body starts
/// with `END`, and a `CASE … END` never follows a `;`. Counting `BEGIN` and `END` instead was
/// fooled by `begin` as a name (`CREATE TRIGGER … ON begin BEGIN …`), which SQLite allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    /// Not a trigger, or not yet known to be one.
    No,
    /// In the trigger, its `; END` still to come.
    Body,
    /// A terminator of the body came last.
    AfterTerminator,
    /// `; END` came: the next terminator ends the statement.
    Ended,
}

/// What keeps a terminator from ending a statement, per dialect (see the module documentation).
#[derive(Clone, Copy, Debug)]
enum Nesting {
    Sqlite(Trigger),
    Postgres {
        /// The last significant token was the word `BEGIN`: an `ATOMIC` now opens a body. A
        /// plain `BEGIN;` or `BEGIN TRANSACTION` opens nothing.
        after_begin: bool,
        /// `BEGIN ATOMIC` and `CASE` inside it, not yet closed by their `END`.
        blocks: u32,
        parens: u32,
    },
    Mssql {
        parens: u32,
    },
    Mysql,
}

impl Nesting {
    fn new(dialect: Dialect) -> Nesting {
        match dialect {
            Dialect::Sqlite => Nesting::Sqlite(Trigger::No),
            Dialect::Postgres => Nesting::Postgres { after_begin: false, blocks: 0, parens: 0 },
            Dialect::Mssql => Nesting::Mssql { parens: 0 },
            // Nothing nests in MySQL.
            Dialect::Mysql => Nesting::Mysql,
        }
    }

    fn holds_terminators(&self) -> bool {
        match *self {
            Nesting::Sqlite(t) => matches!(t, Trigger::Body | Trigger::AfterTerminator),
            Nesting::Postgres { blocks, parens, .. } => blocks > 0 || parens > 0,
            Nesting::Mssql { parens } => parens > 0,
            Nesting::Mysql => false,
        }
    }

    /// Takes in a terminator that [`Nesting::holds_terminators`] kept in the statement.
    fn held(&mut self) {
        if let Nesting::Sqlite(t @ (Trigger::Body | Trigger::AfterTerminator)) = self {
            *t = Trigger::AfterTerminator;
        }
    }

    /// Takes in the next token of the statement that is neither whitespace, a comment nor a
    /// terminator; `trigger`: the statement's head has just shown it is a SQLite trigger.
    fn see(&mut self, src: &str, t: &Token, trigger: bool) {
        let paren = |parens: &mut u32| match t.kind {
            TokenKind::OpenParen => *parens += 1,
            TokenKind::CloseParen => *parens = parens.saturating_sub(1),
            _ => {}
        };
        match self {
            Nesting::Sqlite(state) => {
                *state = match *state {
                    Trigger::No if trigger => Trigger::Body,
                    Trigger::No => Trigger::No,
                    Trigger::AfterTerminator if t.is_word(src, &["END"]) => Trigger::Ended,
                    Trigger::Body | Trigger::AfterTerminator | Trigger::Ended => Trigger::Body,
                };
            }
            Nesting::Postgres { after_begin, blocks, parens } => {
                if (*after_begin && t.is_word(src, &["ATOMIC"])) || (*blocks > 0 && t.is_word(src, &["CASE"])) {
                    *blocks += 1;
                } else if *blocks > 0 && t.is_word(src, &["END"]) {
                    *blocks -= 1;
                }
                paren(parens);
                *after_begin = t.is_word(src, &["BEGIN"]);
            }
            Nesting::Mssql { parens } => paren(parens),
            Nesting::Mysql => {}
        }
    }
}

/// Decides, one token at a time, where the statements of a text begin and end. It must see
/// every token from where a statement starts: the start of the text, or right after a token it
/// gave [`Role::Terminator`], [`Role::LineEnd`] or [`Role::Separator`].
#[derive(Clone, Debug)]
pub struct Splitter {
    dialect: Dialect,
    nesting: Nesting,
    /// The open statement's first significant tokens, which its head is read from.
    lead: Vec<Token>,
}

impl Splitter {
    /// A splitter for `dialect`. A KQL text, which has no SQL dialect, is cut into blocks by
    /// [`crate::kql`].
    pub fn new(dialect: Dialect) -> Splitter {
        Splitter { dialect, nesting: Nesting::new(dialect), lead: Vec::with_capacity(LEAD) }
    }

    /// What token `t` of `src` is to the statements.
    pub fn feed(&mut self, src: &str, t: &Token) -> Role {
        match t.kind {
            TokenKind::CommandEnd => {
                self.reset();
                Role::LineEnd
            }
            k if k.is_trivia() => Role::Trivia,
            TokenKind::Delimiter if self.nesting.holds_terminators() => {
                self.nesting.held();
                Role::Code
            }
            TokenKind::Delimiter => {
                self.reset();
                Role::Terminator
            }
            TokenKind::BatchSeparator | TokenKind::DelimiterCommand | TokenKind::QuitCommand => {
                self.reset();
                Role::Separator
            }
            TokenKind::ClearCommand => {
                self.reset();
                Role::Clear
            }
            _ => {
                let mut trigger = false;
                if self.lead.len() < LEAD {
                    self.lead.push(*t);
                    trigger = self.dialect == Dialect::Sqlite && {
                        let head = Head::parse(self.dialect, src, &self.lead);
                        head.verb_is(&["CREATE"]) && head.object_is(&["TRIGGER"])
                    };
                }
                self.nesting.see(src, t, trigger);
                Role::Code
            }
        }
    }

    fn reset(&mut self) {
        self.nesting = Nesting::new(self.dialect);
        self.lead.clear();
    }
}

/// A text cut into statements once: its tokens, its pieces, and a view of each statement.
#[derive(Clone, Debug)]
pub struct Script<'s> {
    dialect: Dialect,
    src: &'s str,
    /// Every token; they tile the text.
    tokens: Vec<Token>,
    /// The tokens that are neither whitespace nor comments, terminators and separators
    /// included.
    code: Vec<Token>,
    /// The parentheses of `code` paired, once for every pass that asks about them
    /// ([`Script::paired`]).
    pairs: Vec<isize>,
    /// What the T-SQL rule reads of `code` as a whole, once for every statement it cuts or
    /// looks into ([`tsql::Flow`]); empty in the other dialects.
    flow: tsql::Flow,
    pieces: Vec<Piece>,
    /// The statement of each piece that is one, in order.
    by_piece: Vec<Bounds>,
    /// The statements ([`Script::statements`]): `by_piece` but in SQL Server.
    statements: Vec<Bounds>,
    /// The text ends inside a string, a comment or a quoted name.
    unterminated: bool,
    /// The mysql client's commands, in order ([`Script::commands`]).
    commands: Vec<Command>,
}

/// A mysql client command of a [`Script`], and what the app does for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// Where it is: a line of its own (without its terminator, if it has one) or the command
    /// inside a statement, its argument included.
    pub sql: Range<usize>,
    /// Where it ends with its terminator.
    pub reach: usize,
    /// A line of its own (a [`PieceKind::ClientCommand`] piece), not a command inside a
    /// statement.
    pub line: bool,
    pub what: ClientCommand,
}

/// Where a statement of a [`Script`] is, in the text and among its code tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bounds {
    /// Where it starts: at its first token, or at the comments on the lines before it.
    pub(super) start: usize,
    /// Where its last token ends, the `;` after it left out.
    pub(super) end: usize,
    /// Where it ends with that `;`.
    pub(super) reach: usize,
    /// Its tokens in [`Script::code`], from this index ...
    pub(super) code_start: usize,
    /// ... up to this one, the `;` after it left out.
    pub(super) code_end: usize,
}

impl<'s> Script<'s> {
    /// Cuts `src` into pieces at terminators, `GO` lines, `DELIMITER` lines and the line breaks
    /// that end mysql client commands. Strings, quoted names, comments, dollar quotes and the
    /// bodies and parentheses that hold terminators never split; the content of a MySQL
    /// executable comment (`/*!40101 SET … */`) is code.
    pub fn new(dialect: Dialect, src: &'s str) -> Script<'s> {
        /// The piece being read.
        struct Open {
            start: usize,
            first: Option<usize>,
            last_end: usize,
            has_code: bool,
            code_start: usize,
            /// It is a mysql client command line ([`TokenKind::CommandName`]).
            command: bool,
        }
        impl Open {
            fn new(start: usize, code_start: usize) -> Open {
                Open { start, first: None, last_end: start, has_code: false, code_start, command: false }
            }
            fn close(&self, end: usize, terminator: Option<Range<usize>>) -> Piece {
                let sql = match self.first {
                    Some(f) => f..self.last_end,
                    None => {
                        let at = terminator.as_ref().map_or(end, |t| t.start);
                        at..at
                    }
                };
                let kind = match (self.command, self.has_code) {
                    (true, _) => PieceKind::ClientCommand,
                    (false, true) => PieceKind::Statement,
                    (false, false) => PieceKind::Empty,
                };
                Piece { range: self.start..end, sql, terminator, kind }
            }
        }

        let mut script = Script {
            dialect,
            src,
            tokens: Vec::new(),
            code: Vec::new(),
            pairs: Vec::new(),
            flow: tsql::Flow::default(),
            pieces: Vec::new(),
            by_piece: Vec::new(),
            statements: Vec::new(),
            unterminated: false,
            commands: Vec::new(),
        };
        let mut lexer = Lexer::new(dialect, src);
        let mut splitter = Splitter::new(dialect);
        let mut open = Open::new(0, 0);
        while let Some(t) = lexer.next() {
            let role = splitter.feed(src, &t);
            script.tokens.push(t);
            match role {
                Role::Trivia => {
                    // A command inside a statement (or before one on its line): the delimiter
                    // it ends with is the one in effect after it.
                    if t.kind == TokenKind::ClientCommand
                        && let Some(what) = ClientCommand::parse(t.text(src), lexer.state().delimiter())
                    {
                        script.commands.push(Command { sql: t.start..t.end, reach: t.end, line: false, what });
                    }
                    if t.kind.is_comment() {
                        open.first.get_or_insert(t.start);
                        open.last_end = t.end;
                    }
                }
                Role::Code => {
                    open.command |= t.kind == TokenKind::CommandName;
                    open.first.get_or_insert(t.start);
                    open.last_end = t.end;
                    open.has_code = true;
                    script.code.push(t);
                }
                Role::Terminator | Role::LineEnd => {
                    let terminator = (role == Role::Terminator).then_some(t.start..t.end);
                    script.push(open.close(t.end, terminator), open.code_start);
                    if role == Role::Terminator {
                        script.code.push(t);
                    }
                    open = Open::new(t.end, script.code.len());
                }
                Role::Separator => {
                    if t.start > open.start {
                        script.push(open.close(t.start, None), open.code_start);
                    }
                    let kind = match t.kind {
                        TokenKind::DelimiterCommand => PieceKind::DelimiterCommand,
                        TokenKind::QuitCommand => PieceKind::ClientCommand,
                        _ => {
                            let count = src[t.start + 2..t.end].trim();
                            PieceKind::BatchSeparator { repeat: count.parse::<u32>().unwrap_or(1).max(1) }
                        }
                    };
                    script.code.push(t);
                    script.push(Piece { range: t.start..t.end, sql: t.start..t.end, terminator: None, kind }, script.code.len());
                    open = Open::new(t.end, script.code.len());
                }
                // What came before the `\c` in its statement is never sent: a piece with nothing
                // to run, which ends with the command.
                Role::Clear => {
                    open.first.get_or_insert(t.start);
                    open.last_end = t.end;
                    open.has_code = false;
                    script.push(open.close(t.end, None), open.code_start);
                    open = Open::new(t.end, script.code.len());
                }
            }
        }
        if open.start < src.len() {
            script.push(open.close(src.len(), None), open.code_start);
        }
        script.unterminated = !lexer.state().is_normal();
        script.pairs = code::pairs(&script.code);
        script.statements = match dialect {
            Dialect::Mssql => {
                script.flow = tsql::Flow::new(script.paired());
                tsql::statements(&script)
            }
            _ => script.by_piece.clone(),
        };
        script
    }

    /// Adds `piece`, whose tokens start at `code_start` in `code` and run to the last one so far
    /// (its terminator comes after).
    fn push(&mut self, piece: Piece, code_start: usize) {
        match piece.kind {
            PieceKind::Statement => {
                let (start, end, reach) = (piece.sql.start, piece.sql.end, piece.reach());
                self.by_piece.push(Bounds { start, end, reach, code_start, code_end: self.code.len() });
            }
            PieceKind::ClientCommand => {
                // A command line's argument never holds the delimiter: it is no part of it. The
                // command is read from its name, its first code token, past the comments on the
                // lines above it (`-- note⏎status;`), which its range keeps as a statement's does.
                let name = self.code.get(code_start).map_or(piece.sql.start, |t| t.start);
                if let Some(what) = ClientCommand::parse(&self.src[name.clamp(piece.sql.start, piece.sql.end)..piece.sql.end], "") {
                    self.commands.push(Command { sql: piece.sql.clone(), reach: piece.reach(), line: true, what });
                }
            }
            _ => {}
        }
        self.pieces.push(piece);
    }

    /// The mysql client's commands, lines of their own and inside statements, in the order of
    /// the text: none but in MySQL.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// The dialect the text was cut as.
    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub fn src(&self) -> &'s str {
        self.src
    }

    /// Every token of the text.
    pub fn tokens(&self) -> &[Token] {
        &self.tokens
    }

    /// The tokens that are neither whitespace nor comments, terminators and separators
    /// included.
    pub fn code(&self) -> &[Token] {
        &self.code
    }

    /// [`Script::code`] with its parentheses paired, for the passes that ask about them.
    pub(super) fn paired(&self) -> Code<'_> {
        Code::paired(self.src, &self.code, &self.pairs)
    }

    /// What the T-SQL rule reads of [`Script::code`] as a whole.
    pub(super) fn flow(&self) -> &tsql::Flow {
        &self.flow
    }

    /// The pieces, which together are the whole text.
    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    pub fn into_pieces(self) -> Vec<Piece> {
        self.pieces
    }

    /// Whether the text ends inside a string, a comment or a quoted name.
    pub fn unterminated(&self) -> bool {
        self.unterminated
    }

    /// The statements, in order: the ones of the dialect, so in SQL Server the T-SQL statements
    /// outside any other (see the module documentation), and elsewhere the pieces with SQL to
    /// run.
    pub fn statements(&self) -> impl Iterator<Item = Stmt<'_>> {
        self.statements.iter().map(move |&at| Stmt { script: self, at })
    }

    /// The statement of each piece, in SQL Server the statements of a piece together: what
    /// redaction masks by. The T-SQL rule cuts a statement short when in doubt, which is the
    /// wrong way round for redaction: where it cannot tell which literal holds a secret, it masks
    /// every literal of the statement, and a piece holds every statement written without `;`
    /// between them.
    pub(super) fn piece_statements(&self) -> impl Iterator<Item = Stmt<'_>> {
        self.by_piece.iter().map(move |&at| Stmt { script: self, at })
    }

    /// The statements of the pieces `pieces` (indices into [`Script::pieces`]) together, for
    /// a `GO` batch that is one statement up to its `GO`; None when they hold none.
    pub(super) fn joined(&self, pieces: Range<usize>) -> Option<Bounds> {
        let (from, to) = (self.pieces.get(pieces.start)?.range.start, self.pieces.get(pieces.end.checked_sub(1)?)?.range.end);
        let mut within = self.by_piece.iter().filter(|b| from <= b.start && b.end <= to);
        let first = *within.next()?;
        let last = within.next_back().copied().unwrap_or(first);
        Some(Bounds { end: last.end, reach: last.reach, code_end: last.code_end, ..first })
    }
}

/// One statement of a [`Script`].
#[derive(Clone, Copy, Debug)]
pub struct Stmt<'a> {
    script: &'a Script<'a>,
    at: Bounds,
}

impl<'a> Stmt<'a> {
    /// The script it is a statement of.
    pub(super) fn script(&self) -> &'a Script<'a> {
        self.script
    }

    /// Its range in the text: from its first token (comments included) to its last, without
    /// the `;` after it.
    pub fn range(&self) -> Range<usize> {
        self.at.start..self.at.end
    }

    /// Where it ends with the `;` after it, if one follows (in MySQL the delimiter `DELIMITER`
    /// set, or `\g`).
    pub fn reach(&self) -> usize {
        self.at.reach
    }

    pub fn sql(&self) -> &'a str {
        &self.script.src[self.range()]
    }

    /// Its tokens that are neither whitespace nor comments, without the `;` after it; a
    /// terminator it holds (in a trigger's body, in parentheses, in a T-SQL block) is among
    /// them.
    pub fn tokens(&self) -> &'a [Token] {
        &self.script.code[self.at.code_start..self.at.code_end]
    }

    /// [`Stmt::tokens`] with their parentheses paired: a `(` that closes after the statement is
    /// still open in it, and a `)` whose `(` came before it closes nothing in it.
    pub(super) fn code(&self) -> Code<'a> {
        self.script.paired().slice(self.at.code_start..self.at.code_end)
    }

    /// Every token of its range, whitespace and comments included.
    pub(super) fn all_tokens(&self) -> &'a [Token] {
        let all = &self.script.tokens;
        &all[all.partition_point(|t| t.start < self.at.start)..all.partition_point(|t| t.end <= self.at.end)]
    }

    /// The mysql client's commands inside it ([`TokenKind::ClientCommand`]), which the client
    /// takes out of what it sends and so does the run ([`super::Batch::text`]).
    pub fn left_out(&self) -> Vec<Range<usize>> {
        self.all_tokens().iter().filter(|t| t.kind == TokenKind::ClientCommand).map(|t| t.start..t.end).collect()
    }

    /// Whether the text ends inside a string, a comment or a quoted name of this statement.
    pub(super) fn open(&self) -> bool {
        self.script.unterminated && self.at.end == self.script.src.len()
    }

    /// Where its tokens start in [`Script::code`], for a pass that keeps something per token of
    /// the whole script.
    pub fn at(&self) -> usize {
        self.at.code_start
    }

    pub fn head(&self) -> Head<'a> {
        Head::parse(self.script.dialect, self.script.src, self.tokens())
    }

    /// Whether it is a plain read, as [`super::is_plain_read`] judges a text that holds only
    /// this statement, without lexing it again.
    pub fn reads(&self) -> bool {
        protect::statement_reads(self)
    }

    /// The statements it holds, in order: in T-SQL what an `IF` runs and its `ELSE`, what a
    /// `WHILE` runs, and the statements of a block, each of which may hold others again. Only
    /// T-SQL has statements that hold others outside a routine's body.
    ///
    /// Asking each of those in turn, at every depth, reads about as much as the text: the
    /// script keeps what it found on the way down ([`tsql::Flow`]).
    pub fn held(&self) -> Vec<Stmt<'a>> {
        if self.script.dialect != Dialect::Mssql {
            return Vec::new();
        }
        let toks = self.tokens();
        tsql::held(self.script, self.at.code_start..self.at.code_end)
            .into_iter()
            .map(|r| {
                let end = toks[r.end - 1].end;
                let reach = toks.get(r.end).filter(|t| t.kind == TokenKind::Delimiter).map_or(end, |t| t.end);
                let code_start = self.at.code_start + r.start;
                let at = Bounds { start: toks[r.start].start, end, reach, code_start, code_end: self.at.code_start + r.end };
                Stmt { script: self.script, at }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sqls(d: Dialect, text: &str) -> Vec<&str> {
        Script::new(d, text).statements().map(|s| &text[s.range()]).collect()
    }

    /// The cases where the passes used to cut the same text differently, each now cut once.
    /// Protect, redaction, the MCP check and completion each cut at every terminator (redaction
    /// held one inside parentheses in every dialect), split alone knew the bodies that hold one
    /// and the mysql client's command lines.
    #[test]
    fn one_cut_for_every_pass() {
        let cases: &[(Dialect, &str, &[&str])] = &[
            // SQL Server takes `OPENROWSET`'s arguments with `;` between them: one statement.
            (
                Dialect::Mssql,
                "SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'pw', 'SELECT 1'); SELECT 2",
                &["SELECT * FROM OPENROWSET('SQLNCLI', 'srv';'sa';'pw', 'SELECT 1')", "SELECT 2"],
            ),
            // MySQL and SQLite split as their clients do, parentheses or not.
            (Dialect::Mysql, "select (1; select 2)", &["select (1", "select 2)"]),
            (Dialect::Sqlite, "select (1; select 2)", &["select (1", "select 2)"]),
            (
                Dialect::Sqlite,
                "CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END; SELECT 2",
                &["CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END", "SELECT 2"],
            ),
            (
                Dialect::Postgres,
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END; SELECT 2",
                &["CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END", "SELECT 2"],
            ),
            (Dialect::Mysql, "USE shop\nPREPARE s FROM 'SELECT 1'", &["USE shop", "PREPARE s FROM 'SELECT 1'"]),
        ];
        for (d, text, want) in cases {
            assert_eq!(&sqls(*d, text), want, "{d:?}: {text}");
        }
    }

    /// A statement's tokens are its significant ones, without its terminator but with the ones
    /// it holds; a separator is no statement.
    #[test]
    fn statements_and_their_tokens() {
        let text = "select (1; 2);\n-- c\nGO\nselect 3";
        let script = Script::new(Dialect::Mssql, text);
        let stmts: Vec<Stmt> = script.statements().collect();
        assert_eq!(stmts.len(), 2);
        let words: Vec<&str> = stmts[0].tokens().iter().map(|t| t.text(text)).collect();
        assert_eq!(words, ["select", "(", "1", ";", "2", ")"]);
        assert_eq!(&script.code()[stmts[1].at()..stmts[1].at() + 2], stmts[1].tokens());
        assert_eq!(stmts[1].head().verb(), Some("select"));
        assert!(!script.unterminated());
        assert!(Script::new(Dialect::Postgres, "select 'open").unterminated());
    }

    /// The splitter fed from a statement start cuts as the whole text is cut.
    #[test]
    fn the_splitter_alone_cuts_as_the_script() {
        let text = "USE r9\nSELECT 1; CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 2; END;\nstatus\nSELECT 3";
        for d in [Dialect::Mysql, Dialect::Sqlite] {
            let mut ends = Vec::new();
            let mut splitter = Splitter::new(d);
            for t in Lexer::new(d, text) {
                if matches!(splitter.feed(text, &t), Role::Terminator | Role::LineEnd | Role::Separator) {
                    ends.push(t.end);
                }
            }
            let pieces: Vec<usize> = Script::new(d, text).pieces().iter().map(|p| p.range.end).collect();
            assert_eq!(ends, pieces[..ends.len()], "{d:?}");
        }
    }
}

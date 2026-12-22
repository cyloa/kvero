//! The MCP client's gate for KQL (`docs/dev/plans/PLAN-APPINSIGHTS.md`, section 9): whether a
//! text of the client's may go to the server, and if not, why. [`gate`] holds the whole rule
//! in the order it is applied, and every refusal it can give is a [`Refusal`]. It is closed to
//! what it does not read for certain: a form this module could read otherwise than the server
//! is refused rather than guessed at. What it read of a text it takes comes with its verdict
//! ([`Analysis`]), so the steps after it (the check of the tables it reads against the target)
//! read the text as the gate did, and never read one the gate refused.
//!
//! A word after a `|` that this module does not know is an exception: it goes to the server, with
//! what follows it read as values, so that every call in it is still checked. Whether it is an
//! operator is the server's to say, and only the server tells the client the place of a typo
//! (`| sumarize count()`). On Kustainer (2026-12-22, `kql_kustainer_mcp.rs`) nothing is lost by
//! it. The server reads the whole text before it runs any of it, and refuses a word it does not
//! know as a syntax error. Of the keywords in Microsoft's published grammar, the operators it
//! takes that the lists here lack (`super::words`) either hold no query (`mvexpand`,
//! `project-by-names`, `graph-where-nodes`, `graph-where-edges`, `assert-schema`,
//! `__executeAndCache`) or are read or refused by name (`mvapply`, `__partitionby`).
//!
//! An operator the server learns later, or that Azure Monitor Logs has and Kustainer does not,
//! could hold a query, so a query in the parentheses of such a word is refused
//! ([`Refusal::Operator`]: `| newer (union *)`, `| jion (T | take 1) on a`). What this leaves
//! open is such an operator that reads a table by its name or a wildcard alone (`| newer T`,
//! `| newer (Log*)`), which cannot be told from a column: a saved function's name is refused
//! wherever it stands (`assist::check::kql_tables`), but the wildcard would take views in. An
//! operator like that has to be added to the walk (`super::sources`).
//!
//! The user's own runs are not held to it; the editor's check (`getschema`) refuses only what
//! would run in full ([`super::getschema_query`]).

use std::fmt;
use std::ops::Range;

use super::blocks::batches;
use super::code::CodeBuf;
use super::getschema::query_statement;
use super::lexer::{LITERALS, Lexer};
use super::literal::StringToken;
use super::names::{Name, written_in};
use super::reach::reach;
use crate::query::unclear_characters;
use crate::sql::{Token, TokenKind};

/// How long a text of the client's may be: a query is far shorter, and every step of the gate
/// is linear or close to it, but a text of megabytes would still hold the engine's thread up.
pub const MAX_LEN: usize = 64 * 1024;

/// How deep parentheses, brackets and braces may nest in the MCP client's KQL: far beyond what
/// a query is written with.
pub const MAX_NESTING: usize = 64;

/// Why the gate refuses a text, in the order it looks (see [`gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Longer than [`MAX_LEN`].
    TooLong,
    /// Control or invisible characters, which the server, the app and the user could read
    /// differently (`crate::query::unclear_characters`).
    Characters,
    /// No query: nothing but `let` and `set` statements and comments, or nothing at all.
    Empty,
    /// More than one block (blank lines separate them): the editor runs each on its own, and
    /// the server would read them as one.
    Blocks,
    /// A string whose line ends before its closing quote, or a multi-line string whose text
    /// ends before its closing fence.
    OpenString,
    /// A parenthesis, bracket or brace without its partner, closed by another kind, or nested
    /// deeper than [`MAX_NESTING`].
    Brackets,
    /// A typed literal (`datetime(`, `long(`, … [`LITERALS`]) that the server reads raw up to
    /// the first `)` after it, whatever lies between, where this module reads that `)` inside a
    /// string, a comment or a bracketed name, or there is none: `datetime('1) | … // ')` and
    /// ```` datetime(```1) | … ```) ```` run on Kustainer with all of `| …`, which the check
    /// would read as a string.
    Literal,
    /// A number run into a name or another number with nothing between (`1.5x`), or a character
    /// beyond ASCII outside strings, comments and bracketed names (a letter, a sign, a space of
    /// another script): the server refuses both, or reads them otherwise than this module.
    Name,
    /// A statement that starts with `.`: a management command. The query APIs refuse them as
    /// syntax errors (A1); this catches one before the server, should that change.
    Management,
    /// `externaldata` (or `external_data`, or `inline_external_table`): it reads the URLs the
    /// query names.
    ExternalData,
    /// A function that reads another resource: `workspace()`, `app()`, `resource()`, `adx()`,
    /// `arg()`, and Azure Data Explorer's `cluster()` and `database()`, also by a bracketed name
    /// (`['workspace']('…')`, which the server calls as the function).
    OtherResource,
    /// `evaluate` with a plugin that is not one of [`super::SAFE_PLUGINS`], or whose plugin
    /// cannot be told: one may name its columns after values of the data (`pivot`,
    /// `bag_unpack`), and `getschema` and a run's columns would hand those names to the client,
    /// or call out (`http_request`, `sql_request`, `ai_embeddings`, `python`).
    Plugin,
    /// A call of a function that is neither one of KQL's own nor one the block defines with
    /// `let`: a saved function (also a view, or one named like a keyword: `with()`), or
    /// `table()`, `materialized_view()`, `external_table()`, `graph()`, which reach what the
    /// metadata does not show. What a saved function reads, its columns and their types are not
    /// in the text, so the check cannot see them, and withholding names cannot close what
    /// counting its columns or testing one with `column_ifexists` tells (the second review of
    /// 2026-12-03). A name the gate cannot read for certain where one is defined, called or read
    /// as a table is refused so too. The tables a block reads by name are checked against the
    /// target's metadata apart from this ([`Analysis::sources`]).
    Function,
    /// `union`, `search` or `find` over tables a wildcard names (`union *`, `union App*`,
    /// `find in (App*)`), or `search` and `find` without `in (…)`, which read every table:
    /// the server takes views into these (Kustainer's `union *` and `search` read a view), and
    /// the check cannot see what a view reads.
    Wildcard,
    /// More than one tabular statement (a batch): `getschema` would check the last, and the
    /// ones before it would run in full.
    Batch,
    /// `fork` or `facet` where an operator stands, which give several tables: their branches
    /// would run in full. A name that reads so (`sum(fork)`, `join (fork) on a`) is none.
    ForkOrFacet,
    /// A place the walk cannot read as the server does, refused rather than guessed at: an
    /// operator's option whose value is no name, number, string or literal call
    /// (`union kind=dynamic([1]) PivotF` hid `PivotF` from the check, the review of
    /// 2026-12-03), a place where only a table goes (a query's start, a `union` operand,
    /// `join`'s right side) that holds more than a name, a call or a parenthesized query, or
    /// text nested deeper than the walk follows.
    Unclear,
    /// A word after a `|` that is no operator known here, with a query in its parentheses
    /// (`| newer (union *)`): what an operator the server knows would read there, the check
    /// cannot see.
    Operator,
}

impl Refusal {
    /// What the user is told when the editor's check refuses their block
    /// ([`super::getschema_query`] gives `Empty`, `Batch` and `ForkOrFacet`). The MCP client is
    /// told in its own words (`assist::refusal`), the other refusals among them.
    pub fn message(self) -> &'static str {
        match self {
            Refusal::Empty => "the block holds no query to check, only let or set statements and comments",
            Refusal::Batch => "the block holds more than one query (a batch): check them one at a time, as the ones before the last would run in full",
            Refusal::ForkOrFacet => "a query with fork or facet cannot be checked without running its branches",
            Refusal::TooLong
            | Refusal::Characters
            | Refusal::Blocks
            | Refusal::OpenString
            | Refusal::Brackets
            | Refusal::Literal
            | Refusal::Name
            | Refusal::Management
            | Refusal::ExternalData
            | Refusal::OtherResource
            | Refusal::Plugin
            | Refusal::Function
            | Refusal::Wildcard
            | Refusal::Unclear
            | Refusal::Operator => "the block is one the MCP client's check refuses",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Refusal {}

/// A text of the MCP client's that the gate took, as it read it: its one block, which may run,
/// the names that block reads tables by, and every name it writes. The text is read once for
/// all three, as the gate's steps read it. There is no `Analysis` of a text the gate refuses:
/// the walk that finds the tables stops being complete at the first place it refuses
/// (`PivotF() | union T` gives `T` alone), so its names are never at hand for such a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    block: Range<usize>,
    sources: Vec<String>,
    written: Vec<Name>,
}

impl Analysis {
    /// The one block that may run, as a range of the text the gate read: its lines, the
    /// comments among them too, without the blank lines and comment-only blocks around it.
    pub fn block(&self) -> Range<usize> {
        self.block.clone()
    }

    /// The names the block reads tables by, as the server reads them, in their order and each
    /// once: every name in a place where a table goes (where a query starts, the operands of
    /// `union`, `join` and `lookup`, `in (…)`, `toscalar(…)`, the first argument of a lookup
    /// plugin) that is not one the block defines (`let`, a `let` function's parameter, `as`).
    /// Each has to be one of the tables the target's metadata lists: anything else there (a
    /// saved function or view called by its bare name, `PivotF | count`) is refused
    /// (`assist::check::kql_tables`), as the text alone cannot tell the two apart.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Every name the block writes, wherever it stands, as the server reads it: what
    /// [`super::written_names`] reads of the whole text, read here with the rest. The check of
    /// the tables refuses a text that writes the name of a saved function anywhere.
    pub fn written(&self) -> &[Name] {
        &self.written
    }
}

/// The one block of the MCP client's `text` that may run, with what the gate read of it
/// ([`Analysis`]), or why none may. In this order, each refusal before the steps after it:
///
/// 1. at most [`MAX_LEN`] long, before anything reads it ([`Refusal::TooLong`]);
/// 2. no control or invisible characters (`crate::query::unclear_characters`), so the server,
///    the app and the user read the text alike ([`Refusal::Characters`]);
/// 3. one block (blank lines separate them) that holds a query ([`Refusal::Empty`],
///    [`Refusal::Blocks`]);
/// 4. the whole text, not the block alone, read alike by this module and the server
///    ([`unclear`]): a string or literal still open where the block ends could run on into what
///    the server reads after it. From here on its brackets pair, kind by kind, so every later
///    step finds each group where the server does;
/// 5. what the block reaches past the target, from its tokens alone (a management command,
///    `externaldata`, another resource, a plugin), then from a walk of its grammar (a saved
///    function, a wildcard over tables; `super::sources`), which also gathers the names it
///    reads tables by;
/// 6. one tabular statement, without `fork` or `facet`: what the `getschema` check takes
///    ([`Refusal::Batch`], [`Refusal::ForkOrFacet`], [`Refusal::Empty`]);
/// 7. last, a place the walk could not read for certain ([`Refusal::Unclear`]): a more telling
///    refusal goes first (`set x = T | take 1; print 1` is two queries, the first of them no
///    `set`).
///
/// The block is read once, after step 4, and steps 5 to 7 and the names of the [`Analysis`]
/// all read that one reading. The names the block reads tables by ([`Analysis::sources`]) are
/// checked against the target's metadata apart from this, once it is loaded
/// (`assist::check::kql_tables`).
pub fn gate(text: &str) -> Result<Analysis, Refusal> {
    if text.len() > MAX_LEN {
        return Err(Refusal::TooLong);
    }
    if unclear_characters(text) {
        return Err(Refusal::Characters);
    }
    let mut blocks = batches(text).into_iter();
    let block = match (blocks.next(), blocks.next()) {
        (None, _) => return Err(Refusal::Empty),
        (Some(one), None) => one.sql,
        (Some(_), Some(_)) => return Err(Refusal::Blocks),
    };
    if let Some(why) = unclear(text) {
        return Err(why);
    }
    let buf = CodeBuf::new(&text[block.clone()]);
    let code = buf.code();
    let walked = reach(code);
    if let Some(why) = walked.refusal.filter(|r| *r != Refusal::Unclear) {
        return Err(why);
    }
    query_statement(code)?;
    if let Some(why) = walked.refusal {
        return Err(why);
    }
    // Taken: the walk went through the whole block without refusing, so its names are all of
    // them.
    Ok(Analysis { block, sources: walked.sources, written: written_in(code) })
}

/// What of `text` the gate cannot read for certain as the server does, or `None`: a form where
/// this module's tokens could end elsewhere than the server's. Four reviews in a row found a
/// text the server reads one way and the check another (`datetime('1)`,
/// `union kind=dynamic([1])`, `1abc`), each hiding what came after it from every check; so the
/// client's KQL is held to the forms both read alike, and anything else is refused. For the
/// MCP client's KQL only: the editor's lexer takes any text.
pub(super) fn unclear(text: &str) -> Option<Refusal> {
    let mut lexer = Lexer::new(text);
    let tokens: Vec<Token> = lexer.by_ref().collect();
    if !lexer.state().is_normal() {
        return Some(Refusal::OpenString);
    }
    let mut open: Vec<u8> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        let s = t.text(text);
        match t.kind {
            TokenKind::String if !StringToken::parse(s).is_some_and(|s| s.closed) => return Some(Refusal::OpenString),
            // Beyond ASCII only where both read characters as they are; elsewhere a letter, a
            // sign or a space of another script could be a name's, an operator or nothing.
            TokenKind::String | TokenKind::LineComment | TokenKind::BlockComment | TokenKind::QuotedIdent => {}
            _ if !s.is_ascii() => return Some(Refusal::Name),
            TokenKind::Number => {
                let next = tokens.get(i + 1).filter(|n| n.start == t.end);
                if next.is_some_and(|n| matches!(n.kind, TokenKind::Word | TokenKind::QuotedIdent | TokenKind::Number)) {
                    return Some(Refusal::Name);
                }
            }
            TokenKind::Word
                if LITERALS.contains(&s) && tokens[i + 1..].iter().find(|n| !n.kind.is_trivia()).is_some_and(|n| n.kind == TokenKind::OpenParen) =>
            {
                // The server's literal ends at the first `)` after its `(`: here, that `)` has to
                // be a token of its own, so every token before it lies inside the literal. With
                // space or a comment before the `(`, Kustainer reads no literal (a syntax error,
                // or for `bool` a call: 2026-12-05); held to the same rule all the same.
                let open = tokens[i + 1..].iter().find(|n| !n.kind.is_trivia()).map_or(t.end, |n| n.end);
                let Some(close) = text[open..].find(')').map(|k| open + k) else { return Some(Refusal::Literal) };
                let at = tokens.partition_point(|x| x.start < close);
                if !tokens.get(at).is_some_and(|x| x.start == close && x.kind == TokenKind::CloseParen) {
                    return Some(Refusal::Literal);
                }
            }
            _ => {}
        }
        let (opens, closes) = match (t.kind, s) {
            (TokenKind::OpenParen, _) => (Some(b')'), None),
            (TokenKind::CloseParen, _) => (None, Some(b')')),
            (TokenKind::Operator, "[") => (Some(b']'), None),
            (TokenKind::Operator, "]") => (None, Some(b']')),
            (TokenKind::Operator, "{") => (Some(b'}'), None),
            (TokenKind::Operator, "}") => (None, Some(b'}')),
            _ => (None, None),
        };
        if let Some(c) = opens {
            open.push(c);
            if open.len() > MAX_NESTING {
                return Some(Refusal::Brackets);
            }
        }
        if let Some(c) = closes
            && open.pop() != Some(c)
        {
            return Some(Refusal::Brackets);
        }
    }
    (!open.is_empty()).then_some(Refusal::Brackets)
}

#[cfg(test)]
mod tests;

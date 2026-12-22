//! What completion should offer at a cursor: tables after `FROM`/`JOIN`, a table's columns after
//! `alias.`, elsewhere the columns of the tables the statement names, then keywords. This module
//! only reads the text; [`crate::schema::candidates`] turns the context into names.

use std::ops::Range;

use super::Dialect;
use super::code::{Code, CodeBuf};
use super::decode::ident_text;
use super::keywords::is_reserved;
use super::lexer::{LexPoint, Lexer, Token, TokenKind};
use super::script::{Role, Splitter};

/// A table the statement names, with its alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableRef {
    /// The name parts as the server reads them: unquoted (`["dbo", "Orders"]`), and in
    /// PostgreSQL folded to lower case where they were not quoted.
    pub name: Vec<String>,
    pub alias: Option<String>,
}

impl TableRef {
    /// The table part of the name.
    pub fn table(&self) -> &str {
        self.name.last().map_or("", String::as_str)
    }

    /// Whether `qualifier` (from `qualifier.`) names this table: its alias, or its name when it
    /// has no alias.
    pub fn is_named(&self, qualifier: &str) -> bool {
        match &self.alias {
            Some(a) => a.eq_ignore_ascii_case(qualifier),
            None => self.table().eq_ignore_ascii_case(qualifier),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    /// Inside a string, comment or variable, or naming an alias: offer nothing.
    None,
    /// A table or view name, below `qualifier` (a schema or database) when given.
    Table { qualifier: Vec<String> },
    /// After `x.` outside a table position: the columns of the table `x` names (an alias or a
    /// table), or else the tables of schema `x`.
    Member { qualifier: Vec<String> },
    /// Columns of the statement's tables, then keywords.
    Column,
    /// After `USE`.
    Database,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionContext {
    pub kind: CompletionKind,
    /// The part of the name already typed before the cursor, unquoted.
    pub prefix: String,
    /// The text a chosen candidate replaces: the whole name under the cursor, the part after
    /// the cursor and a closing quote included, since the candidate brings its own quotes. A
    /// quoted name whose closing quote is missing or belongs to other code is replaced up to
    /// the cursor only. Empty at the cursor where no name is typed.
    pub replace: Range<usize>,
    /// The tables of the statement under the cursor.
    pub tables: Vec<TableRef>,
}

/// Words that end a `FROM` list: after them a comma no longer introduces a table.
const CLAUSE_WORDS: &[&str] = &[
    "APPLY", "CROSS", "EXCEPT", "FETCH", "FOR", "FULL", "GROUP", "HAVING", "INNER", "INTERSECT", "JOIN", "LEFT", "LIMIT", "NATURAL", "OFFSET", "ON", "ORDER",
    "OUTER", "OUTPUT", "PIVOT", "RETURNING", "RIGHT", "SELECT", "SET", "UNION", "UNPIVOT", "USING", "VALUES", "WHERE", "WINDOW", "WITH",
];

/// Clause words that keep a `FROM` list going: joins and their conditions.
const FROM_CONTINUES: &[&str] = &["APPLY", "CROSS", "FULL", "INNER", "JOIN", "LEFT", "NATURAL", "ON", "OUTER", "RIGHT", "USING"];

fn ends_from_list(src: &str, t: &Token) -> bool {
    t.is_word(src, CLAUSE_WORDS) && !t.is_word(src, FROM_CONTINUES)
}

/// A part of a table name as the server reads it: unquoted, and in PostgreSQL folded to lower
/// case unless it was quoted, so `Orders` finds `orders` and `"Orders"` finds `Orders`.
pub(super) fn name_part(dialect: Dialect, src: &str, t: &Token) -> String {
    let name = ident_text(src, t);
    if dialect == Dialect::Postgres && t.kind == TokenKind::Word { name.to_ascii_lowercase() } else { name }
}

/// How far past the cursor completion reads the statement around it, for the tables the
/// statement names. Completion runs on keystrokes, and a statement can run on to the end of a
/// long script: an open parenthesis holds every `;` after it in PostgreSQL and SQL Server, as an
/// unfinished trigger body or `BEGIN ATOMIC` does, and while it is being typed it closes nowhere.
/// A table named further on than this is no help at the cursor.
const LOOKAHEAD: usize = 64 * 1024;

/// Works out the completion context for a cursor at byte `cursor` in `text`.
pub fn completion_context(dialect: Dialect, text: &str, cursor: usize) -> CompletionContext {
    completion_context_from(dialect, text, cursor, &LexPoint::start(), &mut Vec::new())
}

/// [`completion_context`], lexing from `from` instead of from the start of the text: a point
/// where a statement starts, which an earlier call put into `starts`. The text must have the
/// same bytes as the one that call was given up to the end of the point's line (see
/// [`LexPoint`]); the context is then the same as from the start, and what it costs no longer
/// grows with the text before the statement. A point past the cursor lexes from the start.
/// [`CompletionCache`] keeps the points and that rule.
///
/// `starts` gets the start of each statement the lexer passes before the cursor's, for the
/// calls to come.
pub(crate) fn completion_context_from(dialect: Dialect, text: &str, cursor: usize, from: &LexPoint, starts: &mut Vec<LexPoint>) -> CompletionContext {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    // Only the tokens of the statement around the cursor are kept, and lexing stops at its end,
    // or [`LOOKAHEAD`] past the cursor. Where a statement ends is the splitter's to say, as for
    // every other pass: a trigger's body or a PostgreSQL parenthesis holds its `;`, a mysql
    // client command line ends at its line break.
    let mut lexer = if from.offset() <= cursor { Lexer::resume(dialect, text, from) } else { Lexer::new(dialect, text) };
    let mut splitter = Splitter::new(dialect);
    let mut stmt: Vec<Token> = Vec::new();
    // Lexing stopped before the end of the text, so the lexer's state there says nothing about
    // the last token kept.
    let mut cut = false;
    while let Some(t) = lexer.next() {
        if t.start > cursor + LOOKAHEAD {
            cut = true;
            break;
        }
        match splitter.feed(text, &t) {
            Role::Terminator | Role::LineEnd | Role::Separator | Role::Clear if t.end <= cursor => {
                stmt.clear();
                starts.push(lexer.point());
            }
            Role::Terminator | Role::Separator | Role::Clear => {
                cut = true;
                break;
            }
            // The line break is whitespace: the statement it ends holds the cursor.
            Role::LineEnd => {
                stmt.push(t);
                break;
            }
            Role::Trivia | Role::Code => stmt.push(t),
        }
    }
    let open_at_end = !cut && !lexer.state().is_normal();
    let significant: Vec<Token> = stmt.iter().copied().filter(|t| !t.kind.is_trivia()).collect();
    let tables = table_refs(dialect, text, &significant);
    let Some(Typed { prefix, replace, start }) = typed(text, &stmt, cursor, open_at_end) else {
        return CompletionContext { kind: CompletionKind::None, prefix: String::new(), replace: cursor..cursor, tables };
    };
    let kind = kind_before(dialect, text, &significant, start);
    CompletionContext { kind, prefix, replace, tables }
}

/// What has been typed of the name the cursor is in or right after ([`typed`]).
struct Typed {
    /// The name up to the cursor, without its opening quote.
    prefix: String,
    /// What a completion replaces: the whole name, or nothing at the cursor.
    replace: Range<usize>,
    /// Where the name starts, or the cursor where there is none.
    start: usize,
}

/// What has been typed at a cursor at byte `cursor`, among the tokens `stmt` of its statement:
/// the word or quoted name it is in or right after. None where nothing completes: in a comment,
/// a string or a client command's argument, also one still open at the end of the text
/// (`open_at_end`), and in a variable.
fn typed(text: &str, stmt: &[Token], cursor: usize, open_at_end: bool) -> Option<Typed> {
    let at = stmt.iter().position(|t| t.start < cursor && cursor <= t.end);
    let mut typed = Typed { prefix: String::new(), replace: cursor..cursor, start: cursor };
    if let Some(i) = at {
        let t = stmt[i];
        let unterminated = open_at_end && i == stmt.len() - 1;
        match t.kind {
            // A client command's argument has no closing quote: its end is where the user is
            // still typing it, as at the end of a line comment.
            TokenKind::LineComment | TokenKind::CommandArgument => return None,
            TokenKind::BlockComment | TokenKind::String if cursor < t.end || unterminated => return None,
            TokenKind::Variable => return None,
            TokenKind::Word => typed = Typed { prefix: text[t.start..cursor].to_string(), replace: t.start..t.end, start: t.start },
            TokenKind::QuotedIdent if cursor < t.end || unterminated => {
                let quote = text[t.start..].chars().next().map_or(1, char::len_utf8);
                let end = if !unterminated && closes_the_name(text, &t, cursor) { t.end } else { cursor };
                typed = Typed { prefix: text[(t.start + quote).min(cursor)..cursor].to_string(), replace: t.start..end, start: t.start };
            }
            _ => {}
        }
    }
    Some(typed)
}

/// What a name that starts at byte `start` is, from the significant tokens of its statement
/// before it: a table after `FROM` and its like (or in a `FROM` list), a database after `USE`,
/// nothing after `AS`, a member after a qualifier (`t.`, `s.t.`), a column anywhere else.
fn kind_before(dialect: Dialect, text: &str, significant: &[Token], start: usize) -> CompletionKind {
    let before: Vec<Token> = significant.iter().copied().filter(|t| t.end <= start).collect();
    // The qualifier, a dotted name ending in the `.` right before the cursor's name (`s.t.`),
    // and where it starts.
    let dot = before.len().checked_sub(1).filter(|&d| before[d].kind == TokenKind::Dot);
    let (j, qualifier) = match dot.and_then(|d| Code::new(text, &before).name_before(d)) {
        Some(name) => (name.first, name.parts().map(|p| name_part(dialect, text, &before[p])).collect()),
        None => (before.len(), Vec::new()),
    };
    let prev = j.checked_sub(1).map(|p| before[p]);
    let first_word = significant.first().filter(|t| t.kind == TokenKind::Word);

    let table_position = match prev {
        Some(p) if p.is_word(text, &["FROM", "JOIN", "INTO", "UPDATE", "TABLE", "TRUNCATE"]) => true,
        Some(p) if p.is_word(text, &["DESCRIBE", "DESC"]) => dialect == Dialect::Mysql && first_word.is_some_and(|f| f.start == p.start),
        Some(p) if p.kind == TokenKind::Comma => in_from_list(CodeBuf::new(text, &before[..j - 1]).code()),
        _ => false,
    };
    if table_position {
        CompletionKind::Table { qualifier }
    } else if prev.is_some_and(|p| p.is_word(text, &["USE"])) && qualifier.is_empty() {
        CompletionKind::Database
    } else if prev.is_some_and(|p| p.is_word(text, &["AS"])) && qualifier.is_empty() {
        CompletionKind::None
    } else if !qualifier.is_empty() {
        CompletionKind::Member { qualifier }
    } else {
        CompletionKind::Column
    }
}

/// What completions in one text remember between keystrokes: the statement starts the last ones
/// passed, with the text they were found in, so the next completion lexes from the start of the
/// statement around the cursor, not from the start of a long script. A start is used while the
/// text is the same up to the end of its line, as [`LexPoint`] needs; another dialect, or
/// another text, only means the starts no longer fit and are found again.
#[derive(Clone, Debug, Default)]
pub struct CompletionCache {
    dialect: Option<Dialect>,
    /// The text, as far as the starts need it: up to the end of the last one's line.
    text: String,
    /// The starts in text order, each with the end of its line (past the line break).
    points: Vec<(LexPoint, usize)>,
}

impl CompletionCache {
    /// The completion context at byte `cursor` of `text`: what [`completion_context`] gives,
    /// lexed from the start of the statement around the cursor when an earlier call found it.
    pub fn context(&mut self, dialect: Dialect, text: &str, cursor: usize) -> CompletionContext {
        self.keep_for(dialect, text);
        let mut found = Vec::new();
        let ctx = completion_context_from(dialect, text, cursor, &self.from(cursor), &mut found);
        self.add(text, found);
        ctx
    }

    /// Where [`CompletionCache::context`] at `cursor` of `text` starts lexing: the statement
    /// start it resumes from, or 0.
    pub fn lexes_from(&mut self, dialect: Dialect, text: &str, cursor: usize) -> usize {
        self.keep_for(dialect, text);
        self.from(cursor).offset()
    }

    /// Drops the starts that `text` no longer has: those on or after the first byte that
    /// differs from the text they were found in, or on its line.
    fn keep_for(&mut self, dialect: Dialect, text: &str) {
        if self.dialect != Some(dialect) {
            *self = CompletionCache { dialect: Some(dialect), ..CompletionCache::default() };
        }
        let same = common_prefix(self.text.as_bytes(), text.as_bytes());
        self.points.retain(|(_, line_end)| *line_end <= same);
        // What is kept is now the same as `text`.
        self.text.truncate(self.points.last().map_or(0, |(_, e)| *e));
    }

    /// The last start at or before `cursor`, or the start of the text.
    fn from(&self, cursor: usize) -> LexPoint {
        self.points.iter().rev().find(|(p, _)| p.offset() <= cursor).map_or_else(LexPoint::start, |(p, _)| p.clone())
    }

    /// Takes in the starts a completion passed in `text`. A start on a line that runs to the end
    /// of the text is not kept: typing on that line could change what the lexer made of it.
    fn add(&mut self, text: &str, found: Vec<LexPoint>) {
        for p in found {
            let Some(nl) = text[p.offset()..].find('\n') else { break };
            let line_end = p.offset() + nl + 1;
            if let Err(i) = self.points.binary_search_by_key(&p.offset(), |(q, _)| q.offset()) {
                self.points.insert(i, (p, line_end));
            }
        }
        let need = self.points.last().map_or(0, |(_, e)| *e);
        if need > self.text.len() {
            self.text.push_str(&text[self.text.len()..need]);
        }
    }
}

/// How many leading bytes `a` and `b` share.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 4096 <= n && a[i..i + 4096] == b[i..i + 4096] {
        i += 4096;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// Whether the closing quote of `t`, a quoted name with the cursor inside, closes the name being
/// completed, so that a chosen name replaces the rest of it and the quote too. A quote typed
/// before other quoted names pairs with the next one's opening quote, and the "rest" would then
/// run on over other code: that shows as a line break in it, an opening bracket in a bracketed
/// name, or a name or another quote right after the closing quote. Only up to the cursor is
/// replaced then, as when the quote is still open.
fn closes_the_name(text: &str, t: &Token, cursor: usize) -> bool {
    let close = text.as_bytes()[t.end - 1];
    let rest = &text[cursor..t.end - 1];
    let after = text[t.end..].chars().next();
    !rest.contains(['\n', '\r'])
        && !(close == b']' && rest.contains('['))
        && !after.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '"' | '\'' | '`' | '['))
}

/// Whether the tokens `before` end inside a `FROM a, b, …` list at the current parenthesis level.
fn in_from_list(before: Code) -> bool {
    let src = before.src;
    before
        .back()
        .map(|j| &before.toks[j])
        .find_map(|t| {
            if t.is_word(src, &["FROM"]) {
                Some(true)
            } else if ends_from_list(src, t) {
                Some(false)
            } else {
                None
            }
        })
        .unwrap_or(false)
}

/// The tables named after `FROM`, `JOIN`, `UPDATE`, `INTO` and `TABLE`, and after commas in a
/// `FROM` list, with their aliases. `significant` holds no whitespace or comments.
pub fn table_refs(dialect: Dialect, src: &str, significant: &[Token]) -> Vec<TableRef> {
    let mut out = Vec::new();
    // Per parenthesis level: whether a comma there continues a FROM list.
    let mut in_from = vec![false];
    let mut i = 0;
    while i < significant.len() {
        let t = significant[i];
        match t.kind {
            TokenKind::OpenParen => {
                in_from.push(false);
                i += 1;
            }
            TokenKind::CloseParen => {
                if in_from.len() > 1 {
                    in_from.pop();
                }
                i += 1;
            }
            TokenKind::Comma if in_from.last() == Some(&true) => {
                i = read_ref(dialect, src, significant, i + 1, false, &mut out);
            }
            TokenKind::Word if t.is_word(src, &["FROM", "JOIN", "UPDATE", "INTO", "TABLE"]) => {
                if t.is_word(src, &["FROM"]) {
                    *in_from.last_mut().expect("never empty") = true;
                } else if !t.is_word(src, &["JOIN"]) {
                    *in_from.last_mut().expect("never empty") = false;
                }
                let paren_ok = t.is_word(src, &["INTO", "TABLE"]);
                i = read_ref(dialect, src, significant, i + 1, paren_ok, &mut out);
            }
            TokenKind::Word if ends_from_list(src, &t) => {
                *in_from.last_mut().expect("never empty") = false;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Reads `name [AS] [alias]` at `i`; returns the index after it. A name followed by `(` is a
/// function call unless `paren_ok` (`INSERT INTO t (a, b)`).
fn read_ref(dialect: Dialect, src: &str, toks: &[Token], mut i: usize, paren_ok: bool, out: &mut Vec<TableRef>) -> usize {
    while i < toks.len() && toks[i].is_word(src, &["ONLY", "LATERAL", "IF", "NOT", "EXISTS", "IGNORE"]) {
        i += 1;
    }
    let mut name = Vec::new();
    // A reserved word starts no table's name.
    if let Some(n) = Code::new(src, toks).name_at(i).filter(|_| !(toks[i].kind == TokenKind::Word && is_reserved(dialect, toks[i].text(src)))) {
        name = n.parts().map(|p| name_part(dialect, src, &toks[p])).collect();
        i = n.next;
    }
    if name.is_empty() {
        return i;
    }
    if !paren_ok && toks.get(i).is_some_and(|t| t.kind == TokenKind::OpenParen) {
        return i;
    }
    let mut alias = None;
    let has_as = toks.get(i).is_some_and(|t| t.is_word(src, &["AS"]));
    let a = if has_as { i + 1 } else { i };
    if let Some(t) = toks.get(a) {
        let usable = match t.kind {
            TokenKind::QuotedIdent => true,
            TokenKind::Word => !is_reserved(dialect, t.text(src)) && !t.is_word(src, CLAUSE_WORDS),
            _ => false,
        };
        if usable {
            alias = Some(ident_text(src, t));
            i = a + 1;
        }
    }
    out.push(TableRef { name, alias });
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` marks the cursor.
    fn ctx(d: Dialect, marked: &str) -> CompletionContext {
        let cursor = marked.find('|').expect("cursor mark");
        let text = marked.replacen('|', "", 1);
        completion_context(d, &text, cursor)
    }

    fn q(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn kinds_at_the_cursor() {
        use CompletionKind::*;
        let cases: Vec<(Dialect, &str, CompletionKind, &str)> = vec![
            (Dialect::Postgres, "select * from |", Table { qualifier: vec![] }, ""),
            (Dialect::Postgres, "select * from ord|", Table { qualifier: vec![] }, "ord"),
            (Dialect::Postgres, "select * from public.ord|", Table { qualifier: q(&["public"]) }, "ord"),
            (Dialect::Postgres, "select * from a join |", Table { qualifier: vec![] }, ""),
            (Dialect::Postgres, "select * from a, |", Table { qualifier: vec![] }, ""),
            (Dialect::Postgres, "select a, | from t", Column, ""),
            (Dialect::Postgres, "select * from t where x in (1, |)", Column, ""),
            (Dialect::Postgres, "select o.| from orders o", Member { qualifier: q(&["o"]) }, ""),
            (Dialect::Postgres, "select o.cu| from orders o", Member { qualifier: q(&["o"]) }, "cu"),
            (Dialect::Postgres, "select 'from |'", None, ""),
            (Dialect::Postgres, "select 1 -- from |", None, ""),
            (Dialect::Postgres, "select x as |", None, ""),
            (Dialect::Postgres, "select 1; select * from |; select 2", Table { qualifier: vec![] }, ""),
            (Dialect::Postgres, "select * from |; select 'never closed", Table { qualifier: vec![] }, ""),
            (Dialect::Postgres, "select * from Public.ord|", Table { qualifier: q(&["public"]) }, "ord"),
            (Dialect::Postgres, "select * from \"Public\".|", Table { qualifier: q(&["Public"]) }, ""),
            (Dialect::Postgres, "select \"Ord|", Column, "Ord"),
            (Dialect::Mssql, "use |", Database, ""),
            (Dialect::Mssql, "select * from erp.dbo.|", Table { qualifier: q(&["erp", "dbo"]) }, ""),
            (Dialect::Mssql, "select * from [my db].|", Table { qualifier: q(&["my db"]) }, ""),
            (Dialect::Mssql, "select @v|", None, ""),
            (Dialect::Mysql, "desc |", Table { qualifier: vec![] }, ""),
            (Dialect::Mysql, "select a from t order by a desc |", Column, ""),
            (Dialect::Sqlite, "insert into |", Table { qualifier: vec![] }, ""),
            (Dialect::Sqlite, "update t set |", Column, ""),
        ];
        for (d, marked, kind, prefix) in cases {
            let c = ctx(d, marked);
            assert_eq!(c.kind, kind, "{d:?}: {marked}");
            assert_eq!(c.prefix, prefix, "{d:?}: {marked}");
        }
        let c = ctx(Dialect::Postgres, "select o.cu|stomer from orders o");
        assert_eq!(c.replace, 9..17);
    }

    /// A chosen name replaces the whole name under the cursor: the part after it and the
    /// closing quote too, so `ord|ers` does not become `ordersers` and `"Order Lines|"` does not
    /// get a second closing quote (bug B73). Nothing past the name goes with it: not what
    /// follows a cursor at its end, nor an operator, a dot or the next part of a qualified
    /// name. A quote with no closing quote of its own on the line (still open, or paired with
    /// the opening quote of a name further on) replaces only up to the cursor.
    #[test]
    fn the_whole_name_under_the_cursor_is_replaced() {
        let cases: Vec<(Dialect, &str, &str)> = vec![
            (Dialect::Sqlite, "select * from ord|ers", "orders"),
            (Dialect::Sqlite, "select * from ord|ers where id = 1", "orders"),
            (Dialect::Sqlite, "select * from orders|", "orders"),
            (Dialect::Sqlite, "select * from orders| o", "orders"),
            (Dialect::Postgres, "select o|.id from orders o", "o"),
            (Dialect::Postgres, "select total|+1 from orders", "total"),
            (Dialect::Postgres, "select * from public.ord|ers o", "orders"),
            (Dialect::Postgres, "select * from pub|lic.orders", "public"),
            (Dialect::Mssql, "select * from erp.db|o.orders", "dbo"),
            (Dialect::Sqlite, "select * from \"Order Lines|\"", "\"Order Lines\""),
            (Dialect::Postgres, "select * from \"Order| Lines\" l", "\"Order Lines\""),
            (Dialect::Postgres, "select * from \"public\".\"Ord|er Lines\".x", "\"Order Lines\""),
            (Dialect::Postgres, "select * from \"Pub|lic\".\"Order Lines\"", "\"Public\""),
            (Dialect::Postgres, "select \"We|i\"\"rd\" from t", "\"Wei\"\"rd\""),
            (Dialect::Mssql, "select * from [Order| Lines] l", "[Order Lines]"),
            (Dialect::Mssql, "select * from dbo.[Order Lines|]", "[Order Lines]"),
            (Dialect::Mysql, "select * from `Order| Lines` where 1", "`Order Lines`"),
            (Dialect::Mysql, "select * from shop.`Order Lines|`", "`Order Lines`"),
            // After a closing quote the name is done: completion adds to it, it eats nothing.
            (Dialect::Sqlite, "select * from \"Order Lines\"| where 1", ""),
            // A quote still open: what follows on to the end of the text is no part of the name.
            (Dialect::Postgres, "select * from \"Ord|\nwhere 1 = 1", "\"Ord"),
            (Dialect::Mssql, "select * from [Ord| where 1 = 1", "[Ord"),
            // A quote typed before other quoted names pairs with the next one's opening quote.
            (Dialect::Sqlite, "select \"cu| from \"Order Lines\"", "\"cu"),
            (Dialect::Postgres, "select \"cu|, \"x\" from t", "\"cu"),
            (Dialect::Mssql, "select [cu| from [dbo].[Order Lines]", "[cu"),
            (Dialect::Mysql, "select `cu| from `Order Lines`", "`cu"),
            (Dialect::Postgres, "select \"cu|\nfrom t\" where 1", "\"cu"),
        ];
        for (d, marked, want) in cases {
            let cursor = marked.find('|').expect("cursor mark");
            let text = marked.replacen('|', "", 1);
            let c = ctx(d, marked);
            assert!(c.replace.start <= cursor && cursor <= c.replace.end, "{d:?}: {marked}: {:?}", c.replace);
            assert_eq!(&text[c.replace.clone()], want, "{d:?}: {marked}");
        }
    }

    /// L21: lexing from the start of the statement around the cursor, at a point an earlier
    /// call found, gives what lexing from the start of the text gives, at every cursor.
    #[test]
    fn lexing_from_a_statement_start_changes_nothing() {
        let scripts = [
            (Dialect::Postgres, "select 1;\nselect * from orders o where o.| = 1; select 'x;'\n-- c;\nselect $$;$$, a from b;"),
            (Dialect::Mssql, "select 1\nGO\nselect * from [a;b] x join |\ngo 2\nupdate t set a = 1;"),
            (Dialect::Mysql, "DELIMITER //\nselect 1; select 2//\nDELIMITER ;\nstatus\nselect * from t where a = 'b;c';\nselect |"),
            (Dialect::Sqlite, "create trigger t after insert on a begin select 1; end; select * from |; pragma x;"),
        ];
        for (d, marked) in scripts {
            let text = marked.replacen('|', "", 1);
            let mut starts = Vec::new();
            let _ = completion_context_from(d, &text, text.len(), &LexPoint::start(), &mut starts);
            assert!(starts.len() >= 2, "{d:?}: {starts:?}");
            for cursor in 0..=text.len() {
                let whole = completion_context(d, &text, cursor);
                for from in starts.iter().filter(|p| p.offset() <= cursor) {
                    assert_eq!(completion_context_from(d, &text, cursor, from, &mut Vec::new()), whole, "{d:?} cursor {cursor} from {}", from.offset());
                }
            }
        }
    }

    /// L21: from a statement start, what lies before it is not lexed at all, however long it
    /// is: text before the point that would change everything (an open quote) changes nothing.
    #[test]
    fn work_does_not_grow_with_the_text_before_the_statement() {
        let prefix = "select 1 from t;\n".repeat(20_000);
        let text = format!("{prefix}select * from ");
        let mut starts = Vec::new();
        let full = completion_context_from(Dialect::Postgres, &text, text.len(), &LexPoint::start(), &mut starts);
        assert_eq!(full.kind, CompletionKind::Table { qualifier: vec![] });
        let last = starts.last().expect("a statement start").clone();
        assert_eq!(last.offset(), prefix.len() - 1, "after the last `;`");
        let mut spoiled = text.clone().into_bytes();
        spoiled[0] = b'\'';
        let spoiled = String::from_utf8(spoiled).unwrap();
        assert_eq!(completion_context(Dialect::Postgres, &spoiled, spoiled.len()).kind, CompletionKind::None, "lexed from the start: one string");
        let mut found = Vec::new();
        assert_eq!(completion_context_from(Dialect::Postgres, &spoiled, spoiled.len(), &last, &mut found), full);
        assert!(found.is_empty(), "no statement start passed: {found:?}");
    }

    #[test]
    fn tables_and_aliases() {
        type Refs<'a> = Vec<(Vec<String>, Option<&'a str>)>;
        let cases: Vec<(Dialect, &str, Refs)> = vec![
            (
                Dialect::Postgres,
                "select | from public.orders o join customers as c on c.id = o.cid, items",
                vec![(q(&["public", "orders"]), Some("o")), (q(&["customers"]), Some("c")), (q(&["items"]), None)],
            ),
            (
                Dialect::Mssql,
                "select | from [dbo].[Order Lines] l with (nolock) left join x on 1=1 where y in (select z from w)",
                vec![(q(&["dbo", "Order Lines"]), Some("l")), (q(&["x"]), None), (q(&["w"]), None)],
            ),
            (Dialect::Postgres, "select | from generate_series(1, 3) g, (select 1) s, t", vec![(q(&["t"]), None)]),
            (Dialect::Mysql, "insert into t (a, b) select | from u", vec![(q(&["t"]), None), (q(&["u"]), None)]),
            (Dialect::Postgres, "update t set a = | where b", vec![(q(&["t"]), None)]),
        ];
        for (d, marked, want) in cases {
            let got: Vec<(Vec<String>, Option<String>)> = ctx(d, marked).tables.into_iter().map(|t| (t.name, t.alias)).collect();
            let want: Vec<(Vec<String>, Option<String>)> = want.into_iter().map(|(n, a)| (n, a.map(str::to_string))).collect();
            assert_eq!(got, want, "{marked}");
        }
    }

    /// The statement around the cursor is the one the splitter finds, as for every other pass:
    /// completion used to cut at every `;`, so inside a trigger's body it saw only the body's
    /// last statement, and in PostgreSQL an open parenthesis did not join what follows.
    #[test]
    fn the_statement_is_the_one_every_pass_cuts() {
        let tables = |d: Dialect, marked: &str| -> Vec<String> { ctx(d, marked).tables.into_iter().map(|t| t.table().to_string()).collect() };
        assert_eq!(
            tables(Dialect::Sqlite, "create trigger t after insert on a begin insert into b select * from a; update c set n = |; end; select * from d"),
            ["b", "a", "c"]
        );
        assert_eq!(tables(Dialect::Postgres, "select * from t where n in (select |;\nselect * from u"), ["t", "u"]);
        // A mysql client command line ends at its line break, and what follows starts afresh.
        let text = "USE shop\nselect * from |";
        let mut starts = Vec::new();
        let c = completion_context_from(Dialect::Mysql, &text.replace('|', ""), text.len() - 1, &LexPoint::start(), &mut starts);
        assert_eq!(c.kind, CompletionKind::Table { qualifier: vec![] });
        assert_eq!(starts.iter().map(LexPoint::offset).collect::<Vec<_>>(), [text.find("select").unwrap()]);
    }

    /// The line break ends a mysql client command line, and what follows it on the next lines
    /// is the next statement's: a cursor in the indentation or on a blank line after `USE shop`
    /// gets that statement's tables (it got none: the whitespace after the line break was still
    /// the `USE` line's).
    #[test]
    fn after_a_client_command_line_the_next_statement_starts() {
        let tables = |marked: &str| -> Vec<String> { ctx(Dialect::Mysql, marked).tables.into_iter().map(|t| t.table().to_string()).collect() };
        assert_eq!(tables("USE shop\n|  select * from t"), ["t"]);
        assert_eq!(tables("USE shop\n|\nselect * from t"), ["t"]);
        assert_eq!(ctx(Dialect::Mysql, "USE |\nselect * from t").kind, CompletionKind::Database);
    }

    /// A mysql client command's argument is no SQL, so nothing completes inside it, as inside a
    /// string, nor at its end, where the user is still typing it: unlike a string it has no
    /// closing quote to be past (it offered SQL there).
    #[test]
    fn nothing_completes_in_a_client_command_argument() {
        assert_eq!(ctx(Dialect::Mysql, "\\u sh|op").kind, CompletionKind::None);
        assert_eq!(ctx(Dialect::Mysql, "source /tmp/f|.sql\nselect * from t").kind, CompletionKind::None);
        for marked in ["\\u sh|", "source /tmp/f|", "help contents|;", "\\u shop|\nselect * from t", "\\. /tmp/f.sql|"] {
            assert_eq!(ctx(Dialect::Mysql, marked).kind, CompletionKind::None, "{marked:?}");
        }
        // The next statement completes as ever.
        assert_eq!(ctx(Dialect::Mysql, "\\u shop\nselect * from |").kind, CompletionKind::Table { qualifier: vec![] });
    }

    /// Past the cursor, completion reads the statement only [`LOOKAHEAD`] bytes far: a
    /// parenthesis still being typed holds every `;` after it in PostgreSQL, and each keystroke
    /// would lex the rest of the script.
    #[test]
    fn past_the_cursor_completion_reads_only_so_far() {
        let tail = "select * from far;\n".repeat(LOOKAHEAD / 16);
        let marked = format!("select * from t where n in (select |;\nselect * from u;\n{tail}select * from last");
        let tables: Vec<String> = ctx(Dialect::Postgres, &marked).tables.into_iter().map(|t| t.table().to_string()).collect();
        assert_eq!(tables[..3], ["t", "u", "far"]);
        assert!(!tables.contains(&"last".to_string()), "{} tables", tables.len());
        // A statement that ends sooner is read to its end.
        assert_eq!(ctx(Dialect::Postgres, "select | from a, b; select * from c").tables.len(), 2);
    }

    /// The cache resumes from the start of the cursor's statement while the text before it, and
    /// the line it is on, stay as they were; another dialect starts afresh.
    #[test]
    fn the_cache_resumes_where_the_text_is_unchanged() {
        let mut cache = CompletionCache::default();
        let text = "select 1;\nselect 2;\nselect * from ";
        let last = text.rfind('\n').unwrap();
        assert_eq!(cache.lexes_from(Dialect::Postgres, text, text.len()), 0);
        assert_eq!(cache.context(Dialect::Postgres, text, text.len()), completion_context(Dialect::Postgres, text, text.len()));
        assert_eq!(cache.lexes_from(Dialect::Postgres, text, text.len()), last);
        assert_eq!(cache.lexes_from(Dialect::Postgres, &format!("{text}o"), text.len() + 1), last, "typed at the end");
        let edited = text.replacen("select 2", "select '2", 1);
        assert_eq!(cache.lexes_from(Dialect::Postgres, &edited, edited.len()), "select 1;".len(), "an edit on its line");
        assert_eq!(cache.context(Dialect::Postgres, &edited, edited.len()).kind, CompletionKind::None, "the quote opens a string");
        assert_eq!(cache.lexes_from(Dialect::Mysql, &edited, edited.len()), 0);
    }
}

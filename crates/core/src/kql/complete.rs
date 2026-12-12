//! What completion offers at a cursor in a KQL text (PLAN-APPINSIGHTS section 6, "Completion,
//! first level", A4): tables, saved functions and `let` names where a query starts (also after
//! `union`, `join`, `lookup` and in `let x = `), the tabular operators right after a `|`, and
//! after that the columns the query has at that point with the functions, followed through the
//! pipes before it ([`super::shape`], A5). After `X.`, `X.a.` or `X['`, where `X` is a
//! `dynamic` column, the keys below it, which the caller has from the results it loaded
//! ([`super::KeyIndex`], section 11); `$left.` and `$right.` in a join's condition offer that
//! side's columns; after any other `.` nothing.
//!
//! The block around the cursor is what is read: the run of non-blank lines it is in, as Run
//! sends it, with a blank line the cursor is on counted as a line of the block (typing there
//! joins it to the lines around it). This module only reads the text and asks a [`Catalog`] for
//! the tables; [`crate::schema::kql_candidates`] turns what it finds into names from the
//! schema cache.

use std::collections::HashSet;
use std::ops::Range;

use super::code::{Code, CodeBuf};
use super::keys::MAX_DEPTH;
use super::lexer::tokenize;
use super::literal::{Delim, StringToken};
use super::names::{ident_text, name_at};
use super::shape::{Catalog, Column, Columns, Eval};
use super::syntax::{Keys, options, right_side};
use super::words::{DASHED, TABULAR_OPERATORS};
use crate::sql::{Token, TokenKind};

#[cfg(test)]
mod tests;

/// The words that start a statement or a query of their own, offered with the tables where a
/// statement starts.
pub const STATEMENT_WORDS: &[&str] = &["let", "set", "declare", "union", "print", "range", "datatable", "externaldata", "search", "find"];

/// The operators that may follow a `|`, in alphabetical order: the tabular operators, the
/// dashed ones as one word, but those that only start a query (`print`, `range` …).
pub fn pipe_operators() -> Vec<&'static str> {
    const SOURCES_ONLY: &[&str] = &["datatable", "externaldata", "print", "range", "find", "materialized_view"];
    let mut out: Vec<&'static str> = TABULAR_OPERATORS.iter().chain(DASHED).copied().filter(|w| !SOURCES_ONLY.contains(w)).collect();
    out.sort_unstable();
    out
}

/// What fits at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// Inside a string or a comment, a name being made up, or after a `.` that is not a
    /// `dynamic` column's.
    Nothing,
    /// Tables, saved functions and `let` names; with the words that start a statement (`let`,
    /// `union`, `print` …) where one starts.
    Sources { statement: bool },
    /// The tabular operators, right after a `|`.
    Operators,
    /// The chart kinds, right after `render`.
    Charts,
    /// The columns at that point of the query, in their order, with the `let` names; the
    /// functions with them in an expression, and `$left` and `$right` in a join's condition.
    Columns { columns: Vec<Column>, functions: bool, sides: bool },
    /// The keys of the `dynamic` column `column` after `column.`, `column['` or deeper
    /// (`column.a.`): `path` holds the keys between the column and the cursor.
    Keys { column: String, path: Vec<String> },
}

/// What completion found at a cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub want: Want,
    /// The names the block's `let`s bound before the cursor.
    pub lets: Vec<String>,
    /// What is typed of the name before the cursor, without the `['` of a bracketed name.
    pub prefix: String,
    /// The text a chosen name replaces: the whole name at the cursor, a bracketed one with its
    /// brackets (the candidate brings its own), or nothing at the cursor where none is typed. A
    /// key replaces its `.` too, as it brings a `.` or brackets of its own ([`super::key_insert`]).
    pub replace: Range<usize>,
    /// The tables whose columns were needed and the catalog does not have yet: the caller loads
    /// them and asks again.
    pub pending: Vec<String>,
}

/// What completion offers at byte `cursor` of `text`, with the tables as `catalog` knows them.
pub fn complete(text: &str, cursor: usize, catalog: &dyn Catalog) -> Completion {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let tokens = tokenize(text);
    let block = block_around(text, &tokens, cursor);
    let block: Vec<Token> = tokens.into_iter().filter(|t| t.start >= block.start && t.end <= block.end).collect();
    let Some(typed) = typed(text, &block, cursor) else {
        return Completion { want: Want::Nothing, lets: Vec::new(), prefix: String::new(), replace: cursor..cursor, pending: Vec::new() };
    };
    let before = CodeBuf::of(text, block.into_iter().filter(|t| !t.kind.is_trivia() && t.end <= typed.start).collect());
    // A bracketed name being typed, which may be a key: `customDimensions['re`.
    let bracket = (typed.start < cursor && text[typed.start..].starts_with('[')).then_some(typed.start);
    let mut eval = Eval::new(catalog);
    let want = Place { eval: &mut eval, code: before.code(), open: Vec::new(), bracket }.want();
    let mut replace = typed.replace;
    if matches!(want, Want::Keys { .. })
        && bracket.is_none()
        && let Some(dot) = before.code().last()
    {
        replace.start = dot.start;
    }
    Completion { want, lets: eval.let_names(), prefix: typed.prefix, replace, pending: eval.pending }
}

/// The block the cursor is in: from after the last blank line before it to the first blank
/// line after it. A blank line the cursor is on separates nothing, as typing there would make
/// it a line of the block.
fn block_around(text: &str, tokens: &[Token], cursor: usize) -> Range<usize> {
    let (mut from, mut to) = (0, text.len());
    for t in tokens.iter().filter(|t| t.kind == TokenKind::Whitespace) {
        let breaks: Vec<usize> = t.text(text).match_indices('\n').map(|(i, _)| t.start + i).collect();
        // Two line breaks in one white space token have only blanks between them: a blank line.
        for w in breaks.windows(2) {
            if w[1] < cursor {
                from = from.max(w[1] + 1);
            } else if w[0] >= cursor {
                to = to.min(w[0]);
            }
        }
    }
    from..to.max(from)
}

/// What has been typed at the cursor ([`typed`]).
struct Typed {
    prefix: String,
    replace: Range<usize>,
    /// Where the name being typed starts, or the cursor where none is.
    start: usize,
}

/// What has been typed at byte `cursor`, among the tokens of its block: the word or bracketed
/// name it is in or right after, a dashed operator name as one (`project-aw`). None where
/// nothing completes: in a comment or a string, or inside a number or an operator.
fn typed(text: &str, block: &[Token], cursor: usize) -> Option<Typed> {
    let at = block.iter().position(|t| t.start < cursor && cursor <= t.end);
    let none = Typed { prefix: String::new(), replace: cursor..cursor, start: cursor };
    let Some(i) = at else { return Some(none) };
    let t = block[i];
    let s = t.text(text);
    match t.kind {
        TokenKind::Whitespace => Some(none),
        TokenKind::LineComment | TokenKind::Number => None,
        TokenKind::String => {
            // `['Ord` while it is typed: a `[`, then a string that is still open.
            let bracket = i.checked_sub(1).map(|p| block[p]).filter(|b| b.is_op(text, "[") && b.end == t.start);
            let string = StringToken::parse(s);
            let closed = string.as_ref().is_some_and(|s| s.closed);
            match (bracket, string) {
                (Some(b), Some(string)) if !closed && matches!(string.delim, Delim::Quote(_)) => {
                    let from = (t.start + string.body.start).min(cursor);
                    Some(Typed { prefix: text[from..cursor].to_string(), replace: b.start..cursor, start: b.start })
                }
                _ if cursor < t.end || !closed => None,
                _ => Some(none),
            }
        }
        TokenKind::QuotedIdent if cursor < t.end => {
            let open = if s[1..].starts_with('@') { 3 } else { 2 };
            let from = (t.start + open).min(cursor);
            Some(Typed { prefix: text[from..cursor].to_string(), replace: t.start..t.end, start: t.start })
        }
        TokenKind::Word => {
            let start = dashed_start(text, block, i, cursor).unwrap_or(t.start);
            Some(Typed { prefix: text[start..cursor].to_string(), replace: start..t.end, start })
        }
        // `project-` with the rest of the name still to come.
        TokenKind::Operator if s == "-" && cursor == t.end => match dashed_start(text, block, i, cursor) {
            Some(start) => Some(Typed { prefix: text[start..cursor].to_string(), replace: start..cursor, start }),
            None => Some(none),
        },
        _ if cursor < t.end => None,
        _ => Some(none),
    }
}

/// Where a dashed operator name being typed starts, when the tokens up to `block[i]` are its
/// words and dashes written together (`project`, `-`, `aw`) and they begin one of the names.
fn dashed_start(text: &str, block: &[Token], i: usize, cursor: usize) -> Option<usize> {
    let mut j = i;
    while j >= 1 && block[j - 1].end == block[j].start && (block[j - 1].kind == TokenKind::Word || block[j - 1].is_op(text, "-")) {
        j -= 1;
    }
    let start = block[j].start;
    let typed = &text[start..cursor];
    (j < i && block[j].kind == TokenKind::Word && DASHED.iter().any(|d| d.starts_with(typed))).then_some(start)
}

/// What a group still open at the cursor holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    /// A query of its own: `join (`, `union (`, `materialize(`, `(` where a query starts.
    Query,
    /// Operators applied to the pipe's columns at that point: `fork (`, `facet … with (`,
    /// `mv-apply … on (`, `partition by x (`.
    Branch,
    /// A function's body, statements: `let f = (a: int) {`.
    Body,
    /// An expression: a call's arguments, a list, an index.
    Expression,
}

/// What the group opened at token `open` of `code` holds, from the tokens of its pipe's
/// segment before it (`seg`) and what it holds so far outside the groups open in it (`inner`).
fn group_kind(code: Code, open: usize, seg: Code, inner: Code) -> Group {
    let src = code.src;
    if code.op(open, "{") {
        return Group::Body;
    }
    if !code.kind_is(open, TokenKind::OpenParen) {
        return Group::Expression;
    }
    let Some(prev) = seg.len().checked_sub(1) else { return Group::Query };
    if seg.word(prev, &["materialize", "toscalar"]) {
        return Group::Query;
    }
    if seg.word(0, &["join", "lookup"]) && join_condition(seg.from(1)).is_none_or(|c| c.is_empty()) {
        return Group::Query;
    }
    if seg.word(0, &["union"]) {
        return Group::Query;
    }
    if seg.word(0, &["fork"])
        || (seg.word(0, &["facet"]) && seg.word(prev, &["with"]))
        || (seg.word(0, &["mv-apply"]) && seg.word(prev, &["on"]))
        || (seg.word(0, &["partition"]) && prev >= 1 && seg.word(prev - 1, &["by"]))
    {
        return Group::Branch;
    }
    // `in (T | project x)`: a query where a list of values could be.
    let list = seg.word(prev, &["in", "!in", "in~", "!in~", "has_any", "has_all"]);
    if list && inner.find(|t| t.is_op(src, "|")).is_some() { Group::Query } else { Group::Expression }
}

/// The condition of a `join` or `lookup` (`rest` follows its word), from its `on` or `where`
/// on, as the gate reads where the right side ends ([`syntax::right_side`]): empty while the
/// cursor is still in the right side; none when an option is one the gate could not read.
fn join_condition(rest: Code) -> Option<Code> {
    let opts = options(rest, Keys::Any).ok()?;
    Some(right_side(rest.from(opts.end)).1)
}

/// Works out the place of the cursor, following the block's `let`s and pipes as it goes, and
/// going down into the groups still open at the cursor one after the other: in a loop, as
/// deep as they go, each token looked at once on the way. Every place passed is the rest of
/// the tokens from some point to the cursor, so it is named by where it starts.
struct Place<'e, 'a> {
    eval: &'e mut Eval<'a>,
    /// The block's tokens before what is typed at the cursor.
    code: Code<'a>,
    /// The groups still open at the cursor, in the statement it is in: the indexes in `code`
    /// of their opening tokens, outermost first.
    open: Vec<usize>,
    /// Where a bracketed name being typed at the cursor starts (`['re`), if one is.
    bracket: Option<usize>,
}

/// A place on the way to the cursor, or the cursor's.
enum Step {
    /// A function's body, statements, from here.
    Body(usize),
    /// A query from here: the shape a branch starts from, and whether the query starts a
    /// statement of the block.
    Query(usize, Option<Columns>, bool),
    Found(Want),
}

impl<'a> Place<'_, 'a> {
    /// What fits at the cursor: the `let`s of the block's statements before the cursor's, then
    /// the place in that one.
    fn want(mut self) -> Want {
        let code = self.code;
        let statements = code.split(|t| t.kind == TokenKind::Delimiter);
        let (last, earlier) = statements.split_last().expect("split gives one part at least");
        for s in earlier {
            self.eval.statement(*s);
        }
        let start = code.len() - last.len();
        self.open = last.open_groups().into_iter().map(|i| start + i).collect();
        let mut step = self.statement(start);
        loop {
            step = match step {
                Step::Found(want) => return want,
                Step::Body(at) => self.body(at),
                Step::Query(at, input, top) => self.query(at, input, top),
            };
        }
    }

    /// The outermost group still open at the cursor that opens at `at` or after.
    fn open_from(&self, at: usize) -> Option<usize> {
        self.open.get(self.open.partition_point(|&o| o < at)).copied()
    }

    /// The tokens from `at` that are outside the groups still open there: up to the next of
    /// them. What lies in those comes later on the way down.
    fn outside_open(&self, at: usize) -> Code<'a> {
        self.code.slice(at..self.open_from(at).unwrap_or(self.code.len()))
    }

    /// A function's body up to the cursor, from `at`, after its `{`: its parameters, the `let`s
    /// of the statements before the cursor's, then the place in that one.
    fn body(&mut self, at: usize) -> Step {
        if let Some(params) = self.params_before(at - 1) {
            self.eval.enter_body(params);
        }
        let head = self.outside_open(at);
        let statements = head.split(|t| t.kind == TokenKind::Delimiter);
        let (last, earlier) = statements.split_last().expect("split gives one part at least");
        for s in earlier {
            self.eval.statement(*s);
        }
        self.statement(at + head.len() - last.len())
    }

    /// The tokens in the parentheses right before the `{` at `brace`, which declare the
    /// parameters of the function whose body it opens; none for a `{` without them.
    fn params_before(&self, brace: usize) -> Option<Code<'a>> {
        let close = brace.checked_sub(1)?;
        if !self.code.kind_is(close, TokenKind::CloseParen) {
            return None;
        }
        let open = self.code.open_of(close)?;
        self.code.kind_is(open, TokenKind::OpenParen).then(|| self.code.slice(open + 1..close))
    }

    /// The place in the statement from `at`: after `let x =` a query (or a value), elsewhere
    /// in `let`, `set` and the like a name being made up, else a query.
    fn statement(&mut self, at: usize) -> Step {
        let s = self.code.from(at);
        if s.is_empty() {
            return Step::Found(Want::Sources { statement: true });
        }
        if s.word(0, &["let"]) {
            return match name_at(s, 1).filter(|n| s.op(n.next, "=")) {
                Some(n) => Step::Query(at + n.next + 1, None, false),
                None => Step::Found(Want::Nothing),
            };
        }
        if s.kind_is(0, TokenKind::Dot) || typing_a_statement(s) {
            return Step::Found(Want::Nothing);
        }
        Step::Query(at, None, true)
    }

    /// The place in a query from `at` up to the cursor: in a group still open there, if it
    /// holds a query, a branch or a body; else in the last segment of its pipe. `input` is the
    /// shape a branch starts from, whose segments are all operators; `top` says the query
    /// starts a statement of the block.
    fn query(&mut self, at: usize, input: Option<Columns>, top: bool) -> Step {
        let code = self.code;
        let pipe = |t: &Token| t.is_op(code.src, "|");
        if let Some(g) = self.open_from(at) {
            let segs = code.slice(at..g).split(pipe);
            let seg = segs[segs.len() - 1];
            match group_kind(code, g, seg, self.outside_open(g + 1)) {
                Group::Body => return Step::Body(g + 1),
                Group::Query => return Step::Query(g + 1, None, false),
                Group::Branch => {
                    let shape = self.shape_before(&segs[..segs.len() - 1], input);
                    return Step::Query(g + 1, Some(shape), false);
                }
                Group::Expression => {
                    if let Some(inner) = self.query_inside(g + 1) {
                        return Step::Query(inner, None, false);
                    }
                }
            }
        }
        let segs = code.from(at).split(pipe);
        let (seg, done) = segs.split_last().expect("split gives one part at least");
        if done.is_empty() && input.is_none() {
            return Step::Found(self.source(*seg, top));
        }
        let shape = self.shape_before(done, input);
        if seg.is_empty() {
            return Step::Found(Want::Operators);
        }
        Step::Found(self.operator(shape, *seg))
    }

    /// In an expression still open at the cursor, from `at`: where a query nested in it starts
    /// (`toscalar(T | …`, `in (T | …`), if there is one.
    fn query_inside(&self, mut at: usize) -> Option<usize> {
        let code = self.code;
        while let Some(g) = self.open_from(at) {
            let kind = group_kind(code, g, code.slice(at..g), self.outside_open(g + 1));
            if kind == Group::Query && code.kind_is(g, TokenKind::OpenParen) && g > at {
                return Some(g + 1);
            }
            at = g + 1;
        }
        None
    }

    /// The shape after the segments `segs`: the first a source unless `input` is given.
    fn shape_before(&mut self, segs: &[Code<'a>], input: Option<Columns>) -> Columns {
        let mut it = segs.iter();
        let mut shape = match input {
            Some(s) => s,
            None => it.next().map_or_else(Columns::default, |s| self.eval.source(*s)),
        };
        for s in it {
            shape = self.eval.operator(shape, *s);
        }
        shape
    }

    /// The place in a query's first segment, its source.
    fn source(&mut self, seg: Code<'a>, top: bool) -> Want {
        if seg.is_empty() {
            return Want::Sources { statement: top };
        }
        if seg.word(0, &["union"]) {
            return union_list(seg.from(1));
        }
        if seg.word(0, &["print", "range"]) {
            // Their expressions hold values only: functions and `let`s.
            return Want::Columns { columns: Vec::new(), functions: true, sides: false };
        }
        // After a table's name comes a `|`; in `datatable` and the like, values.
        Want::Nothing
    }

    /// The place in an operator's segment, with the columns before it.
    fn operator(&mut self, shape: Columns, seg: Code<'a>) -> Want {
        let rest = seg.from(1);
        let word = if seg.kind_is(0, TokenKind::Word) { seg.text(0) } else { "" };
        if matches!(word, "join" | "lookup") {
            return self.join(shape, seg);
        }
        if let Some(keys) = self.keys(&shape, seg) {
            return keys;
        }
        if seg.last().is_some_and(|t| t.kind == TokenKind::Dot) {
            return Want::Nothing;
        }
        match word {
            "" | "as" => Want::Nothing,
            "union" => union_list(rest),
            // The chart kind first; then only its `with (…)` names columns.
            "render" if rest.is_empty() => Want::Charts,
            "render" if rest.open_groups().is_empty() => Want::Nothing,
            _ => Want::Columns { columns: shape.into_list(), functions: true, sides: false },
        }
    }

    /// After `X.`, `X.a.` or `X['` at the end of `seg`, where `X` is a `dynamic` column of
    /// `shape` (or of unknown type), or one `shape` may have when it is not exact: the column and
    /// the keys after it. A key is joined to what it is a key of by a `.`, or written right
    /// after it in brackets (`X['a'].`); nothing is offered deeper than the keys are kept.
    fn keys(&self, shape: &Columns, seg: Code<'a>) -> Option<Want> {
        let last = seg.last()?;
        let mut end = match self.bracket {
            Some(at) if last.end == at => seg.len(),
            Some(_) => return None,
            None if last.kind == TokenKind::Dot => seg.len() - 1,
            None => return None,
        };
        let mut path = Vec::new();
        let column = loop {
            let i = end.checked_sub(1)?;
            let t = seg[i];
            if !matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent) {
                return None;
            }
            let name = ident_text(seg.src, &t);
            let prev = i.checked_sub(1).map(|p| seg[p]);
            if prev.is_some_and(|p| p.kind == TokenKind::Dot) {
                end = i - 1;
            } else if t.kind == TokenKind::QuotedIdent && prev.is_some_and(|p| p.end == t.start && matches!(p.kind, TokenKind::Word | TokenKind::QuotedIdent)) {
                end = i;
            } else {
                break name;
            }
            path.push(name);
            if path.len() >= MAX_DEPTH {
                return None;
            }
        };
        path.reverse();
        let dynamic = match shape.get(&column) {
            Some(c) => c.is_dynamic(),
            None => !shape.exact,
        };
        dynamic.then_some(Want::Keys { column, path })
    }

    /// The place in a `join` or `lookup`: the right side's table before `on`, a side's columns
    /// after `$left.` or `$right.`, both sides' after `on`. The options and the right side are
    /// read as the gate reads them.
    fn join(&mut self, left: Columns, seg: Code<'a>) -> Want {
        let src = seg.src;
        let rest = seg.from(1);
        let on_or_where = |t: &Token| t.kind == TokenKind::Word && matches!(t.text(src), "on" | "where");
        if rest.last().is_some_and(|t| t.is_op(src, "=")) && rest.find(on_or_where).is_none() {
            // An option's value: `kind=`.
            return Want::Nothing;
        }
        let Ok(opts) = options(rest, Keys::Any) else { return Want::Nothing };
        let after = rest.from(opts.end);
        let (table, condition) = right_side(after);
        if condition.is_empty() {
            return if after.is_empty() { Want::Sources { statement: false } } else { Want::Nothing };
        }
        let right = self.eval.tabular(table);
        let n = seg.len();
        if n >= 2 && seg.kind_is(n - 1, TokenKind::Dot) {
            return match seg.text(n - 2) {
                "$left" => Want::Columns { columns: left.into_list(), functions: false, sides: false },
                "$right" => Want::Columns { columns: right.into_list(), functions: false, sides: false },
                _ => Want::Nothing,
            };
        }
        // The left side's columns, then the right side's whose names it has not.
        let mut columns = left.into_list();
        let mut seen: HashSet<String> = columns.iter().map(|c| c.name.clone()).collect();
        for c in right.into_list() {
            if seen.insert(c.name.clone()) {
                columns.push(c);
            }
        }
        Want::Columns { columns, functions: false, sides: true }
    }
}

/// The place in a `union`'s list of tables (`rest` follows the word `union`): a table after
/// the word, its options or a comma; nothing in an option's value or right after a table. The
/// options are read as the gate reads them.
fn union_list(rest: Code) -> Want {
    if rest.last().is_some_and(|t| t.is_op(rest.src, "=")) {
        return Want::Nothing;
    }
    let Ok(opts) = options(rest, Keys::Any) else { return Want::Nothing };
    let after = rest.from(opts.end);
    if after.is_empty() || after.last().is_some_and(|t| t.kind == TokenKind::Comma) { Want::Sources { statement: false } } else { Want::Nothing }
}

/// Whether `s`, a statement up to the cursor, is a `set`, `declare`, `alias` or `restrict`
/// statement being typed: the word alone, or a word after it (`set notruncation`, `restrict
/// access`). Before anything else, a pipe above all, the word names a table or a `let`, as the
/// gate reads a whole statement (`let restrict = T; restrict | where`).
fn typing_a_statement(s: Code) -> bool {
    s.word(0, &["set", "declare", "alias", "restrict"]) && (s.len() == 1 || s.kind_is(1, TokenKind::Word))
}

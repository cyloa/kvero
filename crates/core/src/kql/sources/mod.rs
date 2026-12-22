//! What a KQL block reads, for the MCP client's checks (PLAN-APPINSIGHTS section 9): the
//! names in the places where a table goes, and every call. Over MCP a block may read only what
//! the check can see: the target's tables (the metadata lists them and their columns), what
//! the block itself defines, and KQL's own functions. A saved function or view is code the
//! text does not show: its columns can be named after values of the data, and their count and
//! types tell a value a letter at a time (`PivotF() | project-keep ['hun*']`, the second review
//! of 2026-12-03), which withholding names cannot close. So a call of anything but KQL's own
//! functions and the block's `let` functions is refused here ([`Refusal::Function`]), and so
//! are `union`, `search` and `find` over a wildcard or every table ([`Refusal::Wildcard`]),
//! which the server lets read views. The names in table places are only gathered: the caller
//! looks them up in the target's metadata ([`super::Analysis::sources`]).
//!
//! How the server reads a name, checked against Kustainer (2026-12-03):
//!
//! - A saved function without parameters is called by its bare name where a table goes
//!   (`PivotF | count`, `union PivotF`, `join PivotF on N`, `in (PivotF)`, `toscalar(PivotF)`,
//!   the first argument of `ipv4_lookup`), also when it is named like an operator or keyword
//!   (`take | count`, `evaluate | count`): such a word is a name there unless the operator's own
//!   grammar follows it. Where a scalar goes, a bare name is a column, or a saved function that
//!   gives a scalar, called in a comparison (`where Secret == ScalarF`, `NumF > 1`; the
//!   hardening review of 2026-12-03), which the walk cannot tell from a column: the caller
//!   refuses a block that writes the name of any of the target's functions anywhere
//!   (`assist::check::kql_tables`). A parenthesized query is no scalar.
//! - A place where only a query goes (a statement, a `union` operand, `join`'s right side)
//!   holds a name, a call or a parenthesized query and nothing after it, or is refused
//!   ([`Refusal::Unclear`]): read as a value, the rest would hide the names in it.
//! - A call `f(…)` calls a saved function whose name is no built-in one: KQL's own functions
//!   cannot be the name of a saved one (`.create function strlen()` is refused, "reserved"),
//!   but `with`, `on`, `view`, `step`, `declare`, `access`, `toscalar`, `materialize` and most
//!   operator words can, and `with()` then calls it. `toscalar(` and `materialize(` stay the
//!   built-in ones as plain words; KQL's string operators, `by`, `to`, `typeof`, `title` and the
//!   type names are keywords in an expression, so `has (…)` is no call. A bracketed name is
//!   always a name: `['toscalar'](…)` calls the saved function.
//! - `let` names shadow saved functions from the end of their statement on (`let PivotF =
//!   PivotF | take 1` reads the saved one in its body), within the braces they are in; so do a
//!   `let` function's parameters inside its body, and `as` names from the `as` on.
//!
//! The grammar it reads by (statements, `let` forms, options, `join`'s right side) is
//! `super::syntax`'s, which the predicted shape and completion read by too.

use std::collections::HashSet;

use super::code::Code;
use super::functions::{IN_LISTS, LOOKUP_PLUGINS, NOT_CALLED, OPERATOR_WORDS, SOURCE_OPERATORS, is_built_in, keyword_before_group};
use super::gate::Refusal;
use super::names::{Name, name_at};
use super::syntax::{Keys, LetBody, Statement, apply_on, graph_partition, let_body, options, param, partition_group, right_side, statement_kind, statements};
use super::words::{DASHED, STRING_OPERATORS, TABULAR_OPERATORS};
use crate::sql::TokenKind;

/// What a walk over a block found.
#[derive(Debug, Default)]
pub(super) struct Walk {
    /// The first thing found that a block may not do over MCP.
    pub refusal: Option<Refusal>,
    /// The names in table places the block does not define, in order, each once. All of them
    /// only when there is no `refusal`: the walk goes on past a place it refuses, but not into
    /// what it could not read there (`PivotF() | union T` gives `T` alone). The gate hands them
    /// on only for a block it takes ([`super::Analysis::sources`]).
    pub sources: Vec<String>,
}

/// Walks `code` (a block).
pub(super) fn walk(code: Code) -> Walk {
    let mut w = Walker { scopes: vec![Vec::new()], walk: Walk::default(), seen: HashSet::new(), depth: 0, unknown: false };
    w.block(code, true);
    w.walk
}

/// How deep the walk goes into nested groups and pipes before it gives up and refuses: far
/// beyond what a query is written with, short of the stack's end.
const MAX_DEPTH: usize = 200;

/// What a name the block defines stands for.
#[derive(Clone, Debug)]
enum Def {
    /// A `let` function: for each parameter, whether it takes a table (`T:(*)`).
    Function(Vec<bool>),
    /// A `declare pattern` with a body (`declare pattern P = ...`).
    Pattern,
    /// Anything else: a value, a table, a parameter, an `as` name, an alias.
    Name,
}

struct Walker {
    /// The names defined so far, innermost braces last.
    scopes: Vec<Vec<(String, Def)>>,
    walk: Walk,
    /// The names in `walk.sources`, so that a block of thousands costs their number.
    seen: HashSet<String>,
    depth: usize,
    /// Inside an operator the walk does not know ([`known_operator`]), and not in a query it
    /// reads there: a query in its groups is refused ([`Walker::group`]).
    unknown: bool,
}

impl Walker {
    fn refuse(&mut self, why: Refusal) {
        self.walk.refusal.get_or_insert(why);
    }

    fn define(&mut self, name: String, def: Def) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name, def));
        }
    }

    fn defined(&self, name: &str) -> Option<&Def> {
        self.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|(n, _)| n == name).map(|(_, d)| d)
    }

    /// A name in a table place: the block's own, or one the metadata must list.
    fn source(&mut self, name: &str) {
        if self.defined(name).is_none() && self.seen.insert(name.to_string()) {
            self.walk.sources.push(name.to_string());
        }
    }

    /// `n`, refused when the walk cannot read it for certain: a name it defines, calls or reads
    /// as a table has to be the one the server reads, or the walk could take a saved function
    /// for something else.
    fn sure(&mut self, n: Name) -> Name {
        if !n.exact {
            self.refuse(Refusal::Function);
        }
        n
    }

    /// The name at token `i` of `code`, refused unless read for certain ([`Walker::sure`]).
    fn name(&mut self, code: Code, i: usize) -> Option<Name> {
        name_at(code, i).map(|n| self.sure(n))
    }

    /// `walk` one level deeper; past [`MAX_DEPTH`] it is not walked, and refused as a place
    /// the walk cannot read.
    fn nested(&mut self, walk: impl FnOnce(&mut Self)) {
        if self.depth >= MAX_DEPTH {
            return self.refuse(Refusal::Unclear);
        }
        self.depth += 1;
        walk(self);
        self.depth -= 1;
    }

    /// The statements of a block, or of a function's braces. `strict`: each query statement
    /// stands where only a query goes ([`Walker::table`]); not so in a `let` function's body,
    /// which may end in a value, nor in braces met among values, which are a `dynamic({…})`
    /// bag's.
    fn block(&mut self, code: Code, strict: bool) {
        self.nested(|w| {
            for s in statements(code) {
                match statement_kind(s) {
                    Statement::Let => {
                        let Some(n) = w.name(s, 1) else { continue };
                        let def = w.let_body(s.from(n.next + 1));
                        w.define(n.text, def);
                    }
                    Statement::Set => w.scalar(s.from(1), &[]),
                    // Its parameters are not taken as the block's names: a table place that
                    // names one is looked up in the metadata.
                    Statement::QueryParameters => w.scalar(s.from(2), &[]),
                    Statement::Pattern => {
                        if let Some(n) = w.name(s, 2) {
                            if s.op(n.next, "=") {
                                w.pattern(s.from(n.next + 1));
                                w.define(n.text, Def::Pattern);
                            } else {
                                w.scalar(s.from(n.next), &[]);
                            }
                        }
                    }
                    Statement::Alias => {
                        if let Some(n) = w.name(s, 2) {
                            w.scalar(s.from(n.next), &[]);
                            w.define(n.text, Def::Name);
                        }
                    }
                    Statement::Restrict => {
                        let (inner, _) = s.from(3).group();
                        for e in inner.split(|t| t.kind == TokenKind::Comma) {
                            w.table(e);
                        }
                    }
                    Statement::Query => w.tabular_as(s, strict),
                }
            }
        });
    }

    /// The braces of a function, a pattern's rule or `partition`: a block of its own, whose
    /// names end with it. `strict` as for [`Walker::block`].
    fn braces(&mut self, inner: Code, params: Vec<(String, Def)>, strict: bool) {
        self.scopes.push(params);
        self.block(inner, strict);
        self.scopes.pop();
    }

    /// What follows a pattern's `=`: its parameters, then its rules in braces, each
    /// `(values)[.[path]] = { query };`, the query walked where only a query goes.
    fn pattern(&mut self, code: Code) {
        let src = code.src;
        let mut at = 0;
        while at < code.len() && !code.op(at, "{") {
            at = code.past(at);
        }
        self.scalar(code.to(at), &[]);
        if at == code.len() {
            return;
        }
        let (rules, after) = code.from(at).group();
        for rule in rules.split(|t| t.kind == TokenKind::Delimiter).into_iter().filter(|r| !r.is_empty()) {
            let eq = rule.find(|t| t.is_op(src, "=")).unwrap_or(rule.len());
            self.scalar(rule.to(eq), &[]);
            let body = rule.from((eq + 1).min(rule.len()));
            if body.op(0, "{") {
                let (query, end) = body.group();
                self.braces(query, Vec::new(), true);
                self.scalar(body.from(end), &[]);
            } else {
                self.scalar(body, &[]);
            }
        }
        self.scalar(code.from(at + after), &[]);
    }

    /// What a `let` binds: a function (`(x:long) { … }`, `view () { … }`), or a query or value.
    fn let_body(&mut self, body: Code) -> Def {
        match let_body(body) {
            LetBody::Function { params: list, body, after } => {
                let mut kinds = Vec::new();
                let mut names = Vec::new();
                if !list.is_empty() {
                    for part in list.split(|t| t.kind == TokenKind::Comma) {
                        let Some(p) = param(part) else {
                            self.refuse(Refusal::Unclear);
                            self.scalar(part, &[]);
                            continue;
                        };
                        let name = self.sure(p.name.clone());
                        if !p.rest.op(0, ":") || (!p.rest.kind_is(1, TokenKind::OpenParen) && !p.rest.kind_is(1, TokenKind::Word)) {
                            self.refuse(Refusal::Unclear);
                        }
                        kinds.push(p.table());
                        names.push((name.text, Def::Name));
                        // A default value is a constant; a call in it is checked.
                        self.scalar(p.rest, &[]);
                    }
                }
                // Not strict: a function's body may end in a value (`{ x * 2 }`) as well as a
                // query.
                self.braces(body, names, false);
                if !after.is_empty() {
                    self.refuse(Refusal::Unclear);
                    self.scalar(after, &[]);
                }
                Def::Function(kinds)
            }
            LetBody::Expr(body) => {
                self.tabular(body);
                Def::Name
            }
        }
    }

    /// A query, or a value where either may stand (a `let`'s body, `toscalar(…)`, an `in (…)`
    /// list): its source, then its operators. `as` names live only until its end.
    fn tabular(&mut self, code: Code) {
        self.tabular_as(code, false);
    }

    /// A place where only a query goes (a statement, a `union` operand, `join`'s right side, a
    /// `let` function's table argument): its source has to be one the walk reads for certain
    /// ([`Walker::source_of`]), or it is refused as [`Refusal::Unclear`].
    fn table(&mut self, code: Code) {
        self.tabular_as(code, true);
    }

    fn tabular_as(&mut self, code: Code, strict: bool) {
        if code.is_empty() {
            if strict {
                self.refuse(Refusal::Unclear);
            }
            return;
        }
        let src = code.src;
        let outside = std::mem::replace(&mut self.unknown, false);
        self.nested(|w| {
            w.scopes.push(Vec::new());
            let segments = code.split(|t| t.is_op(src, "|"));
            w.source_of(segments[0], strict);
            for seg in &segments[1..] {
                w.operator(*seg, false);
            }
            w.scopes.pop();
        });
        self.unknown = outside;
    }

    /// A query without a source (`partition`'s and `mv-apply`'s): each part is an operator.
    fn subquery(&mut self, code: Code) {
        if code.is_empty() {
            return self.refuse(Refusal::Unclear);
        }
        let src = code.src;
        self.nested(|w| {
            w.scopes.push(Vec::new());
            for seg in code.split(|t| t.is_op(src, "|")) {
                w.operator(seg, false);
            }
            w.scopes.pop();
        });
    }

    /// What a query starts from. `strict`: only a query goes here, so the segment has to be a
    /// name, a call, a parenthesized query, an operator that makes a table (`print`, `union`, …)
    /// or `entity_group […]`, each alone; anything else, which the walk would read as a value
    /// and so pass over the names in it (`([1]) PivotF`), is refused as [`Refusal::Unclear`].
    fn source_of(&mut self, seg: Code, strict: bool) {
        let Some(first) = seg.first() else {
            return self.refuse(Refusal::Unclear);
        };
        // Whatever follows the source in its segment: nothing, where only a query goes.
        let rest = |w: &mut Self, from: usize| {
            if strict && from < seg.len() {
                w.refuse(Refusal::Unclear);
            }
            w.scalar(seg.from(from.min(seg.len())), &[]);
        };
        let operator = seg.word(0, SOURCE_OPERATORS) && seg.len() > 1;
        // Where a query or a value may go, the walk reads past the source as a value, and a
        // value never has a name right after an operand (`([1]) PivotF`, `T PivotF`): such a
        // name the server could read some other way, so the segment is refused.
        if !strict && !operator && name_after_operand(seg) {
            self.refuse(Refusal::Unclear);
        }
        if first.kind == TokenKind::OpenParen {
            let (inner, after) = seg.group();
            self.tabular_as(inner, strict);
            return rest(self, after);
        }
        if operator {
            return self.operator(seg, true);
        }
        if seg.word(0, &["entity_group"]) && seg.op(1, "[") {
            let after = 1 + self.elements(seg.from(1));
            return rest(self, after);
        }
        // `true` and `false` are values (`let x = true;`).
        if seg.word(0, &["true", "false"]) {
            return rest(self, 0);
        }
        let Some(n) = self.name(seg, 0) else { return rest(self, 0) };
        if seg.kind_is(n.next, TokenKind::OpenParen) {
            let pattern = matches!(self.defined(&n.text), Some(Def::Pattern));
            let mut after = self.call(seg, 0, &n.text, n.plain);
            // A pattern's path: `P('a').['b']`, `P('a').b`.
            if pattern
                && seg.kind_is(after, TokenKind::Dot)
                && let Some(p) = name_at(seg, after + 1)
            {
                after = p.next;
            }
            return rest(self, after);
        }
        self.source(&n.text);
        rest(self, n.next);
    }

    /// The tables of a group that opens at token 0 of `code` (`find in (…)`,
    /// `entity_group […]`), each named: a wildcard is refused. The index after the group.
    fn elements(&mut self, code: Code) -> usize {
        let (inner, after) = code.group();
        for e in inner.split(|t| t.kind == TokenKind::Comma) {
            if star(e) {
                self.refuse(Refusal::Wildcard);
            } else {
                self.table(e);
            }
        }
        after
    }

    /// An operator and what follows it, up to the next `|`. `source`: it starts the query.
    fn operator(&mut self, seg: Code, source: bool) {
        let outside = std::mem::replace(&mut self.unknown, !known_operator(seg));
        self.operator_parts(seg, source);
        self.unknown = outside;
    }

    /// [`Walker::operator`], by the grammar of each.
    fn operator_parts(&mut self, seg: Code, source: bool) {
        if !seg.kind_is(0, TokenKind::Word) {
            self.refuse(Refusal::Unclear);
            return self.scalar(seg, &[]);
        }
        let rest = seg.from(1);
        match seg.text(0) {
            "join" | "lookup" => {
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                self.scalar(rest.to(opts.end), &[]);
                // The right-hand table, and anything between it and its `on` (or `where`),
                // refused with it.
                let (table, condition) = right_side(rest.from(opts.end));
                self.table(table);
                // `condition` starts with its own `on` or `where`; nothing after it may be
                // skipped as an operator keyword (`on N, where()` calls `where`).
                if !condition.is_empty() {
                    self.scalar(condition.from(1), &[]);
                }
            }
            "union" => {
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                self.scalar(rest.to(opts.end), &[]);
                for operand in rest.from(opts.end).split(|t| t.kind == TokenKind::Comma) {
                    if star(operand) {
                        self.refuse(Refusal::Wildcard);
                    } else {
                        self.table(operand);
                    }
                }
            }
            "find" | "search" => {
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                let i = opts.end;
                self.scalar(rest.to(i), &[]);
                if rest.word(i, &["in"]) && rest.kind_is(i + 1, TokenKind::OpenParen) {
                    let after = i + 1 + self.elements(rest.from(i + 1));
                    self.scalar(rest.from(after), &[]);
                } else if source {
                    // Every table of the target, and its views.
                    self.refuse(Refusal::Wildcard);
                } else {
                    self.scalar(rest.from(i), &[]);
                }
            }
            "as" => {
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                let i = opts.end;
                self.scalar(rest.to(i), &[]);
                if let Some(n) = self.name(rest, i) {
                    self.define(n.text, Def::Name);
                    self.scalar(rest.from(n.next), &[]);
                }
            }
            "evaluate" => {
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                self.scalar(rest.to(opts.end), &[]);
                let Some(p) = name_at(rest, opts.end).filter(|n| rest.kind_is(n.next, TokenKind::OpenParen)) else {
                    return self.refuse(Refusal::Unclear);
                };
                let p = self.sure(p);
                let (inner, after) = rest.from(p.next).group();
                let lookup = LOOKUP_PLUGINS.contains(&p.text.to_ascii_lowercase().as_str());
                for (k, a) in inner.split(|t| t.kind == TokenKind::Comma).into_iter().enumerate() {
                    if k == 0 && lookup { self.table(a) } else { self.scalar(a, &[]) }
                }
                if p.next + after < rest.len() {
                    self.refuse(Refusal::Unclear);
                    self.scalar(rest.from(p.next + after), &[]);
                }
            }
            // The server's own `partition`, undocumented: its subquery may follow a literal
            // (`__partitionby a id 1 (…)`) or a name that reads as a call, and would be walked
            // as a value.
            "__partitionby" => {
                self.refuse(Refusal::Unclear);
                self.scalar(rest, &[]);
            }
            "make-graph" => {
                // `… partitioned-by Column (subquery)`: not read, so it is refused rather than
                // walked as the call it looks like.
                if graph_partition(rest).is_some() {
                    self.refuse(Refusal::Unclear);
                }
                // `make-graph Source --> Target [with Nodes on Id]`: past the arrow and Target,
                // so a column named `with` does not hide the real `with` clause.
                let arrow = rest.find_index(|i| rest.op(i, "-") && rest.op(i + 1, "-")).map(|i| if rest.op(i + 2, ">") { i + 3 } else { i + 2 });
                let from = arrow.map(|after| name_at(rest, after).map_or(after, |n| n.next)).unwrap_or(0);
                let tail = rest.from(from);
                match tail.find_index(|i| tail.word(i, &["with"])).map(|k| from + k) {
                    Some(w) => {
                        self.scalar(rest.to(w), &[]);
                        for e in rest.from(w + 1).split(|t| t.kind == TokenKind::Comma) {
                            let on = e.find_index(|i| e.word(i, &["on"])).unwrap_or(e.len());
                            self.table(e.to(on));
                            self.scalar(e.from(on), &[]);
                        }
                    }
                    None => self.scalar(rest, &[]),
                }
            }
            "graph-merge" => {
                let on = rest.find_index(|i| rest.word(i, &["on"])).unwrap_or(rest.len());
                self.table(rest.to(on));
                self.scalar(rest.from(on), &[]);
            }
            "partition" => {
                // `partition [options] by Column (subquery)`, or `{ query }`.
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                self.scalar(rest.to(opts.end), &[]);
                let Some((column, g)) = partition_group(rest, opts.end) else {
                    return self.refuse(Refusal::Unclear);
                };
                self.sure(column);
                let (inner, after) = rest.from(g).group();
                if rest.kind_is(g, TokenKind::OpenParen) {
                    self.subquery(inner);
                } else if statements(inner).is_empty() {
                    self.refuse(Refusal::Unclear);
                } else {
                    self.braces(inner, Vec::new(), true);
                }
                if g + after < rest.len() {
                    self.refuse(Refusal::Unclear);
                    self.scalar(rest.from(g + after), &[]);
                }
            }
            // `mv-apply … on (subquery)`, also in its older spelling: nothing may follow the
            // subquery.
            "mv-apply" | "mvapply" => match apply_on(rest) {
                Some(k) => {
                    self.scalar(rest.to(k), &[]);
                    let (inner, after) = rest.from(k + 1).group();
                    self.subquery(inner);
                    if k + 1 + after < rest.len() {
                        self.refuse(Refusal::Unclear);
                        self.scalar(rest.from(k + 1 + after), &[]);
                    }
                }
                None => {
                    self.refuse(Refusal::Unclear);
                    self.scalar(rest, &[]);
                }
            },
            "macro-expand" => {
                // `macro-expand [options] entity_group [T, …] as X (query)`, or a `let` entity
                // group's name in place of `entity_group […]`.
                let Ok(opts) = options(rest, Keys::Any) else { return self.refuse(Refusal::Unclear) };
                let mut i = opts.end;
                self.scalar(rest.to(i), &[]);
                if rest.word(i, &["entity_group"]) && rest.op(i + 1, "[") {
                    i += 1 + self.elements(rest.from(i + 1));
                } else if let Some(n) = name_at(rest, i).filter(|n| n.text != "as" || !n.exact) {
                    let n = self.sure(n);
                    self.source(&n.text);
                    i = n.next;
                } else {
                    return self.refuse(Refusal::Unclear);
                }
                let named = if rest.word(i, &["as"]) { name_at(rest, i + 1) } else { None };
                match named {
                    Some(n) if rest.kind_is(n.next, TokenKind::OpenParen) => {
                        let n = self.sure(n);
                        let (inner, after) = rest.from(n.next).group();
                        if statements(inner).is_empty() {
                            self.refuse(Refusal::Unclear);
                        } else {
                            self.braces(inner, vec![(n.text, Def::Name)], true);
                        }
                        if n.next + after < rest.len() {
                            self.refuse(Refusal::Unclear);
                            self.scalar(rest.from(n.next + after), &[]);
                        }
                    }
                    // Not in the operator's one form: what the server reads its parts as is
                    // not certain.
                    _ => self.refuse(Refusal::Unclear),
                }
            }
            "invoke" => {
                // `T | invoke f(a, …)`: the input is f's first parameter (KQL declares the
                // table ones first), the arguments go to those after it.
                let Some(n) = name_at(rest, 0).filter(|n| rest.kind_is(n.next, TokenKind::OpenParen)) else {
                    self.refuse(Refusal::Unclear);
                    return self.scalar(rest, &[]);
                };
                let n = self.sure(n);
                if NOT_CALLED.contains(&n.text.as_str()) {
                    return self.refuse(Refusal::Function);
                }
                match self.defined(&n.text).cloned() {
                    Some(Def::Function(kinds)) => {
                        let (inner, after) = rest.from(n.next).group();
                        for (k, a) in inner.split(|t| t.kind == TokenKind::Comma).into_iter().enumerate() {
                            if kinds.get(k + 1).copied().unwrap_or(false) { self.table(a) } else { self.scalar(a, &[]) }
                        }
                        if n.next + after < rest.len() {
                            self.refuse(Refusal::Unclear);
                            self.scalar(rest.from(n.next + after), &[]);
                        }
                    }
                    _ => self.refuse(Refusal::Function),
                }
            }
            "scan" => self.scalar(rest, &["declare", "with"]),
            "render" | "facet" | "externaldata" | "external_data" => self.scalar(rest, &["with"]),
            "parse-kv" => self.scalar(rest, &["as", "with"]),
            // The operators that take expressions only, and the words that are no operator known
            // here, which are the server's to refuse unless a query is in their parentheses
            // (see `super::gate`).
            _ => self.scalar(rest, &[]),
        }
    }

    /// Where scalars go: every call is checked, and the groups that hold queries are walked as
    /// queries. `allow`: words that are the operator's own before a `(` here, each once and at
    /// this level only (`render … with (…)`): a second `with (` is a call.
    fn scalar(&mut self, code: Code, allow: &[&str]) {
        self.nested(|w| {
            let mut allow = allow.to_vec();
            let mut i = 0;
            while i < code.len() {
                if let Some(n) = name_at(code, i) {
                    // The operator's word, where it first stands, with or without its group.
                    let own = allow.iter().position(|a| n.plain && *a == n.text).map(|k| allow.remove(k)).is_some();
                    if code.kind_is(n.next, TokenKind::OpenParen) {
                        if own {
                            let (inner, after) = code.from(n.next).group();
                            w.group(inner);
                            i = n.next + after;
                        } else {
                            i = w.call(code, i, &n.text, n.plain);
                        }
                        continue;
                    }
                    i = n.next;
                    continue;
                }
                if code.opens(i) {
                    let (inner, after) = code.from(i).group();
                    if code.op(i, "{") {
                        w.braces(inner, Vec::new(), false)
                    } else {
                        w.group(inner)
                    }
                    i += after;
                    continue;
                }
                i += 1;
            }
        });
    }

    /// What a group or a call's parentheses hold where scalars go. After a word that is no
    /// operator known here it must not be a query, which would be read as a value.
    fn group(&mut self, inner: Code) {
        if self.unknown && holds_query(inner) {
            self.refuse(Refusal::Operator);
        }
        self.scalar(inner, &[]);
    }

    /// The call whose name starts at token `at` of `code`: checked, and its arguments walked.
    /// The index after its `)`.
    fn call(&mut self, code: Code, at: usize, name: &str, plain: bool) -> usize {
        let Some(n) = self.name(code, at) else { return at + 1 };
        let (inner, after) = code.from(n.next).group();
        let args = || inner.split(|t| t.kind == TokenKind::Comma);
        if plain && matches!(name, "toscalar" | "materialize") {
            self.tabular(inner);
        } else if plain && IN_LISTS.contains(&name) {
            for a in args() {
                self.tabular(a);
            }
        } else if plain && keyword_before_group(name) {
            self.group(inner);
        } else if NOT_CALLED.contains(&name) {
            self.refuse(Refusal::Function);
        } else {
            // A function's table parameter takes a query; a pattern's arguments may be either.
            let tables = match self.defined(name) {
                Some(Def::Function(kinds)) => Some((kinds.clone(), true)),
                Some(Def::Pattern) => Some((vec![true; args().len()], false)),
                Some(Def::Name) | None => None,
            };
            match tables {
                Some((tables, strict)) => {
                    for (k, a) in args().into_iter().enumerate() {
                        if tables.get(k).copied().unwrap_or(false) { self.tabular_as(a, strict) } else { self.group(a) }
                    }
                }
                None if is_built_in(name) => self.group(inner),
                None => self.refuse(Refusal::Function),
            }
        }
        n.next + after
    }
}

/// Whether `seg` starts with an operator of KQL's the lists know ([`super::words`]) or the walk
/// reads by name. One whose name only starts like it (`project-newer`) is another: the lexer
/// reads a name with a `-` as one word only when it knows it.
fn known_operator(seg: Code) -> bool {
    let known = seg.word(0, TABULAR_OPERATORS) || seg.word(0, DASHED) || seg.word(0, &["external_data", "mvapply", "__partitionby"]);
    let longer = seg.op(1, "-") && seg.kind_is(2, TokenKind::Word) && seg[0].end == seg[1].start && seg[1].end == seg[2].start;
    known && !longer
}

/// Whether `code`, what a group holds, is or holds a query, outside its own groups: a `|`,
/// which no value has, or an operator's word with an operand right after it (`union T`,
/// `take 1`, `search in (…)`), where a column of that name has an operator or nothing
/// (`count > 1`). A name alone may be either, and is no query here.
fn holds_query(code: Code) -> bool {
    code.find_index(|i| {
        let source = code.word(i, SOURCE_OPERATORS);
        if !source && !code.word(i, TABULAR_OPERATORS) && !code.word(i, DASHED) {
            return code.op(i, "|");
        }
        let next = i + 1;
        match code.get(next).map(|t| t.kind) {
            Some(TokenKind::Word) => {
                let between = code.word(next, STRING_OPERATORS) || code.word(next, OPERATOR_WORDS);
                !between || (code.word(i, &["search", "find"]) && code.word(next, &["in"]))
            }
            Some(TokenKind::Number | TokenKind::String | TokenKind::QuotedIdent) => true,
            _ => code.op(next, "[") || (source && code.op(next, "*")),
        }
    })
    .is_some()
}

/// Whether a plain name follows an operand in `seg` with no operator between, outside its
/// groups: an operand ends with a name, a number, a string, a bracketed name or a group's
/// closing; a name is a word that is no operator word (`and`, `has`, `in`, …). In a value
/// that never is, whatever the text means; in a query, only the source can stand there, and
/// it stands first.
fn name_after_operand(seg: Code) -> bool {
    let operator_word = |i: usize| seg.word(i, STRING_OPERATORS) || seg.word(i, OPERATOR_WORDS);
    let mut after_operand = false;
    let mut i = 0;
    while let Some(t) = seg.get(i) {
        if seg.opens(i) {
            i = seg.past(i);
            after_operand = true;
            continue;
        }
        match t.kind {
            TokenKind::Word if operator_word(i) => after_operand = false,
            TokenKind::Word if after_operand => return true,
            TokenKind::Word | TokenKind::Number | TokenKind::String | TokenKind::QuotedIdent => after_operand = true,
            _ => after_operand = false,
        }
        i += 1;
    }
    false
}

/// Whether a `*` stands outside groups in `code`: a wildcard among table names.
fn star(code: Code) -> bool {
    code.find(|t| t.is_op(code.src, "*")).is_some()
}

#[cfg(test)]
mod tests;

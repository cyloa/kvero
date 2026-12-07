//! Following a block: its statements and `let`s, the sources its queries start from, and the
//! functions they call, each read as the MCP client's gate reads it ([`crate::kql::syntax`]).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use super::columns::{Builder, Column, Columns, same};
use super::expr::{bare, call, name, string_value};
use super::naming::{arithmetic, type_name};
use super::{Catalog, TableColumns};
use crate::kql::code::Code;
use crate::kql::names::name_at;
use crate::kql::syntax::{self, LetBody, Statement, let_body, statement_kind};
use crate::sql::TokenKind;

/// What a `let` binds.
#[derive(Clone, Debug)]
pub(super) enum Bound<'a> {
    /// A tabular expression, with the columns it gives.
    Table(Columns),
    /// A function or view (`let f = (a: int) { … }`): its parameters, its body, evaluated where
    /// it is called, and the columns it gave there for the tables it was called with, kept for
    /// its next calls with the same ([`Eval::call_function`]).
    Function { params: Vec<(String, Param)>, body: Code<'a>, kept: Vec<Kept> },
    /// A scalar, with its type where it is known.
    Scalar(Option<String>),
}

/// The columns a function's body gave for the tables it was called with.
#[derive(Clone, Debug)]
pub(super) struct Kept {
    tables: Vec<Columns>,
    shape: Columns,
}

/// A parameter of a function, as its declaration says.
#[derive(Clone, Debug)]
pub(super) enum Param {
    /// A table (`T:(*)`, `T:(a: long, *)`), with the columns it declares.
    Table(Vec<Column>),
    /// A value, with its declared type where it is one KQL names.
    Scalar(Option<String>),
}

/// How deep nested queries, function calls and expressions are followed: deeper, a query's
/// columns and an expression's type and name are not known. Each level costs stack, and text
/// nested deep enough would overflow it.
pub(super) const MAX_DEPTH: usize = 32;

/// How many calls of a function with different tables are kept ([`Eval::call_function`]).
/// Past them, a call with yet other tables reads the body as if it were called with none, so
/// functions that call each other with ever new tables cost their number, not the number of
/// the tables' combinations.
const MAX_KEPT: usize = 8;

/// Follows a block's statements and pipes, with the `let`s bound so far.
pub(in crate::kql) struct Eval<'a> {
    pub(super) catalog: &'a dyn Catalog,
    lets: Vec<(String, Bound<'a>)>,
    /// Where in `lets` each name is bound, in order: a block of many `let`s, each naming the
    /// ones before, costs its length.
    let_at: HashMap<String, Vec<usize>>,
    /// The tables whose columns were needed and are not loaded yet.
    pub(in crate::kql) pending: Vec<String>,
    pending_seen: HashSet<String>,
    /// How deep the query or expression being read is nested, against [`MAX_DEPTH`].
    depth: Cell<usize>,
    /// How many times the reading stopped at [`MAX_DEPTH`]: a shape read while it went up is
    /// not exact, and an expression whose name it hid makes no column.
    pub(super) cut: Cell<u32>,
    /// The number of the last `ColumnN` given: KQL counts them through the query and its
    /// `let`s, and through each function's body on its own.
    defaults: u32,
    /// The columns of each `union` of wildcards alone read so far, by its text: they do not
    /// depend on the `let`s, so a block with two (`union * | join (union *) on …`) reads its
    /// hundreds of tables once.
    pub(super) unions: HashMap<String, Columns>,
    /// How many columns the `join`s and `lookup`s read so far have put together, against
    /// [`MAX_JOINED`].
    joined: usize,
}

/// How many columns the `join`s and `lookup`s of a block may put together before the shape
/// is no longer read: each copies the columns of both sides, so a chain of them costs the
/// square of its length (the review of 2026-12-03: 3,000 joins in 64 KiB took a second).
/// Thousands of joins of wide tables; past it the shape is not exact, and the MCP client's
/// answer withholds the names it cannot tell came from the schema or the text.
const MAX_JOINED: usize = 250_000;

/// One level deeper into nested text, left when it goes.
pub(super) struct Deeper<'e>(&'e Cell<usize>);

impl Drop for Deeper<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl<'a> Eval<'a> {
    pub(in crate::kql) fn new(catalog: &'a dyn Catalog) -> Eval<'a> {
        Eval {
            catalog,
            lets: Vec::new(),
            let_at: HashMap::new(),
            pending: Vec::new(),
            pending_seen: HashSet::new(),
            depth: Cell::new(0),
            cut: Cell::new(0),
            defaults: 0,
            unions: HashMap::new(),
            joined: 0,
        }
    }

    /// Whether the columns of a `join` or `lookup` of `left` and `right` are within
    /// [`MAX_JOINED`] with those before; if not, the reading is cut there.
    pub(super) fn may_join(&mut self, left: &Columns, right: &Columns) -> bool {
        self.joined += left.list.len() + right.list.len();
        if self.joined > MAX_JOINED {
            self.cut.set(self.cut.get() + 1);
            return false;
        }
        true
    }

    /// One level deeper into an expression, if [`MAX_DEPTH`] allows; else the reading is cut
    /// there.
    pub(super) fn deeper(&self) -> Option<Deeper<'_>> {
        let d = self.depth.get();
        if d >= MAX_DEPTH {
            self.cut.set(self.cut.get() + 1);
            return None;
        }
        self.depth.set(d + 1);
        Some(Deeper(&self.depth))
    }

    /// The next `ColumnN` that is not `taken` and names no `let`, for a column the query does
    /// not name and KQL gives no name of its own.
    pub(super) fn default_name(&mut self, taken: impl Fn(&str) -> bool) -> String {
        loop {
            self.defaults += 1;
            let name = format!("Column{}", self.defaults);
            if !taken(&name) && self.bound(&name).is_none() {
                return name;
            }
        }
    }

    /// The names the `let`s bound so far, each once, in the order they were bound.
    pub(in crate::kql) fn let_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.lets.iter().filter(|(n, _)| seen.insert(n.as_str())).map(|(n, _)| n.clone()).collect()
    }

    /// The index of the `let` that bound `name` last.
    fn bound_at(&self, name: &str) -> Option<usize> {
        self.let_at.get(name).and_then(|at| at.last().copied())
    }

    fn push_let(&mut self, name: String, bound: Bound<'a>) {
        self.let_at.entry(name.clone()).or_default().push(self.lets.len());
        self.lets.push((name, bound));
    }

    /// Takes away the `let`s from number `at` on, giving them back.
    fn pop_lets(&mut self, at: usize) -> Vec<(String, Bound<'a>)> {
        let gone = self.lets.split_off(at);
        for (name, _) in &gone {
            if let Some(at) = self.let_at.get_mut(name) {
                at.pop();
            }
        }
        gone
    }

    fn bound(&self, name: &str) -> Option<&Bound<'a>> {
        self.bound_at(name).map(|i| &self.lets[i].1)
    }

    /// The type of a name an expression uses: a column of `scope`, else a scalar `let`.
    pub(super) fn type_of_name(&self, name: &str, scope: &Columns) -> Option<String> {
        if let Some(c) = scope.get(name) {
            return c.ty.clone();
        }
        match self.bound(name) {
            Some(Bound::Scalar(t)) => t.clone(),
            _ => None,
        }
    }

    /// Takes in a statement: a `let` binds its name; anything else binds nothing.
    pub(in crate::kql) fn statement(&mut self, s: Code<'a>) {
        if statement_kind(s) == Statement::Let {
            self.bind_let(s);
        }
    }

    /// Binds the name of `s`, a `let` statement ([`Statement::Let`]).
    fn bind_let(&mut self, s: Code<'a>) {
        let Some(n) = name_at(s, 1) else { return };
        let bound = self.bind(s.from(n.next + 1));
        self.push_let(n.text, bound);
    }

    /// What `let x = <body>` binds.
    fn bind(&mut self, body: Code<'a>) -> Bound<'a> {
        match let_body(body) {
            LetBody::Function { params, body, .. } => Bound::Function { params: self.parameters(params), body, kept: Vec::new() },
            LetBody::Expr(e) if self.is_tabular(e) => Bound::Table(self.tabular(e)),
            LetBody::Expr(e) => Bound::Scalar(self.type_of(e, &Columns::default())),
        }
    }

    /// The parameters a function declares in its parentheses (`list`, inside them): `T:(*)`,
    /// `T:(a: long, *)`, `n: long = 5`, in their order; one without its type declares none.
    fn parameters(&self, list: Code) -> Vec<(String, Param)> {
        let mut out = Vec::new();
        for p in syntax::params(list) {
            let Some(ty) = p.ty().filter(|t| !t.is_empty()) else { continue };
            let param =
                if ty.kind_is(0, TokenKind::OpenParen) { Param::Table(self.schema_list(ty)) } else { Param::Scalar(type_name(ty.text(0)).map(str::to_string)) };
            out.push((p.name.text, param));
        }
        out
    }

    /// Binds a function's parameters as `let`s, for its body to see in place of what the names
    /// stand for around it: each table to the columns in `tables`, in their order, and each
    /// value to its declared type.
    fn bind_params(&mut self, params: &[(String, Param)], tables: Vec<Columns>) {
        let mut tables = tables.into_iter();
        for (name, p) in params {
            let bound = match p {
                Param::Table(_) => Bound::Table(tables.next().unwrap_or_default()),
                Param::Scalar(ty) => Bound::Scalar(ty.clone()),
            };
            self.push_let(name.clone(), bound);
        }
    }

    /// The columns of a function's tables when nothing says what it is called with: those they
    /// declare, which may not be all.
    fn declared(params: &[(String, Param)]) -> Vec<Columns> {
        params
            .iter()
            .filter_map(|(_, p)| match p {
                Param::Table(cols) => Some(Columns::new(cols.clone(), false)),
                Param::Scalar(_) => None,
            })
            .collect()
    }

    /// Goes into the body of a function declared with `params` (the tokens in its
    /// parentheses), where the cursor is: the body numbers its columns on its own, and sees its
    /// parameters, its tables with the columns they declare, as nothing says what it is called
    /// with.
    pub(in crate::kql) fn enter_body(&mut self, params: Code) {
        self.defaults = 0;
        let params = self.parameters(params);
        let tables = Self::declared(&params);
        self.bind_params(&params, tables);
    }

    /// Whether `e` is a tabular expression rather than a scalar one: it has pipes, starts
    /// with an operator that makes a table, or names a table or a tabular `let`.
    fn is_tabular(&self, e: Code) -> bool {
        let src = e.src;
        let e = bare(e);
        if e.find(|t| t.is_op(src, "|")).is_some() {
            return true;
        }
        if e.word(0, &["materialize", "union", "print", "range", "datatable", "externaldata", "search", "find", "table", "view"]) {
            return true;
        }
        let Some(n) = name(e, 0) else { return false };
        let called = e.kind_is(n.next, TokenKind::OpenParen);
        if e.len() > n.next && !(called && call(e).is_some()) {
            return false;
        }
        match self.bound(&n.text) {
            Some(Bound::Table(_) | Bound::Function { .. }) => true,
            Some(Bound::Scalar(_)) => false,
            None => !called && self.catalog.columns(&n.text) != TableColumns::NotATable,
        }
    }

    /// The shape of a statement list (a block, a function's body): the last tabular statement
    /// after the `let`s before it; none when it has no tabular statement. The statements are
    /// told apart as the gate tells them ([`statement_kind`]): a `let` named like a statement
    /// word (`let restrict = T; restrict | take 1`) is a query.
    pub(in crate::kql) fn statements(&mut self, code: Code<'a>) -> Option<Columns> {
        let mut last = None;
        for s in syntax::statements(code) {
            match statement_kind(s) {
                Statement::Let => self.bind_let(s),
                Statement::Query => last = Some(self.tabular(s)),
                _ => {}
            }
        }
        last
    }

    /// The shape of a tabular expression: its source, then each operator after a `|`. Nested
    /// deeper than [`MAX_DEPTH`], it is not known.
    pub(in crate::kql) fn tabular(&mut self, code: Code<'a>) -> Columns {
        let depth = self.depth.get();
        let cut = self.cut.get();
        if depth >= MAX_DEPTH {
            self.cut.set(cut + 1);
            return Columns::unknown();
        }
        self.depth.set(depth + 1);
        let src = code.src;
        let code = bare(code);
        let segments = code.split(|t| t.is_op(src, "|"));
        let mut shape = self.source(segments[0]);
        for seg in &segments[1..] {
            shape = self.operator(shape, *seg);
        }
        self.depth.set(depth);
        // Something in it was too deep to read.
        if self.cut.get() != cut { shape.inexact() } else { shape }
    }

    /// The shape at the start of a pipe: a table, a `let`, a call, a parenthesized query,
    /// `union`, `print`, `range`, `datatable`.
    pub(in crate::kql) fn source(&mut self, seg: Code<'a>) -> Columns {
        let src = seg.src;
        if seg.kind_is(0, TokenKind::OpenParen) {
            let (inner, after) = seg.group();
            return if after == seg.len() { self.tabular(inner) } else { Columns::unknown() };
        }
        let rest = seg.from(1.min(seg.len()));
        if seg.kind_is(0, TokenKind::Word) {
            match seg.text(0) {
                "union" => return self.union(None, rest),
                "print" => return self.print(rest),
                "range" => return self.range(rest),
                "datatable" | "externaldata" => return Columns::exact(self.schema_list(rest)),
                "materialize" if rest.kind_is(0, TokenKind::OpenParen) => return self.tabular(rest.group().0),
                "table" if rest.kind_is(0, TokenKind::OpenParen) => {
                    return match *rest.group().0 {
                        [t] if t.kind == TokenKind::String => self.table(&string_value(src, &t)),
                        _ => Columns::unknown(),
                    };
                }
                _ => {}
            }
        }
        let Some(n) = name(seg, 0) else { return Columns::unknown() };
        let rest = seg.from(n.next);
        let called = rest.kind_is(0, TokenKind::OpenParen);
        if !rest.is_empty() && !called {
            // `workspace('…').T`, `T.x` or something this module does not read.
            return Columns::unknown();
        }
        let Some(at) = self.bound_at(&n.text) else {
            return if called { Columns::unknown() } else { self.table(&n.text) };
        };
        match &self.lets[at].1 {
            Bound::Table(shape) => shape.clone(),
            Bound::Function { .. } => {
                // A view is named without parentheses; a call that is not all of the segment
                // has arguments this module does not read.
                let args = if called { call(seg).map(|(_, args)| args) } else { Some(Vec::new()) };
                self.call_function(at, args.as_deref())
            }
            Bound::Scalar(_) => Columns::unknown(),
        }
    }

    /// The columns of the body of the function `let` number `at` binds, where it is called
    /// with `args` (`None`: arguments not known).
    ///
    /// The body sees the `let`s before the function, as in KQL: not those after it, and not
    /// the function itself, so a function that names itself in its body (which KQL refuses)
    /// gives no columns there rather than calling itself again and again. It sees its
    /// parameters in place of what their names stand for around it: a table as the columns of
    /// the argument it is called with, read here, where it is called (else as the columns it
    /// declares, not exact), and a value as its declared type. It numbers its unnamed columns
    /// on its own, from `Column1`, as the server does (`union f(), f()` has one `Column1`, and
    /// a query's own `Column1` beside it makes `Column1_long` and the like).
    ///
    /// So a body gives the same columns at every call with the same tables: they are kept from
    /// the first, and a function called several times, or from functions called several
    /// times, is read once for each set of tables (up to [`MAX_KEPT`] of them). Also when the
    /// first call was nested too deep to read the body whole: the next ones then know as
    /// little, which only text nested deeper than anyone writes notices.
    fn call_function(&mut self, at: usize, args: Option<&[Code<'a>]>) -> Columns {
        let Bound::Function { params, .. } = &self.lets[at].1 else { return Columns::unknown() };
        let params = params.clone();
        let mut tables = Vec::new();
        for (i, (_, p)) in params.iter().enumerate() {
            if let Param::Table(declared) = p {
                tables.push(match args.and_then(|a| a.get(i)).filter(|a| !a.is_empty()) {
                    Some(arg) => self.tabular(*arg),
                    None => Columns::new(declared.clone(), false),
                });
            }
        }
        let kept = |eval: &Eval, tables: &[Columns]| match &eval.lets[at].1 {
            Bound::Function { kept, .. } => {
                kept.iter().find(|k| k.tables.len() == tables.len() && k.tables.iter().zip(tables).all(|(a, b)| same(a, b))).map(|k| k.shape.clone())
            }
            _ => None,
        };
        if let Some(shape) = kept(self, &tables) {
            return shape;
        }
        if matches!(&self.lets[at].1, Bound::Function { kept, .. } if kept.len() >= MAX_KEPT) {
            tables = Self::declared(&params);
            if let Some(shape) = kept(self, &tables) {
                return shape;
            }
        }
        let later = self.pop_lets(at);
        let outer = std::mem::take(&mut self.defaults);
        self.bind_params(&params, tables.clone());
        let shape = match &later[0].1 {
            Bound::Function { body, .. } => self.statements(*body).unwrap_or_default(),
            _ => Columns::unknown(),
        };
        self.defaults = outer;
        self.pop_lets(at);
        for (name, bound) in later {
            self.push_let(name, bound);
        }
        if let Bound::Function { kept, .. } = &mut self.lets[at].1 {
            kept.push(Kept { tables, shape: shape.clone() });
        }
        shape
    }

    /// The columns of table `name` as the catalog has them.
    pub(super) fn table(&mut self, name: &str) -> Columns {
        match self.catalog.known_columns(name) {
            Ok(cols) => Columns::exact(
                cols.iter()
                    .map(|c| {
                        let mut c = c.clone();
                        c.table.get_or_insert_with(|| name.to_string());
                        c
                    })
                    .collect(),
            ),
            Err(not) => {
                self.not_known(name, not);
                Columns::unknown()
            }
        }
    }

    /// Notes table `name` for the caller to load, when the catalog's answer for it says it is
    /// still to come.
    pub(super) fn not_known(&mut self, name: &str, answer: TableColumns) {
        if answer == TableColumns::Pending && self.pending_seen.insert(name.to_string()) {
            self.pending.push(name.to_string());
        }
    }

    /// The columns of a schema in parentheses, as `datatable`, `externaldata` and `parse-kv`
    /// declare them: `(a: int, ['b c']: string)`.
    pub(super) fn schema_list(&self, code: Code) -> Vec<Column> {
        let src = code.src;
        let Some(open) = code.iter().position(|t| t.kind == TokenKind::OpenParen) else { return Vec::new() };
        let (inner, _) = code.from(open).group();
        let mut out = Vec::new();
        for part in inner.split(|t| t.kind == TokenKind::Comma) {
            if let Some(n) = name(part, 0)
                && part.op(n.next, ":")
                && let Some(ty) = part.get(n.next + 1)
            {
                out.push(Column::new(n.text, type_name(ty.text(src))));
            }
        }
        out
    }

    /// `print a = 1, 2`: each item a column, the unnamed ones `print_0`, `print_1` … by their
    /// place in the list.
    fn print(&mut self, rest: Code<'a>) -> Columns {
        let mut b = Builder::default();
        for (i, it) in super::operators::items(rest).into_iter().enumerate() {
            let ty = self.type_of(it.expr, &Columns::default());
            match it.names.first() {
                Some(n) => b.declare(Column::new(n.clone(), ty.as_deref()), false),
                None => b.add(Column::new(format!("print_{i}"), ty.as_deref()), false),
            }
        }
        b.finish(true)
    }

    /// `range x from a to b step c`: one column, of the type of `a`.
    fn range(&mut self, rest: Code<'a>) -> Columns {
        let Some(n) = name(rest, 0) else { return Columns::unknown() };
        let at = |w: &str| (0..rest.len()).find(|&i| rest.word(i, &[w]));
        let (from, to, step) = (at("from"), at("to"), at("step"));
        let ty = match (from, to) {
            (Some(f), Some(t)) if f < t => {
                // The type of `from + step`, as the server adds them.
                let a = self.type_of(rest.slice(f + 1..t), &Columns::default());
                let s = step.and_then(|s| self.type_of(rest.from(s + 1), &Columns::default()));
                match (a.as_deref(), s.as_deref()) {
                    (Some(a), Some(s)) => arithmetic("+", a, s).map(str::to_string).or(Some(a.to_string())),
                    (a, _) => a.map(str::to_string),
                }
            }
            _ => None,
        };
        Columns::exact(vec![Column { name: n.text, ty, table: None }])
    }
}

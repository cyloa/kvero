//! The columns after each operator of a pipe, from those before it. The options at the start
//! of an operator are read as the gate reads them ([`crate::kql::syntax::options`]); one it
//! could not read leaves the columns after it unknown.

use std::collections::HashSet;

use super::columns::{Builder, Column, Columns, Leg, unify, unique};
use super::eval::Eval;
use super::expr::{bare, call, name, whole_name};
use super::naming::{TUPLES, type_name};
use crate::kql::code::Code;
use crate::kql::syntax::{self, Keys, Options, options};
use crate::sql::TokenKind;

/// An item of a list like `project`'s: the names it assigns (`x = …`, `(a, b) = …`), none
/// when it assigns none, and its expression.
pub(super) struct Item<'a> {
    pub(super) names: Vec<String>,
    pub(super) expr: Code<'a>,
}

fn item(code: Code) -> Item {
    if let Some(n) = name(code, 0)
        && code.op(n.next, "=")
    {
        return Item { names: vec![n.text], expr: code.from(n.next + 1) };
    }
    if code.kind_is(0, TokenKind::OpenParen) {
        let (inner, after) = code.group();
        if code.op(after, "=") {
            let names: Option<Vec<String>> = inner.split(|t| t.kind == TokenKind::Comma).into_iter().map(whole_name).collect();
            if let Some(names) = names.filter(|n| !n.is_empty()) {
                return Item { names, expr: code.from(after + 1) };
            }
        }
    }
    Item { names: Vec::new(), expr: code }
}

/// The items of a comma-separated list.
pub(super) fn items(code: Code) -> Vec<Item> {
    if code.is_empty() {
        return Vec::new();
    }
    code.split(|t| t.kind == TokenKind::Comma).into_iter().filter(|p| !p.is_empty()).map(item).collect()
}

/// Whether an argument is `*` alone (`arg_max(t, *)`).
fn star_arg(a: &Code) -> bool {
    a.len() == 1 && a.op(0, "*")
}

/// `code` without a sort order or `nulls first` at its end (`top`, `project-reorder`).
fn without_order(mut code: Code) -> Code {
    let n = code.len();
    if n >= 2 && code.word(n - 2, &["nulls"]) {
        code = code.to(n - 2);
    }
    match code.len() {
        n if n > 0 && code.word(n - 1, &["asc", "desc", "granny-asc", "granny-desc"]) => code.to(n - 1),
        _ => code,
    }
}

/// Whether `name` fits `pattern`, where `*` stands for any run of characters (`project-away`'s
/// wildcards).
pub(super) fn wildcard(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) || !name[first.len()..].ends_with(last) || name.len() < first.len() + last.len() {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for p in &parts[1..parts.len() - 1] {
        match rest.find(p) {
            Some(i) => rest = &rest[i + p.len()..],
            None => return false,
        }
    }
    true
}

/// The pattern an item of a column list is, with `*` where it has one: `a*`, `*`, `['a b']`.
fn pattern(code: Code) -> Option<String> {
    let mut s = String::new();
    let mut i = 0;
    while i < code.len() {
        // A wildcard is written without spaces: `a *` is no pattern.
        if i > 0 && code[i - 1].end != code[i].start {
            return None;
        }
        if code.op(i, "*") {
            s.push('*');
            i += 1;
        } else {
            let n = name(code, i)?;
            s.push_str(&n.text);
            i = n.next;
        }
    }
    (!s.is_empty()).then_some(s)
}

/// The options at the start of `rest` (what follows an operator's word), the operator's own
/// options `own` besides the `hint.…` ones, and the tokens after them; none when an option's
/// value is in no form the gate reads ([`syntax::options`]).
fn after_options<'a>(rest: Code<'a>, own: &[&str]) -> Option<(Options<'a>, Code<'a>)> {
    let opts = options(rest, Keys::Only(own)).ok()?;
    let after = rest.from(opts.end);
    Some((opts, after))
}

/// `count [as name]`: one column, `Count` unless named.
fn count(rest: Code) -> Columns {
    let name = if rest.word(0, &["as"]) { whole_name(rest.from(1)) } else { None };
    Columns::exact(vec![Column::new(name.unwrap_or_else(|| "Count".into()), Some("long"))])
}

/// `getschema [kind=csl]`: the columns that describe columns, or the schema as one string.
fn getschema(rest: Code) -> Columns {
    let src = rest.src;
    let csl = rest.windows(3).any(|w| w[0].kind == TokenKind::Word && w[0].text(src) == "kind" && w[1].is_op(src, "=") && w[2].text(src).contains("csl"));
    if csl {
        return Columns::exact(vec![Column::new("Schema", Some("string"))]);
    }
    let cols = [("ColumnName", "string"), ("ColumnOrdinal", "int"), ("DataType", "string"), ("ColumnType", "string")];
    Columns::exact(cols.iter().map(|(n, t)| Column::new(*n, Some(t))).collect())
}

impl<'a> Eval<'a> {
    /// The shape after one operator: `seg` is what follows a `|`, its first token the
    /// operator's word.
    pub(in crate::kql) fn operator(&mut self, input: Columns, seg: Code<'a>) -> Columns {
        if !seg.kind_is(0, TokenKind::Word) {
            return input.inexact();
        }
        let rest = seg.from(1);
        match seg.text(0) {
            "where" | "filter" | "take" | "limit" | "sort" | "order" | "sample" | "render" | "as" | "consume" | "top" => input,
            "extend" => self.extend(input, rest),
            "serialize" => self.serialize(input, rest),
            "project" => self.project(&input, rest),
            "project-away" => self.away_or_keep(input, rest, false),
            "project-keep" => self.away_or_keep(input, rest, true),
            "project-rename" => self.rename(input, rest),
            "project-reorder" => self.reorder(input, rest),
            "summarize" => self.summarize(&input, rest),
            "distinct" => self.distinct(input, rest),
            "count" => count(rest),
            "getschema" => getschema(rest),
            "join" => self.join(input, rest),
            "lookup" => self.lookup(input, rest),
            "union" => self.union(Some(input), rest),
            "parse" | "parse-where" => self.parse(input, rest),
            "parse-kv" => self.parse_kv(input, rest),
            "mv-expand" => self.mv_expand(input, rest),
            "make-series" => self.make_series(&input, rest),
            "sample-distinct" => self.sample_distinct(input, rest),
            // `evaluate`, `invoke`, `fork`, `facet`, `mv-apply`, `top-nested`, `reduce` and the
            // rest: what they give is not read here.
            _ => input.inexact(),
        }
    }

    /// `serialize [options] a = …, …`: as `extend`, after its options.
    fn serialize(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        match after_options(rest, &[]) {
            Some((_, rest)) => self.extend(input, rest),
            None => input.inexact(),
        }
    }

    /// `distinct *` keeps the columns; `distinct a, b` is a `project`.
    fn distinct(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        match after_options(rest, &[]) {
            Some((_, rest)) if rest.len() == 1 && rest.op(0, "*") => input,
            Some((_, rest)) => self.project(&input, rest),
            None => input.inexact(),
        }
    }

    /// `parse-kv … as (a: type, …)`: the input's columns, then those it declares.
    fn parse_kv(&mut self, mut input: Columns, rest: Code<'a>) -> Columns {
        if let Some(a) = (0..rest.len()).find(|&i| rest.word(i, &["as"])) {
            for c in self.schema_list(rest.from(a + 1)) {
                input.push(c);
            }
        }
        input
    }

    /// `sample-distinct n of x`: the column of `x`.
    fn sample_distinct(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let Some(o) = (0..rest.len()).find(|&i| rest.word(i, &["of"])) else { return input.inexact() };
        let mut b = Builder::default();
        self.project_item(&mut b, &input, &Item { names: Vec::new(), expr: rest.from(o + 1) }, false);
        b.finish(input.exact)
    }

    /// `extend a = …, f(x), …`: the input's columns, each item replacing the column of its name
    /// in place or coming after them. The input is extended where it is, not copied.
    fn extend(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let exact = input.exact;
        let mut b = Builder::with(input);
        // Each item sees the input's columns only: the server cannot resolve `a` in `extend a =
        // 1, b = a * 2`. So all items are read before any is added.
        let mut added: Vec<(Column, bool)> = Vec::new();
        let mut given: HashSet<String> = HashSet::new();
        for it in items(rest) {
            if let Some((c, named)) = self.extend_item(&b.cols, &given, &it) {
                given.insert(c.name.clone());
                added.push((c, named));
            }
        }
        for (c, named) in added {
            if named { b.declare(c, true) } else { b.add(c, true) }
        }
        b.finish(exact)
    }

    /// The column an item of `extend` adds, read against its input (`scope`), and whether the
    /// query names it; none for a column alone, or a conversion that changes nothing of it.
    /// `given` holds the names of the items before it, which a `ColumnN` must not take. An
    /// unnamed item too deep to read adds none: whether it is a column, and its name, are not
    /// known.
    fn extend_item(&mut self, scope: &Columns, given: &HashSet<String>, it: &Item) -> Option<(Column, bool)> {
        let expr = bare(it.expr);
        if let Some(n) = it.names.first() {
            let ty = self.type_of(expr, scope);
            return Some((Column::new(n.clone(), ty.as_deref()), true));
        }
        let cut = self.cut.get();
        if self.column_ref(expr, scope).is_some() {
            return None;
        }
        let ty = self.type_of(expr, scope);
        let name = self.result_name(expr, scope);
        if self.cut.get() != cut {
            return None;
        }
        let name = name.unwrap_or_else(|| self.default_name(|n| scope.get(n).is_some() || given.contains(n)));
        Some((Column::new(name, ty.as_deref()), false))
    }

    /// `project a, b = …`: the items, each a column in their order.
    fn project(&mut self, input: &Columns, rest: Code<'a>) -> Columns {
        let mut b = Builder::default();
        for it in items(rest) {
            self.project_item(&mut b, input, &it, false);
        }
        b.finish(input.exact)
    }

    /// One item of `project`, a `by` list or an aggregation list (`summarize`): a name given,
    /// else the column's own, else the name KQL makes for the expression. An unnamed item too
    /// deep to read makes no column: its name is not known.
    fn project_item(&mut self, b: &mut Builder, scope: &Columns, it: &Item, aggregate: bool) {
        let expr = bare(it.expr);
        let cut = self.cut.get();
        if aggregate && let Some((f, args)) = call(expr).filter(|(f, _)| TUPLES.contains(f)) {
            let cols = self.tuple(f, &args, scope, b);
            if self.cut.get() != cut {
                return;
            }
            for (i, mut c) in cols.into_iter().enumerate() {
                match it.names.get(i) {
                    Some(n) => {
                        c.name = n.clone();
                        b.declare(c, false);
                    }
                    None => b.add(c, false),
                }
            }
            return;
        }
        let ty = self.type_of(expr, scope);
        if let Some(n) = it.names.first() {
            b.declare(Column { name: n.clone(), ty, table: None }, false);
            return;
        }
        if let Some(c) = self.column_ref(expr, scope) {
            b.declare(c, false);
            return;
        }
        if let Some(n) = whole_name(expr) {
            // A name of no column this module knows: the query's own, kept as written.
            b.declare(Column { name: n, ty, table: None }, false);
            return;
        }
        let name = self.result_name(expr, scope);
        if self.cut.get() != cut {
            return;
        }
        let name = name.unwrap_or_else(|| self.default_name(|n| b.position(n).is_some()));
        b.add(Column { name, ty, table: None }, false);
    }

    /// The column of `scope` that `expr` stands for unchanged: the column named alone, or a
    /// conversion to the type it already has (`tostring(Name)` of a string).
    fn column_ref(&self, expr: Code, scope: &Columns) -> Option<Column> {
        let _deeper = self.deeper()?;
        let expr = bare(expr);
        let whole = whole_name(expr);
        if whole.is_some() || expr.len() == 1 {
            return scope.get(&whole?).cloned();
        }
        let (f, args) = call(expr)?;
        let to = match f {
            "tostring" => "string",
            "toint" => "int",
            "tolong" => "long",
            "todouble" | "toreal" => "real",
            "tobool" | "toboolean" => "bool",
            "todatetime" => "datetime",
            "totimespan" | "totime" => "timespan",
            "todynamic" => "dynamic",
            "toguid" => "guid",
            "todecimal" => "decimal",
            _ => return None,
        };
        match args.as_slice() {
            [a] => self.column_ref(*a, scope).filter(|c| c.ty.as_deref() == Some(to)),
            _ => None,
        }
    }

    /// The columns of an aggregation that gives several (`arg_max`, `take_any`,
    /// `percentiles`), unnamed as KQL names them. Those of `b` already made (the `by` keys)
    /// are left out of a `*`.
    fn tuple(&mut self, f: &str, args: &[Code], scope: &Columns, b: &Builder) -> Vec<Column> {
        // Indexed by name, so a `*` over many columns costs one pass.
        let mut out = Columns::default();
        match f {
            "percentile" | "percentiles" | "percentilew" | "percentilesw" => {
                let Some(value) = args.first() else { return Vec::new() };
                let Some(value_name) = self.result_name(*value, scope) else { return Vec::new() };
                let ty = self.type_of(*value, scope).map(|t| match t.as_str() {
                    "int" => "long".to_string(),
                    "decimal" => "real".to_string(),
                    _ => t,
                });
                let skip = if f.ends_with('w') { 2 } else { 1 };
                for p in args.iter().skip(skip) {
                    let fragment: String = p.iter().map(|t| t.text(p.src)).collect::<String>().replace(['.', '-', '+'], "_");
                    out.push(Column { name: format!("percentile_{value_name}_{fragment}"), ty: ty.clone(), table: None });
                }
            }
            "take_any" => {
                let star = args.iter().any(star_arg);
                for (i, a) in args.iter().enumerate() {
                    if star_arg(a) {
                        for c in &scope.list {
                            if out.get(&c.name).is_none() && b.position(&c.name).is_none() {
                                out.push(c.clone());
                            }
                        }
                        continue;
                    }
                    let it = item(*a);
                    if let Some(c) = self.column_ref(it.expr, scope) {
                        if star && out.get(&c.name).is_some() {
                            continue;
                        }
                        out.push(Column { name: it.names.first().cloned().unwrap_or(c.name), ..c });
                    } else {
                        let name = self.result_name(it.expr, scope).filter(|n| !n.is_empty()).unwrap_or_else(|| format!("any_arg{i}"));
                        out.push(Column { name, ty: self.type_of(it.expr, scope), table: None });
                    }
                }
            }
            _ => {
                // arg_max and arg_min: the expression maximized, then those returned with it.
                let prefix = if f == "arg_max" { "max" } else { "min" };
                let star = args.iter().any(star_arg);
                let primary = args.first().and_then(|a| self.result_name(*a, scope)).unwrap_or_default();
                for (i, a) in args.iter().enumerate() {
                    if star_arg(a) {
                        for c in &scope.list {
                            if out.get(&c.name).is_none() && b.position(&c.name).is_none() {
                                out.push(c.clone());
                            }
                        }
                        continue;
                    }
                    let it = item(*a);
                    if let Some(c) = self.column_ref(it.expr, scope) {
                        let taken = out.get(&c.name).is_some() || b.position(&c.name).is_some();
                        if i > 0 && star && taken {
                            continue;
                        }
                        out.push(Column { name: it.names.first().cloned().unwrap_or(c.name), ..c });
                    } else {
                        let name = it
                            .names
                            .first()
                            .cloned()
                            .or_else(|| self.result_name(it.expr, scope))
                            .unwrap_or_else(|| if i == 0 { format!("{prefix}_") } else { format!("{prefix}_{primary}_arg{i}") });
                        out.push(Column { name, ty: self.type_of(it.expr, scope), table: None });
                    }
                }
            }
        }
        out.into_list()
    }

    /// `summarize [options] aggregations by keys`: the keys first, then the aggregations.
    fn summarize(&mut self, input: &Columns, rest: Code<'a>) -> Columns {
        let Some((_, rest)) = after_options(rest, &[]) else { return input.clone().inexact() };
        let (aggs, keys) = match rest.find_index(|i| rest.word(i, &["by"])) {
            Some(i) => (rest.to(i), rest.from(i + 1)),
            None => (rest, rest.from(rest.len())),
        };
        let mut b = Builder::default();
        for it in items(keys) {
            self.project_item(&mut b, input, &it, false);
        }
        for it in items(aggs) {
            self.project_item(&mut b, input, &it, true);
        }
        b.finish(input.exact)
    }

    /// `project-away` and `project-keep`: the input's columns that the list names (`keep`) or
    /// does not, in the input's order. A list item may be a pattern with `*`.
    fn away_or_keep(&mut self, input: Columns, rest: Code<'a>, keep: bool) -> Columns {
        let patterns: Vec<String> = rest.split(|t| t.kind == TokenKind::Comma).into_iter().filter_map(pattern).collect();
        // The names without a `*` are looked up, so a long list costs no more than a short one.
        let (wild, plain): (Vec<&String>, Vec<&String>) = patterns.iter().partition(|p| p.contains('*'));
        let plain: HashSet<&str> = plain.into_iter().map(String::as_str).collect();
        let exact = input.exact;
        let listed = |name: &str| plain.contains(name) || wild.iter().any(|p| wildcard(p, name));
        Columns::new(input.list.into_iter().filter(|c| listed(&c.name) == keep).collect(), exact)
    }

    /// `project-rename new = old, …`: each column renamed in place.
    fn rename(&mut self, mut input: Columns, rest: Code<'a>) -> Columns {
        for it in items(rest) {
            if let (Some(new), Some(old)) = (it.names.first(), whole_name(it.expr)) {
                input.rename(&old, new);
            }
        }
        input
    }

    /// `project-reorder a, b*, c asc`: the columns the list names first, in its order (a
    /// pattern's matches in the input's order, or by name with `asc` and `desc`), then the rest.
    fn reorder(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let mut first: Vec<Column> = Vec::new();
        // The names in `first`.
        let mut placed: HashSet<String> = HashSet::new();
        for part in rest.split(|t| t.kind == TokenKind::Comma) {
            let order = part.len().checked_sub(1).map(|l| part.text(l)).filter(|o| matches!(*o, "asc" | "desc" | "granny-asc" | "granny-desc"));
            let Some(p) = pattern(without_order(part)) else { continue };
            let mut matched: Vec<Column> = input.list.iter().filter(|c| wildcard(&p, &c.name) && !placed.contains(&c.name)).cloned().collect();
            match order {
                Some("asc" | "granny-asc") => matched.sort_by_key(|c| c.name.to_lowercase()),
                Some("desc" | "granny-desc") => matched.sort_by_key(|c| std::cmp::Reverse(c.name.to_lowercase())),
                _ => {}
            }
            placed.extend(matched.iter().map(|c| c.name.clone()));
            first.extend(matched);
        }
        let exact = input.exact;
        first.extend(input.list.into_iter().filter(|c| !placed.contains(&c.name)));
        Columns::new(first, exact)
    }

    /// The right side of a `join` or `lookup` and its condition, as the gate reads them: the
    /// options, the tabular expression up to `on` (or `where`) after its table
    /// ([`syntax::right_side`]), and the condition after that word. None when an option is
    /// one the gate could not read.
    fn right_side(&mut self, rest: Code<'a>) -> Option<(Options<'a>, Columns, Code<'a>)> {
        let opts = options(rest, Keys::Any).ok()?;
        let (table, condition) = syntax::right_side(rest.from(opts.end));
        let right = self.tabular(table);
        Some((opts, right, condition.from(condition.len().min(1))))
    }

    /// `join kind=… (right) on …`: the left side's columns, then the right side's, a name the
    /// left has already getting a number (`Name1`); a semi or anti join gives one side only.
    fn join(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let Some((opts, right, _)) = self.right_side(rest) else { return Columns::unknown() };
        let kind = opts.get("kind");
        let exact = input.exact && right.exact;
        if !self.may_join(&input, &right) {
            return Columns::unknown();
        }
        match kind.as_deref().unwrap_or("innerunique") {
            "leftsemi" | "leftanti" | "anti" | "leftantisemi" => Columns { exact, ..input },
            "rightsemi" | "rightanti" | "rightantisemi" => Columns { exact, ..right },
            _ => Columns::new(unique(input.list, right.list), exact),
        }
    }

    /// `lookup (right) on …`: the left side's columns, then the right side's but its keys,
    /// which the left side's stand for.
    fn lookup(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let src = rest.src;
        let Some((_, right, condition)) = self.right_side(rest) else { return Columns::unknown() };
        let mut keys: HashSet<String> = HashSet::new();
        for part in condition.split(|t| t.kind == TokenKind::Comma || (t.kind == TokenKind::Word && t.text(src) == "and")) {
            if let Some(n) = whole_name(part) {
                keys.insert(n);
                continue;
            }
            // `$left.a == $right.b`: the right side's `b`.
            for i in 0..part.len() {
                if part.word(i, &["$right"])
                    && part.kind_is(i + 1, TokenKind::Dot)
                    && let Some(n) = name(part, i + 2)
                {
                    keys.insert(n.text);
                }
            }
        }
        let exact = input.exact && right.exact;
        if !self.may_join(&input, &right) {
            return Columns::unknown();
        }
        let right: Vec<Column> = right.list.into_iter().filter(|c| !keys.contains(&c.name)).collect();
        Columns::new(unique(input.list, right), exact)
    }

    /// `union`, first in a query or after a `|` (`input`): the columns of all its tables, one
    /// column for each name and type (a name with two types becomes `x_string` and `x_long`),
    /// after the `withsource` column; with `kind=inner` only the columns all of them have. Its
    /// options are read as the gate reads them; one it could not read leaves the columns
    /// unknown.
    pub(super) fn union(&mut self, input: Option<Columns>, rest: Code<'a>) -> Columns {
        let src = rest.src;
        let Ok(opts) = options(rest, Keys::Any) else { return Columns::unknown() };
        let parts = rest.from(opts.end).split(|t| t.kind == TokenKind::Comma);
        // A union of wildcards alone names tables only, whatever the `let`s: read once a block.
        let wildcards = parts.iter().all(|p| p.is_empty() || pattern(*p).is_some_and(|p| p.contains('*')));
        let key = (input.is_none() && wildcards).then(|| rest.iter().map(|t| t.text(src)).collect::<Vec<_>>().join(" "));
        if let Some(shape) = key.as_ref().and_then(|k| self.unions.get(k)) {
            return shape.clone();
        }
        let shape = self.union_of(input, &opts, parts);
        if let Some(k) = key {
            self.unions.insert(k, shape.clone());
        }
        shape
    }

    fn union_of(&mut self, input: Option<Columns>, opts: &Options, parts: Vec<Code<'a>>) -> Columns {
        let mut legs: Vec<Leg> = input.into_iter().map(Leg::Own).collect();
        for part in parts {
            if part.is_empty() {
                continue;
            }
            match pattern(part).filter(|p| p.contains('*')) {
                Some(p) => match self.catalog.table_names() {
                    Some(names) => {
                        for n in names.iter().filter(|n| wildcard(&p, n)) {
                            match self.catalog.known_columns(n) {
                                Ok(cols) => legs.push(Leg::Table(n.clone(), cols)),
                                Err(not) => {
                                    self.not_known(n, not);
                                    legs.push(Leg::Own(Columns::unknown()));
                                }
                            }
                        }
                    }
                    None => legs.push(Leg::Own(Columns::unknown())),
                },
                None => {
                    let shape = self.tabular(part);
                    legs.push(Leg::Own(shape));
                }
            }
        }
        let exact = legs.iter().all(Leg::exact) && !legs.is_empty();
        let mut columns: Vec<Column> = Vec::new();
        if let Some(source) = opts.get("withsource").or_else(|| opts.get("with_source")) {
            columns.push(Column::new(source, Some("string")));
        }
        let all: Vec<Column> = if opts.get("kind").as_deref() == Some("inner") {
            let each: Vec<Vec<(&Column, Option<&str>)>> = legs.iter().map(Leg::columns).collect();
            let first = each.first().cloned().unwrap_or_default();
            first
                .into_iter()
                .filter(|(c, _)| each.iter().all(|t| t.iter().any(|(o, _)| o.name == c.name && (o.ty == c.ty || o.ty.is_none() || c.ty.is_none()))))
                .map(|(c, _)| Column { table: None, ..c.clone() })
                .collect()
        } else {
            unify(legs.iter().flat_map(Leg::columns).collect())
        };
        columns.extend(all);
        Columns::new(columns, exact)
    }

    /// `parse [kind=…] expr with "text" name "text" name: type …`: the input's columns, then
    /// the names of the pattern, strings unless typed. A name the input has replaces its
    /// column in place, with the type of the name's last place in the pattern; a new name
    /// comes after the others once for each place it has, as Kustainer gives them.
    fn parse(&mut self, mut input: Columns, rest: Code<'a>) -> Columns {
        let src = rest.src;
        let Some(with) = rest.find_index(|i| rest.word(i, &["with"])) else { return input };
        let pat = rest.from(with + 1);
        let had = input.list.len();
        let mut i = 0;
        while i < pat.len() {
            let Some(n) = name(pat, i) else {
                i += 1;
                continue;
            };
            let typed = pat.op(n.next, ":");
            let ty = if typed { pat.get(n.next + 1).and_then(|ty| type_name(ty.text(src))) } else { Some("string") };
            match input.position(&n.text).filter(|&at| at < had) {
                Some(at) => input.list[at] = Column::new(n.text, ty),
                None => input.push(Column::new(n.text, ty)),
            }
            i = if typed { n.next + 2 } else { n.next };
        }
        input
    }

    /// `mv-expand [options] a, b = c [to typeof(t)] [limit n]`: the input's columns with each
    /// expanded one in place (a new name after them), `dynamic` unless typed; then the
    /// `with_itemindex` column.
    fn mv_expand(&mut self, input: Columns, rest: Code<'a>) -> Columns {
        let Some((opts, rest)) = after_options(rest, &["kind", "bagexpansion", "with_itemindex"]) else { return input.inexact() };
        let end = rest.find_index(|i| rest.word(i, &["limit"])).unwrap_or(rest.len());
        let exact = input.exact;
        let mut b = Builder::with(input);
        // The names are read against the input before any column is replaced.
        let mut expanded = Vec::new();
        for part in rest.to(end).split(|t| t.kind == TokenKind::Comma) {
            let (part, ty) = match part.find_index(|i| part.word(i, &["to"])) {
                Some(i) => {
                    let ty = call(part.from(i + 1)).and_then(|(f, a)| (f == "typeof").then_some(a)).and_then(|a| match a.as_slice() {
                        [t] if t.len() == 1 => type_name(t.text(0)),
                        _ => None,
                    });
                    (part.to(i), ty.or(Some("dynamic")))
                }
                None => (part, Some("dynamic")),
            };
            let it = item(part);
            let name = it.names.first().cloned().or_else(|| self.result_name(it.expr, &b.cols));
            if let Some(name) = name {
                expanded.push(Column::new(name, ty));
            }
        }
        for c in expanded {
            b.declare(c, true);
        }
        if let Some(index) = opts.get("with_itemindex") {
            b.add(Column::new(index, Some("long")), false);
        }
        b.finish(exact)
    }

    /// `make-series aggregations on axis from … to … step … by keys`: the keys, then the
    /// aggregations and the axis, each a series (`dynamic`).
    fn make_series(&mut self, input: &Columns, rest: Code<'a>) -> Columns {
        let Some((_, rest)) = after_options(rest, &["kind"]) else { return input.clone().inexact() };
        let on = rest.find_index(|i| rest.word(i, &["on"]));
        let by = rest.find_index(|i| rest.word(i, &["by"]));
        let aggs = rest.to(on.or(by).unwrap_or(rest.len()));
        let mut b = Builder::default();
        if let Some(by) = by {
            for it in items(rest.from(by + 1)) {
                self.project_item(&mut b, input, &it, false);
            }
        }
        for it in items(aggs) {
            // `avg(x) default = 0`: the default is no part of the name.
            let expr = match it.expr.find_index(|i| it.expr.word(i, &["default"])) {
                Some(d) => it.expr.to(d),
                None => it.expr,
            };
            let before = b.cols.list.len();
            self.project_item(&mut b, input, &Item { names: it.names.clone(), expr }, true);
            for c in &mut b.cols.list[before..] {
                c.ty = Some("dynamic".into());
            }
        }
        if let Some(on) = on {
            let after = rest.from(on + 1);
            let end = after.find_index(|i| after.word(i, &["from", "to", "step", "in", "by"])).map_or(rest.len(), |e| on + 1 + e);
            let axis = rest.slice(on + 1..end);
            let before = b.cols.list.len();
            self.project_item(&mut b, input, &Item { names: Vec::new(), expr: axis }, false);
            for c in &mut b.cols.list[before..] {
                c.ty = Some("dynamic".into());
                c.table = None;
            }
        }
        b.finish(input.exact)
    }
}

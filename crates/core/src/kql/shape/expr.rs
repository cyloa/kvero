//! The names and types of expressions: the name KQL gives the column of an expression the
//! query does not name, and the type of its value, as far as the tokens tell them.

use super::columns::{Column, Columns};
use super::eval::Eval;
use super::naming::{CONDITIONS, Naming, arithmetic, naming, number_type, result_type, type_name};
use crate::kql::code::Code;
use crate::kql::literal::StringToken;
use crate::kql::names::{Name, ident_text, name_at};
use crate::kql::words::TYPES;
use crate::sql::{Token, TokenKind};

/// The name at token `i` of `code`, as the server reads it ([`name_at`]), if one starts
/// there: not `true` or `false`, which are values, nor a word with a `$` (`$left`, a side of
/// a join).
pub(super) fn name(code: Code, i: usize) -> Option<Name> {
    let n = name_at(code, i)?;
    let value = n.plain && (n.text.starts_with('$') || matches!(n.text.as_str(), "true" | "false"));
    (!value).then_some(n)
}

/// The name that is all of `code`, if it is one.
pub(super) fn whole_name(code: Code) -> Option<String> {
    name(code, 0).filter(|n| n.next == code.len()).map(|n| n.text)
}

/// The value of string token `t` as KQL reads it, without its prefixes, quotes or fence and
/// with its escapes read.
pub(super) fn string_value(src: &str, t: &Token) -> String {
    let text = t.text(src);
    StringToken::parse(text).map_or_else(|| text.to_string(), |s| s.value())
}

/// `code` without the parentheses around all of it, as many pairs as there are; an opening
/// one still open at the end goes alone, if `code` ends in a `)`.
pub(super) fn bare(mut code: Code) -> Code {
    while code.kind_is(0, TokenKind::OpenParen) && code.last().is_some_and(|t| t.kind == TokenKind::CloseParen) {
        match code.close(0) {
            // Still open: it goes alone.
            None => code = code.from(1),
            // Its pair closes at the end: both go.
            Some(c) if c + 1 == code.len() => code = code.slice(1..c),
            // It closes before the end: these are no parentheses around all of it.
            Some(_) => break,
        }
    }
    code
}

/// A call `f(…)` that is all of `code`: the function's name and its arguments.
pub(super) fn call(code: Code<'_>) -> Option<(&str, Vec<Code<'_>>)> {
    if !code.kind_is(0, TokenKind::Word) || !code.kind_is(1, TokenKind::OpenParen) {
        return None;
    }
    let (inner, after) = code.from(1).group();
    if after + 1 != code.len() || code.last()?.kind != TokenKind::CloseParen {
        return None;
    }
    let args = if inner.is_empty() { Vec::new() } else { inner.split(|t| t.kind == TokenKind::Comma) };
    Some((code.text(0), args))
}

/// The parts of a path that is all of `code`: `d.a.b`, `d['a']`, `d[0]`; at least two.
fn path(code: Code) -> Option<Vec<String>> {
    let src = code.src;
    let first = name(code, 0)?;
    let mut parts = vec![first.text];
    let mut i = first.next;
    while i < code.len() {
        let t = code[i];
        match t.kind {
            TokenKind::Dot => {
                let n = name(code, i + 1)?;
                parts.push(n.text);
                i = n.next;
            }
            TokenKind::QuotedIdent => {
                parts.push(ident_text(src, &t));
                i += 1;
            }
            TokenKind::Operator if code.op(i, "[") => {
                let lit = code.get(i + 1)?;
                if !code.op(i + 2, "]") {
                    return None;
                }
                let text = lit.text(src);
                let part = match lit.kind {
                    TokenKind::String => string_value(src, lit),
                    TokenKind::Number if text.bytes().all(|b| b.is_ascii_digit()) => text.to_string(),
                    _ => return None,
                };
                parts.push(part);
                i += 3;
            }
            _ => return None,
        }
    }
    (parts.len() > 1).then_some(parts)
}

impl Eval<'_> {
    /// The name KQL gives the column of `expr` when the query names none, if it gives one of
    /// its own (else the caller numbers it: `Column1`).
    pub(super) fn result_name(&self, expr: Code, scope: &Columns) -> Option<String> {
        let _deeper = self.deeper()?;
        let src = expr.src;
        let expr = bare(expr);
        let whole = whole_name(expr);
        if whole.is_some() || expr.len() == 1 {
            return whole;
        }
        if let Some(parts) = path(expr) {
            // A member of a `dynamic` column (or one whose type is not known) is named after
            // the whole path; of any other value, after its last part.
            let dynamic = scope.get(&parts[0]).is_none_or(Column::is_dynamic);
            return Some(if dynamic { parts.join("_") } else { parts[parts.len() - 1].clone() });
        }
        let (f, args) = call(expr)?;
        let first = || args.first().and_then(|a| self.result_name(*a, scope));
        match naming(f) {
            Naming::Prefix(p) => Some(format!("{p}_{}", first().unwrap_or_default())),
            Naming::First => first(),
            Naming::Only => (args.len() == 1).then(first).flatten(),
            Naming::IfColumn => match args.first().map(|a| &a[..]) {
                Some([t]) if t.kind == TokenKind::String => scope.get(&string_value(src, t)).map(|c| c.name.clone()),
                _ => None,
            },
            Naming::Fixed(n) => Some(n.to_string()),
            Naming::None => None,
        }
    }

    /// The type of `expr`'s value, where the tokens tell it.
    pub(super) fn type_of(&self, expr: Code, scope: &Columns) -> Option<String> {
        let _deeper = self.deeper()?;
        let src = expr.src;
        let expr = bare(expr);
        if let [t] = *expr {
            let text = t.text(src);
            match t.kind {
                TokenKind::String => return Some("string".into()),
                TokenKind::Number => return Some(number_type(text).into()),
                TokenKind::Word if matches!(text, "true" | "false") => return Some("bool".into()),
                _ => {}
            }
        }
        let whole = whole_name(expr);
        if whole.is_some() || expr.len() == 1 {
            return self.type_of_name(&whole?, scope);
        }
        if path(expr).is_some() {
            return Some("dynamic".into());
        }
        if let Some((f, args)) = call(expr) {
            if let Some(t) = TYPES.contains(&f).then(|| type_name(f)).flatten() {
                return Some(t.into());
            }
            if let Some(t) = result_type(f) {
                return Some(t.into());
            }
            let arg = |i: usize| args.get(i).and_then(|a| self.type_of(*a, scope));
            return match f {
                "bin" | "floor" | "bin_at" | "abs" => arg(0).map(|t| if t == "int" { "long".into() } else { t }),
                // Rounded, a whole number is a real.
                "round" | "ceiling" => arg(0).map(|t| if matches!(t.as_str(), "int" | "long") { "real".into() } else { t }),
                "sum" | "sumif" => arg(0).map(|t| if matches!(t.as_str(), "int" | "bool") { "long".into() } else { t }),
                // The type all the arguments fit in: an `int` and a `long` give a `long`.
                "coalesce" | "min_of" | "max_of" => {
                    let types: Option<Vec<String>> = (0..args.len()).map(arg).collect();
                    types?.into_iter().map(Some).reduce(|a, b| match (a.as_deref(), b.as_deref()) {
                        (Some(x), Some(y)) if x == y => a,
                        (Some(x), Some(y)) => arithmetic("+", x, y).map(str::to_string),
                        _ => None,
                    })?
                }
                "min" | "max" | "minif" | "maxif" | "any" | "anyif" | "take_anyif" | "prev" | "next" | "binary_all_and" | "binary_all_or"
                | "binary_all_xor" => arg(0),
                "iff" | "iif" | "case" | "column_ifexists" | "columnifexists" => arg(1),
                // The mean of times or durations is one; of numbers, a real.
                "avg" | "avgif" => Some(arg(0).filter(|t| matches!(t.as_str(), "datetime" | "timespan")).unwrap_or_else(|| "real".into())),
                _ => None,
            };
        }
        // An operator outside parentheses: a comparison or a logical one makes a `bool`, an
        // arithmetic one between two values the type their types give.
        let outer = expr.outside();
        if outer.iter().any(|&i| CONDITIONS.contains(&expr.text(i)) && matches!(expr[i].kind, TokenKind::Operator | TokenKind::Word)) {
            return Some("bool".into());
        }
        let ops: Vec<usize> =
            outer.into_iter().filter(|&i| i > 0 && matches!(expr.text(i), "+" | "-" | "*" | "/" | "%") && expr[i].kind == TokenKind::Operator).collect();
        if let [op] = ops.as_slice() {
            let a = self.type_of(expr.to(*op), scope)?;
            let b = self.type_of(expr.from(op + 1), scope)?;
            return arithmetic(expr.text(*op), &a, &b).map(str::to_string);
        }
        None
    }
}

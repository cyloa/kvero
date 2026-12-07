//! Where a statement gives a variable its value, and how far that value goes.

use super::super::code::Code;
use super::super::lexer::{Token, TokenKind};

/// Where a statement gives a value to the variable at index `i`.
pub(super) enum Assigned {
    /// `… INTO @v` (MySQL's `SELECT … INTO`): any literal of the statement may be in it.
    Statement,
    /// The expression that starts at this index.
    Value(usize),
}

/// Whether and how the statement with tokens `toks` assigns to the variable at index `i`:
/// `SET @v = …`, `SET @v := …`, `SET @v += …`, `SELECT @v = …`, `DECLARE @v type = …`, or
/// `… INTO @v`.
pub(super) fn assignment(src: &str, toks: &[Token], i: usize) -> Option<Assigned> {
    let c = Code::new(src, toks);
    // `INTO @a, @v`: the variables come after the values.
    let mut back = i;
    while back >= 2 && c.kind(back - 1) == Some(TokenKind::Comma) && c.kind(back - 2) == Some(TokenKind::Variable) {
        back -= 2;
    }
    if back >= 1 && c.word(back - 1, &["INTO"]) {
        return Some(Assigned::Statement);
    }
    let declares = || toks.iter().any(|t| t.is_word(src, &["DECLARE"]));
    let value = if c.op(i + 1, "=") {
        Some(i + 2)
    } else if ["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", ":="].iter().any(|op| c.ops(i + 1, op)) {
        Some(i + 3)
    } else if (c.word(i.wrapping_sub(1), &["DECLARE"]) || c.kind(i.wrapping_sub(1)) == Some(TokenKind::Comma)) && declares() {
        // `DECLARE @v [AS] type[(n)] = …`, the type possibly qualified.
        let mut j = i + 1;
        if c.word(j, &["AS"]) {
            j += 1;
        }
        while c.kind(j) == Some(TokenKind::Word) && c.kind(j + 1) == Some(TokenKind::Dot) {
            j += 2;
        }
        if c.kind(j) == Some(TokenKind::Word) {
            j += 1;
            if c.kind(j) == Some(TokenKind::OpenParen) {
                while c.kind(j).is_some_and(|k| k != TokenKind::CloseParen) {
                    j += 1;
                }
                j += 1;
            }
        }
        c.op(j, "=").then_some(j + 1)
    } else {
        None
    };
    value.map(|v| Assigned::Value(v.min(toks.len())))
}

/// How many of `toks` the expression at their start takes: operands joined by operators, where
/// an operand is a literal, a variable, a name, a call, a parenthesis or a `CASE … END`. It ends
/// where something else follows, such as a `,`, a `;`, or the next T-SQL statement after a value
/// without `;` (`SET @v = 'x' SELECT …`).
pub(super) fn value_len(src: &str, toks: &[Token]) -> usize {
    let mut depth = 0u32;
    let mut operand = true;
    for (n, t) in toks.iter().enumerate() {
        let opens = t.kind == TokenKind::OpenParen || t.is_word(src, &["CASE"]);
        let closes = t.kind == TokenKind::CloseParen || (depth > 0 && t.is_word(src, &["END"]));
        if depth > 0 || (operand && opens) {
            if opens {
                depth += 1;
            } else if closes {
                depth -= 1;
                operand = depth > 0;
            }
        } else if operand {
            match t.kind {
                // A sign, or the second character of `||`.
                TokenKind::Operator => {}
                // A call: its parenthesis follows. A MySQL character set introducer
                // (`_utf8mb4'…'`): its literal follows.
                TokenKind::Word
                    if toks
                        .get(n + 1)
                        .is_some_and(|next| next.kind == TokenKind::OpenParen || (t.text(src).starts_with('_') && next.kind == TokenKind::String)) => {}
                TokenKind::String | TokenKind::Number | TokenKind::Variable | TokenKind::Word | TokenKind::QuotedIdent => operand = false,
                _ => return n,
            }
        } else if t.kind == TokenKind::Operator && !t.is_op(src, "=") {
            operand = true;
        } else {
            return n;
        }
    }
    toks.len()
}

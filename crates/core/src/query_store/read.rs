//! What a statement in a tab reads of Query Store: whether it does and of which database, the
//! time range that stands in its text and setting it, and what of a recorded statement can be
//! used elsewhere: its parameters as variables, and a stretch of it without values.

use std::ops::Range;

use crate::sql::{Dialect, Token, TokenKind, ident_text, tokenize};

/// Whose store a statement reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// It names no database: the one its session was in when it ran.
    Session,
    Database(String),
    /// More than one, so a number of a query says nothing.
    Several,
}

/// Whether the statement `sql` names one of Query Store's views (`sys.query_store_…`), and
/// whose store that is. The state's view counts as one.
pub fn reads(sql: &str) -> Option<Named> {
    let code = Code::of(sql);
    let mut found: Option<Named> = None;
    for at in 0..code.toks.len() {
        let Some(view) = code.name(at) else { continue };
        let view = view.to_ascii_lowercase();
        if !(view.starts_with("query_store_") || view == "database_query_store_options") || !code.qualified_by(at, "sys") {
            continue;
        }
        // `[shop].sys.query_store_query`: the view, a dot, `sys`, a dot, the database.
        let named = match at.checked_sub(4).filter(|_| code.is(at - 3, TokenKind::Dot)).and_then(|d| code.name(d)) {
            Some(db) => Named::Database(db),
            None => Named::Session,
        };
        found = Some(match found {
            Some(before) if !same(&before, &named) => return Some(Named::Several),
            Some(before) => before,
            None => named,
        });
    }
    found
}

fn same(a: &Named, b: &Named) -> bool {
    match (a, b) {
        (Named::Database(a), Named::Database(b)) => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

/// The unit of a range in the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Hour,
    Day,
}

/// A range as it stands in the text: the last `n` hours or days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub n: u32,
    pub unit: Unit,
}

/// The ranges the box offers. Less than 4 hours says little at one value an hour.
pub const OFFERED: [Span; 5] = [
    Span { n: 4, unit: Unit::Hour },
    Span { n: 24, unit: Unit::Hour },
    Span { n: 2, unit: Unit::Day },
    Span { n: 7, unit: Unit::Day },
    Span { n: 30, unit: Unit::Day },
];

impl Span {
    /// "Last 24 hours".
    pub fn label(self) -> String {
        match (self.unit, self.n) {
            (Unit::Hour, 1) => "Last hour".to_string(),
            (Unit::Day, 1) => "Last day".to_string(),
            (Unit::Hour, n) => format!("Last {n} hours"),
            (Unit::Day, n) => format!("Last {n} days"),
        }
    }

    /// The time it starts at, as the presets write it.
    pub fn expression(self) -> String {
        let unit = match self.unit {
            Unit::Hour => "hour",
            Unit::Day => "day",
        };
        format!("DATEADD({unit}, -{}, SYSDATETIMEOFFSET())", self.n)
    }

    /// The same as KQL's `ago` writes it: `24h`, `7d`.
    pub fn kql(self) -> String {
        match self.unit {
            Unit::Hour => format!("{}h", self.n),
            Unit::Day => format!("{}d", self.n),
        }
    }
}

/// The range a statement's text has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InText {
    /// One expression, the same wherever it stands, which can be picked anew.
    Last(Span),
    /// Two of them that differ, or another time.
    Own,
}

/// The time columns of Query Store's views.
const TIMES: [&str; 8] = [
    "start_time", "end_time", "first_execution_time", "last_execution_time", "initial_compile_start_time", "last_compile_start_time",
    "last_force_failure_time", "last_updated_time",
];

/// The range that stands in the statement `sql`, if it has one: the presets'
/// `DATEADD(hour, -24, SYSDATETIMEOFFSET())`, or whatever else a time column is compared with.
pub fn range_of(sql: &str) -> Option<InText> {
    let code = Code::of(sql);
    let spans = code.spans();
    let mut own = spans.windows(2).any(|w| w[0].1 != w[1].1);
    // A time column beside a `<`, a `>` or BETWEEN that has no such expression at its other side.
    for at in 0..code.toks.len() {
        let is_time = code.name(at).is_some_and(|n| TIMES.iter().any(|t| n.eq_ignore_ascii_case(t)));
        if !is_time {
            continue;
        }
        if let Some(mut next) = code.compared_after(at) {
            while code.op(next, "=") {
                next += 1;
            }
            own |= !spans.iter().any(|(r, _)| r.start == next);
        }
        // The column may be qualified: what stands before the whole name counts.
        let mut first = at;
        while first >= 2 && code.is(first - 1, TokenKind::Dot) && code.name(first - 2).is_some() {
            first -= 2;
        }
        if let Some(before) = first.checked_sub(1) {
            let mut op = before;
            while op > 0 && code.op(op, "=") {
                op -= 1;
            }
            if code.op(op, "<") || code.op(op, ">") {
                own |= !op.checked_sub(1).is_some_and(|end| spans.iter().any(|(r, _)| r.end == end + 1));
            }
        }
    }
    match spans.first() {
        _ if own => Some(InText::Own),
        Some((_, span)) => Some(InText::Last(*span)),
        None => None,
    }
}

/// The statement `sql` with `span` for the range it has everywhere; `None` where it has none to
/// pick ([`range_of`]).
pub fn with_range(sql: &str, span: Span) -> Option<String> {
    if !matches!(range_of(sql), Some(InText::Last(_))) {
        return None;
    }
    let code = Code::of(sql);
    let mut out = String::with_capacity(sql.len());
    let mut from = 0;
    for (r, _) in code.spans() {
        out.push_str(&sql[from..code.toks[r.start].start]);
        out.push_str(&span.expression());
        from = code.toks[r.end - 1].end;
    }
    out.push_str(&sql[from..]);
    Some(out)
}

/// A statement's text as Query Store keeps it, for a tab of its own: the parameters it starts
/// with, `(@id int, @name nvarchar(40))`, become a `DECLARE` each, without a value, as the store
/// keeps none. A statement without parameters is as it was.
pub fn parameters_as_declare(sql: &str) -> String {
    let code = Code::of(sql);
    if !code.is(0, TokenKind::OpenParen) || !code.is(1, TokenKind::Variable) {
        return sql.to_string();
    }
    let mut depth = 0;
    let mut starts = vec![1];
    let mut end = None;
    for (i, t) in code.toks.iter().enumerate() {
        match t.kind {
            TokenKind::OpenParen => depth += 1,
            TokenKind::CloseParen => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            TokenKind::Comma if depth == 1 => starts.push(i + 1),
            _ => {}
        }
    }
    let Some(end) = end else { return sql.to_string() };
    let mut out = String::from("-- Query Store keeps no values: give the parameters theirs before you run it.\n");
    for (i, &start) in starts.iter().enumerate() {
        let mut last = starts.get(i + 1).map_or(end, |next| next - 1);
        // What only a parameter has, not a variable.
        while last > start + 1 && code.toks[last - 1].is_word(sql, &["OUTPUT", "OUT", "READONLY"]) {
            last -= 1;
        }
        if last > start {
            out.push_str("DECLARE ");
            out.push_str(&sql[code.toks[start].start..code.toks[last - 1].end]);
            out.push_str(";\n");
        }
    }
    out.push_str(sql[code.toks[end].end..].trim_start());
    out
}

/// The longest and the shortest stretch of a statement that is looked for in another system.
const FRAGMENT_MAX: usize = 160;
const FRAGMENT_MIN: usize = 12;

/// The longest stretch of the statement `sql` that holds no value, no parameter and no comment,
/// to find it by in another system's records: a customer's value must not go there. Cut to
/// [`FRAGMENT_MAX`] bytes at the end of a word. `None` where none is long enough to say
/// anything.
pub fn fragment(sql: &str) -> Option<String> {
    let toks = tokenize(Dialect::Mssql, sql);
    // The parameters in front are the store's, not the statement's.
    let code = Code::of(sql);
    let skip = match (code.is(0, TokenKind::OpenParen), code.is(1, TokenKind::Variable)) {
        (true, true) => {
            let mut depth = 0;
            let close = code.toks.iter().find(|t| {
                match t.kind {
                    TokenKind::OpenParen => depth += 1,
                    TokenKind::CloseParen => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            close.map_or(sql.len(), |t| t.end)
        }
        _ => 0,
    };
    let holds_value = |t: &Token| match t.kind {
        TokenKind::String | TokenKind::Number | TokenKind::Variable => true,
        // `"…"` is a value in a session with QUOTED_IDENTIFIER off.
        TokenKind::QuotedIdent => t.text(sql).starts_with('"'),
        k => k.is_comment(),
    };
    let mut best: Option<Range<usize>> = None;
    let mut from = skip;
    let mut take = |r: Range<usize>| {
        // Each stretch is cut first, so the longest is the longest that can be used.
        let s = &sql[r.clone()];
        let lead = s.len() - s.trim_start().len();
        let (start, text) = (r.start + lead, s.trim());
        let mut len = text.len();
        if len > FRAGMENT_MAX {
            len = text.char_indices().map(|(i, _)| i).take_while(|i| *i <= FRAGMENT_MAX).last().unwrap_or(0);
            len = text[..len].rfind(char::is_whitespace).unwrap_or(len);
        }
        let r = start..start + text[..len].trim_end().len();
        if r.len() >= FRAGMENT_MIN && best.as_ref().is_none_or(|b| b.len() < r.len()) {
            best = Some(r);
        }
    };
    for t in toks.iter().filter(|t| t.start >= skip && holds_value(t)) {
        take(from..t.start);
        from = t.end;
    }
    take(from..sql.len());
    best.map(|r| sql[r].to_string())
}

/// A statement's tokens without whitespace and comments.
struct Code<'a> {
    sql: &'a str,
    toks: Vec<Token>,
}

impl Code<'_> {
    fn of(sql: &str) -> Code<'_> {
        Code { sql, toks: tokenize(Dialect::Mssql, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect() }
    }

    fn is(&self, at: usize, kind: TokenKind) -> bool {
        self.toks.get(at).is_some_and(|t| t.kind == kind)
    }

    fn op(&self, at: usize, op: &str) -> bool {
        self.toks.get(at).is_some_and(|t| t.is_op(self.sql, op))
    }

    fn word(&self, at: usize, word: &str) -> bool {
        self.toks.get(at).is_some_and(|t| t.is_word(self.sql, &[word]))
    }

    /// The name at `at`, without its quotes.
    fn name(&self, at: usize) -> Option<String> {
        let t = self.toks.get(at)?;
        matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent).then(|| ident_text(self.sql, t))
    }

    /// Whether the name at `at` stands behind `by` and a dot.
    fn qualified_by(&self, at: usize, by: &str) -> bool {
        at >= 2 && self.is(at - 1, TokenKind::Dot) && self.name(at - 2).is_some_and(|n| n.eq_ignore_ascii_case(by))
    }

    /// What a comparison of the name at `at` begins with after its operator, if it is compared
    /// by order.
    fn compared_after(&self, at: usize) -> Option<usize> {
        (self.op(at + 1, "<") || self.op(at + 1, ">") || self.word(at + 1, "BETWEEN")).then_some(at + 2)
    }

    /// Each `DATEADD(hour|day, -N, SYSDATETIMEOFFSET())`: its tokens and what it says.
    fn spans(&self) -> Vec<(Range<usize>, Span)> {
        (0..self.toks.len())
            .filter_map(|i| {
                let unit = match () {
                    () if !(self.word(i, "DATEADD") && self.is(i + 1, TokenKind::OpenParen)) => return None,
                    () if self.word(i + 2, "HOUR") => Unit::Hour,
                    () if self.word(i + 2, "DAY") => Unit::Day,
                    () => return None,
                };
                let rest = self.is(i + 3, TokenKind::Comma)
                    && self.op(i + 4, "-")
                    && self.is(i + 5, TokenKind::Number)
                    && self.is(i + 6, TokenKind::Comma)
                    && self.word(i + 7, "SYSDATETIMEOFFSET")
                    && self.is(i + 8, TokenKind::OpenParen)
                    && self.is(i + 9, TokenKind::CloseParen)
                    && self.is(i + 10, TokenKind::CloseParen);
                let n = self.toks.get(i + 5).filter(|_| rest)?.text(self.sql).parse().ok()?;
                Some((i..i + 11, Span { n, unit }))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: &str = "DATEADD(hour, -24, SYSDATETIMEOFFSET())";

    #[test]
    fn whose_store_a_statement_reads() {
        let db = |s: &str| Some(Named::Database(s.to_string()));
        assert_eq!(reads("SELECT * FROM [shop].sys.query_store_query"), db("shop"));
        assert_eq!(reads("SELECT * FROM [my ]] shop] . [sys] . Query_Store_Plan"), db("my ] shop"));
        assert_eq!(reads("SELECT * FROM sys.query_store_query q JOIN sys.query_store_plan p ON 1 = 1"), Some(Named::Session));
        assert_eq!(reads("SELECT * FROM a.sys.query_store_query q JOIN A.sys.query_store_plan p ON 1 = 1"), db("a"));
        assert_eq!(reads("SELECT * FROM a.sys.query_store_query q JOIN b.sys.query_store_plan p ON 1 = 1"), Some(Named::Several));
        assert_eq!(reads("SELECT * FROM a.sys.query_store_query q JOIN sys.query_store_plan p ON 1 = 1"), Some(Named::Several));
        assert_eq!(reads("SELECT * FROM shop.sys.database_query_store_options"), db("shop"));
        // A table of the user's, a text that only mentions one, and a comment.
        for other in ["SELECT query_id FROM dbo.query_store_query", "SELECT 'sys.query_store_query'", "SELECT 1 -- sys.query_store_query"] {
            assert_eq!(reads(other), None, "{other}");
        }
    }

    #[test]
    fn the_range_in_the_text() {
        let last = |n, unit| Some(InText::Last(Span { n, unit }));
        assert_eq!(range_of(&format!("WHERE i.end_time > {DAY}")), last(24, Unit::Hour));
        assert_eq!(range_of(&format!("WHERE i.end_time > {DAY} AND o.initial_compile_start_time <= {DAY}")), last(24, Unit::Hour));
        assert_eq!(range_of("WHERE i.end_time > dateadd( day , - 7 , sysdatetimeoffset( ) )"), last(7, Unit::Day));
        // Two that differ, and a time of the user's, alone or beside one of ours.
        assert_eq!(range_of(&format!("WHERE i.end_time > {DAY} AND x > DATEADD(hour, -2, SYSDATETIMEOFFSET())")), Some(InText::Own));
        assert_eq!(range_of("WHERE i.end_time > '2026-12-01'"), Some(InText::Own));
        assert_eq!(range_of("WHERE '2026-12-01' <= i.end_time"), Some(InText::Own));
        assert_eq!(range_of("WHERE [end_time] BETWEEN @a AND @b"), Some(InText::Own));
        assert_eq!(range_of(&format!("WHERE i.end_time > {DAY} AND i.start_time < '2026-12-01'")), Some(InText::Own));
        assert_eq!(range_of(&format!("WHERE {DAY} < i.end_time")), last(24, Unit::Hour));
        // Times that are only shown or sorted by are no range.
        assert_eq!(range_of("SELECT MIN(start_time), last_execution_time FROM t ORDER BY last_execution_time DESC"), None);
    }

    #[test]
    fn a_pick_replaces_the_range_everywhere() {
        let week = Span { n: 7, unit: Unit::Day };
        let sql = format!("SELECT 'é' WHERE a > {DAY} /* {DAY} */ AND b <= {DAY}\n-- end");
        let picked = with_range(&sql, week).unwrap();
        let w = "DATEADD(day, -7, SYSDATETIMEOFFSET())";
        assert_eq!(picked, format!("SELECT 'é' WHERE a > {w} /* {DAY} */ AND b <= {w}\n-- end"));
        assert_eq!(range_of(&picked), Some(InText::Last(week)));
        assert_eq!(with_range("WHERE end_time > '2026-12-01'", week), None);
        assert_eq!(with_range("SELECT 1", week), None);
        for s in OFFERED {
            assert_eq!(range_of(&s.expression()), Some(InText::Last(s)));
        }
        assert_eq!((week.label(), week.kql()), ("Last 7 days".to_string(), "7d".to_string()));
    }

    #[test]
    fn parameters_become_variables_without_values() {
        let sql = "(@id int,@price decimal(10,2), @done bit OUTPUT)SELECT * FROM t WHERE id = @id";
        assert_eq!(
            parameters_as_declare(sql),
            "-- Query Store keeps no values: give the parameters theirs before you run it.\nDECLARE @id int;\nDECLARE @price decimal(10,2);\nDECLARE \
             @done bit;\nSELECT * FROM t WHERE id = @id"
        );
        for same in ["SELECT 1", "(SELECT 1)", "(@id int", ""] {
            assert_eq!(parameters_as_declare(same), same);
        }
    }

    #[test]
    fn no_value_and_no_comment_goes_elsewhere() {
        let f = |s: &str| fragment(s);
        assert_eq!(f("(@id int)SELECT name, city FROM customers WHERE id = @id").as_deref(), Some("SELECT name, city FROM customers WHERE id ="));
        assert_eq!(f("SELECT 1 FROM a WHERE name = 'Miller' AND street_and_number LIKE 'x%'").as_deref(), Some("AND street_and_number LIKE"));
        assert_eq!(f("/* user 17 looks at orders */ SELECT TOP (5) total FROM orders").as_deref(), Some(") total FROM orders"));
        assert_eq!(f("SELECT \"Miller and his sons\" x").as_deref(), None);
        assert_eq!(f("SELECT 1"), None);
        let long = format!("SELECT {} FROM t", vec!["größe_column"; 60].join(", "));
        let cut = f(&long).unwrap();
        assert!(cut.len() <= FRAGMENT_MAX && cut.len() > 100 && long.contains(&cut) && cut.ends_with("größe_column,"), "{cut}");
    }
}

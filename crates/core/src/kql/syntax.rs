//! KQL's grammar as every pass over a text reads it: the MCP client's gate (`sources`), the
//! predicted shape (`shape`) and completion (`complete`). What kind of statement a statement
//! is, what a `let` binds, where an operator's options end, and where `join`'s right side ends:
//! each has one reading here, so the shape and completion follow a text as the gate approved
//! it. A pass reads what it needs from these and decides itself what to do with a form they
//! cannot read (the gate refuses it, the shape is no longer exact, completion offers nothing).

use super::code::Code;
use super::lexer::LITERALS;
use super::names::{Name, name_at};
use crate::sql::TokenKind;

/// What a statement of a block is (KQL's "query statements"). Only the forms below are no
/// query, each as its grammar has it (checked against Kustainer, 2026-12-03); anything else
/// is a tabular statement that the server runs, a bare name too. Read by its first word, a
/// statement like `pattern;` after `let pattern = T | …;` was taken for a pattern statement,
/// though the server runs it as a query of its own, in full, before the one checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Statement {
    /// `let <name> = …`.
    Let,
    /// `set <option>` or `set <option> = <value>`.
    Set,
    /// `declare query_parameters (…)`.
    QueryParameters,
    /// `declare pattern <name>` or `declare pattern <name> = …`.
    Pattern,
    /// `alias database <name> = …`.
    Alias,
    /// `restrict access to (…)`.
    Restrict,
    /// A tabular statement: it runs, and its table is in the answer.
    Query,
}

/// The statements of `code` (a block's tokens, or those inside a function's braces): cut at
/// each `;` outside groups, the empty ones left out. A `let` function's body may hold
/// statements of its own (`{ let y = x * 2; y + 1 }`).
pub(super) fn statements(code: Code) -> Vec<Code> {
    code.split(|t| t.kind == TokenKind::Delimiter).into_iter().filter(|s| !s.is_empty()).collect()
}

/// What statement `s` is, from its grammar ([`Statement`]). The words are KQL's, with their
/// case.
pub(super) fn statement_kind(s: Code) -> Statement {
    // A group that opens at `i` and closes at the end of the statement.
    let group_to_end = |i: usize| s.kind_is(i, TokenKind::OpenParen) && i + s.from(i).group().1 == s.len();
    let name = |i: usize| name_at(s, i);
    if s.word(0, &["let"]) {
        if let Some(n) = name(1)
            && s.op(n.next, "=")
            && s.len() > n.next + 1
        {
            return Statement::Let;
        }
        return Statement::Query;
    }
    if s.word(0, &["set"]) && s.kind_is(1, TokenKind::Word) {
        // The value is a literal: one token, a sign before it, or a literal call
        // (`time(1d)`, `datetime(…)` is one token already).
        let value = match s.get(2) {
            None => true,
            Some(t) if t.is_op(s.src, "=") => {
                let v = s.from(3);
                let v = if v.op(0, "-") || v.op(0, "+") { v.from(1) } else { v };
                match *v {
                    [one] => matches!(one.kind, TokenKind::Number | TokenKind::String | TokenKind::Word),
                    [f, open, ..] => f.kind == TokenKind::Word && open.kind == TokenKind::OpenParen && 1 + v.from(1).group().1 == v.len(),
                    [] => false,
                }
            }
            Some(_) => false,
        };
        return if value { Statement::Set } else { Statement::Query };
    }
    if s.word(0, &["declare"]) && s.word(1, &["query_parameters"]) && group_to_end(2) {
        return Statement::QueryParameters;
    }
    if s.word(0, &["declare"])
        && s.word(1, &["pattern"])
        && let Some(n) = name(2)
        && (n.next == s.len() || s.op(n.next, "="))
    {
        return Statement::Pattern;
    }
    if s.word(0, &["alias"])
        && s.word(1, &["database"])
        && let Some(n) = name(2)
        && s.op(n.next, "=")
        && s.len() > n.next + 1
    {
        return Statement::Alias;
    }
    if s.word(0, &["restrict"]) && s.word(1, &["access"]) && s.word(2, &["to"]) && group_to_end(3) {
        return Statement::Restrict;
    }
    Statement::Query
}

/// The options at the start of an operator's tokens (`kind = inner`, `withsource = T`,
/// `hint.strategy = shuffle`): each `name = value`, the name a word or words joined by dots, as
/// [`options`] reads them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Opt<'a> {
    /// The option's name, its words and dots.
    pub(super) key: Code<'a>,
    /// Its value, a token or more ([`option_value`]).
    pub(super) value: Code<'a>,
}

impl<'a> Opt<'a> {
    /// The option's name as written, `hint.strategy` with its dots.
    pub(super) fn key_text(&self) -> &'a str {
        let src = self.key.src;
        match (self.key.first(), self.key.last()) {
            (Some(a), Some(z)) => &src[a.start..z.end],
            _ => "",
        }
    }

    /// The value: a name as the server reads it (`['S']` is `S`), anything else as written.
    pub(super) fn value_text(&self) -> String {
        let v = self.value;
        match name_at(v, 0).filter(|n| n.next == v.len()) {
            Some(n) => n.text,
            None => match (v.first(), v.last()) {
                (Some(a), Some(z)) => v.src[a.start..z.end].to_string(),
                _ => String::new(),
            },
        }
    }
}

/// Which names an operator's options may have.
#[derive(Clone, Copy, Debug)]
pub(super) enum Keys<'w> {
    /// Any word, or words joined by dots: how the gate reads the options of `union`, `join`,
    /// `lookup`, `find`, `search`, `as` and `macro-expand`, so that no table after them hides
    /// among them.
    Any,
    /// The operator's own options, besides the `hint.…` ones every operator takes: where an
    /// assignment can follow the operator (`summarize kind = count()` names a column).
    Only(&'w [&'w str]),
}

/// An operator's options, and the index of the token after them.
#[derive(Clone, Debug, Default)]
pub(super) struct Options<'a> {
    pub(super) list: Vec<Opt<'a>>,
    pub(super) end: usize,
}

impl Options<'_> {
    /// The value of the option named `key`, the first of that name.
    pub(super) fn get(&self, key: &str) -> Option<String> {
        self.list.iter().find(|o| o.key_text() == key).map(Opt::value_text)
    }
}

/// A form the reading cannot be certain of: the caller refuses it (the gate), or knows no more
/// there (the shape, completion).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unreadable;

/// The options at the start of `code`, an operator's tokens after its word, with names as
/// `keys` allows. They end at the first token that starts no `name = value` (a name without
/// its `=`, or with nothing after it, is no option). `Err` for an option whose value is in none
/// of the forms [`option_value`] reads: read wrongly, the end of the options is the wrong
/// place, and a table after them goes unseen.
pub(super) fn options<'a>(code: Code<'a>, keys: Keys) -> Result<Options<'a>, Unreadable> {
    let mut out = Options::default();
    let mut i = 0;
    loop {
        if !code.kind_is(i, TokenKind::Word) {
            break;
        }
        let mut j = i + 1;
        while code.kind_is(j, TokenKind::Dot) && code.kind_is(j + 1, TokenKind::Word) {
            j += 2;
        }
        let allowed = match keys {
            Keys::Any => true,
            Keys::Only(own) => {
                if code.word(i, &["hint"]) {
                    j > i + 1
                } else {
                    j == i + 1 && code.word(i, own)
                }
            }
        };
        if !allowed || !code.op(j, "=") || code.get(j + 1).is_none() {
            break;
        }
        let end = option_value(code, j + 1).ok_or(Unreadable)?;
        out.list.push(Opt { key: code.slice(i..j), value: code.slice(j + 1..end) });
        i = end;
    }
    out.end = i;
    Ok(out)
}

/// The index after the option value that starts at token `at`, in each form Kustainer takes
/// after `union`'s, `join`'s, `partition`'s, `evaluate`'s and `summarize`'s options (the review
/// of 2026-12-03 found 32): a name (`inner`, `['S']`), a number, a sign and a number or word
/// (`-1`, `-inf`), strings in a row (`'a' 'b'`, which the server joins), and a type's literal
/// (`long(1)`, `bool(true)`, `dynamic([1])`, `datetime('2026-01-01')`). `None` for anything
/// else. A name before `(` that is no type is the value alone: in `join kind=leftouter (T)`
/// the group is the right side. Should the server read some other `word(…)` as one value, the
/// group goes to a place where only a table goes, which the gate refuses.
fn option_value(code: Code, at: usize) -> Option<usize> {
    let t = code.get(at)?;
    if code.op(at, "-") || code.op(at, "+") {
        let n = code.get(at + 1)?;
        return matches!(n.kind, TokenKind::Number | TokenKind::Word).then_some(at + 2);
    }
    match t.kind {
        TokenKind::Number => Some(at + 1),
        TokenKind::String => Some(at + code.from(at).iter().take_while(|s| s.kind == TokenKind::String).count()),
        // A literal: one of the words the server reads raw, with the `(` right after it, or
        // `dynamic`, also with space before its `(` (Kustainer, 2026-12-05: `kind = dynamic
        // ( [1] )` is the value; `date (T)` and `boolean(true)` are none).
        TokenKind::Word
            if code
                .get(at + 1)
                .is_some_and(|p| p.kind == TokenKind::OpenParen && (code.text(at) == "dynamic" || (LITERALS.contains(&code.text(at)) && p.start == t.end))) =>
        {
            Some(at + 1 + code.from(at + 1).group().1)
        }
        _ => name_at(code, at).map(|n| n.next),
    }
}

/// `join`'s and `lookup`'s right side, from the tokens after their options: the table, which
/// begins with a group or a name and runs to the first `on` or `where` outside groups after
/// that, and the condition from that word on (empty when it has none yet). So a table named
/// `where` stays the table (`join kind=inner where on N`).
pub(super) fn right_side(code: Code) -> (Code, Code) {
    let first = if code.kind_is(0, TokenKind::OpenParen) {
        code.group().1
    } else if let Some(n) = name_at(code, 0) {
        n.next
    } else {
        code.len().min(1)
    };
    let on = code.from(first).find(|t| t.kind == TokenKind::Word && matches!(t.text(code.src), "on" | "where")).map_or(code.len(), |k| first + k);
    (code.to(on), code.from(on))
}

/// `partition`'s column and the index of the group after it (`by Column (…)`, `by Column {…}`),
/// from the tokens after its word, `at` the end of its options. `None` for any other form: the
/// server takes a column's name there and nothing between it and the group.
pub(super) fn partition_group(rest: Code, at: usize) -> Option<(Name, usize)> {
    if !rest.word(at, &["by"]) {
        return None;
    }
    let column = name_at(rest, at + 1)?;
    let group = column.next;
    (rest.kind_is(group, TokenKind::OpenParen) || rest.op(group, "{")).then_some((column, group))
}

/// The index of the `on` before `mv-apply`'s subquery, from the tokens after its word: `on (…)`
/// ends the operator, so the last top-level `on (` after an item is it, not a call `x = on(1)`
/// before it.
pub(super) fn apply_on(rest: Code) -> Option<usize> {
    let ends_item = |i: usize| {
        rest.get(i).is_some_and(|t| {
            matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent | TokenKind::Number | TokenKind::String | TokenKind::CloseParen)
                || rest.op(i, "]")
                || rest.op(i, "}")
        })
    };
    rest.outside().into_iter().rev().find(|&i| i > 0 && ends_item(i - 1) && rest.word(i, &["on"]) && rest.kind_is(i + 1, TokenKind::OpenParen))
}

/// The index of `make-graph`'s `partitioned-by`, from the tokens after its word: after it come a
/// column's name and, in parentheses, a subquery over each part's graph. The lexer reads the
/// clause's word as three tokens.
pub(super) fn graph_partition(rest: Code) -> Option<usize> {
    rest.find_index(|i| rest.word(i, &["partitioned"]) && rest.op(i + 1, "-") && rest.word(i + 2, &["by"]))
}

/// The index in `seg`, an operator with what follows it up to the next `|`, of the bracket that
/// opens its subquery: the operators whose group in parentheses starts with an operator instead
/// of a table (`partition by a (take 1)`, `mv-apply … on (…)`), as Microsoft's published grammar
/// has them. `fork`'s and `facet`'s own groups are not among them: a caller that looks for a
/// subquery stops at the operator itself. `Ok(None)` for an operator that has none, a word that
/// is a name here (`partition == 1`) among them; `Err` when it has one but where it opens cannot
/// be told.
pub(super) fn subquery_group(seg: Code) -> Result<Option<usize>, Unreadable> {
    let Some(first) = seg.first().filter(|t| t.kind == TokenKind::Word) else { return Ok(None) };
    let rest = seg.from(1);
    match first.text(seg.src) {
        "partition" => {
            let opts = options(rest, Keys::Any)?;
            if opts.end == 0 && !rest.word(0, &["by"]) {
                return Ok(None);
            }
            partition_group(rest, opts.end).map(|(_, group)| Some(1 + group)).ok_or(Unreadable)
        }
        "mv-apply" | "mvapply" => apply_on(rest).map(|on| Some(1 + on + 1)).ok_or(Unreadable),
        "make-graph" => match graph_partition(rest) {
            Some(at) => {
                let group = name_at(rest, at + 3).map(|n| n.next).filter(|&g| rest.kind_is(g, TokenKind::OpenParen));
                group.map(|g| Some(1 + g)).ok_or(Unreadable)
            }
            None => Ok(None),
        },
        // Undocumented, the server's own `partition` (Kustainer takes it, 2026-12-22).
        "__partitionby" => Err(Unreadable),
        _ => Ok(None),
    }
}

/// What a `let` binds after its `=`.
#[derive(Clone, Copy, Debug)]
pub(super) enum LetBody<'a> {
    /// A function or a view (`(x:long) { … }`, `view () { … }`): what its parentheses hold,
    /// what its braces hold, and what follows them (nothing, in a statement the server takes).
    Function { params: Code<'a>, body: Code<'a>, after: Code<'a> },
    /// A query or a value.
    Expr(Code<'a>),
}

/// What `body`, the tokens after a `let`'s `=`, binds.
pub(super) fn let_body(body: Code) -> LetBody {
    let at = usize::from(body.word(0, &["view"]) && body.kind_is(1, TokenKind::OpenParen));
    if body.kind_is(at, TokenKind::OpenParen) {
        let (params, after) = body.from(at).group();
        let open = at + after;
        if body.op(open, "{") {
            let (inner, close) = body.from(open).group();
            return LetBody::Function { params, body: inner, after: body.from(open + close) };
        }
    }
    LetBody::Expr(body)
}

/// A parameter of a `let` function, from its parentheses: its name, and what follows the name
/// (`: type`, `: (columns)`, ` = default`).
#[derive(Debug)]
pub(super) struct Param<'a> {
    pub(super) name: Name,
    pub(super) rest: Code<'a>,
}

impl<'a> Param<'a> {
    /// Whether it takes a table: `T:(*)`, `T:(a: long)`.
    pub(super) fn table(&self) -> bool {
        self.rest.op(0, ":") && self.rest.kind_is(1, TokenKind::OpenParen)
    }

    /// What follows its `:`: its type, or its table's columns in parentheses; none without a
    /// `:`.
    pub(super) fn ty(&self) -> Option<Code<'a>> {
        self.rest.op(0, ":").then(|| self.rest.from(1))
    }
}

/// One parameter of a function (`name: type`, `name: (columns)`), or `None` when `part` starts
/// with no name.
pub(super) fn param(part: Code) -> Option<Param> {
    name_at(part, 0).map(|n| Param { rest: part.from(n.next), name: n })
}

/// The parameters in a function's parentheses (`params`, inside them), in their order; a part
/// between commas that starts with no name is none.
pub(super) fn params(params: Code) -> Vec<Param> {
    params.split(|t| t.kind == TokenKind::Comma).into_iter().filter(|p| !p.is_empty()).filter_map(param).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kql::code::CodeBuf;

    fn kind(text: &str) -> Vec<Statement> {
        let buf = CodeBuf::new(text);
        statements(buf.code()).into_iter().map(statement_kind).collect()
    }

    #[test]
    fn statements_by_their_grammar() {
        use Statement::*;
        assert_eq!(kind("let x = 1; set a; set b = -1; set c = time(1d); T"), [Let, Set, Set, Set, Query]);
        assert_eq!(kind("let restrict = T;\nrestrict | take 1"), [Let, Query]);
        assert_eq!(
            kind("declare query_parameters (p:string);\ndeclare pattern P;\nalias database d = cluster('c').database('d')"),
            [QueryParameters, Pattern, Alias]
        );
        assert_eq!(kind("restrict access to (T);\nset x = T | take 1;\nlet = 1;\nLet x = 1"), [Restrict, Query, Query, Query]);
        assert_eq!(kind("let f = () { T; U };\nf()"), [Let, Query]);
    }

    fn read(text: &str, keys: Keys) -> Result<(Vec<(String, String)>, usize), Unreadable> {
        let buf = CodeBuf::new(text);
        let o = options(buf.code(), keys)?;
        Ok((o.list.iter().map(|o| (o.key_text().to_string(), o.value_text())).collect(), o.end))
    }

    #[test]
    fn options_end_where_their_values_do() {
        let pairs = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
        assert_eq!(read("kind=inner hint.strategy = shuffle (T) on a", Keys::Any), Ok((pairs(&[("kind", "inner"), ("hint.strategy", "shuffle")]), 8)));
        assert_eq!(read("kind = dynamic ( [1] ) T", Keys::Any), Ok((pairs(&[("kind", "dynamic ( [1] )")]), 8)));
        assert_eq!(read("withsource=['S'] isfuzzy=true T", Keys::Any), Ok((pairs(&[("withsource", "S"), ("isfuzzy", "true")]), 6)));
        assert_eq!(read("kind='a' 'b' -1 T", Keys::Any).map(|o| o.1), Ok(4));
        assert_eq!(read("kind=-1 T", Keys::Any).map(|o| o.1), Ok(4));
        assert_eq!(read("kind=(1) T", Keys::Any), Err(Unreadable));
        assert_eq!(read("kind=", Keys::Any), Ok((Vec::new(), 0)));
        assert_eq!(read("x = count() by a", Keys::Only(&[])), Ok((Vec::new(), 0)));
        assert_eq!(read("hint.shufflekey = a x = count()", Keys::Only(&[])).map(|o| o.1), Ok(5));
        assert_eq!(read("hint = a T", Keys::Only(&["kind"])).map(|o| o.1), Ok(0));
        assert_eq!(read("kind = inner T", Keys::Only(&["kind"])).map(|o| o.1), Ok(3));
        let buf = CodeBuf::new("kind = leftouter withsource=['S'] T");
        let o = options(buf.code(), Keys::Any).expect("readable");
        assert_eq!((o.get("kind").as_deref(), o.get("withsource").as_deref(), o.get("isfuzzy")), (Some("leftouter"), Some("S"), None));
    }

    #[test]
    fn the_right_side_ends_at_its_condition() {
        let side = |text: &str| {
            let buf = CodeBuf::new(text);
            let (table, on) = right_side(buf.code());
            (table.len(), on.len())
        };
        assert_eq!(side("(U | where a > 1) on a"), (8, 2));
        assert_eq!(side("where on N"), (1, 2));
        assert_eq!(side("U where x"), (1, 2));
        assert_eq!(side("U"), (1, 0));
        assert_eq!(side(""), (0, 0));
    }

    /// Where an operator's subquery opens, whatever stands before it, and that the operators
    /// without one, and names that read like one, have none.
    #[test]
    fn subqueries_are_found_by_their_operator() {
        // The group is told by the text it starts with.
        let found = |text: &str| {
            let buf = CodeBuf::new(text);
            let seg = buf.code();
            subquery_group(seg).map(|at| at.map(|i| text[seg[i].start..].to_string()))
        };
        let at = |group: &str| Ok(Some(group.to_string()));
        assert_eq!(found("partition by a (take 1)"), at("(take 1)"));
        assert_eq!(found("partition hint.concurrency=long(1) by [ 'a' ] { T }"), at("{ T }"));
        assert_eq!(found("mv-apply x = on(1), y = b limit 2 on (take 1)"), at("(take 1)"));
        assert_eq!(found("mvapply on = b on (take 1)"), at("(take 1)"));
        assert_eq!(found("make-graph a --> b with (T) on c partitioned-by d (graph-match (e))"), at("(graph-match (e))"));
        for none in ["", "(a)", "where (a)", "make-graph a --> b with (T) on c", "partition", "partition == (a)", "join (T) on a", "macro-expand X as Y (Y)"] {
            assert_eq!(found(none), Ok(None), "{none}");
        }
        for unreadable in [
            "partition by (a) (take 1)",
            "partition by a in (b) (take 1)",
            "partition hint.x=(1) by a (take 1)",
            "mv-apply (take 1)",
            "make-graph a --> b partitioned-by (c)",
            "__partitionby a (take 1)",
        ] {
            assert_eq!(found(unreadable), Err(Unreadable), "{unreadable}");
        }
    }

    #[test]
    fn what_a_let_binds() {
        let buf = CodeBuf::new("view (t:(*), n:long = 5, [ 'a' ]) { t | take n } | x");
        let LetBody::Function { params: p, body, after } = let_body(buf.code()) else { panic!("a function") };
        let ps = params(p);
        assert_eq!(ps.iter().map(|p| (p.name.text.as_str(), p.table())).collect::<Vec<_>>(), [("t", true), ("n", false), ("a", false)]);
        assert_eq!(ps.iter().map(|p| p.ty().map(|t| t.len())).collect::<Vec<_>>(), [Some(3), Some(3), None]);
        assert_eq!((body.len(), after.len()), (4, 2));
        let buf = CodeBuf::new("view | take 1");
        assert!(matches!(let_body(buf.code()), LetBody::Expr(_)));
    }
}

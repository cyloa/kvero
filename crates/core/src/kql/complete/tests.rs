use std::time::{Duration, Instant};

use super::*;
use crate::kql::shape::tests::{APP_REQUESTS, Tables};

/// What completion finds at the `‸` of `text`.
fn at(text: &str) -> Completion {
    let cursor = text.find('‸').expect("a cursor");
    complete(&text.replace('‸', ""), cursor, &Tables)
}

/// The names of the columns completion offers at the `‸` of `text`, which must be a place for
/// columns.
fn columns(text: &str) -> Vec<String> {
    match at(text).want {
        Want::Columns { columns, .. } => columns.into_iter().map(|c| c.name).collect(),
        other => panic!("{text}: {other:?}"),
    }
}

fn requests() -> Vec<String> {
    APP_REQUESTS.iter().map(|(n, _)| n.to_string()).collect()
}

#[test]
fn where_a_query_starts_the_tables() {
    let c = at("‸");
    assert_eq!(c.want, Want::Sources { statement: true });
    assert_eq!((c.prefix.as_str(), c.replace), ("", 0..0));
    let c = at("AppRe‸");
    assert_eq!(c.want, Want::Sources { statement: true });
    assert_eq!((c.prefix.as_str(), c.replace), ("AppRe", 0..5));
    // The whole name is replaced, also what follows the cursor.
    assert_eq!(at("AppRe‸quests").replace, 0..11);
    assert_eq!(at("let x = ‸").want, Want::Sources { statement: false });
    assert_eq!(at("let x = (‸").want, Want::Sources { statement: false });
    assert_eq!(at("let x = materialize(‸").want, Want::Sources { statement: false });
}

#[test]
fn after_a_pipe_the_operators_dashed_ones_as_one_word() {
    assert_eq!(at("AppRequests | ‸").want, Want::Operators);
    assert_eq!(at("AppRequests |‸").want, Want::Operators);
    assert_eq!(at("AppRequests\n| wh‸").prefix, "wh");
    let c = at("AppRequests | project-‸");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (Want::Operators, "project-", 14..22));
    let c = at("AppRequests | project-aw‸");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (Want::Operators, "project-aw", 14..24));
    let ops = pipe_operators();
    assert!(ops.contains(&"project-away") && ops.contains(&"where") && ops.contains(&"mv-expand"));
    assert!(!ops.contains(&"print") && !ops.contains(&"datatable"));
}

#[test]
fn after_the_first_pipe_the_columns() {
    let c = at("AppRequests | where Na‸");
    assert_eq!(c.prefix, "Na");
    assert!(matches!(&c.want, Want::Columns { functions: true, sides: false, .. }));
    assert_eq!(columns("AppRequests | where Na‸"), requests());
    assert_eq!(columns("AppRequests | where Name == 'x' and ‸"), requests());
    assert_eq!(columns("AppRequests | summarize count() by ‸"), requests());
    assert_eq!(columns("AppRequests | project-away ‸"), requests());
    assert_eq!(columns("AppRequests | where strlen(‸"), requests());
}

#[test]
fn columns_follow_the_pipes() {
    assert_eq!(columns("AppRequests | summarize n = count() by Name | where ‸"), ["Name", "n"]);
    assert_eq!(
        columns("AppRequests\n| summarize count(), avg(DurationMs) by bin(TimeGenerated, 1h)\n| order by ‸"),
        ["TimeGenerated", "count_", "avg_DurationMs"]
    );
    assert_eq!(columns("AppRequests | project Name, d = DurationMs | extend ‸"), ["Name", "d"]);
    let cols = columns("AppRequests | join (AppDependencies) on OperationId | project ‸");
    assert!(cols.contains(&"Target".to_string()) && cols.contains(&"Name1".to_string()));
}

/// The items of an `extend` see only the columns before it: the server resolves no name an
/// earlier item of the same `extend` makes.
#[test]
fn extend_offers_the_columns_before_it() {
    assert_eq!(columns("AppRequests | extend x = 1, ‸"), requests());
    assert_eq!(columns("AppRequests | extend x = 1 | extend y = ‸").last().map(String::as_str), Some("x"));
}

#[test]
fn nothing_after_a_dot_in_strings_comments_and_numbers() {
    // After a `.` that is not a `dynamic` column's.
    assert_eq!(at("AppRequests | where Name.‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | where Name.a‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | where strcat(Name).‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | where Name == 'ab‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | where Name == 'a‸b'").want, Want::Nothing);
    assert_eq!(at("// a comm‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | take 1‸").want, Want::Nothing);
    assert_eq!(at("AppRequests ‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | as ‸").want, Want::Nothing);
    assert_eq!(at("let x‸").want, Want::Nothing);
    assert_eq!(at("set query_now = ‸").want, Want::Nothing);
    assert_eq!(at("datatable (a: int) [‸").want, Want::Nothing);
    // After a closed string there is room for more.
    assert_eq!(columns("AppRequests | where Name == 'ab' and ‸"), requests());
}

/// The keys of a `dynamic` column after `X.`, `X['` and deeper, with what they replace: from
/// the `.` or the `[` on, as a key brings its own.
#[test]
fn after_a_dynamic_columns_dot_its_keys() {
    let keys = |column: &str, path: &[&str]| Want::Keys { column: column.into(), path: path.iter().map(|p| p.to_string()).collect() };
    let c = at("AppRequests | where Properties.‸");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (keys("Properties", &[]), "", 30..31));
    let c = at("AppRequests | where Properties.re‸gion == 'x'");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (keys("Properties", &[]), "re", 30..37));
    assert_eq!(at("AppRequests | where Properties.a.‸").want, keys("Properties", &["a"]));
    assert_eq!(at("AppRequests | where Properties.a.b.c.‸").want, keys("Properties", &["a", "b", "c"]));
    // Deeper than the keys are kept, nothing.
    assert_eq!(at("AppRequests | where Properties.a.b.c.d.‸").want, Want::Nothing);
    // Bracketed, also on the way.
    let c = at("AppRequests | where Properties['re‸");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (keys("Properties", &[]), "re", 30..34));
    let c = at("AppRequests | where Properties['re‸gion']");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (keys("Properties", &[]), "re", 30..40));
    assert_eq!(at("AppRequests | where Properties['a b'].‸").want, keys("Properties", &["a b"]));
    assert_eq!(at("AppRequests | where Properties.a['b'].‸").want, keys("Properties", &["a", "b"]));
    assert_eq!(at("AppRequests | where ['Properties'].‸").want, keys("Properties", &[]));
    // A `dynamic` column made in the pipes, and one of a table not known.
    assert_eq!(at("AppRequests | extend d = Properties.a | where d.‸").want, keys("d", &[]));
    assert_eq!(at("Unknown | where p.‸").want, keys("p", &[]));
    // Not a column's: a known shape without it, a name with a space before `['`, a key after a
    // call.
    assert_eq!(at("AppRequests | where Missing.‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | project Properties | where Name.‸").want, Want::Nothing);
    assert!(matches!(at("AppRequests | where Properties ['a‸").want, Want::Columns { .. }));
    assert_eq!(at("AppRequests | where parse_json(Name).‸").want, Want::Nothing);
}

#[test]
fn bracketed_names_complete_without_their_brackets() {
    let c = at("AppRequests | project ['Na‸");
    assert_eq!((c.prefix.as_str(), c.replace), ("Na", 22..26));
    assert_eq!(columns("AppRequests | project ['Na‸"), requests());
    let c = at("AppRequests | project ['Na‸me']");
    assert_eq!((c.prefix.as_str(), c.replace), ("Na", 22..30));
    let c = at("['AppRe‸");
    assert_eq!((c.want, c.prefix.as_str(), c.replace), (Want::Sources { statement: true }, "AppRe", 0..7));
}

#[test]
fn union_join_and_lookup_take_a_table() {
    assert_eq!(at("union ‸").want, Want::Sources { statement: false });
    assert_eq!(at("union AppRequests, ‸").want, Want::Sources { statement: false });
    assert_eq!(at("union withsource=T ‸").want, Want::Sources { statement: false });
    assert_eq!(at("union kind=‸").want, Want::Nothing);
    assert_eq!(at("union AppRequests ‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | union Hea‸").want, Want::Sources { statement: false });
    assert_eq!(at("AppRequests | union (‸").want, Want::Sources { statement: false });
    assert_eq!(at("AppRequests | join ‸").want, Want::Sources { statement: false });
    assert_eq!(at("AppRequests | join kind=inner (‸").want, Want::Sources { statement: false });
    assert_eq!(at("AppRequests | join kind=‸").want, Want::Nothing);
    assert_eq!(at("AppRequests | lookup ‸").want, Want::Sources { statement: false });
    assert_eq!(columns("AppRequests | join (AppDependencies | where Ta‸"), ["TimeGenerated", "Name", "Target", "DurationMs", "OperationId"]);
}

#[test]
fn a_join_condition_offers_both_sides() {
    let c = at("AppRequests | join (AppDependencies) on ‸");
    let Want::Columns { columns, sides, functions } = c.want else { panic!() };
    assert!(sides && !functions);
    let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["TimeGenerated", "Name", "DurationMs", "Success", "Properties", "ItemCount", "OperationId", "Target"]);
    assert_eq!(columns_of("AppRequests | join (AppDependencies) on $left.‸"), requests());
    assert_eq!(columns_of("AppRequests | join (Heartbeat) on $left.TimeGenerated == $right.‸"), ["TimeGenerated", "Computer"]);
    assert_eq!(columns_of("AppRequests | lookup (Heartbeat) on $right.Com‸"), ["TimeGenerated", "Computer"]);
}

fn columns_of(text: &str) -> Vec<String> {
    columns(text)
}

#[test]
fn lets_and_statements() {
    let c = at("let t = AppRequests;\n‸");
    assert_eq!(c.want, Want::Sources { statement: true });
    assert_eq!(c.lets, ["t"]);
    assert_eq!(columns("let t = AppRequests | project Name;\nt | where ‸"), ["Name"]);
    assert_eq!(columns("let f = (n: int) { AppRequests | where ‸"), requests());
    let c = at("let a = 1;\nlet b = AppRequests;\nb | where ‸");
    assert_eq!(c.lets, ["a", "b"]);
}

/// In a function's body, its parameters hide the names around it: a table has the columns it
/// declares (none for `(*)`), not those of a table or `let` of its name, and the parameters
/// are offered with the `let`s. The body numbers its unnamed columns on its own.
#[test]
fn a_bodys_parameters_hide_the_names_around_it() {
    assert_eq!(columns("let f = (AppRequests:(Name: string)) { AppRequests | where ‸"), ["Name"]);
    assert_eq!(columns("let Heartbeat = AppRequests;\nlet f = (Heartbeat:(*), n:long) { Heartbeat | where ‸"), Vec::<String>::new());
    let c = at("let f = (T:(*), n:long) { T | where ‸");
    assert_eq!(c.lets, ["T", "n"]);
    assert_eq!(columns("let a = AppRequests | extend 1;\nlet f = () { Heartbeat | extend 2 | where ‸"), ["TimeGenerated", "Computer", "Column1"]);
}

#[test]
fn the_block_at_the_cursor_is_read() {
    assert_eq!(columns("Heartbeat\n\nAppRequests | where ‸"), requests());
    assert_eq!(columns("AppRequests | where ‸\n\nHeartbeat | where x"), requests());
    // A blank line the cursor is on joins the lines around it; one between blanks starts a
    // query of its own.
    assert_eq!(columns("Heartbeat | take 1\n‸\nAppRequests"), ["TimeGenerated", "Computer"]);
    assert_eq!(at("Heartbeat | take 1\n\n‸\n\nAppRequests").want, Want::Sources { statement: true });
}

#[test]
fn render_offers_the_charts() {
    assert_eq!(at("AppRequests | render ‸").want, Want::Charts);
    assert_eq!(at("AppRequests | render time‸").want, Want::Charts);
    assert_eq!(at("AppRequests | render timechart ‸").want, Want::Nothing);
    assert_eq!(columns("AppRequests | render timechart with (xcolumn = ‸"), requests());
}

#[test]
fn a_table_still_loading_is_asked_for() {
    let c = at("Loading | where ‸");
    assert_eq!(c.pending, ["Loading"]);
    assert_eq!(c.want, Want::Columns { columns: Vec::new(), functions: true, sides: false });
}

#[test]
fn nested_queries_and_branches() {
    assert_eq!(at("AppRequests | where DurationMs > toscalar(‸").want, Want::Sources { statement: false });
    assert_eq!(columns("AppRequests | where DurationMs > toscalar(Heartbeat | where Com‸"), ["TimeGenerated", "Computer"]);
    assert_eq!(columns("AppRequests | where OperationId in (Heartbeat | project ‸"), ["TimeGenerated", "Computer"]);
    assert_eq!(columns("AppRequests | where Name in (‸"), requests());
    assert_eq!(at("AppRequests | fork (‸").want, Want::Operators);
    assert_eq!(columns("AppRequests | fork (where Su‸"), requests());
    assert_eq!(columns("AppRequests | mv-apply Properties on (top 1 by ‸"), requests());
    assert_eq!(columns("AppRequests | partition by Name (summarize count() by Success | where ‸"), ["Success", "count_"]);
}

#[test]
fn print_offers_values_only() {
    assert_eq!(at("print strl‸").want, Want::Columns { columns: Vec::new(), functions: true, sides: false });
}

#[test]
fn any_cursor_in_any_text_is_safe() {
    let texts = [
        "let t = AppRequests | where x == 'ä' // ö\n| summarize count() by bin(TimeGenerated, 1h)\n\nunion ['a b'], (Heartbeat | where ",
        "AppRequests | join kind=inner (AppDependencies | project-away *) on $left.a == $right.",
        "let f = (T:(x: string)) { T | extend y = x };\nf(AppRequests) | render timechart with (title='x')",
        "['open | ['x'] | [@'y'] | 'unterminated",
    ];
    for t in texts {
        for i in 0..=t.len() + 2 {
            let _ = complete(t, i, &Tables);
        }
    }
}

/// What completion finds at the end of `text`, on a thread with a small stack (256 KiB, an
/// eighth of the one the window's thread has, and a debug build's frames are large), and how
/// long it took.
fn at_end_on_a_small_stack(text: String) -> (Want, Duration) {
    std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(move || {
            let started = Instant::now();
            let c = complete(&text, text.len(), &Tables);
            (c.want, started.elapsed())
        })
        .expect("a thread")
        .join()
        .expect("completion did not panic")
}

/// Text nested ever so deep neither overflows the stack nor takes long: the way down to the
/// cursor through the groups still open there is a loop, each token looked at once, and what
/// is nested deeper than a query or an expression is followed gives no columns, no type and no
/// name. 20,000 `(` overflowed the window thread's stack, closing the app with the text not
/// saved; 10,000 nested functions took fourteen seconds. The bound is generous for a slow
/// machine.
#[test]
fn deep_nesting_is_safe_and_quick() {
    let deep = |n: usize, open: &str, middle: &str, close: &str, after: &str| format!("{}{middle}{}{after}", open.repeat(n), close.repeat(n));
    let n = 10_000;
    let mut requests_and_x = requests();
    requests_and_x.push("x".into());
    let heartbeat = vec!["TimeGenerated".to_string(), "Computer".to_string()];
    let cases = [
        (deep(n, "(", "", "", ""), Want::Sources { statement: false }),
        (deep(n, "{", "", "", ""), Want::Sources { statement: true }),
        (deep(n, "let f = () {", "", "", ""), Want::Sources { statement: true }),
        (deep(n, "AppRequests | where f(", "", "", ""), names(requests())),
        (deep(n, "AppRequests | where toscalar(Heartbeat | where x in (", "", "", ""), names(heartbeat)),
        (deep(n, "(", "AppRequests", ")", " | where "), names(requests())),
        (deep(n, "AppRequests | where x in (", "AppRequests", ")", " | where "), names(requests())),
        (format!("AppRequests | extend x = {} | where ", deep(n, "f(", "1", ")", "")), names(requests_and_x)),
        // Too deep to follow: no columns, rather than wrong ones.
        (deep(n, "let f = () { ", "AppRequests", " };\nf()", " | where "), names(Vec::new())),
        // As deep as anyone writes: followed.
        (deep(20, "let f = () { ", "AppRequests", " };\nf()", " | where "), names(requests())),
    ];
    for (text, want) in cases {
        let head: String = text.chars().take(50).collect();
        let (got, took) = at_end_on_a_small_stack(text);
        assert!(took < Duration::from_secs(5), "{head}…: {took:?}");
        assert_eq!(names_only(got), want, "{head}…");
    }
    // Nested deep and closed again before the cursor, each a way down of its own: columns, as
    // many as could be followed.
    let closed = [
        deep(n, "AppRequests | join (", "AppRequests", ") on Name", " | where "),
        deep(n, "AppRequests | lookup (", "AppRequests", ") on Name", " | where "),
        deep(n, "union (", "AppRequests", ")", " | where "),
        deep(n, "materialize(", "AppRequests", ")", " | where "),
        format!("AppRequests | fork {} | where ", deep(n, "(fork ", "where x", ")", "")),
        format!("AppRequests | {} | where ", deep(n, "mv-apply Properties on (", "top 1 by Name", ")", "")),
        format!("AppRequests | project x = {} | where ", deep(n, "toscalar(AppRequests | project x = ", "1", ")", "")),
        format!("AppRequests | summarize x = {} | where ", deep(n, "sum(", "1", ")", "")),
        format!("AppRequests | extend x = {} | where ", deep(n, "iff(a, ", "1", ", 2)", "")),
        format!("AppRequests | extend x = 1{} | where ", " + 1.5 * 2".repeat(n)),
        format!("{}f{} | where ", (1..n).map(|i| format!("let f{i} = () {{ f{}() }};\n", i - 1)).collect::<String>(), n - 1),
    ];
    for text in closed {
        let head: String = text.chars().take(50).collect();
        let (got, took) = at_end_on_a_small_stack(text);
        assert!(took < Duration::from_secs(5), "{head}…: {took:?}");
        assert!(matches!(got, Want::Columns { .. }), "{head}…: {got:?}");
    }
}

/// The place for columns named `names`, as completion gives it after a pipe, without their
/// types and tables.
fn names(names: Vec<String>) -> Want {
    Want::Columns { columns: names.into_iter().map(|n| Column { name: n, ty: None, table: None }).collect(), functions: true, sides: false }
}

/// `want` with only its columns' names, to compare with [`names`].
fn names_only(want: Want) -> Want {
    match want {
        Want::Columns { columns, functions, sides } => {
            Want::Columns { columns: columns.into_iter().map(|c| Column { name: c.name, ty: None, table: None }).collect(), functions, sides }
        }
        other => other,
    }
}

/// Unclosed `~~~` multi-line strings (including `[~~~foo`) stay inside the string and offer no
/// completion, matching ```` ``` ````.
#[test]
fn unclosed_tilde_strings_do_not_complete() {
    for text in ["print ~~~‸", "print ~~~hello~‸", "T | project [~~~foo‸"] {
        assert_eq!(at(text).want, Want::Nothing, "{text}");
    }
}

/// A `let` named like a statement word is a query where it is used, as the gate reads it;
/// the statement itself, being typed, offers nothing.
#[test]
fn a_let_named_like_a_statement_word_is_a_query() {
    assert_eq!(columns("let restrict = AppRequests;\nrestrict | where ‸"), requests());
    assert_eq!(columns("let set = AppRequests;\nset | where ‸"), requests());
    assert_eq!(at("restrict access to (‸").want, Want::Nothing);
    assert_eq!(at("set notrunc‸").want, Want::Nothing);
    assert_eq!(at("declare pattern ‸").want, Want::Nothing);
}

/// Options, names and `join`'s right side are read as the gate reads them: a table goes after
/// an option's value in any form, a `let` with a bracketed name binds it, and a word right
/// after `join` is its table.
#[test]
fn the_text_is_read_as_the_gate_reads_it() {
    let sources = Want::Sources { statement: false };
    assert_eq!(at("union withsource = [ 'S' ] ‸").want, sources);
    assert_eq!(at("union kind = dynamic ( [1] ) ‸").want, sources);
    assert_eq!(at("AppRequests | join hint.shufflekey = [ 'Name' ] ‸").want, sources);
    assert_eq!(at("union kind=-(1) ‸").want, Want::Nothing);
    let c = at("let ['Piv' 'otF'] = ‸");
    assert_eq!(c.want, sources);
    assert_eq!(at("let ['Piv' 'otF'] = AppRequests;\nPivotF | where ‸").lets, ["PivotF"]);
    assert_eq!(columns("let ['R'] = AppRequests;\n[ 'R' ] | where ‸"), requests());
    assert_eq!(at("AppRequests | join where ‸").want, Want::Nothing);
}

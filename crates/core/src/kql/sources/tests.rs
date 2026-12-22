use super::super::code::CodeBuf;
use super::*;

fn walked(block: &str) -> Walk {
    walk(CodeBuf::new(block).code())
}

/// The second review of 2026-12-03, as Kustainer showed it: a saved function is reached by
/// a call, by its bare name where a table goes, and through `union *`, `search` and `find`
/// (which take views in). Calls of anything but KQL's own functions and the block's own are
/// refused; the names in table places are gathered for the metadata; the wildcards are
/// refused.
#[test]
fn saved_functions_are_reached_by_calls_and_by_name() {
    let refused: &[(&str, Refusal)] = &[
        ("PivotF() | project-keep ['hun*']", Refusal::Function),
        ("Logins | project t = column_ifexists('hunter2', '') | union (PivotF())", Refusal::Function),
        ("ViaDb() | count", Refusal::Function),
        ("Logins | extend y = Twice(N)", Refusal::Function),
        ("Logins | invoke Inv()", Refusal::Function),
        ("['PivotF']() | count", Refusal::Function),
        ("['toscalar'](PivotF) | count", Refusal::Function),
        ("table('PivotF') | count", Refusal::Function),
        ("table('Piv' 'otF') | count", Refusal::Function),
        ("materialized_view('V') | count", Refusal::Function),
        ("external_table('E') | count", Refusal::Function),
        ("print x = with()", Refusal::Function),
        ("Logins | extend x = on()", Refusal::Function),
        ("Logins | extend x = step(), y = view()", Refusal::Function),
        ("let v = view(); v", Refusal::Function),
        ("Logins | where Name matches regex(1)", Refusal::Function),
        ("Logins | render timechart with (title = 'x') with ()", Refusal::Function),
        ("Logins | render timechart with (title = with())", Refusal::Function),
        ("Logins | join Other on N, on()", Refusal::Function),
        ("union *", Refusal::Wildcard),
        ("union withsource=T * | count", Refusal::Wildcard),
        ("union Log*", Refusal::Wildcard),
        ("Logins | union L*, Other", Refusal::Wildcard),
        ("search 'hunter2'", Refusal::Wildcard),
        ("search kind=case_sensitive 'x'", Refusal::Wildcard),
        ("search in (*) 'x'", Refusal::Wildcard),
        ("search in (Log*) 'x'", Refusal::Wildcard),
        ("find 'hunter2'", Refusal::Wildcard),
        ("find where N > 0", Refusal::Wildcard),
        ("find in (*) where N > 0", Refusal::Wildcard),
        ("find withsource=S in (L*, Logins) where N > 0", Refusal::Wildcard),
        // Fourth review: `as` cannot escape its pipeline, `Def::Name` is not callable,
        // `NOT_CALLED` cannot be shadowed, `declare pattern` cannot shadow its own body,
        // and `mv-apply` finds `on (` past a column named `on`.
        ("let _ = print 1 | as PivotF; PivotF() | project-keep ['hun*']", Refusal::Function),
        ("let _ = print 1 | as table; table('PivotF') | project-keep ['hun*']", Refusal::Function),
        ("let table = 1; table('PivotF') | project-keep ['hun*']", Refusal::Function),
        ("let f = (table: long) { table('PivotF') }; f(1)", Refusal::Function),
        ("declare pattern PivotF = (x:string) { ('a') = { PivotF() }; }; PivotF('a')", Refusal::Function),
        ("declare pattern table = (x:string) { ('a') = { table('PivotF') }; }; table('a')", Refusal::Function),
        ("declare pattern table; table('PivotF') | count", Refusal::Function),
        ("Logins | extend a = dynamic([1]) | mv-apply on = a on (union *)", Refusal::Wildcard),
    ];
    for (block, why) in refused {
        assert_eq!(walked(block).refusal, Some(*why), "{block}");
    }
    let sources: &[(&str, &[&str])] = &[
        ("PivotF | count", &["PivotF"]),
        ("PivotF", &["PivotF"]),
        ("['PivotF'] | count", &["PivotF"]),
        ("[@'PivotF'] | count", &["PivotF"]),
        ("union Logins, PivotF", &["Logins", "PivotF"]),
        ("union isfuzzy=true (PivotF), Logins", &["PivotF", "Logins"]),
        ("Logins | union PivotF", &["Logins", "PivotF"]),
        ("Logins | join kind=inner PivotF on N", &["Logins", "PivotF"]),
        ("Logins | join hint.strategy = broadcast (PivotF | where N > 1) on N", &["Logins", "PivotF"]),
        ("Logins | lookup kind=leftouter PivotF on N", &["Logins", "PivotF"]),
        ("Logins | where N in (PivotF)", &["Logins", "PivotF"]),
        ("Logins | where N !in (1, PivotF)", &["Logins", "PivotF"]),
        ("Logins | where Secret has_any (LoginView)", &["Logins", "LoginView"]),
        ("print toscalar(PivotF | count)", &["PivotF"]),
        ("Logins | extend x = toscalar(PivotF)", &["Logins", "PivotF"]),
        ("let t = materialize(PivotF); t | count", &["PivotF"]),
        ("let t = PivotF; t | count", &["PivotF"]),
        ("let PivotF = PivotF | take 1; PivotF | count", &["PivotF"]),
        ("let g = () { let PivotF = Logins; 1 }; PivotF | count", &["Logins", "PivotF"]),
        ("let f = (T:(N:long)) { T | count }; f(PivotF)", &["PivotF"]),
        ("let f = (T:(*)) { T | getschema }; f(PivotF)", &["PivotF"]),
        ("let f = () { PivotF }; f()", &["PivotF"]),
        ("let v = view () { PivotF }; v | count", &["PivotF"]),
        ("Logins | evaluate ipv4_lookup(PivotF, Ip, Network)", &["Logins", "PivotF"]),
        ("Logins | make-graph N --> N with PivotF on N", &["Logins", "PivotF"]),
        ("find in (Logins, PivotF) where N > 0", &["Logins", "PivotF"]),
        ("search in (LoginView) 'x'", &["LoginView"]),
        ("macro-expand entity_group [Logins, PivotF] as X (X | count)", &["Logins", "PivotF"]),
        ("let f = (T:(*), U:(*), n:long) { T | union U | take n }; Logins | invoke f(PivotF, 1)", &["Logins", "PivotF"]),
        ("let f = (T:(*), n:long) { T | take n }; Logins | invoke f(N)", &["Logins"]),
        ("restrict access to (PivotF);\nPivotF | count", &["PivotF"]),
        // A word of KQL's is a name where a table goes, unless its operator follows.
        ("take | count", &["take"]),
        ("evaluate | count", &["evaluate"]),
        ("Logins | join kind=inner where on N", &["Logins", "where"]),
        ("union take, Logins", &["take", "Logins"]),
        ("print | count", &["print"]),
        // Fourth review: `as` scoped to its pipeline, multi-token bracketed options,
        // `mv-apply`/`make-graph`/`join` with column/table named `on`/`with`, `declare pattern`
        // body walked before definition, `macro-expand` with `;`-separated `let`, and hidden
        // multi-line bracketed table names.
        ("let _ = print 1 | as PivotF; PivotF | project-keep ['hun*']", &["PivotF"]),
        ("union (print 1 | as PivotF), PivotF | project-keep ['hun*']", &["PivotF"]),
        ("Logins | where N == toscalar(print 1 | as PivotF | count) | union PivotF", &["Logins", "PivotF"]),
        ("[h```PivotF```] | project-keep ['hun*']", &["PivotF"]),
        ("Logins | extend a = dynamic([1]) | mv-apply on = a on (union PivotF)", &["Logins", "PivotF"]),
        ("Logins | extend with = Id | make-graph with --> Id with PivotF on Id", &["Logins", "PivotF"]),
        ("Logins | join kind=inner on on N", &["Logins", "on"]),
        ("union withsource = [ 'S' ] PivotF | count", &["PivotF"]),
        ("union withsource = [@'S'] (PivotF) | count", &["PivotF"]),
        ("Logins | join hint.shufflekey = [ 'N' ] PivotF on N", &["Logins", "PivotF"]),
        ("declare pattern PivotF = (x:string) { ('a') = { PivotF }; }; PivotF('a')", &["PivotF"]),
        ("macro-expand entity_group [Logins] as let (let a = 1; PivotF | count)", &["Logins", "PivotF"]),
        ("macro-expand entity_group [Logins] as X (let a = 1; X | count)", &["Logins"]),
        ("Logins | extend time = Id | partition by time(join PivotF on Id)", &["Logins", "PivotF"]),
    ];
    for (block, want) in sources {
        let w = walked(block);
        let got: Vec<&str> = w.sources.iter().map(String::as_str).collect();
        assert_eq!((w.refusal, got.as_slice()), (None, *want), "{block}");
    }
}

/// What a query of the client's is written with passes: KQL's own functions and operators,
/// the block's `let`s and `as` names, columns where scalars go, the operators' own groups.
#[test]
fn ordinary_queries_read_their_tables_only() {
    let cases: &[(&str, &[&str])] = &[
        ("AppRequests | where TimeGenerated > ago(1h) | summarize count() by bin(TimeGenerated, 5m), Name", &["AppRequests"]),
        ("AppRequests | extend d = strlen(Name), t = tostring(Properties.a) | top 5 by d desc", &["AppRequests"]),
        ("AppRequests | where Name has ('x') and (Success or ResultCode == '500') | where Name contains ('y')", &["AppRequests"]),
        ("AppRequests | where Name in ('a', 'b') and DurationMs between (1 .. 10)", &["AppRequests"]),
        ("AppRequests | mv-expand x = Properties to typeof(string) | project x, y = dynamic([1, 2]), z = int(null)", &["AppRequests"]),
        ("AppRequests | render timechart with (title='x', ytitle='y')", &["AppRequests"]),
        ("AppRequests | parse-kv Name as (a:string, b:long) with (pair_delimiter=',', kv_delimiter='=')", &["AppRequests"]),
        ("AppRequests | scan declare (n:long = 0) with (step s: true => n = s.n + 1;)", &["AppRequests"]),
        ("AppRequests | partition hint.strategy=native by Name (top 1 by DurationMs)", &["AppRequests"]),
        ("AppRequests | mv-apply x = Properties on (summarize c = count())", &["AppRequests"]),
        ("AppRequests | join kind=leftouter (AppTraces | project OperationId) on OperationId", &["AppRequests", "AppTraces"]),
        ("AppRequests | join (AppTraces) on $left.OperationId == $right.OperationId", &["AppRequests", "AppTraces"]),
        ("AppRequests | as R | join (R | take 1) on Name", &["AppRequests"]),
        ("let n = 5;\nlet since = ago(1d);\nlet t = AppRequests | where TimeGenerated > since;\nt | take n", &["AppRequests"]),
        ("let f = (x:long) { let y = x * 2; y + 1 };\nAppRequests | extend z = f(ItemCount)", &["AppRequests"]),
        ("let ok = true;\nlet names = dynamic(['a']);\nAppRequests | where Success == ok and Name in (names)", &["AppRequests"]),
        ("let top_names = AppRequests | summarize count() by Name | top 3 by count_;\nAppRequests | where Name in (top_names)", &["AppRequests"]),
        ("print x = 1, y = now(), z = pack_array(1, 2), w = range(1, 5, 1)", &[]),
        ("range x from 1 to 10 step 1 | extend y = x * 2", &[]),
        ("datatable (a:long, b:string) [1, 'x', 2, 'y'] | where a > 1", &[]),
        ("union AppRequests, (AppTraces | where SeverityLevel > 1), withsource", &["AppRequests", "AppTraces", "withsource"]),
        ("union withsource = Table kind = outer AppRequests, AppTraces | count", &["AppRequests", "AppTraces"]),
        (
            "AppRequests | serialize | extend r = row_number(), p = prev(Name), w = row_window_session(TimeGenerated, 1h, 5m, Name != prev(Name))",
            &["AppRequests"],
        ),
        ("AppRequests | evaluate narrow() | evaluate hint.distribution = single autocluster(0.6)", &["AppRequests"]),
        ("AppRequests | evaluate session_count(UserId, TimeGenerated, ago(7d), now(), 1d, 1d)", &["AppRequests"]),
        ("AppRequests | summarize arg_max(TimeGenerated, *) by Name | project-away Prop*", &["AppRequests"]),
        ("['My Logs_CL'] | take 5", &["My Logs_CL"]),
        ("AppRequests | extend ['strlen'] = ['strlen'](Name)", &["AppRequests"]),
        ("AppRequests | where Name == 'PivotF()' // PivotF()", &["AppRequests"]),
        ("AppRequests | search 'x'", &["AppRequests"]),
    ];
    for (block, want) in cases {
        let w = walked(block);
        let got: Vec<&str> = w.sources.iter().map(String::as_str).collect();
        assert_eq!((w.refusal, got.as_slice()), (None, *want), "{block}");
    }
}

/// The hardening review of 2026-12-03 (F2): an option's value of more than one token (a type's
/// literal, strings in a row) ended the options too early, and the table after them went to
/// the walk as a value, unseen: Kustainer ran `PivotF` behind each of these. The values are
/// read in the forms it takes, the table is a source, and a place where only a table goes
/// refuses what is more than a name, a call or a parenthesized query.
#[test]
fn option_values_and_table_places_are_read_as_the_server_reads_them() {
    let found: &[(&str, &[&str])] = &[
        ("union kind=dynamic([1]) PivotF", &["PivotF"]),
        ("union hint.concurrency=long(1) PivotF", &["PivotF"]),
        ("union hint.spread=bool(true) PivotF", &["PivotF"]),
        ("union withsource='a' 'b' PivotF", &["PivotF"]),
        ("union isfuzzy=datetime('2020-01-01') PivotF", &["PivotF"]),
        ("union hint.concurrency=-1 PivotF", &["PivotF"]),
        ("Logins | join hint.distribution=long(1) PivotF on N", &["Logins", "PivotF"]),
        ("Logins | join hint.num_partitions=dynamic([1]) (PivotF) on N", &["Logins", "PivotF"]),
        ("let u = union kind=dynamic([1]) PivotF; u", &["PivotF"]),
        ("union kind = dynamic ( [1] ) PivotF", &["PivotF"]),
        // A literal word with space before its group is no value: the group is a table.
        ("Logins | join hint.shufflekey = date (AppTraces) on date", &["Logins", "AppTraces"]),
        ("Logins | lookup kind=leftouter (Logins) on N", &["Logins"]),
        ("Logins | join kind=inner (Logins) where $left.N == $right.N", &["Logins"]),
        ("declare pattern P = (x:string) { ('a') = { Logins | take 1 }; };\nP('a') | count", &["Logins"]),
        ("declare pattern P = (x:string)[y:string] { ('a').['b'] = { Logins }; };\nP('a').b | count", &["Logins"]),
    ];
    for (block, want) in found {
        let w = walked(block);
        let got: Vec<&str> = w.sources.iter().map(String::as_str).collect();
        assert_eq!((w.refusal, got.as_slice()), (None, *want), "{block}");
    }
    for block in [
        // A value in no form the walk reads, and what it would leave where a table goes.
        "union kind=-(1) PivotF",
        "union kind=foo(1) PivotF",
        "Logins | join kind=bar(1) PivotF on N",
        // More than a source where only a table goes.
        "([1]) PivotF",
        "union Logins PivotF",
        "union (Logins) PivotF",
        "Logins | join (Logins) PivotF on N",
        "Logins | lookup Logins PivotF on N",
        "select 1",
        "Logins | union",
        "declare pattern P = (x:string) { ('a') = { ([1]) PivotF }; };\nP('a')",
        "Logins | macro-expand ([1]) PivotF",
        // Where a query or a value may go: a name right after an operand.
        "let x = ([1]) PivotF; x",
        "print a = toscalar(([1]) PivotF)",
        "Logins | where Secret in (([1]) PivotF)",
        "let x = 1 PivotF; print x",
        "let x = toscalar(Logins) PivotF; print x",
        "let f = () { (1) PivotF }; print f()",
    ] {
        assert_eq!(walked(block).refusal, Some(Refusal::Unclear), "{block}");
    }
    // Values with operator words between their operands, also the older spellings.
    for block in [
        "let x = 'a' has 'b' and 'c' !in ('d'); print x",
        "let x = 'a' notcontains 'b' or 'a' like 'c' or 5 !between (1 .. 2); print x",
        "let x = 'a' matches regex 'b'; print x",
        "let x = d.a['b'].c; print x",
        "let x = dynamic({'a': 1, 'b': [2]}); print x",
        "print a = toscalar(Logins | where Secret has_any ('x') | count)",
    ] {
        assert_eq!(walked(block).refusal, None, "{block}");
    }
}

/// Text nested past any query's depth is refused rather than walked to the stack's end: as a
/// place the walk cannot read, not as a call of a saved function, which it may not hold.
#[test]
fn deep_nesting_is_refused() {
    let deep = format!("print {}1{}", "(".repeat(5000), ")".repeat(5000));
    assert_eq!(walked(&deep).refusal, Some(Refusal::Unclear));
    let deep = format!("{}T{}", "toscalar(".repeat(3000), ")".repeat(3000));
    assert_eq!(walked(&deep).refusal, Some(Refusal::Unclear));
    // Just within the depth, walked to its end.
    let fits = format!("print {}1{}", "(".repeat(MAX_DEPTH - 3), ")".repeat(MAX_DEPTH - 3));
    assert_eq!(walked(&fits).refusal, None);
}

/// Forms the walk read a way of its own, and Kustainer (2026-12-06) refuses as syntax errors:
/// read so, a table they name was passed over. `partition` takes its options before `by`, a
/// column's name after it and then its subquery, and nothing more: `by tostring(a) (union
/// Hidden)` took the call's group for the subquery and walked the real one as a value, and
/// `by a hint.x=1 (union Hidden)` walked it all as one. A pipe goes into an operator, never
/// a group or a name in brackets (`T | (Hidden)` walked `Hidden` as a value). A query starts
/// with its source (`union (| union Hidden)`), and a place where only a query goes is never
/// empty (`union ()`). Each is refused as a place the walk cannot read.
#[test]
fn forms_outside_the_grammar_are_unclear() {
    for block in [
        // `partition`, the column a call, or something after it.
        "T | partition by tostring(a) (union Hidden)",
        "T | partition by tostring (a) (union Hidden)",
        "T | partition by tostring(a) // c\n (union Hidden)",
        "T | partition by tostring(['a']) (union Hidden)",
        "T | partition by tostring(a) {Hidden}",
        "T | partition by toscalar(Hidden | count) (take 1)",
        "T | partition hint.strategy=native by tostring(a) (union Hidden)",
        "T | partition by a hint.x=1 (union Hidden)",
        "T | partition by a // c\n hint.x=1 (union Hidden)",
        "T | partition by a hint.x=1 {Hidden}",
        "T | partition by a hint.concurrency=toscalar(Hidden | count) (take 1)",
        "T | partition by a, (union Hidden)",
        "T | partition by a (take 1) (union Hidden)",
        "T | partition by a (take 1),(union Hidden)",
        "T | partition by a {Hidden} (union Hidden)",
        // `partition` without its column or its group, or with a group of another kind.
        "T | partition by (a) (take 1)",
        "T | partition by (union Hidden)",
        "T | partition (union Hidden)",
        "T | partition by a",
        "T | partition by a [union Hidden]",
        // Options in no form the walk reads.
        "T | partition hint.concurrency=(2) by a (take 1)",
        "T | partition hint.concurrency = toscalar(T | count) by a (take 1)",
        // A pipe into something that is no operator.
        "T | (Hidden)",
        "T | (Hidden | take 1)",
        "T | ( // c\n Hidden )",
        "T | ['Hidden']",
        "T | {Hidden}",
        "T | 1",
        "T | | take 1",
        "T |",
        "T | partition by a (| union Hidden)",
        "T | partition by a ()",
        "T | mv-apply y = x on (| union Hidden)",
        // A query without its source, or an empty place where only a query goes.
        "| union Hidden",
        "(| union Hidden)",
        "union (| union Hidden)",
        "union ( // c\n | union Hidden)",
        "union isfuzzy=true (| union Hidden)",
        "union T, (| union Hidden)",
        "T | union (| union Hidden)",
        "T | join (| union Hidden) on a",
        "T | join kind=leftouter (| union Hidden) on a",
        "T | lookup (| union Hidden) on a",
        "T | partition by a {| union Hidden}",
        "T | partition by a { }",
        "T | partition by a {()}",
        "let x = (| union Hidden); x",
        "print toscalar(| union Hidden | count)",
        "union (), T",
        "T | union ()",
        "T | union kind=outer ( )",
        "let f = (t:(*)) { t | count }; f()",
    ] {
        assert_eq!(walked(block).refusal, Some(Refusal::Unclear), "{block}");
    }
    // The forms the server takes, with comments, bracketed names and options between.
    let found: &[(&str, &[&str])] = &[
        ("T | partition by a (union Hidden)", &["T", "Hidden"]),
        ("T | partition by a(union Hidden)", &["T", "Hidden"]),
        ("T | partition by a // c\n (union Hidden)", &["T", "Hidden"]),
        ("T | partition by a\n(take 1)\n| union Hidden", &["T", "Hidden"]),
        ("T | partition by a (take 1) // c", &["T"]),
        ("T | partition by ['a'] {Hidden}", &["T", "Hidden"]),
        ("T | partition by [ 'a' ] (union Hidden)", &["T", "Hidden"]),
        ("T | partition by a {(Hidden)}", &["T", "Hidden"]),
        ("T | partition hint.strategy = legacy hint.materialized = true hint.spread = 1 by a {Hidden}", &["T", "Hidden"]),
        ("T | partition hint.shufflekey=a hint.strategy=shuffle by a (take 1)", &["T"]),
        ("T | partition kind=x by a (union Hidden)", &["T", "Hidden"]),
        ("T | partition hint.concurrency=-1 by a (take 1)", &["T"]),
        ("T | partition hint.materialized=bool(true) by a (take 1)", &["T"]),
        ("T | mv-apply y = x on (union Hidden)", &["T", "Hidden"]),
        ("let on = (x:long) { x }; T | mv-apply x = on(1) on (union Hidden)", &["T", "Hidden"]),
        ("union (T | union Hidden)", &["T", "Hidden"]),
        ("T | join kind=inner (Hidden) on a", &["T", "Hidden"]),
    ];
    for (block, want) in found {
        let w = walked(block);
        let got: Vec<&str> = w.sources.iter().map(String::as_str).collect();
        assert_eq!((w.refusal, got.as_slice()), (None, *want), "{block}");
    }
}

/// The operators whose subquery would pass for a value, or for a call of one of the block's own
/// functions: `mvapply`, the older spelling, is read as `mv-apply`; `__partitionby` and
/// `make-graph`'s `partitioned-by`, which Kustainer runs too (2026-12-22), are refused.
#[test]
fn subqueries_of_the_rarer_operators_do_not_pass_as_values() {
    let let_id = "let a = (x:long) { x }; ";
    for block in [
        "T | __partitionby a (union Hidden)".to_string(),
        "T | __partitionby a id 1 (union Hidden)".to_string(),
        format!("{let_id}T | __partitionby a (union Hidden)"),
        format!("{let_id}T | make-graph b --> c with U on d partitioned-by a (graph-to-table nodes | union Hidden)"),
        format!("{let_id}T | make-graph b --> c partitioned-by a (graph-to-table nodes)"),
        "T | mvapply (union Hidden)".to_string(),
    ] {
        assert_eq!(walked(&block).refusal, Some(Refusal::Unclear), "{block}");
    }
    let w = walked("let on = (x:long) { x }; T | mvapply y = x on (union Hidden)");
    assert_eq!((w.refusal, w.sources), (None, vec!["T".to_string(), "Hidden".to_string()]));
    let wild = "let on = (x:long) { x }; T | mvapply y = x on (union *)";
    assert_eq!(walked(wild).refusal, Some(Refusal::Wildcard));
}

/// Regression tests for the KQL gate bypasses found in review: malformed `evaluate` clauses,
/// `join` / `lookup` calling the other condition keyword, non-parameter items in `let`
/// function headers, shadowed `NOT_CALLED` functions in `invoke`, `mv-apply` without an
/// `on (…)` clause, and unexpected trailing tokens after operator or function groups.
#[test]
fn review_bypasses_are_refused() {
    let refused: &[(&str, Refusal)] = &[
        ("T | evaluate (table('PivotF')) narrow()", Refusal::Unclear),
        ("T | evaluate { union * } narrow()", Refusal::Unclear),
        ("T | evaluate (PivotF | count) narrow()", Refusal::Unclear),
        ("T | evaluate hint.distribution = narrow() pivot(Secret)", Refusal::Unclear),
        ("T | evaluate narrow() (union PivotF)", Refusal::Unclear),
        ("Logins | join Other on N, where()", Refusal::Function),
        ("Logins | join Other where $left.N == $right.N and on()", Refusal::Function),
        ("let f = ((table('PivotF'))) { 1 }; print 1", Refusal::Unclear),
        ("let f = () { 1 } (union PivotF); print 1", Refusal::Unclear),
        ("T | mv-apply (union Hidden)", Refusal::Unclear),
        ("T | mv-apply y = x on (take 1) (union Hidden)", Refusal::Unclear),
        ("macro-expand entity_group [T] as X (X | count) (union PivotF)", Refusal::Unclear),
        ("let table = (T:(*), x:string) { T }; Logins | invoke table('PivotF')", Refusal::Function),
        ("let f = (T:(*)) { T }; Logins | invoke f() (union PivotF)", Refusal::Unclear),
    ];
    for (block, why) in refused {
        assert_eq!(walked(block).refusal, Some(*why), "{block}");
    }
}

/// A word after a `|` that is no operator known here is the server's to refuse, but not with a
/// query in its parentheses, which the walk would read as a value: an operator the server knows
/// would run it. A query in a place the walk reads as one (`in (…)`, `toscalar(…)`) is checked
/// there, and what may be a value stays the server's.
#[test]
fn a_query_after_an_unknown_operator_is_refused() {
    let refused = [
        "T | newer (union *)",
        "T | newer (union U, Other)",
        "T | newer (union ['U'])",
        "T | newer (U | take 1)",
        "T | jion (U | take 1) on a",
        "T | newer (join U on a)",
        "T | newer by (take 1)",
        "T | newer x to (search 'x')",
        "T | newer (search in (*) 'x')",
        "T | newer (find in (Log*) where a > 1)",
        "T | newer (search * has 'x')",
        "T | newer (print x = 1)",
        "T | newer (range x from 1 to 3 step 1)",
        "T | newer (evaluate narrow())",
        "T | newer (make-series count() on a) x",
        "T | newer ((union *))",
        "T | newer (a, union *)",
        "T | newer (x = union *)",
        "T | newer [union *]",
        "T | newer strlen(union *)",
        "T | newer x = iff(true, (U | count), 1)",
        // Named like one it knows, with more after it.
        "T | project-newer by (union *)",
        "T | search-newer by (union *)",
        "T | newer-join by (union *)",
        // Within another query, and before an operator it knows.
        "T | join (U | newer (union *)) on a",
        "T | where a in ((U | newer (union *)))",
        "T | mv-apply y = x on (newer (union *))",
        "T | newer (union *) | take 1",
        "let f = () { T | newer (union *) }; f()",
    ];
    let other: Vec<_> = refused.iter().map(|b| (*b, walked(b).refusal)).filter(|(_, r)| *r != Some(Refusal::Operator)).collect();
    assert!(other.is_empty(), "{other:#?}");
    let taken: &[(&str, &[&str])] = &[
        ("T | sumarize count() by b", &["T"]),
        ("T | sumarize (count()) by (bin(a, 1))", &["T"]),
        ("T | sumarize count by b", &["T"]),
        ("T | wher (a > 1 and (b has 'x' or not(a in (1, 2))))", &["T"]),
        // Columns named like operators.
        ("T | wher (count > 1) and (top == 2) or (sample.x == 'a') and (take)", &["T"]),
        ("T | wher (count has 'x') or (limit * 2 > 1, union)", &["T"]),
        ("T | mvexpand x = dynamic([1, 2]) to typeof(long) limit 5", &["T"]),
        ("T | mvexpand x = array_concat(range(1, 3), (range(4, 5)))", &["T"]),
        ("T | project-by-names dynamic(['a', 'b'])", &["T"]),
        ("T | newer (U)", &["T"]),
        // Queries the walk reads as such.
        ("T | wher a in ((U | project a))", &["T", "U"]),
        ("T | wher a > toscalar(U | count)", &["T", "U"]),
        // Operators it knows.
        ("T | project -a, (a)", &["T"]),
        ("T | join (U | take 1) on a | take 1", &["T", "U"]),
    ];
    for (block, sources) in taken {
        let walk = walked(block);
        assert_eq!(walk.refusal, None, "{block}");
        assert_eq!(walk.sources, *sources, "{block}");
    }
}

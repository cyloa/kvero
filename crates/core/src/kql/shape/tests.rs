use std::cell::Cell;
use std::time::{Duration, Instant};

use super::columns::unique;
use super::eval::MAX_DEPTH;
use super::operators::wildcard;
use super::*;
use crate::kql::code::CodeBuf;

/// The tables the tests query, with a part of Application Insights' columns; `Loading` is one
/// whose columns are not loaded yet.
pub(crate) struct Tables;

pub(crate) const APP_REQUESTS: &[(&str, &str)] = &[
    ("TimeGenerated", "datetime"),
    ("Name", "string"),
    ("DurationMs", "real"),
    ("Success", "bool"),
    ("Properties", "dynamic"),
    ("ItemCount", "int"),
    ("OperationId", "string"),
];

const APP_DEPENDENCIES: &[(&str, &str)] =
    &[("TimeGenerated", "datetime"), ("Name", "string"), ("Target", "string"), ("DurationMs", "real"), ("OperationId", "string")];

const HEARTBEAT: &[(&str, &str)] = &[("TimeGenerated", "datetime"), ("Computer", "string")];

/// A table whose `Name` is a number, for `union`'s columns of two types.
const NUMBERED: &[(&str, &str)] = &[("Name", "long"), ("Value", "real")];

impl Catalog for Tables {
    fn columns(&self, name: &str) -> TableColumns {
        let cols = match name {
            "AppRequests" => APP_REQUESTS,
            "AppDependencies" => APP_DEPENDENCIES,
            "Heartbeat" => HEARTBEAT,
            "Numbered" => NUMBERED,
            "Loading" => return TableColumns::Pending,
            _ => return TableColumns::NotATable,
        };
        TableColumns::Known(cols.iter().map(|(n, t)| Column::new(*n, Some(t))).collect())
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some(["AppRequests", "AppDependencies", "Heartbeat", "Numbered", "Loading"].map(String::from).to_vec())
    }
}

fn shape(q: &str) -> Shape {
    block_shape(q, &Tables)
}

/// The names of the columns `q` gives, asserting its shape is exact.
fn names(q: &str) -> Vec<String> {
    let s = shape(q);
    assert!(s.exact, "not exact: {q}");
    s.columns.into_iter().map(|c| c.name).collect()
}

/// The names and types of the columns `q` gives, as `name:type`, asserting its shape is exact.
fn typed(q: &str) -> Vec<String> {
    let s = shape(q);
    assert!(s.exact, "not exact: {q}");
    s.columns.into_iter().map(|c| format!("{}:{}", c.name, c.ty.as_deref().unwrap_or("?"))).collect()
}

fn requests_and(extra: &[&str]) -> Vec<String> {
    APP_REQUESTS.iter().map(|(n, _)| n.to_string()).chain(extra.iter().map(|s| s.to_string())).collect()
}

#[test]
fn a_table_alone_gives_its_columns_and_names_its_table() {
    let s = shape("AppRequests");
    assert!(s.exact);
    assert_eq!(s.columns.len(), APP_REQUESTS.len());
    assert!(s.columns.iter().all(|c| c.table.as_deref() == Some("AppRequests")));
    assert_eq!(names("['AppRequests']"), requests_and(&[]));
    assert_eq!(names("(AppRequests)"), requests_and(&[]));
}

#[test]
fn filters_and_sorts_keep_the_columns() {
    let q = "AppRequests | where Success and Name has 'x' | take 10 | sort by DurationMs desc | top 5 by DurationMs | as R | render table";
    assert_eq!(names(q), requests_and(&[]));
}

#[test]
fn project_gives_its_items_in_order_with_kql_names() {
    assert_eq!(typed("AppRequests | project Name, d = DurationMs * 2"), ["Name:string", "d:real"]);
    // A function's own name before its argument's, its first argument's, then `Column1` and
    // on, as Kustainer names them.
    assert_eq!(
        typed("AppRequests | project strlen(Name), Name, x = 1, tostring(ItemCount), ItemCount + 1, ItemCount * 2"),
        ["strlen_Name:long", "Name:string", "x:long", "ItemCount:string", "Column1:long", "Column2:long"]
    );
    assert_eq!(names("AppRequests | project ['My col'] = Name"), ["My col"]);
}

#[test]
fn extend_adds_after_and_replaces_in_place() {
    let s = typed("AppRequests | extend x = 1, Name = strlen(Name)");
    assert_eq!(s[1], "Name:long");
    assert_eq!(s.last().unwrap(), "x:long");
    assert_eq!(s.len(), APP_REQUESTS.len() + 1);
    // A column alone or a conversion to its own type adds nothing; one to another type
    // replaces it.
    assert_eq!(names("AppRequests | extend Name, tostring(Name)"), requests_and(&[]));
    assert_eq!(typed("AppRequests | extend tostring(ItemCount)")[5], "ItemCount:string");
    // An item sees the input's columns, not those of the items before it, which the server
    // does not resolve: `a` is a name of no column.
    assert_eq!(typed("AppRequests | extend a = 1, b = ItemCount * 2.5").last().unwrap(), "b:real");
    assert_eq!(typed("AppRequests | extend a = 2.5, b = a").last().unwrap(), "b:?");
}

/// A literal has its type: a typed literal the one it names, a number with a unit a timespan.
#[test]
fn literals_have_their_types() {
    let cases = [
        ("long(5)", "long"),
        ("int64(5)", "long"),
        ("int(1)", "int"),
        ("real(1.5)", "real"),
        ("double(1.5)", "real"),
        ("decimal(1.5)", "decimal"),
        ("bool(true)", "bool"),
        ("datetime(2024-01-01)", "datetime"),
        ("date(2024-01-01)", "datetime"),
        ("timespan(1d)", "timespan"),
        ("time(1d)", "timespan"),
        ("guid(74be27de-1e4e-49d9-b579-fe0b331d3642)", "guid"),
        ("3d", "timespan"),
        ("20tick", "timespan"),
        ("2.5", "real"),
        ("1e3", "real"),
        ("0x1F", "long"),
        ("42", "long"),
    ];
    for (literal, ty) in cases {
        assert_eq!(typed(&format!("AppRequests | extend x = {literal}")).last().unwrap(), &format!("x:{ty}"), "{literal}");
    }
}

#[test]
fn unnamed_columns_are_counted_through_the_query() {
    assert_eq!(names("AppRequests | project ItemCount + 1 | extend Column1 * 2"), ["Column1", "Column2"]);
    assert_eq!(names("AppRequests | extend ItemCount + 1 | extend ItemCount * 2, ItemCount * 3"), requests_and(&["Column1", "Column2", "Column3"]));
}

#[test]
fn dynamic_paths_are_named_after_the_whole_path() {
    assert_eq!(
        typed("AppRequests | project Properties.a, Properties['b'], Properties[0], Properties.a.b"),
        ["Properties_a:dynamic", "Properties_b:dynamic", "Properties_0:dynamic", "Properties_a_b:dynamic"]
    );
}

#[test]
fn summarize_gives_the_keys_then_the_aggregations() {
    assert_eq!(
        typed("AppRequests | summarize count(), avg(DurationMs) by bin(TimeGenerated, 1h), Name"),
        ["TimeGenerated:datetime", "Name:string", "count_:long", "avg_DurationMs:real"]
    );
    assert_eq!(names("AppRequests | summarize n = count() by Name | where n > 5"), ["Name", "n"]);
    assert_eq!(names("AppRequests | summarize by Name, Success"), ["Name", "Success"]);
    assert_eq!(
        typed("AppRequests | summarize by startofweek(TimeGenerated), bin(ItemCount, 10), ItemCount % 2"),
        ["Column1:datetime", "ItemCount:long", "Column2:long"]
    );
    assert_eq!(names("AppRequests | summarize hint.strategy=shuffle count() by Name"), ["Name", "count_"]);
    // `kind` is no option of `summarize`: here it names a column.
    assert_eq!(names("AppRequests | summarize kind = count()"), ["kind"]);
}

#[test]
fn summarize_names_as_kustainer_does() {
    let q = "AppRequests | summarize take_any(Name), any(Name), make_list(Name), make_set(Name), dcount(Name), countif(Success), \
             sumif(DurationMs, Success), arg_max(TimeGenerated, Name), max(TimeGenerated), sum(ItemCount), avg(ItemCount), \
             stdev(DurationMs), sum(DurationMs * 2) by strlen(Name)";
    assert_eq!(
        typed(q),
        [
            "strlen_Name:long", "Name:string", "any_Name:string", "list_Name:dynamic", "set_Name:dynamic", "dcount_Name:long", "countif_Success:long",
            "sumif_DurationMs:real", "TimeGenerated:datetime", "Name1:string", "max_TimeGenerated:datetime", "sum_ItemCount:long", "avg_ItemCount:real",
            "stdev_DurationMs:real", "sum_:real",
        ]
    );
}

#[test]
fn tuple_aggregations_give_several_columns() {
    assert_eq!(
        names("AppRequests | summarize arg_max(TimeGenerated, *) by Name"),
        ["Name", "TimeGenerated", "DurationMs", "Success", "Properties", "ItemCount", "OperationId"]
    );
    assert_eq!(
        typed("AppRequests | summarize percentiles(DurationMs, 50, 99.9), percentile(ItemCount, 5), x = arg_min(DurationMs, Name, ItemCount)"),
        ["percentile_DurationMs_50:real", "percentile_DurationMs_99_9:real", "percentile_ItemCount_5:long", "x:real", "Name:string", "ItemCount:int"]
    );
    assert_eq!(names("AppRequests | summarize (t, n) = arg_max(TimeGenerated, Name)"), ["t", "n"]);
}

#[test]
fn project_away_keep_rename_and_reorder() {
    assert_eq!(names("AppRequests | project-away Prop*, ItemCount"), ["TimeGenerated", "Name", "DurationMs", "Success", "OperationId"]);
    assert_eq!(names("AppRequests | project-keep *Id, Name"), ["Name", "OperationId"]);
    assert_eq!(names("AppRequests | project-rename Title = Name, ['Took'] = DurationMs")[1..3], ["Title", "Took"]);
    assert_eq!(
        names("AppRequests | project-reorder Success, Name"),
        ["Success", "Name", "TimeGenerated", "DurationMs", "Properties", "ItemCount", "OperationId"]
    );
    assert_eq!(names("AppRequests | project-reorder * asc")[..3], ["DurationMs", "ItemCount", "Name"]);
}

#[test]
fn distinct_count_and_getschema() {
    assert_eq!(names("AppRequests | distinct Name, Success"), ["Name", "Success"]);
    assert_eq!(names("AppRequests | distinct *"), requests_and(&[]));
    assert_eq!(typed("AppRequests | count"), ["Count:long"]);
    assert_eq!(names("AppRequests | getschema"), ["ColumnName", "ColumnOrdinal", "DataType", "ColumnType"]);
    assert_eq!(names("AppRequests | getschema kind=csl"), ["Schema"]);
}

#[test]
fn join_gives_both_sides_and_numbers_the_right_sides_names() {
    let q = "AppRequests | join kind=inner (AppDependencies) on OperationId";
    assert_eq!(names(q), requests_and(&["TimeGenerated1", "Name1", "Target", "DurationMs1", "OperationId1"]));
    let q = "AppRequests | join (AppDependencies | project OperationId, Target) on $left.OperationId == $right.OperationId";
    assert_eq!(names(q), requests_and(&["OperationId1", "Target"]));
    assert_eq!(names("AppRequests | join kind=leftsemi AppDependencies on OperationId"), requests_and(&[]));
    assert_eq!(names("AppRequests | join kind=rightanti (Heartbeat) on TimeGenerated"), ["TimeGenerated", "Computer"]);
}

#[test]
fn lookup_leaves_out_the_right_sides_keys() {
    assert_eq!(names("AppRequests | lookup (AppDependencies | project OperationId, Target) on OperationId"), requests_and(&["Target"]));
    assert_eq!(names("AppRequests | lookup kind=leftouter (Heartbeat) on $left.TimeGenerated == $right.TimeGenerated"), requests_and(&["Computer"]));
}

#[test]
fn union_unifies_columns_by_name_and_type() {
    assert_eq!(names("union AppRequests, Heartbeat"), requests_and(&["Computer"]));
    assert_eq!(names("union withsource=Source AppRequests, Heartbeat")[..2], ["Source", "TimeGenerated"]);
    assert_eq!(names("Heartbeat | union AppDependencies"), ["TimeGenerated", "Computer", "Name", "Target", "DurationMs", "OperationId"]);
    assert_eq!(names("union kind=inner AppRequests, Heartbeat"), ["TimeGenerated"]);
    assert_eq!(names("union Heartbeat, Numbered"), ["TimeGenerated", "Computer", "Name", "Value"]);
    assert_eq!(names("union AppDependencies, Numbered")[1..3], ["Name_string", "Name_long"]);
    assert_eq!(names("union App*"), requests_and(&["Target"]));
    assert_eq!(names("union (AppRequests | project Name), (Heartbeat | project Computer)"), ["Name", "Computer"]);
}

#[test]
fn mv_expand_parse_and_make_series() {
    assert_eq!(typed("AppRequests | mv-expand Properties")[4], "Properties:dynamic");
    assert_eq!(typed("AppRequests | mv-expand with_itemindex=i p = Properties to typeof(string)").split_off(APP_REQUESTS.len()), ["p:string", "i:long"]);
    assert_eq!(typed("AppRequests | parse Name with 'a' x ' b' y:int *").split_off(APP_REQUESTS.len()), ["x:string", "y:int"]);
    assert_eq!(typed("AppRequests | parse-kv Name as (a: long, b: string) with (pair_delimiter=',')").split_off(APP_REQUESTS.len()), ["a:long", "b:string"]);
    assert_eq!(
        typed("AppRequests | make-series n = count() default = 0 on TimeGenerated step 1h by Name"),
        ["Name:string", "n:dynamic", "TimeGenerated:dynamic"]
    );
}

#[test]
fn lets_bind_tables_functions_and_values() {
    assert_eq!(names("let t = AppRequests | where Success;\nt | project Name"), ["Name"]);
    assert_eq!(names("let f = () { AppRequests | project Name };\nf()"), ["Name"]);
    assert_eq!(names("let f = view () { Heartbeat };\nf | count"), ["Count"]);
    assert_eq!(names("let n = 5;\nAppRequests | take n | project Name"), ["Name"]);
    assert_eq!(typed("let k = 2.5;\nAppRequests | project x = k"), ["x:real"]);
    assert_eq!(names("let t = materialize(Heartbeat);\nt"), ["TimeGenerated", "Computer"]);
}

#[test]
fn sources_of_their_own() {
    assert_eq!(names("print 1, x = 2, strlen('a')"), ["print_0", "x", "print_2"]);
    assert_eq!(typed("range i from 1 to 10 step 1"), ["i:long"]);
    assert_eq!(typed("range t from ago(1d) to now() step 1h"), ["t:datetime"]);
    assert_eq!(typed("datatable (a: int, ['b c']: string) [1, 'x']"), ["a:int", "b c:string"]);
}

#[test]
fn what_it_cannot_see_into_is_not_exact() {
    // An operator it does not follow keeps the columns.
    let s = shape("AppRequests | evaluate bag_unpack(Properties)");
    assert!(!s.exact);
    assert_eq!(s.columns.len(), APP_REQUESTS.len());
    // A saved function, a table still loading, a table of another workspace.
    assert!(!shape("MyFunction | project x").exact);
    assert!(!shape("workspace('w').AppRequests").exact);
    let catalog = Tables;
    let mut eval = Eval::new(&catalog);
    let buf = CodeBuf::new("Loading | where x");
    assert!(!eval.statements(buf.code()).unwrap().exact);
    assert_eq!(eval.pending, ["Loading"]);
}

#[test]
fn wildcards() {
    assert!(wildcard("a*", "abc"));
    assert!(wildcard("*c", "abc"));
    assert!(wildcard("a*c", "abc"));
    assert!(wildcard("*", ""));
    assert!(!wildcard("a*c", "ab"));
    assert!(!wildcard("ab*bc", "abc"));
    assert!(wildcard("*b*", "abc"));
}

#[test]
fn unique_names_skip_names_already_taken() {
    let cols = |names: &[&str]| names.iter().map(|n| Column::new(*n, None)).collect::<Vec<_>>();
    assert_eq!(unique(cols(&["c", "c"]), cols(&["c1"])).into_iter().map(|c| c.name).collect::<Vec<_>>(), ["c", "c2", "c1"]);
    assert_eq!(unique(cols(&["a", "b"]), cols(&["b", "a", "b"])).into_iter().map(|c| c.name).collect::<Vec<_>>(), ["a", "b", "b1", "a1", "b2"]);
}

#[test]
fn nothing_breaks_on_half_written_queries() {
    for q in [
        "",
        "|",
        "AppRequests |",
        "AppRequests | project",
        "AppRequests | summarize by",
        "AppRequests | join (",
        "let",
        "let x",
        "let x =",
        "(",
        ")",
        "AppRequests | extend x = (",
        "union",
        "AppRequests | mv-expand with_itemindex=",
        "print",
        "range",
        "AppRequests | project-rename =",
        "AppRequests | summarize arg_max(",
        "AppRequests | parse Name with",
        "let f = () {",
        "datatable(",
        "AppRequests | make-series on",
    ] {
        let _ = shape(q);
    }
}

/// [`Tables`], counting the tables it is asked for. Past `limit` asks the test fails at once,
/// rather than after the minutes a reading that grows with the text's nesting would take.
struct Counting {
    asked: Cell<usize>,
    limit: usize,
}

impl Counting {
    fn new(limit: usize) -> Counting {
        Counting { asked: Cell::new(0), limit }
    }
}

impl Catalog for Counting {
    fn columns(&self, name: &str) -> TableColumns {
        self.asked.set(self.asked.get() + 1);
        assert!(self.asked.get() <= self.limit, "asked for a table's columns more than {} times", self.limit);
        Tables.columns(name)
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Tables.table_names()
    }
}

/// A function's body sees the `let`s before it, as the server's does, not itself: one that
/// names itself eight times in its body is read once, where it was read again for each name,
/// eight levels deep (nearly 17 million times, two seconds on every keystroke). The server
/// refuses it; here its own names give no columns.
#[test]
fn a_function_that_names_itself_is_read_once() {
    let catalog = Counting::new(10);
    let s = block_shape("let f = () { union AppRequests, f(), f(), f(), f(), f(), f(), f(), f() };\nf()", &catalog);
    assert_eq!(s.columns.into_iter().map(|c| c.name).collect::<Vec<_>>(), requests_and(&[]));
    assert!(!s.exact);
    assert_eq!(catalog.asked.get(), 1);
    // Nor does it see the functions after it.
    assert!(shape("let f = () { g() };\nlet g = () { AppRequests };\nf()").columns.is_empty());
}

/// A function's body gives the same columns at every call, as the server names them: a
/// function called again and again, also by functions called again and again, is read once.
/// Twelve functions, each calling the one before twice, were read 511 times, and still not
/// to the end.
#[test]
fn a_function_called_again_and_again_is_read_once() {
    let mut q = String::from("let f0 = () { AppRequests };\n");
    for i in 1..=12 {
        q.push_str(&format!("let f{i} = () {{ union f{p}(), f{p}() }};\n", p = i - 1));
    }
    q.push_str("f12()");
    let catalog = Counting::new(10);
    let s = block_shape(&q, &catalog);
    assert!(s.exact);
    assert_eq!(s.columns.into_iter().map(|c| c.name).collect::<Vec<_>>(), requests_and(&[]));
    assert_eq!(catalog.asked.get(), 1);
    // Kustainer: both calls name their column `Column1`, and the count goes on after them.
    let f = "let f = () { AppRequests | project n = ItemCount, ItemCount + 1 };\n";
    assert_eq!(names(&format!("{f}union f(), f()")), ["n", "Column1"]);
    assert_eq!(names(&format!("{f}union (f() | extend n * 2), (f() | extend n * 3)")), ["n", "Column1", "Column2", "Column3"]);
}

/// A long pipeline costs its length: `extend` adds to the columns where they are, and finding
/// a column by its name or renaming one costs the same however many there are. 10,000 lines,
/// each naming the column the line before made, took eight seconds; the bound is generous for
/// a slow machine.
#[test]
fn a_long_pipeline_costs_its_length() {
    let mut q = String::from("AppRequests\n| extend d0 = ItemCount\n");
    for i in 1..=5_000 {
        q.push_str(&format!("| extend c{i} = d{p} * 2\n| project-rename d{i} = c{i}\n", p = i - 1));
    }
    let started = Instant::now();
    let s = typed(&q);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "10,000 lines took {took:?}");
    assert_eq!(s.len(), APP_REQUESTS.len() + 5_001);
    assert_eq!(s.last().unwrap(), "d5000:long");
}

/// Tables of their own columns, as many as asked for (`T0`, `T1` …): each has `TimeGenerated`,
/// `Value` (a `long` in the even ones, a `string` in the odd ones) and `columns` of its own.
struct Many {
    tables: usize,
    columns: usize,
}

impl Catalog for Many {
    fn columns(&self, name: &str) -> TableColumns {
        let Some(i) = name.strip_prefix('T').and_then(|n| n.parse::<usize>().ok()).filter(|&i| i < self.tables) else {
            return TableColumns::NotATable;
        };
        let mut cols = vec![Column::new("TimeGenerated", Some("datetime")), Column::new("Value", Some(if i % 2 == 0 { "long" } else { "string" }))];
        cols.extend((0..self.columns).map(|k| Column::new(format!("c{i}_{k}"), Some("string"))));
        TableColumns::Known(cols)
    }

    fn table_names(&self) -> Option<Vec<String>> {
        Some((0..self.tables).map(|i| format!("T{i}")).collect())
    }
}

/// `union *` over a large workspace costs the number of its columns: they are gathered by
/// name in one pass. 1,000 tables of 40 columns each took twelve seconds, looking through all
/// the columns once for each name; a workspace of 695 tables took 190 ms on every keystroke.
/// The bound is generous for a slow machine.
#[test]
fn a_union_of_many_tables_costs_their_columns() {
    let catalog = Many { tables: 1_000, columns: 40 };
    let started = Instant::now();
    let s = block_shape("union *", &catalog);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "union * took {took:?}");
    assert!(s.exact);
    assert_eq!(s.columns.len(), 3 + 40_000);
    let names: Vec<&str> = s.columns.iter().take(5).map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["TimeGenerated", "Value_long", "Value_string", "c0_0", "c0_1"]);
    assert_eq!(s.columns[0].table, None, "a column of several tables names none");
    assert_eq!(s.columns[3].table.as_deref(), Some("T0"));
}

/// A block of many `let`s costs their number: a name is looked up where it was bound, not
/// searched for through all the `let`s before. 30,000 took eight seconds; the bound is
/// generous for a slow machine.
#[test]
fn many_lets_cost_their_number() {
    let mut q: String = (0..30_000).map(|i| format!("let t{i} = AppRequests;\n")).collect();
    q.push_str("t0 | extend x = 1");
    let started = Instant::now();
    let s = typed(&q);
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "30,000 lets took {took:?}");
    assert_eq!(s.len(), APP_REQUESTS.len() + 1);
}

/// Kustainer numbers the unnamed columns of a function's body on their own, from `Column1`,
/// whatever the query around the call or the `let`s before it numbered: `union` then meets two
/// `Column1` of two types (`Column1_long`, `Column1_datetime`). The block's own `let`s count
/// with its query, and a `let` the body sees still takes its name.
#[test]
fn a_function_body_numbers_its_columns_on_its_own() {
    assert_eq!(
        typed("let f = () { Heartbeat | project TimeGenerated + 1h };\nAppRequests | project ItemCount + 1 | union f()"),
        ["Column1_long:long", "Column1_datetime:datetime"]
    );
    assert_eq!(names("let a = AppRequests | extend 1;\nlet f = () { Heartbeat | extend 2 };\nf()"), ["TimeGenerated", "Computer", "Column1"]);
    assert_eq!(names("let a = AppRequests | extend 1;\nHeartbeat | extend 2"), ["TimeGenerated", "Computer", "Column2"]);
    assert_eq!(names("let Column1 = 5;\nlet f = () { Heartbeat | extend 1 };\nf()"), ["TimeGenerated", "Computer", "Column2"]);
}

/// A function's parameters hide the tables and `let`s of their names inside its body, as on
/// Kustainer: a table stands for the columns of the argument it is called with (`f(Heartbeat)`
/// gives `TimeGenerated, Computer, z`, whatever the outer `X` is), and for columns not known
/// where the argument's are not; a value has the type it is declared with (`v` a `string`, not
/// the outer `n`'s `long`). A function called with other tables gives other columns.
#[test]
fn parameters_hide_the_names_around_the_body() {
    let x = "let X = AppRequests | project Name;\nlet f = (X:(*)) { X | extend z = 1 };\n";
    assert_eq!(names(&format!("{x}f(Heartbeat)")), ["TimeGenerated", "Computer", "z"]);
    assert_eq!(names(&format!("{x}union f(Heartbeat), f(Numbered)")), ["TimeGenerated", "Computer", "z", "Name", "Value"]);
    let s = shape(&format!("{x}f(Loading)"));
    assert!(!s.exact);
    assert_eq!(s.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["z"], "the outer X's columns");
    assert_eq!(typed("let n = 5;\nlet f = (n:string) { print v = n };\nf('a')"), ["v:string"]);
    assert_eq!(typed("let f = (k:long, d:timespan = 1h) { AppRequests | project k * 2, d };\nf(3)"), ["Column1:long", "d:timespan"]);
}

/// Nested deeper than `MAX_DEPTH`, an expression's name and whether it is a column are not
/// known: the shape is not exact, and no column is made up for it (Kustainer gives the input's
/// columns for a conversion of a column to its own type). A column the query names keeps its
/// name.
#[test]
fn the_depth_cap_makes_up_no_column() {
    let mut e = "Name".to_string();
    for _ in 0..MAX_DEPTH {
        e = format!("tostring({e})");
    }
    for q in [format!("AppRequests | extend {e}"), format!("AppRequests | project Name, {e}")] {
        let s = shape(&q);
        let got: Vec<String> = s.columns.iter().map(|c| c.name.clone()).collect();
        assert!(!s.exact, "exact with {got:?}");
        assert!(got.iter().all(|n| !n.starts_with("Column")), "{got:?}");
    }
    assert_eq!(names(&format!("AppRequests | extend x = {e}")), requests_and(&["x"]));
}

/// A block whose first parenthesis is still open and that ends in a `)` (`(f()` while it is
/// typed, or an MCP client's text) is no query the server takes: its shape is not exact, and
/// reading it does not overflow.
#[test]
fn an_open_parenthesis_before_a_call() {
    assert!(!shape("(f()").exact);
    assert!(!shape("(AppRequests | where isnotempty(Name)").exact);
    assert!(!shape("AppRequests | where x)").exact);
    assert!(shape("((AppRequests) | where isnotempty(Name))").exact);
}

/// `parse` into a column the input has replaces it in place, with the type of the name's last
/// place in the pattern; a new name comes after the columns once for each place it has
/// (Kustainer: `c:long, c:string`).
#[test]
fn parse_into_a_column_replaces_it() {
    let s = typed("AppRequests | parse Name with ItemCount:long '/' c");
    assert_eq!(s[5], "ItemCount:long");
    assert_eq!(s.split_at(APP_REQUESTS.len()).1, ["c:string"]);
    assert_eq!(typed("AppRequests | parse Name with Name:long '/' Name")[1], "Name:string");
    assert_eq!(typed("AppRequests | parse Name with c:long '/' c").split_off(APP_REQUESTS.len()), ["c:long", "c:string"]);
}

/// Two `union *` in a block (`union * | join (union *) on …`) read the tables once: the
/// columns of a union of wildcards alone do not depend on the `let`s. A workspace of 695
/// tables took 19 ms a keystroke with two, reading every table's columns twice.
#[test]
fn a_union_of_wildcards_is_read_once_a_block() {
    let catalog = Counting::new(5);
    let s = block_shape("union * | join kind=inner (union *) on TimeGenerated | where Name", &catalog);
    assert!(!s.exact, "Loading is still to come");
    assert!(s.columns.iter().any(|c| c.name == "Computer1"), "{:?}", s.columns);
    assert_eq!(catalog.asked.get(), 5);
}

/// Fragments of queries written together at random, as an MCP client or a half-typed query
/// may send them: reading any of them gives a shape, never a panic. 103 of 80,000 overflowed
/// in a debug build where a group still open met a `)` at the end.
#[test]
fn any_text_gives_a_shape() {
    const PIECES: &[&str] = &[
        "AppRequests", "T", "Loading", " ", "\n", "\n\n", "\t", "|", "| ", ";", "'", "\"", "```", "@'", "h'", "//", "\\", "[", "['", "]", "']", "(", ")", "{",
        "}", ",", ".", "=", "==", "-", "project-", "project-away", "project-rename", "project-reorder", "mv-expand", "mv-apply", "1", "1.5h", "$left",
        "$right", "$left.", "let x = ", "let f = (T:(*)) { ", "let g = () { ", "view () {", "set a = 1", "| render ", "| fork (", "| partition by a (",
        "| getschema", "ä", "😀", "join ", "join kind=", "join kind=inner (", " on ", " on $left.a == $right.", "lookup ", "union ", "union *", "union T*,",
        "withsource=", "kind=inner ", "| where ", "| extend ", "| project ", "| summarize ", " by ", "count()", "arg_max(a, *)", "take_any(*)", "x = ",
        "materialize(", "toscalar(", " in (", "tostring(", "Name", "a", "b", "x", "Column1", "f()", "g()", "f(T)", "f(AppRequests)", "datatable(a:long)[1]",
        "print ", "range i from 1 to 3 step 1", "parse a with * '/' p:int *", "| as R", "| top 3 by a", "| distinct *", "dynamic({\"a\":[1]})", "''", "*",
        "a*", "asc", "nulls first", "| mv-expand a to typeof(", "with_itemindex=", "hint.strategy=", "default = 0", "| make-series count() on ", " step 1h",
        "| parse-kv a as (", "| sample-distinct 3 of ", "| serialize ", "| count as ", "let ", "declare query_parameters(", ".show tables", "!", "!=", "=~",
        ">", "+", "/", "%",
    ];
    // A fixed sequence of numbers (xorshift), so a failure comes back on every run.
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for _ in 0..20_000 {
        let text: String = (0..1 + next(18)).map(|_| PIECES[next(PIECES.len())]).collect();
        let _ = std::panic::catch_unwind(|| shape(&text)).unwrap_or_else(|_| panic!("{text:?}"));
    }
}

/// A `let` named like a statement word is the query where it is used, as the gate reads it;
/// the statements themselves give no table.
#[test]
fn a_let_named_like_a_statement_word_is_a_query() {
    assert_eq!(names("let restrict = AppRequests | project name;\nrestrict | take 1"), ["name"]);
    assert_eq!(names("let pattern = AppRequests | project name;\npattern | take 1"), ["name"]);
    assert_eq!(names("set notruncation;\nrestrict access to (AppRequests);\nAppRequests | project name"), ["name"]);
}

/// Names, options and `join`'s right side are read as the gate reads them: a bracketed name in
/// any form the server takes, an option's value in every form, and nothing known after an
/// option the gate could not read either.
#[test]
fn the_text_is_read_as_the_gate_reads_it() {
    assert_eq!(names("AppRequests | project [ 'a' 'b' ] = Name, [@'c'], [h'Name']"), ["ab", "c", "Name"]);
    assert_eq!(names("let [ 'R' ] = AppRequests | project x = 1;\n[ 'R' ] | take 1"), ["x"]);
    assert_eq!(names("AppRequests | summarize hint.shufflekey=[ 'Name' ] count() by Name"), ["Name", "count_"]);
    assert_eq!(names("AppRequests | join kind=leftsemi hint.remote=auto [ 'Heartbeat' ] on TimeGenerated"), requests_and(&[]));
    assert_eq!(names("Heartbeat | union withsource=S isfuzzy=true [ 'Heartbeat' ]"), ["S", "TimeGenerated", "Computer"]);
    for unread in ["AppRequests | summarize hint.x=(1) count()", "AppRequests | join kind=(1) Heartbeat on Name", "union kind=-(1) AppRequests"] {
        assert!(!shape(unread).exact, "{unread}");
    }
}

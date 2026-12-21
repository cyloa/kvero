//! The texts of a store's page (PLAN-QUERY-STORE.md section 15): its load, its list and the
//! history and the plans of one query for the range, the measure and the hours picked on the
//! chart, and what one query waited for. Each is a preset's statement with these put in, so it
//! reads as one and opens as one ("Open as query"): its range stands as the presets write it, and
//! the hours picked stand beside it as two times. The page's other parts are the presets' and the
//! row's own texts ([`super::OneQuery`]).

use kvero_platform::time::civil_from_days;

use super::{Server, Span, Unit, fill, texts};

/// What the page's chart stacks, its list is ordered by and its history averages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Measure {
    /// The time the runs took.
    #[default]
    Duration,
    Cpu,
    /// The pages read, from memory or from disk.
    Reads,
    /// What the runs waited for, all threads together (SQL Server 2017).
    Waits,
}

impl Measure {
    pub const ALL: [Measure; 4] = [Measure::Duration, Measure::Cpu, Measure::Reads, Measure::Waits];

    /// Its name on the page's switch.
    pub fn label(self) -> &'static str {
        match self {
            Measure::Duration => "Duration",
            Measure::Cpu => "CPU",
            Measure::Reads => "Reads",
            Measure::Waits => "Waits",
        }
    }

    /// As it is named inside a line: "by duration".
    pub fn word(self) -> &'static str {
        match self {
            Measure::Duration => "duration",
            Measure::Cpu => "CPU",
            Measure::Reads => "reads",
            Measure::Waits => "waits",
        }
    }

    /// Whether it is counted in milliseconds: all but the pages read.
    pub fn is_time(self) -> bool {
        self != Measure::Reads
    }

    /// Why `server` cannot measure it, if it cannot.
    pub fn refused(self, server: Server) -> Option<&'static str> {
        (self == Measure::Waits && !server.has_waits()).then_some("needs SQL Server 2017 or later")
    }

    /// The column of the page's list that holds it, which the list is ordered by.
    pub fn list_column(self) -> &'static str {
        match self {
            Measure::Duration => "total_ms",
            Measure::Cpu => "cpu_ms",
            Measure::Reads => "pages_read",
            Measure::Waits => "wait_ms",
        }
    }

    /// The column of the history and the plans that holds its average per run.
    pub fn history_column(self) -> &'static str {
        match self {
            Measure::Duration => "avg_ms",
            Measure::Cpu => "avg_cpu_ms",
            Measure::Reads => "avg_pages",
            Measure::Waits => "avg_wait_ms",
        }
    }

    /// The column of the plans that holds the largest single run; none for the waits, as the
    /// store keeps no total of a run's.
    pub fn max_column(self) -> Option<&'static str> {
        match self {
            Measure::Duration => Some("max_ms"),
            Measure::Cpu => Some("max_cpu_ms"),
            Measure::Reads => Some("max_pages"),
            Measure::Waits => None,
        }
    }

    /// The view its numbers are in.
    fn stats(self) -> &'static str {
        match self {
            Measure::Waits => "query_store_wait_stats",
            _ => "query_store_runtime_stats",
        }
    }

    /// What it is over the rows of [`Measure::stats`] that are summed, as the chart shows it:
    /// seconds, or pages.
    fn load_amount(self) -> &'static str {
        match self {
            Measure::Duration => "SUM(rs.avg_duration * rs.count_executions) / 1e6",
            Measure::Cpu => "SUM(rs.avg_cpu_time * rs.count_executions) / 1e6",
            Measure::Reads => "SUM(rs.avg_logical_io_reads * rs.count_executions)",
            Measure::Waits => "SUM(rs.total_query_wait_time_ms) / 1000.0",
        }
    }

    /// The load's column, as the chart's legend calls its unit.
    fn load_column(self) -> &'static str {
        match self {
            Measure::Reads => "pages",
            _ => "seconds",
        }
    }

    /// The load's title.
    fn load_title(self) -> &'static str {
        match self {
            Measure::Duration => "Query time by query, seconds",
            Measure::Cpu => "CPU time by query, seconds",
            Measure::Reads => "Pages read by query",
            Measure::Waits => "Waiting time by query, all threads together, without Parallelism, seconds",
        }
    }
}

/// Hours picked on the chart: from `from` up to `to`, in seconds since 1970 (UTC), as the
/// chart's time axis counts them. An interval of the store's is in them where it overlaps them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Window {
    pub from: i64,
    pub to: i64,
}

impl Window {
    /// The hours between two times, in either order.
    pub fn new(a: i64, b: i64) -> Window {
        Window { from: a.min(b), to: a.max(b) }
    }

    /// The condition on the interval `i` of a row that it overlaps the hours.
    fn condition(self) -> String {
        format!("i.end_time > {} AND i.start_time < {}", time(self.from), time(self.to))
    }
}

/// The time `secs` (seconds since 1970, UTC) as SQL Server reads it whatever its language and
/// date format: `CAST('2026-12-18T14:00:00+00:00' AS datetimeoffset)`.
fn time(secs: i64) -> String {
    let (days, of_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(i128::from(days));
    let (h, min, s) = (of_day / 3600, of_day / 60 % 60, of_day % 60);
    format!("CAST('{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}+00:00' AS datetimeoffset)")
}

/// What the page asks its parts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageAsk {
    /// How far back the chart goes, and the list where no hours are picked.
    pub span: Span,
    pub measure: Measure,
    /// The hours picked on the chart, which the list, the plans and the waits ask for.
    pub window: Option<Window>,
}

impl PageAsk {
    /// The range alone, without hours: what the chart and the history ask for.
    fn since(self) -> String {
        self.span.expression()
    }

    /// Which rows the list, the plans and the waits ask for: those of the range, and of the hours
    /// picked.
    fn when(self) -> String {
        let since = format!("i.end_time > {}", self.since());
        match self.window {
            Some(w) => format!("{since} AND {}", w.condition()),
            None => since,
        }
    }
}

/// How many hours one column of the page's chart takes over `span`, so that it has 25 to 31 of
/// them: `None` over a day or less, where a column is one of the store's intervals; 2 over two
/// days, 6 over a week and 24 over a month. Where the store's interval is longer, a column is an
/// interval all the same, as each interval falls into one column.
pub fn column_hours(span: Span) -> Option<u32> {
    let hours = span.n * if span.unit == Unit::Day { 24 } else { 1 };
    match hours {
        0..=24 => None,
        25..=48 => Some(2),
        49..=168 => Some(6),
        _ => Some(24),
    }
}

/// Where an interval's column starts, `hours` long, counted from midnight of 2000-01-01 UTC so
/// that a column of a day is a day.
fn column(hours: Option<u32>) -> String {
    match hours {
        None => "i.start_time".to_string(),
        Some(h) => {
            let start = "CAST('2000-01-01T00:00:00+00:00' AS datetimeoffset)";
            format!("DATEADD(hour, DATEDIFF(hour, {start}, i.start_time) / {h} * {h}, {start})")
        }
    }
}

/// The page's chart: the eight queries with the most of the measure over the range, and all
/// others, stacked column by column. The hours picked are shaded on it, not asked for.
pub fn load_text(db: &str, server: Server, ask: PageAsk) -> String {
    let m = ask.measure;
    let also = if m == Measure::Waits { " AND rs.wait_category_desc <> 'Parallelism'" } else { "" };
    let since = ask.since();
    let column = column(column_hours(ask.span));
    let with = [
        ("column", column.as_str()),
        ("amount", m.load_amount()),
        ("y", m.load_column()),
        ("stats", m.stats()),
        ("since", since.as_str()),
        ("also", also),
        ("title", m.load_title()),
    ];
    fill(texts::PAGE_LOAD, db, server, &with)
}

/// The most queries the page's list has ([`list_text`]): with fewer in it, it has every query of
/// its hours but those it leaves out (the server's own, and those that read a Query Store).
pub const LIST_MOST: usize = 50;

/// The page's list: the [`LIST_MOST`] queries with the most of the measure in the hours picked (in the
/// range, where none are), the measure first with its share of all, then the runs, its average
/// per run, the longest run, how many plans and timeouts, the procedure and the text.
pub fn list_text(db: &str, server: Server, ask: PageAsk) -> String {
    let when = ask.when();
    let share = |total: &str| format!("CAST(100 * {total} / NULLIF(SUM({total}) OVER (), 0) AS decimal(5, 1)) AS percent_of_all");
    let (first, order) = match ask.measure {
        Measure::Duration => (
            format!("CAST(s.total_ms AS decimal(18, 1)) AS total_ms, {}, s.runs, CAST(s.total_ms / s.runs AS decimal(18, 2)) AS avg_ms", share("s.total_ms")),
            "s.total_ms",
        ),
        Measure::Cpu => (
            format!("CAST(s.cpu_ms AS decimal(18, 1)) AS cpu_ms, {}, s.runs, CAST(s.cpu_ms / s.runs AS decimal(18, 2)) AS avg_cpu_ms", share("s.cpu_ms")),
            "s.cpu_ms",
        ),
        Measure::Reads => {
            (format!("CAST(s.pages AS bigint) AS pages_read, {}, s.runs, CAST(s.pages / s.runs AS decimal(18, 1)) AS avg_pages", share("s.pages")), "s.pages")
        }
        Measure::Waits => (
            format!("CAST(w.wait_ms AS decimal(18, 1)) AS wait_ms, {}, s.runs, CAST(w.wait_ms / s.runs AS decimal(18, 2)) AS avg_wait_ms", share("w.wait_ms")),
            "w.wait_ms",
        ),
    };
    // The waits' own statement is filled first, so that what an older server lacks goes from it
    // too: what is put into a template stays as it is.
    let (waits, join) = match ask.measure {
        Measure::Waits => (fill(texts::PAGE_LIST_WAITS, db, server, &[("when", &when)]), "\nJOIN w ON w.query_id = s.query_id"),
        _ => (String::new(), ""),
    };
    let with = [("when", when.as_str()), ("first", first.as_str()), ("order", order), ("waits", waits.as_str()), ("waits join", join)];
    fill(texts::PAGE_LIST, db, server, &with)
}

/// The page's history of query `query`: the measure's average per run over the range, a line
/// per plan.
pub fn history_text(db: &str, query: i64, server: Server, ask: PageAsk) -> String {
    let since = ask.since();
    let number = query.to_string();
    if ask.measure == Measure::Waits {
        return fill(texts::PAGE_HISTORY_WAITS, db, server, &[("since", &since), ("query", &number)]);
    }
    let (amount, title) = match ask.measure {
        Measure::Duration => ("SUM(rs.avg_duration * rs.count_executions) / 1000", "Average duration by plan, ms"),
        Measure::Cpu => ("SUM(rs.avg_cpu_time * rs.count_executions) / 1000", "Average CPU by plan, ms"),
        _ => ("SUM(rs.avg_logical_io_reads * rs.count_executions)", "Average pages read by plan"),
    };
    let with = [("since", since.as_str()), ("query", number.as_str()), ("amount", amount), ("y", ask.measure.history_column()), ("title", title)];
    fill(texts::PAGE_HISTORY, db, server, &with)
}

/// What query `query` waited for in the hours picked (in the range, where none are), by
/// category, all threads together.
pub fn waits_text(db: &str, query: i64, server: Server, ask: PageAsk) -> String {
    let when = ask.when();
    fill(texts::PAGE_WAITS, db, server, &[("when", &when), ("query", &query.to_string())])
}

/// The plans of query `query`: how often each ran in the hours picked (in the range, where none
/// are), the measure's average per run and its largest run there, and `avg_ever`, its average over
/// all that the store keeps. Every plan with runs is in it, as the one to go back to may have run
/// only before: with 0 `runs`, no average and no largest run where none were in the hours. Those
/// that ran come first, the lowest average before the others; then the rest by `avg_ever`. By
/// another measure than duration they also have `avg_ms` and `avg_ms_ever`, how long a run took: a
/// plan that saves CPU can be the slower one.
pub fn plans_text(db: &str, query: i64, server: Server, ask: PageAsk) -> String {
    let (when, number) = (ask.when(), query.to_string());
    // What a row of the view has of the measure, whose times are microseconds, and its largest run.
    let (of_row, largest) = match ask.measure {
        Measure::Duration => ("rs.avg_duration * rs.count_executions / 1000", "rs.max_duration / 1000.0"),
        Measure::Cpu => ("rs.avg_cpu_time * rs.count_executions / 1000", "rs.max_cpu_time / 1000.0"),
        Measure::Reads => ("rs.avg_logical_io_reads * rs.count_executions", "rs.max_logical_io_reads"),
        // They are in a view of their own, which has no total of a single run.
        Measure::Waits => ("", ""),
    };
    let (average, most) = if ask.measure.is_time() { ("decimal(18, 2)", "decimal(18, 1)") } else { ("decimal(18, 1)", "bigint") };
    let (mut sums, max) = match ask.measure.max_column() {
        Some(column) => (
            format!("\n           SUM(h.asked * {of_row}) AS amount, MAX(h.asked * {largest}) AS largest,\n           SUM({of_row}) AS amount_ever,"),
            format!(" CAST(CASE WHEN r.runs > 0 THEN r.largest END AS {most}) AS {column},"),
        ),
        None => (String::new(), String::new()),
    };
    let mut took = "";
    if ask.measure != Measure::Duration {
        let of_row = "rs.avg_duration * rs.count_executions / 1000";
        sums.push_str(&format!("\n           SUM(h.asked * {of_row}) AS took, SUM({of_row}) AS took_ever,"));
        took = "\n       CAST(r.took / NULLIF(r.runs, 0) AS decimal(18, 2)) AS avg_ms, CAST(r.took_ever / r.runs_ever AS decimal(18, 2)) AS avg_ms_ever,";
    }
    // What is put into a template stays as it is, so the pieces with a view's name or a line
    // about replicas are filled first.
    let (waits, join, amount, ever) = match ask.measure {
        Measure::Waits => (
            fill(texts::PAGE_PLANS_WAITS, db, server, &[("query", &number)]),
            fill(texts::PAGE_PLANS_WAITS_JOIN, db, server, &[]),
            "COALESCE(w.wait_ms, 0)",
            "COALESCE(w.wait_ms_ever, 0)",
        ),
        _ => (String::new(), String::new(), "r.amount", "r.amount_ever"),
    };
    let forced = if server.replicas_apart() { fill(texts::PAGE_PLANS_FORCED_BY_REPLICA, db, server, &[]) } else { "p.is_forced_plan".to_string() };
    let with = [
        ("when", when.as_str()),
        ("query", number.as_str()),
        ("sums", sums.as_str()),
        ("waits", waits.as_str()),
        ("waits join", join.as_str()),
        ("amount", amount),
        ("ever", ever),
        ("average", average),
        ("y", ask.measure.history_column()),
        ("max", max.as_str()),
        ("took", took),
        ("forced", forced.as_str()),
    ];
    fill(texts::PAGE_PLANS, db, server, &with)
}

/// What a wait category of the store means, and where to look next, in a line.
pub fn wait_guide(category: &str) -> Option<&'static str> {
    let line = match category {
        "CPU" => "waited for a CPU: the server's processors were busy with other work",
        "Worker Thread" => "waited for a thread to run on: the server had more requests at once than threads",
        "Lock" => "waited for another session's transaction. Who shows who holds it",
        "Latch" => "waited for the server's own structures in memory",
        "Buffer Latch" => "waited for a page in memory that others were changing, often many inserts at one end of an index",
        "Buffer IO" => "read pages from disk that were not in memory: a missing index, a scan, or too little memory",
        "Compilation" => "waited for memory to compile its plan",
        "SQL CLR" => "ran .NET code inside the server",
        "Mirroring" => "waited for database mirroring",
        "Transaction" => "waited on a transaction's own bookkeeping, or on a distributed transaction",
        "Idle" => "a thread had nothing to do",
        "Preemptive" => "called out of the server: the operating system, a linked server, an extended procedure",
        "Service Broker" => "waited for Service Broker",
        "Tran Log IO" => "waited for its changes to be written to the log on disk",
        "Network IO" => "waited for the client to take its rows: the client reads slowly, or one row at a time",
        "Parallelism" => "the threads of a parallel plan waited for each other",
        "Memory" => "waited for memory to run in, as a large sort or hash asks for",
        "User Wait" => "waited because it was told to (WAITFOR)",
        "Tracing" => "waited for a trace or an event session",
        "Full Text Search" => "waited for full-text search",
        "Other Disk IO" => "waited for the disk other than to read pages: a backup, a file growing",
        "Replication" => "waited for replication",
        "Log Rate Governor" => "waited because the log is written as fast as the service tier allows",
        "Unknown" => "waited for something the server puts in no category",
        _ => return None,
    };
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::Engine;
    use crate::query;
    use crate::query_store::{InText, Named, Replica, range_of, reads};
    use crate::result::chart::Render;
    use crate::sql::{Dialect, batches};

    fn new() -> Server {
        Server::new(16, 3)
    }

    const OLD: Server = Server { major: 13, azure: false, current: false, sees_waiting: true, replica: Replica::Alone };

    fn ask(span: Span, measure: Measure, window: Option<Window>) -> PageAsk {
        PageAsk { span, measure, window }
    }

    const DAY: Span = Span { n: 24, unit: Unit::Hour };

    /// 2026-12-18 14:00 and 15:00 UTC.
    const WINDOW: Window = Window { from: 1_797_552_000 + 14 * 3600, to: 1_797_552_000 + 15 * 3600 };

    /// Every text of the page, for every range, measure and window, on a new and an old server.
    fn every_text(db: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for server in [new(), OLD, Server::new(12, 5), Server { replica: Replica::Primary, ..new() }] {
            for span in crate::query_store::OFFERED {
                for measure in Measure::ALL.into_iter().filter(|m| m.refused(server).is_none()) {
                    for window in [None, Some(WINDOW)] {
                        let a = ask(span, measure, window);
                        let name = format!("{server:?} {a:?}");
                        out.push((format!("load {name}"), load_text(db, server, a)));
                        out.push((format!("list {name}"), list_text(db, server, a)));
                        out.push((format!("history {name}"), history_text(db, 42, server, a)));
                        out.push((format!("waits {name}"), waits_text(db, 42, server, a)));
                        out.push((format!("plans {name}"), plans_text(db, 42, server, a)));
                    }
                }
            }
        }
        out
    }

    /// Each is one statement that only reads, of the database named, whatever its name; the
    /// charts' hints parse.
    #[test]
    fn each_text_is_one_plain_read_of_the_database_named() {
        for db in ["shop", "my ]shop's {query} Ä"] {
            for (title, sql) in every_text(db) {
                assert!(query::is_plain_read(Engine::Mssql, &sql), "{title}: {sql}");
                assert_eq!(query::outline(Engine::Mssql, &sql).count, 1, "{title}: {sql}");
                assert_eq!(batches(Dialect::Mssql, &sql).len(), 1, "{title}");
                assert_eq!(reads(&sql), Some(Named::Database(db.to_string())), "{title}: {sql}");
                assert_eq!(sql.matches('{').count(), sql.matches("{query} Ä").count(), "{title}: {sql}");
                if !title.starts_with("list") && !title.starts_with("plans") {
                    let render = Render::from_sql(Engine::Mssql, &sql).unwrap_or_else(|| panic!("{title}: no hint in {sql}"));
                    assert!(render.title.is_some(), "{title}");
                }
            }
        }
    }

    /// Without hours picked the range stands as the presets write it, so it can be picked anew
    /// once opened as a query; with them it is the query's own.
    #[test]
    fn the_range_and_the_hours_stand_in_the_text() {
        let span = Span { n: 7, unit: Unit::Day };
        let plain = list_text("shop", new(), ask(span, Measure::Duration, None));
        assert_eq!(range_of(&plain), Some(InText::Last(span)));
        let picked = list_text("shop", new(), ask(span, Measure::Duration, Some(WINDOW)));
        assert!(
            picked.contains(
                "i.end_time > CAST('2026-12-18T14:00:00+00:00' AS datetimeoffset) AND i.start_time < CAST('2026-12-18T15:00:00+00:00' AS datetimeoffset)"
            ),
            "{picked}"
        );
        assert_eq!(range_of(&picked), Some(InText::Own));
        // The chart shows the whole range, with the hours shaded on it.
        assert_eq!(load_text("shop", new(), ask(span, Measure::Duration, Some(WINDOW))), load_text("shop", new(), ask(span, Measure::Duration, None)));
        assert_eq!(range_of(&history_text("shop", 7, new(), ask(span, Measure::Cpu, Some(WINDOW)))), Some(InText::Last(span)));
        assert_eq!(Window::new(5, 2), Window { from: 2, to: 5 });
        assert_eq!(time(-1), "CAST('1969-12-31T23:59:59+00:00' AS datetimeoffset)");
    }

    /// A column is an interval over a day, and longer over longer ranges, so the chart has 25 to
    /// 31 of them.
    #[test]
    fn the_chart_s_columns_by_range() {
        let hours: Vec<Option<u32>> = crate::query_store::OFFERED.iter().map(|s| column_hours(*s)).collect();
        assert_eq!(hours, [None, None, Some(2), Some(6), Some(24)]);
        let week = load_text("shop", new(), ask(Span { n: 7, unit: Unit::Day }, Measure::Duration, None));
        assert!(week.contains("DATEADD(hour, DATEDIFF(hour, CAST('2000-01-01T00:00:00+00:00' AS datetimeoffset), i.start_time) / 6 * 6,"), "{week}");
        assert!(load_text("shop", new(), ask(DAY, Measure::Duration, None)).contains("SELECT i.start_time AS start_time"));
    }

    /// The measure is what the chart stacks, what the list is ordered by and shows first, and
    /// what the history averages; the waits come from their own view.
    #[test]
    fn the_measure_is_what_is_counted() {
        for m in Measure::ALL {
            let list = list_text("shop", new(), ask(DAY, m, None));
            let first = list.lines().find(|l| l.starts_with(&format!("SELECT TOP ({LIST_MOST}) s.query_id"))).unwrap();
            assert!(first.contains(&format!("AS {},", m.list_column())), "{m:?}: {first}");
            let history = history_text("shop", 7, new(), ask(DAY, m, None));
            assert!(history.contains(&format!("AS {}", m.history_column())), "{m:?}: {history}");
            let load = load_text("shop", new(), ask(DAY, m, None));
            assert_eq!(load.contains("query_store_wait_stats"), m == Measure::Waits, "{m:?}");
            assert_eq!(list.contains("query_store_wait_stats"), m == Measure::Waits, "{m:?}");
        }
        assert!(list_text("shop", new(), ask(DAY, Measure::Cpu, None)).ends_with("ORDER BY s.cpu_ms DESC"));
        // The waits are measured from 2017.
        assert_eq!(Measure::Waits.refused(OLD), Some("needs SQL Server 2017 or later"));
        assert_eq!(Measure::Waits.refused(new()), None);
        // An older server has no variants: the waits' own statement loses them too.
        let old = list_text("shop", Server { major: 14, ..OLD }, ask(DAY, Measure::Waits, None));
        assert!(!old.contains("variant"), "{old}");
    }

    const IN_A_GROUP: Server = Server { major: 16, azure: false, current: false, sees_waiting: true, replica: Replica::Primary };

    /// The names of the columns of a text's result: of the last SELECT that starts a line.
    fn columns(sql: &str) -> Vec<String> {
        let at = sql.rfind("\nSELECT ").expect("a SELECT of its own") + "\nSELECT ".len();
        let list = &sql[at..at + sql[at..].find("\nFROM ").expect("its FROM")];
        let (mut depth, mut from, mut items) = (0, 0, Vec::new());
        for (i, c) in list.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    items.push(&list[from..i]);
                    from = i + 1;
                }
                _ => {}
            }
        }
        items.push(&list[from..]);
        items.iter().map(|item| item.trim().rsplit([' ', '.']).next().unwrap_or_default().to_string()).collect()
    }

    /// The plans have the measure's columns, a replica's only where replicas are told apart, and
    /// the XML last; the largest run only where the store has it.
    #[test]
    fn the_plans_have_the_measure_s_columns() {
        for server in [new(), OLD, IN_A_GROUP] {
            for m in Measure::ALL.into_iter().filter(|m| m.refused(server).is_none()) {
                let mut want = vec!["query_id", "plan_id"];
                want.extend(server.replicas_apart().then_some("replica"));
                want.extend(["runs", m.history_column()]);
                want.extend(m.max_column());
                want.push("avg_ever");
                if m != Measure::Duration {
                    want.extend(["avg_ms", "avg_ms_ever"]);
                }
                want.extend(["forced", "parallel", "first_run", "last_run", "query_plan"]);
                let sql = plans_text("shop", 7, server, ask(DAY, m, Some(WINDOW)));
                assert_eq!(columns(&sql), want, "{server:?} {m:?}: {sql}");
                assert!(sql.ends_with(&format!("\nORDER BY CASE WHEN r.runs > 0 THEN 0 ELSE 1 END, {}, avg_ever, p.plan_id", m.history_column())), "{sql}");
                assert_eq!(sql.contains("query_store_wait_stats"), m == Measure::Waits, "{m:?}");
                assert_eq!(sql.matches('(').count(), sql.matches(')').count(), "{sql}");
                assert_eq!(sql.contains("variant"), server.has_variants(), "{sql}");
                assert_eq!(sql.contains("replica"), server.replicas_apart(), "{sql}");
            }
        }
        // Each replica's waits are its own.
        let waits = plans_text("shop", 7, IN_A_GROUP, ask(DAY, Measure::Waits, None));
        assert!(waits.contains("\n           AND w.replica_group_id = r.replica_group_id\n"), "{waits}");
        let max: Vec<Option<&str>> = Measure::ALL.iter().map(|m| m.max_column()).collect();
        assert_eq!(max, [Some("max_ms"), Some("max_cpu_ms"), Some("max_pages"), None]);
        assert_eq!(Measure::ALL.map(Measure::is_time), [true, true, false, true]);
    }

    /// The plans count the hours the list and the waits count, and leave none of the query's out:
    /// the hours stand in no WHERE, only beside each interval. The range can be picked anew.
    #[test]
    fn the_plans_ask_for_the_hours_of_the_list() {
        for m in Measure::ALL {
            for window in [None, Some(WINDOW)] {
                let a = ask(DAY, m, window);
                let (plans, when) = (plans_text("shop", 7, new(), a), a.when());
                for sql in [list_text("shop", new(), a), waits_text("shop", 7, new(), a)] {
                    assert!(sql.contains(&format!("WHERE {when}")), "{m:?}: {sql}");
                }
                assert!(plans.contains(&format!("CASE WHEN {when} THEN 1 ELSE 0 END AS asked")), "{m:?}: {plans}");
                assert_eq!(plans.matches(&when).count(), 1, "{m:?}: {plans}");
                assert_eq!(range_of(&plans), Some(if window.is_some() { InText::Own } else { InText::Last(DAY) }), "{m:?}: {plans}");
            }
        }
    }

    /// The list says what marks a row: its plans and its timeouts; the replicas' share where they
    /// are told apart.
    #[test]
    fn the_list_has_the_marks() {
        let list = list_text("shop", new(), ask(DAY, Measure::Duration, None));
        for column in ["s.plans", "s.timeouts", "AS max_ms", "AS module", "t.query_sql_text"] {
            assert!(list.contains(column), "{column}: {list}");
        }
        assert!(!list.contains("secondaries"));
        let group = list_text("shop", Server { replica: Replica::Primary, ..new() }, ask(DAY, Measure::Duration, None));
        assert!(group.contains("percent_on_secondaries"));
    }

    #[test]
    fn each_wait_category_has_a_line() {
        for c in [
            "Unknown", "CPU", "Worker Thread", "Lock", "Latch", "Buffer Latch", "Buffer IO", "Compilation", "SQL CLR", "Mirroring", "Transaction", "Idle",
            "Preemptive", "Service Broker", "Tran Log IO", "Network IO", "Parallelism", "Memory", "User Wait", "Tracing", "Full Text Search", "Other Disk IO",
            "Replication", "Log Rate Governor",
        ] {
            assert!(wait_guide(c).is_some(), "{c}");
        }
        assert_eq!(wait_guide("Something new"), None);
    }
}

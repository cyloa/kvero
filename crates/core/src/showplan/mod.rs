//! SQL Server's showplan XML read into its statements and the steps of each plan, for people to
//! read (the cell viewer's plan, PLAN-QUERY-STORE section 6) and, cut down to an allow-list, for
//! MCP's `explain` (the engine's `plan.rs`). A plan comes as XML from Query Store
//! (`sys.query_store_plan.query_plan`), from `SET SHOWPLAN_XML` and from `SET STATISTICS XML`,
//! which adds what each step did when it ran.
//!
//! What is read: each statement with its text, cost, rows, parallelism, memory, parameters,
//! missing indexes and warnings; each step (a `RelOp`) with its operators, what it reads, its
//! estimated rows and cost, what it did when it ran, the seek, filter, join keys, order and
//! grouping, and its warnings. Names are written short: `orders.amount` for
//! `[shop].[dbo].[orders].[amount]`, with brackets only where a name needs them. Everything else
//! a plan holds (output lists, statistics, set options, hashes) is left out.
//!
//! Any cell may hold text that begins as a plan does and goes on as it likes, and one of 1 MB is
//! read while the window waits. So the reading takes time in proportion to the text, whatever it
//! holds.

mod tags;

use std::collections::{HashMap, HashSet};

use tags::{Tag, tags};

/// The XML of a plan: its statements, in order. A statement inside an `IF` is one of them too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub statements: Vec<Statement>,
}

/// One statement of a plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Statement {
    /// What the server calls it: `SELECT`, `UPDATE`, `COND WITH QUERY`, `ASSIGN`.
    pub kind: String,
    pub text: Option<String>,
    /// The estimated cost of all of it, in the optimizer's units.
    pub cost: Option<f64>,
    /// The rows it is estimated to return.
    pub rows: Option<f64>,
    /// `TRIVIAL` or `FULL`.
    pub level: Option<String>,
    /// Why the optimizer stopped looking for a better plan, where that was not because it found
    /// a good enough one: `TimeOut`, `MemoryLimitExceeded`.
    pub stopped_early: Option<String>,
    /// The threads a parallel plan ran on, where it says (an actual plan).
    pub threads: Option<u32>,
    /// Why the plan is not parallel, in words.
    pub serial_because: Option<String>,
    pub compile_ms: Option<u64>,
    pub memory: Memory,
    /// What it took when it ran (an actual plan): elapsed and CPU milliseconds.
    pub ran: Option<Ran>,
    /// What it waited for when it ran, longest first.
    pub waits: Vec<Wait>,
    pub parameters: Vec<Parameter>,
    pub missing: Vec<MissingIndex>,
    /// The plan's warnings, in words.
    pub warnings: Vec<String>,
    /// The steps, depth first: each before the steps it reads from.
    pub steps: Vec<Step>,
}

/// The memory a plan wants and, in an actual plan, got and used, in KB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    pub desired_kb: Option<u64>,
    pub granted_kb: Option<u64>,
    pub used_kb: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    pub elapsed_ms: u64,
    pub cpu_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wait {
    pub kind: String,
    pub ms: u64,
}

/// A parameter of the statement: its type and the value the plan was made for, and in an actual
/// plan the value it ran with. The values are written as the server writes them: `(17)`,
/// `N'c17'`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parameter {
    pub name: String,
    pub data_type: Option<String>,
    pub compiled: Option<String>,
    pub runtime: Option<String>,
}

/// An index the optimizer would have used, with how much of the statement's cost it would save,
/// in percent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MissingIndex {
    pub impact: Option<f64>,
    /// The table, as `schema.table`.
    pub table: String,
    /// The key's columns: those compared for equality first, then the others.
    pub equality: Vec<String>,
    pub inequality: Vec<String>,
    pub include: Vec<String>,
}

/// One step of a plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    /// How deep it is: the statement's last step is 0, the steps it reads from 1.
    pub depth: u32,
    /// `Nested Loops`, `Index Seek`, as the server writes them.
    pub physical: String,
    /// `Inner Join`, `Aggregate`: what it does, which can be more than its physical operator says.
    pub logical: String,
    /// A seek on the clustered index for the rest of a row: what tools call a key lookup.
    pub lookup: bool,
    /// Runs in batch mode, many rows at a time.
    pub batch: bool,
    /// The table and index it reads or writes.
    pub object: Option<Object>,
    /// The rows it is estimated to give each time it runs.
    pub rows: Option<f64>,
    /// How often it is estimated to run: once, or once for each row of the step that drives it.
    pub executions: f64,
    /// The rows it is estimated to read each time, where it reads more than it gives.
    pub rows_read: Option<f64>,
    /// The estimated cost of this step and the steps it reads from.
    pub subtree_cost: Option<f64>,
    /// The estimated cost of this step alone.
    pub own_cost: Option<f64>,
    /// What it did when it ran (an actual plan).
    pub actual: Option<Actual>,
    /// What it seeks, filters, joins on, orders and groups by, in the order the server writes
    /// them.
    pub details: Vec<Detail>,
    /// Its warnings, in words.
    pub warnings: Vec<String>,
}

impl Step {
    /// The rows it is estimated to give in all its runs, as an actual plan counts them.
    pub fn all_rows(&self) -> Option<f64> {
        self.rows.map(|r| r * self.executions)
    }
}

/// A table or index, its names without brackets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Object {
    pub database: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub index: Option<String>,
    pub alias: Option<String>,
}

impl Object {
    /// As it is shown: `dbo.orders.ix_customer`, each name in brackets where it needs them; the
    /// database is left out, as a plan reads its own but for a temporary table.
    pub fn shown(&self) -> String {
        [&self.schema, &self.table, &self.index].into_iter().flatten().map(|n| short_name(&format!("[{}]", n.replace(']', "]]")))).collect::<Vec<_>>().join(".")
    }

    /// The alias it is read by, where it is not the table's own name.
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref().filter(|a| Some(*a) != self.table.as_deref())
    }
}

/// What a step did when it ran, added over its threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Actual {
    pub rows: u64,
    pub executions: u64,
    pub rows_read: Option<u64>,
    /// The longest of its threads, the steps it reads from included in row mode.
    pub elapsed_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailKind {
    /// The keys of a seek.
    Seek,
    /// A condition each row is tested with.
    Where,
    /// A join's condition beyond its keys.
    Residual,
    /// The columns a hash or merge join matches.
    On,
    OrderBy,
    GroupBy,
    Top,
    /// The columns an update sets.
    Set,
}

impl DetailKind {
    /// The word it is shown with.
    pub fn word(self) -> &'static str {
        match self {
            DetailKind::Seek => "seek",
            DetailKind::Where => "where",
            DetailKind::Residual => "residual",
            DetailKind::On => "on",
            DetailKind::OrderBy => "order by",
            DetailKind::GroupBy => "group by",
            DetailKind::Top => "top",
            DetailKind::Set => "set",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    pub kind: DetailKind,
    pub text: String,
}

impl Plan {
    /// The plan in `xml`, if it is a showplan: `None` for any other text.
    pub fn read(xml: &str) -> Option<Plan> {
        if !is_showplan(xml) {
            return None;
        }
        let mut r = Reader::default();
        for t in tags(xml) {
            if t.closing {
                r.close(t.name);
            } else {
                r.open(&t);
                if t.empty {
                    r.ended(t.name, r.path.len());
                } else {
                    r.path.push(t.name);
                    *r.names.entry(t.name).or_default() += 1;
                }
            }
        }
        let mut plan = Plan { statements: r.statements };
        for s in &mut plan.statements {
            own_costs(&mut s.steps);
            s.waits.sort_by_key(|w| std::cmp::Reverse(w.ms));
            once(&mut s.warnings);
            s.steps.iter_mut().for_each(|p| once(&mut p.warnings));
        }
        Some(plan)
    }

    /// Whether it says what its steps did when they ran.
    pub fn is_actual(&self) -> bool {
        self.statements.iter().any(|s| s.ran.is_some() || s.steps.iter().any(|p| p.actual.is_some()))
    }
}

/// Whether `text` is a showplan: its first element is `ShowPlanXML`. Only its start is read.
pub fn is_showplan(text: &str) -> bool {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            let Some(end) = after.find("?>") else { return false };
            rest = after[end + 2..].trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else { return false };
            rest = after[end + 3..].trim_start();
        } else {
            break;
        }
    }
    rest.strip_prefix("<ShowPlanXML").is_some_and(|r| r.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/'))
}

/// Each step's own cost is its subtree's less its immediate children's. Subtract each child
/// from its parent as we visit it, so even a long chain takes one pass. Rounding can put
/// the difference below zero.
fn own_costs(steps: &mut [Step]) {
    let mut parents: Vec<usize> = Vec::new();
    for i in 0..steps.len() {
        parents.truncate(steps[i].depth as usize);
        steps[i].own_cost = steps[i].subtree_cost.map(|cost| cost.max(0.0));
        if let (Some(&parent), Some(cost)) = (parents.last(), steps[i].subtree_cost)
            && let Some(own) = &mut steps[parent].own_cost
        {
            *own = (*own - cost).max(0.0);
        }
        parents.push(i);
    }
}

/// Leaves each warning where it stands first, once: a plan repeats one per thread or operator.
fn once(warnings: &mut Vec<String>) {
    if warnings.len() > 1 {
        let mut seen = HashSet::with_capacity(warnings.len());
        warnings.retain(|w| seen.insert(w.clone()));
    }
}

/// Where a warning goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Statement,
    Step,
}

/// A seek's keys as they are read: the comparisons of each `SeekPredicateNew`, and of the range
/// being read, its kind, columns and values.
#[derive(Default)]
struct Seek {
    /// One text per `SeekPredicateNew`, joined by OR at the end.
    alternatives: Vec<String>,
    /// The comparisons of the one being read, joined by AND.
    parts: Vec<String>,
    scan: Option<String>,
    columns: Vec<String>,
    values: Vec<String>,
}

/// The keys of a hash or merge join, each side's columns in order.
#[derive(Default)]
struct Keys {
    left: Vec<String>,
    right: Vec<String>,
}

#[derive(Default)]
struct Reader<'a> {
    statements: Vec<Statement>,
    /// The names of the elements open around the tag being read.
    path: Vec<&'a str>,
    /// How many elements of each name `path` holds, so that a closing tag without one is known
    /// without a look through all of it.
    names: HashMap<&'a str, usize>,
    /// The statements open, and where in `path` each is.
    open_statements: Vec<(usize, usize)>,
    /// The steps open, innermost last: the statement, the step and where in `path` it is.
    open_steps: Vec<(usize, usize, usize)>,
    /// The steps that have an order or a grouping, and where among their details it is.
    order_by: Lists,
    group_by: Lists,
    /// The warnings element open, and whose it is.
    warnings: Option<(Owner, usize)>,
    /// The columns of a `ColumnsWithNoStatistics` being read.
    no_statistics: Vec<String>,
    seek: Option<(Seek, usize)>,
    /// The keys of the innermost step's join, and where in `path` its operator element is. They
    /// come before the step's inputs, which may be joins with keys of their own.
    keys: Option<(Keys, usize)>,
    /// A detail whose expression is the first scalar operator inside it.
    detail: Option<(DetailKind, usize)>,
    /// An `OrderByColumn` being read: whether it ascends.
    ascending: Option<bool>,
    /// The `ColumnGroup` of a missing index being read: `EQUALITY`, `INEQUALITY` or `INCLUDE`.
    usage: Option<String>,
}

impl<'a> Reader<'a> {
    fn parent(&self) -> &'a str {
        self.path.last().copied().unwrap_or("")
    }

    fn statement(&mut self) -> Option<&mut Statement> {
        let &(s, _) = self.open_statements.last()?;
        self.statements.get_mut(s)
    }

    /// The step innermost around the tag being read, and how many elements lie between it and
    /// the tag: 0 for a tag right inside the step.
    fn step(&mut self) -> Option<(&mut Step, usize)> {
        let &(s, p, at) = self.open_steps.last()?;
        let below = self.path.len() - at - 1;
        Some((self.statements.get_mut(s)?.steps.get_mut(p)?, below))
    }

    fn open(&mut self, t: &Tag<'_>) {
        let name = t.name;
        match name {
            "StmtSimple" | "StmtCond" | "StmtCursor" | "StmtReceive" | "StmtUseDb" => {
                let kind = t.attr("StatementType").map_or_else(|| statement_kind(name), str::to_string);
                self.statements.push(Statement {
                    kind,
                    text: t.attr("StatementText").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
                    cost: t.number("StatementSubTreeCost"),
                    rows: t.number("StatementEstRows"),
                    level: t.attr("StatementOptmLevel").map(str::to_string),
                    stopped_early: t.attr("StatementOptmEarlyAbortReason").filter(|r| *r != "GoodEnoughPlanFound").map(str::to_string),
                    ..Statement::default()
                });
                self.open_statements.push((self.statements.len() - 1, self.path.len()));
                return;
            }
            "RelOp" => return self.open_step(t),
            _ => {}
        }
        let parent = self.parent();
        // What belongs to the statement: the plan's own elements.
        if name == "QueryPlan" {
            if let Some(s) = self.statement() {
                s.threads = t.count("DegreeOfParallelism").filter(|&n| n > 1).map(|n| n as u32);
                s.serial_because = t.attr("NonParallelPlanReason").map(serial_reason);
                s.compile_ms = t.count("CompileTime");
                s.memory.granted_kb = t.count("MemoryGrant").filter(|&kb| kb > 0);
            }
            return;
        }
        if parent == "QueryPlan" {
            match name {
                "MemoryGrantInfo" => {
                    if let Some(s) = self.statement() {
                        // Actual plans give the desired grant for the chosen degree of parallelism.
                        s.memory.desired_kb = t.count("DesiredMemory").or_else(|| t.count("SerialDesiredMemory")).filter(|&kb| kb > 0);
                        s.memory.granted_kb = t.count("GrantedMemory").filter(|&kb| kb > 0).or(s.memory.granted_kb);
                        s.memory.used_kb = t.count("MaxUsedMemory").filter(|&kb| kb > 0);
                    }
                }
                "QueryTimeStats" => {
                    if let Some(s) = self.statement() {
                        s.ran = Some(Ran { elapsed_ms: t.count("ElapsedTime").unwrap_or(0), cpu_ms: t.count("CpuTime").unwrap_or(0) });
                    }
                }
                "Warnings" => {
                    self.warnings = Some((Owner::Statement, self.path.len()));
                    self.flag_warnings(t, Owner::Statement);
                }
                _ => {}
            }
            return;
        }
        match (parent, name) {
            ("WaitStats", "Wait") => {
                if let (Some(kind), Some(s)) = (t.attr("WaitType").map(str::to_string), self.statement()) {
                    s.waits.push(Wait { kind, ms: t.count("WaitTimeMs").unwrap_or(0) });
                }
                return;
            }
            ("ParameterList", "ColumnReference") => {
                if let (Some(name), Some(s)) = (t.attr("Column").map(str::to_string), self.statement()) {
                    s.parameters.push(Parameter {
                        name,
                        data_type: t.attr("ParameterDataType").map(str::to_string),
                        compiled: t.attr("ParameterCompiledValue").map(str::to_string),
                        runtime: t.attr("ParameterRuntimeValue").map(str::to_string),
                    });
                }
                return;
            }
            ("MissingIndexes", "MissingIndexGroup") => {
                if let Some(s) = self.statement() {
                    s.missing.push(MissingIndex { impact: t.number("Impact"), ..MissingIndex::default() });
                }
                return;
            }
            ("MissingIndexGroup", "MissingIndex") => {
                let table = [t.attr("Schema"), t.attr("Table")].into_iter().flatten().map(short_name).collect::<Vec<_>>().join(".");
                if let Some(m) = self.statement().and_then(|s| s.missing.last_mut()) {
                    m.table = table;
                }
                return;
            }
            ("MissingIndex", "ColumnGroup") => {
                self.usage = t.attr("Usage").map(str::to_string);
                return;
            }
            ("ColumnGroup", "Column") => {
                let (usage, name) = (self.usage.clone(), t.attr("Name").map(short_name));
                if let (Some(name), Some(m)) = (name, self.statement().and_then(|s| s.missing.last_mut())) {
                    match usage.as_deref() {
                        Some("EQUALITY") => m.equality.push(name),
                        Some("INEQUALITY") => m.inequality.push(name),
                        _ => m.include.push(name),
                    }
                }
                return;
            }
            _ => {}
        }
        if parent == "Warnings" {
            if let Some((owner, _)) = self.warnings
                && let Some(w) = warning(t)
            {
                self.add_warning(owner, w);
            }
            return;
        }
        if parent == "ColumnsWithNoStatistics" && name == "ColumnReference" {
            self.no_statistics.push(column(t));
            return;
        }
        self.open_in_step(t, parent);
    }

    /// A tag inside a step, other than a step.
    fn open_in_step(&mut self, t: &Tag<'_>, parent: &str) {
        let name = t.name;
        let at = self.path.len();
        let Some(&(s, p, step_at)) = self.open_steps.last() else { return };
        let below = at - step_at - 1;
        let ascending = self.ascending;
        let Some(step) = self.statements.get_mut(s).and_then(|st| st.steps.get_mut(p)) else { return };
        match (below, name) {
            (0, "Warnings") => {
                self.warnings = Some((Owner::Step, at));
                self.flag_warnings(t, Owner::Step);
            }
            (_, "RunTimeCountersPerThread") if parent == "RunTimeInformation" && below == 1 => {
                let a = step.actual.get_or_insert_with(Actual::default);
                let executions = t.count("ActualExecutions");
                // A batch operator can fall back to row mode. Ignore idle parallel workers.
                if executions != Some(0)
                    && let Some(mode @ ("Row" | "Batch")) = t.attr("ActualExecutionMode")
                {
                    step.batch = mode == "Batch";
                }
                a.rows += t.count("ActualRows").unwrap_or(0);
                a.executions += executions.unwrap_or(0);
                if let Some(read) = t.count("ActualRowsRead") {
                    *a.rows_read.get_or_insert(0) += read;
                }
                if let Some(ms) = t.count("ActualElapsedms") {
                    a.elapsed_ms = Some(a.elapsed_ms.map_or(ms, |m| m.max(ms)));
                }
            }
            (_, "Object") => {
                if step.object.is_none() {
                    step.object = Some(Object {
                        database: t.attr("Database").map(unbracket),
                        schema: t.attr("Schema").map(unbracket),
                        table: t.attr("Table").map(unbracket),
                        index: t.attr("Index").map(unbracket),
                        alias: t.attr("Alias").map(unbracket),
                    });
                }
            }
            (0, "IndexScan") => step.lookup = t.yes("Lookup"),
            (1, "Predicate") => self.detail = Some((DetailKind::Where, at)),
            (1, "ProbeResidual" | "Residual") => self.detail = Some((DetailKind::Residual, at)),
            (1, "TopExpression") => self.detail = Some((DetailKind::Top, at)),
            (1, "SetPredicate") => self.detail = Some((DetailKind::Set, at)),
            (1, "SeekPredicates") => self.seek = Some((Seek::default(), at)),
            (1, "HashKeysBuild" | "HashKeysProbe" | "InnerSideJoinColumns" | "OuterSideJoinColumns") if self.keys.is_none() => {
                self.keys = Some((Keys::default(), at - 1));
            }
            (2, "OrderByColumn") if parent == "OrderBy" => self.ascending = Some(t.attr("Ascending").is_none_or(|a| a == "1" || a == "true")),
            (3, "ColumnReference") if parent == "OrderByColumn" => {
                let dir = if ascending == Some(false) { " DESC" } else { "" };
                let text = format!("{}{dir}", column(t));
                push_list(&mut self.order_by, (s, p), step, DetailKind::OrderBy, text);
            }
            (2, "ColumnReference") if parent == "GroupBy" => push_list(&mut self.group_by, (s, p), step, DetailKind::GroupBy, column(t)),
            (2, "ColumnReference") if matches!(parent, "HashKeysBuild" | "HashKeysProbe" | "InnerSideJoinColumns" | "OuterSideJoinColumns") => {
                let aggregate = step.logical.ends_with("Aggregate") || step.logical == "Flow Distinct";
                if aggregate && parent == "HashKeysBuild" {
                    push_list(&mut self.group_by, (s, p), step, DetailKind::GroupBy, column(t));
                } else if let Some((keys, _)) = self.keys.as_mut() {
                    let side = if matches!(parent, "HashKeysBuild" | "OuterSideJoinColumns") { &mut keys.left } else { &mut keys.right };
                    side.push(column(t));
                }
            }
            _ => {}
        }
        // The expression of a detail: the first scalar operator right inside it.
        if name == "ScalarOperator"
            && let Some((kind, d)) = self.detail
            && d + 1 == at
        {
            if let Some(s) = t.attr("ScalarString") {
                let text = readable(s);
                if let Some((step, _)) = self.step() {
                    step.details.push(Detail { kind, text });
                }
            }
            self.detail = None;
        }
        // A seek's parts.
        if let Some((seek, _)) = self.seek.as_mut() {
            match name {
                "Prefix" | "StartRange" | "EndRange" => {
                    seek.scan = t.attr("ScanType").map(str::to_string);
                    seek.columns.clear();
                    seek.values.clear();
                }
                "ColumnReference" if parent == "RangeColumns" => seek.columns.push(column(t)),
                "ScalarOperator" if parent == "RangeExpressions" => seek.values.push(t.attr("ScalarString").map(readable).unwrap_or_else(|| "?".into())),
                _ => {}
            }
        }
    }

    fn open_step(&mut self, t: &Tag<'_>) {
        // The step around this one has read all its keys.
        self.finish_keys();
        let Some(&(s, _)) = self.open_statements.last() else { return };
        let depth = match self.open_steps.last() {
            Some(&(st, p, _)) if st == s => self.statements[s].steps[p].depth + 1,
            _ => 0,
        };
        let step = Step {
            depth,
            physical: t.attr("PhysicalOp").unwrap_or("").to_string(),
            logical: t.attr("LogicalOp").unwrap_or("").to_string(),
            batch: t.attr("ActualExecutionMode").or(t.attr("EstimatedExecutionMode")) == Some("Batch"),
            rows: t.number("EstimateRows"),
            executions: 1.0 + t.number("EstimateRebinds").unwrap_or(0.0) + t.number("EstimateRewinds").unwrap_or(0.0),
            rows_read: t.number("EstimatedRowsRead"),
            subtree_cost: t.number("EstimatedTotalSubtreeCost"),
            ..Step::default()
        };
        let steps = &mut self.statements[s].steps;
        steps.push(step);
        self.open_steps.push((s, steps.len() - 1, self.path.len()));
    }

    /// Warnings written as attributes of a `Warnings` element.
    fn flag_warnings(&mut self, t: &Tag<'_>, owner: Owner) {
        for (key, value) in &t.attrs {
            if tags::says_yes(value) {
                let w = match *key {
                    "NoJoinPredicate" => "No join predicate: every row is joined with every row".to_string(),
                    "UnmatchedIndexes" => "A filtered index could not be used, as the statement has parameters".to_string(),
                    "SpatialGuess" => "The row estimate of a spatial index is a guess".to_string(),
                    "FullUpdateForOnlineIndexBuild" => "An online index build makes every update a full one".to_string(),
                    other => words(other),
                };
                self.add_warning(owner, w);
            }
        }
    }

    /// Adds a warning, which may be there already: [`once`] takes the repeated ones out at the
    /// end.
    fn add_warning(&mut self, owner: Owner, w: String) {
        let target = match owner {
            Owner::Statement => self.statement().map(|s| &mut s.warnings),
            Owner::Step => self.step().map(|(p, _)| &mut p.warnings),
        };
        if let Some(list) = target {
            list.push(w);
        }
    }

    /// The end of element `name`, and of every element open inside it that was not closed.
    fn close(&mut self, name: &str) {
        if self.names.get(name).is_none_or(|&open| open == 0) {
            return;
        }
        while let Some(n) = self.path.pop() {
            if let Some(open) = self.names.get_mut(n) {
                *open -= 1;
            }
            self.ended(n, self.path.len());
            if n == name {
                break;
            }
        }
    }

    /// Element `name` at `at` in the path ended.
    fn ended(&mut self, name: &str, at: usize) {
        match name {
            "RelOp" => {
                if self.open_steps.last().is_some_and(|&(_, _, p)| p == at) {
                    self.open_steps.pop();
                }
            }
            "StmtSimple" | "StmtCond" | "StmtCursor" | "StmtReceive" | "StmtUseDb" => {
                if self.open_statements.last().is_some_and(|&(_, p)| p == at) {
                    self.open_statements.pop();
                }
            }
            "Warnings" if self.warnings.is_some_and(|(_, p)| p == at) => self.warnings = None,
            "ColumnsWithNoStatistics" => {
                let columns = std::mem::take(&mut self.no_statistics);
                if !columns.is_empty() {
                    let owner = self.warnings.map_or(Owner::Step, |(o, _)| o);
                    self.add_warning(owner, format!("No statistics on {}", columns.join(", ")));
                }
            }
            "Prefix" | "StartRange" | "EndRange" => {
                if let Some((seek, _)) = self.seek.as_mut() {
                    let op = match seek.scan.as_deref() {
                        Some("EQ") => "=",
                        Some("GT") => ">",
                        Some("GE") => ">=",
                        Some("LT") => "<",
                        Some("LE") => "<=",
                        Some("NE") => "<>",
                        Some("IS") => "IS",
                        Some("IS NOT") | Some("ISNOT") => "IS NOT",
                        _ => "?",
                    };
                    let (columns, values) = (std::mem::take(&mut seek.columns), std::mem::take(&mut seek.values));
                    seek.parts.extend(columns.iter().zip(&values).map(|(c, v)| format!("{c} {op} {v}")));
                }
            }
            "SeekPredicateNew" | "SeekPredicate" => {
                if let Some((seek, _)) = self.seek.as_mut() {
                    let parts = std::mem::take(&mut seek.parts);
                    if !parts.is_empty() {
                        seek.alternatives.push(parts.join(" AND "));
                    }
                }
            }
            "SeekPredicates" if self.seek.as_ref().is_some_and(|(_, p)| *p == at) => {
                let (seek, _) = self.seek.take().unwrap_or_default();
                if !seek.alternatives.is_empty() {
                    let many = seek.alternatives.len() > 1;
                    let text =
                        if many { seek.alternatives.iter().map(|a| format!("({a})")).collect::<Vec<_>>().join(" OR ") } else { seek.alternatives.join("") };
                    if let Some((step, _)) = self.step() {
                        step.details.push(Detail { kind: DetailKind::Seek, text });
                    }
                }
            }
            "OrderByColumn" => self.ascending = None,
            "ColumnGroup" => self.usage = None,
            _ => {}
        }
        if self.detail.is_some_and(|(_, d)| d == at) {
            self.detail = None;
        }
        // A join without inputs in its operator element has its keys when that ends.
        if self.keys.as_ref().is_some_and(|(_, k)| *k == at) {
            self.finish_keys();
        }
    }

    /// Gives the join keys read to the innermost step, whose they are.
    fn finish_keys(&mut self) {
        let Some((keys, _)) = self.keys.take() else { return };
        let pairs: Vec<String> = keys.left.iter().zip(keys.right.iter()).map(|(l, r)| format!("{l} = {r}")).collect();
        if !pairs.is_empty()
            && let Some((step, _)) = self.step()
        {
            step.details.push(Detail { kind: DetailKind::On, text: pairs.join(" AND ") });
        }
    }
}

/// Where a step, by its statement and its number, has a list among its details.
type Lists = HashMap<(usize, usize), usize>;

/// Adds `text` to the list of `kind` of step `at`, which is one detail with its items separated
/// by commas; `lists` knows where each step has it.
fn push_list(lists: &mut Lists, at: (usize, usize), step: &mut Step, kind: DetailKind, text: String) {
    match lists.get(&at).and_then(|&i| step.details.get_mut(i)) {
        Some(d) => {
            d.text.push_str(", ");
            d.text.push_str(&text);
        }
        None => {
            lists.insert(at, step.details.len());
            step.details.push(Detail { kind, text });
        }
    }
}

/// A statement element's kind where it has no `StatementType`.
fn statement_kind(element: &str) -> String {
    match element {
        "StmtCond" => "IF",
        "StmtCursor" => "CURSOR",
        "StmtReceive" => "RECEIVE",
        "StmtUseDb" => "USE",
        _ => "STATEMENT",
    }
    .to_string()
}

/// A warning written as an element inside `Warnings`, in words; `None` for one that only
/// groups others (`ColumnsWithNoStatistics`, read from its columns).
fn warning(t: &Tag<'_>) -> Option<String> {
    let pages = |key: &str| t.count(key).map(|n| format!(", {n} pages written to tempdb")).unwrap_or_default();
    Some(match t.name {
        "ColumnsWithNoStatistics" => return None,
        "SpillToTempDb" => match t.count("SpillLevel") {
            Some(level) => format!("Spilled to tempdb, level {level}"),
            None => "Spilled to tempdb".to_string(),
        },
        "SortSpillDetails" => format!("The sort did not fit its memory{}", pages("WritesToTempDb")),
        "HashSpillDetails" => format!("The hash did not fit its memory{}", pages("WritesToTempDb")),
        "ExchangeSpillDetails" => format!("An exchange of rows between threads spilled{}", pages("WritesToTempDb")),
        "SpillOccurred" => "Spilled to tempdb".to_string(),
        "PlanAffectingConvert" => {
            let what = match t.attr("ConvertIssue") {
                Some("Seek Plan") => "An implicit conversion may keep the plan from seeking",
                Some("Cardinality Estimate") => "An implicit conversion may spoil the row estimate",
                _ => "A conversion affects the plan",
            };
            match t.attr("Expression") {
                Some(e) => format!("{what}: {}", readable(e)),
                None => what.to_string(),
            }
        }
        "MemoryGrantWarning" => {
            let kind = t.attr("GrantWarningKind").unwrap_or("memory grant");
            let kb = |key: &str| t.count(key).map(|n| format!("{n} KB"));
            match (kb("GrantedMemory"), kb("MaxUsedMemory")) {
                (Some(g), Some(u)) => format!("Memory grant: {}: {g} granted, {u} used", kind.to_lowercase()),
                _ => format!("Memory grant: {}", kind.to_lowercase()),
            }
        }
        "Wait" => {
            let kind = t.attr("WaitType").unwrap_or("something");
            match t.count("WaitTime") {
                Some(ms) => format!("Waited {ms} ms for {kind}"),
                None => format!("Waited for {kind}"),
            }
        }
        other => words(other),
    })
}

/// Why a plan is not parallel, in words, for the reasons that are common; else the server's
/// name for it, in words.
fn serial_reason(reason: &str) -> String {
    match reason {
        "MaxDOPSetToOne" => "MAXDOP is 1".to_string(),
        "EstimatedDOPIsOne" => "only one processor is available".to_string(),
        "NoParallelPlansInDesktopOrExpressEdition" => "this edition makes no parallel plans".to_string(),
        "CouldNotGenerateValidParallelPlan" => "no valid parallel plan was found".to_string(),
        "TSQLUserDefinedFunctionsNotParallelizable" => "it calls a T-SQL function that cannot run in parallel".to_string(),
        "NonParallelizableIntrinsicFunction" => "it calls a built-in function that cannot run in parallel".to_string(),
        "TableVariableTransactionsDoNotSupportParallelNestedTransaction" => "it changes a table variable".to_string(),
        "DMLQueryReturnsOutputToClient" => "it returns OUTPUT to the client".to_string(),
        "MixedSerialAndParallelOnlineIndexBuildNotSupported" => "an online index build runs".to_string(),
        "NoParallelForMemoryOptimizedTables" => "it reads a memory-optimized table".to_string(),
        "NoParallelWithRemoteQuery" => "it runs a remote query".to_string(),
        "NoParallelCursorFetchByBookmark" => "a cursor fetches by bookmark".to_string(),
        "NoParallelPlansDuringUpgrade" => "the database is being upgraded".to_string(),
        "ParallelismDisabledByTraceFlag" => "a trace flag switches parallelism off".to_string(),
        other => words(other).to_lowercase(),
    }
}

/// A name the server writes in CamelCase, in words: `SpillToTempDb` is "Spill to temp db".
fn words(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    let chars: Vec<char> = name.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
        let prev = i.checked_sub(1).map(|p| chars[p]);
        let starts_word = c.is_uppercase() && prev.is_some_and(|p| p.is_lowercase() || (p.is_uppercase() && next_lower));
        if starts_word {
            out.push(' ');
        }
        // Words after the first in lower case, unless all of the word is capitals (DOP).
        let in_capitals = c.is_uppercase() && !next_lower;
        if i > 0 && starts_word && !in_capitals {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `[name]` as the server writes names, without the brackets.
fn unbracket(s: &str) -> String {
    s.strip_prefix('[').and_then(|s| s.strip_suffix(']')).map_or_else(|| s.to_string(), |s| s.replace("]]", "]"))
}

/// A name as it is shown: as it is where it is a plain identifier, else in brackets.
fn short_name(s: &str) -> String {
    let n = unbracket(s);
    let plain = n.chars().next().is_some_and(|c| c.is_alphabetic() || matches!(c, '_' | '@' | '#'))
        && n.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$'));
    if plain { n } else { format!("[{}]", n.replace(']', "]]")) }
}

/// A column of a `ColumnReference`: by its alias or table where it has one, as `o.customer`.
fn column(t: &Tag<'_>) -> String {
    let name = short_name(t.attr("Column").unwrap_or("?"));
    match t.attr("Alias").or(t.attr("Table")) {
        Some(owner) if !name.starts_with('@') => format!("{}.{name}", short_name(owner)),
        _ => name,
    }
}

/// An expression as the server writes it in a plan, with its names short: the last two parts of
/// a name of three or four (`orders.amount` for `[shop].[dbo].[orders].[amount]`), the alias of
/// a name given as `… as [o].[amount]`, and brackets only where a name needs them. Strings are
/// kept as written.
pub fn readable(expr: &str) -> String {
    let mut out = String::with_capacity(expr.len());
    let b = expr.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\'' => {
                // A string, to its end; '' is a quote inside it.
                let start = i;
                i += 1;
                while i < b.len() {
                    if b[i] == b'\'' {
                        if b.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push_str(&expr[start..i]);
            }
            b'[' => {
                let (parts, end) = chain(expr, i);
                i = end;
                // `name as [alias].[column]`: the alias's name stands for both.
                let rest = &expr[i..];
                let shown = match rest.strip_prefix(" as [") {
                    Some(_) => {
                        let (alias, after) = chain(expr, i + 4);
                        i = after;
                        alias
                    }
                    None => parts,
                };
                let keep = shown.len().min(2);
                let names: Vec<String> = shown[shown.len() - keep..].iter().map(|p| short_name(&format!("[{}]", p.replace(']', "]]")))).collect();
                out.push_str(&names.join("."));
            }
            _ => {
                let start = i;
                while i < b.len() && b[i] != b'\'' && b[i] != b'[' {
                    i += 1;
                }
                out.push_str(&expr[start..i]);
            }
        }
    }
    out
}

/// The names of a chain of bracketed names that starts at `at` (`[a].[b].[c]`), without their
/// brackets, and where it ends.
fn chain(expr: &str, mut at: usize) -> (Vec<String>, usize) {
    let b = expr.as_bytes();
    let mut parts = Vec::new();
    while b.get(at) == Some(&b'[') {
        let mut j = at + 1;
        let mut name = String::new();
        loop {
            match expr[j..].find(']') {
                Some(k) => {
                    name.push_str(&expr[j..j + k]);
                    j += k + 1;
                    if b.get(j) == Some(&b']') {
                        name.push(']');
                        j += 1;
                        continue;
                    }
                    break;
                }
                None => {
                    name.push_str(&expr[j..]);
                    j = expr.len();
                    break;
                }
            }
        }
        parts.push(name);
        at = j;
        if b.get(at) == Some(&b'.') && b.get(at + 1) == Some(&b'[') {
            at += 1;
        } else {
            break;
        }
    }
    (parts, at)
}

#[cfg(test)]
mod tests;

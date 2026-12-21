//! A plan's XML as the cell viewer shows it (PLAN-QUERY-STORE section 6), read by core
//! ([`kvero_core::showplan`]): each statement with what it is, costs, wants and warns of, then
//! its steps as a tree, a step a line, each with its share of the statement's estimated cost and
//! its rows, and under it what it seeks, filters, joins on, orders and groups by, and its
//! warnings. A plan that ran has the rows each step gave beside the estimate. The pane switches
//! to the XML with one click, and the XML is what Ctrl+C copies without a selection.
//!
//! Each step's line has its share and rows after its name, and the lines under it are indented by
//! the tree alone, as the pane is often narrow. What stands out is coloured: a step that has a
//! quarter of the cost or more, rows far from their estimate, and every warning.

use kvero_core::showplan::{Plan, Statement, Step};
use kvero_ui::widgets::editor::Class;

use super::pretty::{Capped, Formatted, MAX_DEPTH, Paint};
use crate::fmt::{size, thousands};

/// The share of the cost, in percent, from which a step's is marked.
const COSTLY: f64 = 25.0;
/// How far a step's actual rows may be from the estimate, as a factor, before they are marked,
/// where either is at least [`OFF_ROWS`].
const OFF_BY: f64 = 10.0;
const OFF_ROWS: f64 = 100.0;

const FAINT: Paint = Paint::Code(Class::Comment);
const NUMBER: Paint = Paint::Code(Class::Number);
const TREE: Paint = Paint::Code(Class::Punctuation);
const OBJECT: Paint = Paint::Code(Class::Type);

/// `plan` as text, its first `cap` bytes, with its colours.
pub(super) fn plan(plan: &Plan, cap: usize) -> Formatted {
    let mut w = Writer { out: Capped::new(cap, 4096) };
    let n = plan.statements.len();
    for (i, s) in plan.statements.iter().enumerate() {
        if i > 0 {
            w.line();
        }
        statement(&mut w, s, (n > 1).then_some((i + 1, n)));
    }
    w.out.done()
}

/// Writes lines: each but the first starts with a line break.
struct Writer {
    out: Capped,
}

impl Writer {
    fn line(&mut self) {
        if self.out.written() > 0 {
            self.out.push_str("\n");
        }
    }

    fn put(&mut self, s: &str, paint: Option<Paint>) {
        let at = self.out.written();
        self.out.push_str(s);
        if let Some(p) = paint {
            self.out.paint(at..self.out.written(), p);
        }
    }

    fn warning(&mut self, indent: &str, text: &str) {
        self.line();
        self.put(indent, Some(TREE));
        self.put(&format!("⚠ {text}"), Some(Paint::Warning));
    }
}

fn statement(w: &mut Writer, s: &Statement, of: Option<(usize, usize)>) {
    w.line();
    w.put(&s.kind, Some(Class::Keyword.into()));
    if let Some((i, n)) = of {
        w.put(&format!(" · statement {i} of {n}"), Some(FAINT));
    }
    if let Some(c) = s.cost {
        w.put(" · cost ", None);
        w.put(&cost(c), Some(NUMBER));
    }
    if let Some(r) = s.rows {
        w.put(" · ", None);
        w.put(&rows(r), Some(NUMBER));
        w.put(if r == 1.0 { " row estimated" } else { " rows estimated" }, None);
    }
    if let Some(ran) = s.ran {
        w.put(" · took ", None);
        w.put(&format!("{} ms", thousands(ran.elapsed_ms)), Some(NUMBER));
        w.put(", CPU ", None);
        w.put(&format!("{} ms", thousands(ran.cpu_ms)), Some(NUMBER));
    }
    if let Some(text) = &s.text {
        for line in text.lines() {
            w.line();
            w.put(line.trim_end(), None);
        }
    }
    let facts = facts(s);
    if !facts.is_empty() {
        w.line();
        w.put(&facts.join(" · "), Some(FAINT));
    }
    let compiled: Vec<String> = s.parameters.iter().filter_map(|p| p.compiled.as_ref().map(|v| format!("{} = {v}", p.name))).collect();
    if !compiled.is_empty() {
        w.line();
        w.put(&format!("Compiled for {}", compiled.join(", ")), Some(FAINT));
    }
    let ran: Vec<String> = s
        .parameters
        .iter()
        .filter(|p| p.runtime.is_some() && p.runtime != p.compiled)
        .filter_map(|p| p.runtime.as_ref().map(|v| format!("{} = {v}", p.name)))
        .collect();
    if !ran.is_empty() {
        w.line();
        w.put(&format!("Ran with {}", ran.join(", ")), Some(FAINT));
    }
    if !s.waits.is_empty() {
        let waits: Vec<String> = s.waits.iter().take(3).map(|x| format!("{} {} ms", x.kind, thousands(x.ms))).collect();
        w.line();
        w.put(&format!("Waited for {}", waits.join(", ")), Some(FAINT));
    }
    if let Some(why) = &s.stopped_early {
        let why = match why.as_str() {
            "TimeOut" => "it ran out of time".to_string(),
            "MemoryLimitExceeded" => "it ran out of memory".to_string(),
            other => other.to_string(),
        };
        w.warning("", &format!("The optimizer stopped looking for a better plan: {why}"));
    }
    for warning in &s.warnings {
        w.warning("", warning);
    }
    for m in &s.missing {
        let impact = m.impact.map(|i| format!(", would cut the cost by {i:.1} %")).unwrap_or_default();
        let keys: Vec<&str> = m.equality.iter().chain(&m.inequality).map(String::as_str).collect();
        let include = if m.include.is_empty() { String::new() } else { format!(" INCLUDE ({})", m.include.join(", ")) };
        w.warning("", &format!("Missing index{impact}: {} ({}){include}", m.table, keys.join(", ")));
    }
    if !s.steps.is_empty() {
        w.line();
        steps(w, s);
    }
}

/// How the plan was made and what it wants, in a line.
fn facts(s: &Statement) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = s.threads {
        out.push(format!("parallel, {t} threads"));
    } else if s.steps.iter().any(|p| p.physical == "Parallelism") {
        out.push("parallel".to_string());
    } else if let Some(why) = &s.serial_because {
        out.push(format!("serial: {why}"));
    }
    if s.level.as_deref() == Some("TRIVIAL") {
        out.push("a trivial plan".to_string());
    }
    let kb = |n: u64| size(n as usize * 1024);
    let m = s.memory;
    match (m.granted_kb, m.used_kb) {
        (Some(g), used) => {
            let mut text = format!("memory granted {}", kb(g));
            if let Some(d) = m.desired_kb.filter(|&d| d > g) {
                text.push_str(&format!(" of {} wanted", kb(d)));
            }
            if let Some(u) = used {
                text.push_str(&format!(", {} used", kb(u)));
            }
            out.push(text);
        }
        (None, _) => {
            if let Some(d) = m.desired_kb {
                out.push(format!("wants {} of memory", kb(d)));
            }
        }
    }
    if let Some(ms) = s.compile_ms.filter(|&ms| ms > 0) {
        out.push(format!("compiled in {} ms", thousands(ms)));
    }
    out
}

/// The steps as a tree. Each step's line has its name, its share of the cost and its rows, so
/// that the lines under it are indented by the tree alone: the pane is often narrow.
fn steps(w: &mut Writer, s: &Statement) {
    let total = s.cost.or_else(|| s.steps.first().and_then(|p| p.subtree_cost)).filter(|t| *t > 0.0);
    for (p, (branch, under)) in s.steps.iter().zip(prefixes(&s.steps)) {
        w.line();
        w.put(&branch, Some(TREE));
        step_line(w, p, total);
        if let Some(o) = &p.object {
            let shown = o.shown();
            if !shown.is_empty() {
                w.line();
                w.put(&under, Some(TREE));
                w.put(&shown, Some(OBJECT));
                if let Some(alias) = o.alias() {
                    w.put(&format!(" AS {alias}"), Some(FAINT));
                }
            }
        }
        for d in &p.details {
            w.line();
            w.put(&under, Some(TREE));
            w.put(&format!("{}: {}", d.kind.word(), d.text), Some(FAINT));
        }
        if let Some(read) = reads_more(p) {
            w.line();
            w.put(&under, Some(TREE));
            w.put(&read, Some(FAINT));
        }
        for warning in &p.warnings {
            w.warning(&under, warning);
        }
    }
}

/// The step's name, what it does where its name does not say, its share of the statement's
/// cost, its rows (in a plan that ran, those it gave against the estimate) and how often it
/// runs.
fn step_line(w: &mut Writer, p: &Step, total: Option<f64>) {
    let name = if p.lookup { "Key Lookup" } else { p.physical.as_str() };
    w.put(name, None);
    // "Stream Aggregate" says "Aggregate"; "Sort" does not say "TopN Sort".
    let says = p.logical.is_empty() || p.lookup || name.contains(p.logical.as_str());
    if !says {
        w.put(&format!(" ({})", p.logical), Some(FAINT));
    }
    let share = p.own_cost.zip(total).map(|(own, total)| 100.0 * own / total);
    if let Some(share) = share {
        w.put("  ", None);
        w.put(&percent(share), Some(if share >= COSTLY { Paint::Warning } else { FAINT }));
    }
    let estimate = p.all_rows();
    match (p.actual, estimate) {
        (Some(a), estimate) => {
            let off = estimate.is_some_and(|e| {
                let a = a.rows as f64;
                a.max(e) >= OFF_ROWS && a.max(e) / a.min(e).max(1.0) >= OFF_BY
            });
            w.put(" · ", Some(FAINT));
            w.put(&rows_of(a.rows as f64), off.then_some(Paint::Warning));
            if let Some(e) = estimate {
                w.put(&format!(" (est. {})", rows(e)), Some(FAINT));
            }
        }
        (None, Some(e)) => {
            w.put(" · ", Some(FAINT));
            w.put(&rows_of(e), None);
        }
        (None, None) => {}
    }
    let runs = match p.actual {
        Some(a) if a.executions > 1 => Some(format!(" · ran {} times", thousands(a.executions))),
        Some(_) => None,
        None => (p.executions > 1.0).then(|| format!(" · runs {} times", rows(p.executions))),
    };
    if let Some(runs) = runs {
        w.put(&runs, Some(FAINT));
    }
    if p.batch {
        w.put(" · batch mode", Some(FAINT));
    }
}

/// What a step reads against what it gives, where it reads far more: a filter that no index
/// serves.
fn reads_more(p: &Step) -> Option<String> {
    let (read, gave) = match p.actual {
        Some(a) => (a.rows_read? as f64, a.rows as f64),
        None => (p.rows_read? * p.executions, p.all_rows()?),
    };
    (read >= 1000.0 && read >= 2.0 * gave).then(|| format!("reads {} rows for {}", rows(read), rows(gave)))
}

/// The lines before each step and its details. Keep the path from the root so drawing a
/// branch never has to search back through earlier subtrees for its ancestors.
fn prefixes(steps: &[Step]) -> impl Iterator<Item = (String, String)> {
    // When we return to a depth, the previous step there has a sibling under the same parent.
    let mut later = vec![false; steps.len()];
    let mut path: Vec<usize> = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let d = step.depth as usize;
        if let Some(&sibling) = path.get(d) {
            later[sibling] = true;
        }
        path.truncate(d);
        path.push(i);
    }

    path.clear();
    steps.iter().enumerate().map(move |(i, step)| {
        let d = step.depth as usize;
        // Keep showing the steps even when their indentation alone would fill the viewer.
        if d > MAX_DEPTH {
            return (format!("… depth {d}  "), "…   ".to_string());
        }
        path.truncate(d);
        let mut under = String::new();
        for &ancestor in path.iter().skip(1) {
            under.push_str(if later[ancestor] { "│ " } else { "  " });
        }
        path.push(i);
        let mut branch = under.clone();
        if d > 0 {
            branch.push_str(if later[i] { "├ " } else { "└ " });
            under.push_str(if later[i] { "│ " } else { "  " });
        }
        let children = steps.get(i + 1).is_some_and(|next| next.depth > step.depth);
        under.push_str(if children { "│ " } else { "  " });
        (branch, under)
    })
}

/// An estimated cost, to four places where it is small.
fn cost(c: f64) -> String {
    if c >= 100.0 {
        thousands(c.round() as u64)
    } else if c >= 1.0 {
        format!("{c:.2}")
    } else {
        format!("{c:.4}")
    }
}

/// A share of the cost in percent: whole from 10, else to one place; nothing at all is `0%`.
fn percent(p: f64) -> String {
    if p >= 9.95 {
        format!("{p:.0}%")
    } else if p >= 0.05 {
        format!("{p:.1}%")
    } else {
        "0%".to_string()
    }
}

/// A number of rows with its word: `1 row`, `4.8 rows`, `300,000 rows`.
fn rows_of(r: f64) -> String {
    format!("{} {}", rows(r), if r == 1.0 { "row" } else { "rows" })
}

/// A number of rows: an estimate under 10 to one place, as the optimizer guesses fractions;
/// else whole, in thousands.
fn rows(r: f64) -> String {
    if r < 10.0 && r.fract() != 0.0 { format!("{r:.1}") } else { thousands(r.round().max(0.0) as u64) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(xml: &str) -> String {
        plan(&Plan::read(xml).unwrap(), usize::MAX).text
    }

    /// A plan from Query Store: the statement, its parameter and the steps as a tree, the lookup
    /// called so, what each reads, the seek, the filter and the shares of the cost.
    #[test]
    fn a_seek_and_a_lookup_as_a_tree() {
        let got = text(include_str!("../../../core/src/showplan/fixtures/seek_and_lookup.xml"));
        let want = "\
SELECT · cost 0.0066 · 1 row estimated
SELECT o.amount, o.note FROM dbo.orders AS o WHERE o.customer = @c AND o.note <> 'q'
compiled in 39 ms
Compiled for @c = (17)

Nested Loops (Inner Join)  0.1% · 1 row
├ Index Seek  50% · 1 row
│   dbo.orders.ix_customer AS o
│   seek: o.customer = @c
└ Key Lookup  50% · 1 row
    dbo.orders.PK__orders__3213E83F619C6F1B AS o
    seek: o.id = o.id
    where: o.note<'q' OR o.note>'q'";
        assert_eq!(got, want, "\n{got}");
    }

    /// A plan that ran: the rows each step gave against the estimate, its time, memory and
    /// waits, and the sort's spill as warnings under it.
    #[test]
    fn an_actual_plan_with_its_spill() {
        let got = text(include_str!("../../../core/src/showplan/fixtures/actual_sort_spill.xml"));
        assert!(got.starts_with("SELECT · cost 72.19 · 293,769 rows estimated · took 3,073 ms, CPU 1,485 ms\n"), "{got}");
        assert!(got.contains("serial: MAXDOP is 1 · memory granted 512.0 KB of 61.4 MB wanted, 512.0 KB used"), "{got}");
        assert!(got.contains("Waited for ASYNC_NETWORK_IO 1,532 ms, IO_COMPLETION 58 ms"), "{got}");
        assert!(got.contains("\nSort  95% · 293,391 rows (est. 293,769)\n│ order by: orders.note, orders.amount\n│ ⚠ Spilled to tempdb, level 2\n"), "{got}");
        assert!(got.contains("\n└ Clustered Index Scan  5.4% · 293,391 rows (est. 293,769)\n    dbo.orders.PK__orders__3213E83F619C6F1B\n"), "{got}");
    }

    /// Rows far from the estimate are marked; near it, they are not.
    #[test]
    fn rows_far_from_the_estimate_are_marked() {
        let marked = |actual: u64, estimate: f64| {
            let p = Step {
                rows: Some(estimate),
                executions: 1.0,
                actual: Some(kvero_core::showplan::Actual { rows: actual, executions: 1, ..Default::default() }),
                ..Step::default()
            };
            let mut w = Writer { out: Capped::new(usize::MAX, 64) };
            step_line(&mut w, &p, None);
            let f = w.out.done();
            f.paints.iter().any(|(r, paint)| *paint == Paint::Warning && f.text[r.start as usize..r.end as usize].contains("rows"))
        };
        assert!(marked(120_000, 3.0));
        assert!(marked(5, 2000.0));
        assert!(!marked(293_391, 293_769.0));
        assert!(!marked(90, 1.0), "too few rows to matter");
    }

    /// Statements of a batch one after another, with a blank line between; a missing index and
    /// an implicit conversion as warnings of their statement.
    #[test]
    fn statements_and_their_warnings() {
        let got = text(include_str!("../../../core/src/showplan/fixtures/if_then_else.xml"));
        assert!(got.starts_with("COND WITH QUERY · statement 1 of 3 · cost"), "{got}");
        assert!(got.contains("\n\nUPDATE · statement 2 of 3"), "{got}");
        let got = text(include_str!("../../../core/src/showplan/fixtures/missing_index.xml"));
        assert!(got.contains("⚠ Missing index, would cut the cost by 99.9 %: dbo.orders (amount)\n"), "{got}");
        assert!(got.contains("reads 300,000 rows for 4.8"), "{got}");
        let got = text(include_str!("../../../core/src/showplan/fixtures/implicit_conversion.xml"));
        assert!(got.contains("⚠ An implicit conversion may keep the plan from seeking: CONVERT_IMPLICIT(nvarchar(20),orders.code,0)=@code"), "{got}");
    }

    /// The tree's lines go down past a step's details to its next sibling, and not past its
    /// parent's last child.
    #[test]
    fn the_tree_lines_join_siblings() {
        let steps: Vec<Step> = [0, 1, 2, 2, 1, 2].iter().map(|&d| Step { depth: d, ..Step::default() }).collect();
        let lines: Vec<_> = prefixes(&steps).collect();
        let want = [("", "│ "), ("├ ", "│ │ "), ("│ ├ ", "│ │   "), ("│ └ ", "│     "), ("└ ", "  │ "), ("  └ ", "      ")];
        assert_eq!(lines, want.map(|(a, b)| (a.to_string(), b.to_string())));
    }

    #[test]
    fn a_deep_plan_keeps_its_steps_with_bounded_indentation() {
        let n = 3000;
        let xml = format!(
            "<ShowPlanXML><StmtSimple><QueryPlan>{}<RelOp PhysicalOp=\"Table Scan\"/>{}<RelOp PhysicalOp=\"Sort\"/></QueryPlan></StmtSimple></ShowPlanXML>",
            "<RelOp PhysicalOp=\"Filter\" EstimatedTotalSubtreeCost=\"1\">".repeat(n),
            "</RelOp>".repeat(n)
        );
        let got = text(&xml);
        assert_eq!(got.matches("Filter").count(), n);
        assert!(got.ends_with("… depth 3000  Table Scan\nSort"));
        assert!(got.len() < xml.len());
    }

    #[test]
    fn numbers_as_read() {
        assert_eq!((cost(0.00657038), cost(4.65935), cost(1234.5)), ("0.0066".into(), "4.66".into(), "1,235".into()));
        assert_eq!((percent(49.97), percent(0.06), percent(0.01)), ("50%".into(), "0.1%".into(), "0%".into()));
        assert_eq!((rows(4.81618), rows(300000.0), rows(3.0)), ("4.8".into(), "300,000".into(), "3".into()));
    }
}

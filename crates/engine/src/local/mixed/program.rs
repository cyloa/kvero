//! A statement's program as SQLite's `EXPLAIN` lists it, and where the values its comparisons
//! compare come from.
//!
//! A register can be written at several places of the program (each branch of a `CASE`, a
//! subquery's first value and its default), and a comparison reads whatever was written last on
//! the way the program took to it. So the writes that can reach each instruction, along every
//! jump that can lead there, are found for the whole program ([`super::flow`]). Jumps through
//! registers are followed as SQLite's instructions make them: a subroutine's `Return` goes back
//! to the instruction after the `Gosub` that called it, and a coroutine's `Yield` goes from its
//! caller into its body and back. A value is then a column of a table or index of the file, a
//! value computed from such columns (a text function's result, a concatenation, a `CASE`, a
//! subquery's result), a constant, or unknown; a value read from a table SQLite builds for the
//! statement (a subquery's or a `WITH`'s rows, an `IN` list, the rows of a sort) is traced
//! through the records it inserted there.
//!
//! What this costs grows with the program, and the statement waits for it: only the registers a
//! comparison can come to ask for are followed ([`super::instructions::read_registers`]), what
//! reached the calls of a subroutine is found once per register for all the instructions that
//! share its callers (a `UNION` of a hundred arms nests a hundred coroutines, and nearly every
//! instruction is part of the same few hundred subroutines through them), and each step takes
//! its work from the reading's budget ([`super::budget`]).

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use rusqlite::Connection;
use rusqlite::types::Value;

use super::budget::{Budget, QUERY};
use super::flow::Flow;
use super::instructions::{Index, OPENS, Writes, key_collations, read_registers, returning, subroutines, successors, text_function};

/// An instruction of a statement's program, as `EXPLAIN` lists it.
pub(super) struct Op {
    pub(super) code: String,
    pub(super) p1: i64,
    pub(super) p2: i64,
    pub(super) p3: i64,
    pub(super) p4: Option<String>,
    pub(super) p5: i64,
}

/// A column of what a cursor of the file reads (a table or an index): column `column` of the
/// cursor numbered `cursor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Source {
    pub(super) cursor: i64,
    pub(super) column: i64,
}

/// Where a value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Val {
    /// Nothing written it on this way (a register SQLite has not filled there, which it never
    /// reads, or one a `NULL` row of an outer join leaves as it was): adds nothing to the values
    /// it meets.
    Nothing,
    /// A column, read as it is stored: it carries its collation.
    Column(Source),
    /// Computed from these columns: carries no collation of its own.
    Computed(BTreeSet<Source>),
    /// A constant (a literal, `NULL`, a parameter).
    Constant,
    /// Something the walk does not follow.
    Unknown,
}

impl Val {
    /// The value a register holds where several writes of it meet: the one column they all read,
    /// or a value computed from all their columns (a `CASE` carries no collation even when each
    /// branch is a column).
    fn join(vals: impl IntoIterator<Item = Val>) -> Val {
        let mut parts = Vec::new();
        for v in vals {
            match v {
                Val::Nothing => {}
                Val::Unknown => return Val::Unknown,
                v => parts.push(v),
            }
        }
        let Some(first) = parts.first() else { return Val::Nothing };
        if matches!(first, Val::Column(_)) && parts.iter().all(|p| p == first) {
            return first.clone();
        }
        let sources: BTreeSet<Source> = parts.iter().flat_map(Val::sources).collect();
        if sources.is_empty() { Val::Constant } else { Val::Computed(sources) }
    }

    /// A value computed from `args` (a function's, a concatenation's): from their columns, a
    /// constant when they have none.
    fn computed(args: impl IntoIterator<Item = Val>) -> Val {
        match Val::join(args) {
            Val::Column(s) => Val::Computed(BTreeSet::from([s])),
            Val::Nothing => Val::Constant,
            v => v,
        }
    }

    fn sources(&self) -> BTreeSet<Source> {
        match self {
            Val::Column(s) => BTreeSet::from([*s]),
            Val::Computed(s) => s.clone(),
            _ => BTreeSet::new(),
        }
    }
}

/// What a cursor of the program reads.
pub(super) enum Cursor {
    /// A table or an index of the file: its root page, in the file of number `db`, with the
    /// collations of its key when it is an index.
    Stored { db: i64, root: i64, keys: Option<Vec<String>> },
    /// A table or index SQLite builds for the statement (`OpenEphemeral`, `OpenAutoindex`), or
    /// a sort (`SorterOpen`), filled by the records it inserts; with the collations of its key
    /// when it has one.
    Built { keys: Option<Vec<String>> },
    /// One row in a register (`OpenPseudo`): the record a sort hands out.
    Pseudo { record: i64 },
}

/// How the program goes on from one instruction to the next.
#[derive(Clone, Copy)]
pub(super) enum Edge {
    Plain,
    /// From a `Gosub` to the subroutine it calls.
    Call,
    /// From a subroutine's `Return` to the instruction after the `Gosub` at `call`.
    Return {
        call: usize,
    },
}

/// How deep the walk follows values through tables SQLite builds.
const DEPTH: usize = 32;

pub(super) struct Program<'b> {
    pub(super) ops: Vec<Op>,
    /// Per instruction: those that can run right after it, and how.
    succs: Vec<Vec<(usize, Edge)>>,
    /// Per instruction: the `Gosub`s that call a subroutine it is part of, as an index into
    /// `contexts`. Instructions mostly share them (in a `UNION` of many arms nearly every
    /// instruction is part of the same few hundred subroutines, through the coroutines they
    /// yield to), so each list is kept once, and what reached its calls is found once per
    /// register.
    context: Vec<usize>,
    /// The lists of `Gosub`s, each once; the first is empty.
    contexts: Vec<Vec<usize>>,
    /// Per `Gosub`: the `Return`s of the subroutine it calls.
    returns: HashMap<usize, Vec<usize>>,
    /// Per instruction: the registers it writes.
    writes: Vec<Writes>,
    /// The registers whose writes the flow follows ([`read_registers`]).
    read: HashSet<i64>,
    /// The stretches of the program where a `RETURNING` clause reads a row it wrote: from the
    /// `Insert` of the row into its table to the `Insert` of the clause's values into the table
    /// its rows are handed out from ([`returning`]).
    returning: Vec<(usize, usize)>,
    /// Per cursor: the instruction that opened it.
    openers: HashMap<i64, usize>,
    /// Per cursor SQLite builds: the instructions that insert records into it (or into a
    /// duplicate of it).
    inserts: HashMap<i64, Vec<usize>>,
    /// Which writes of each register reach each instruction, once asked for; None when finding
    /// them took too long.
    flow: OnceCell<Option<Flow>>,
    /// Per context and register: the writes that reached its calls ([`Program::callers_writes`]).
    reached: RefCell<Reached>,
    /// Per context: what reaches its calls ([`Program::calls`]).
    calls: RefCell<HashMap<usize, Option<Rc<Calls>>>>,
    at_calls: RefCell<HashMap<usize, Rc<Vec<u64>>>>,
    memo: RefCell<HashMap<(usize, i64), Val>>,
    busy: RefCell<HashSet<(usize, i64)>>,
    /// The work the reading may still do.
    budget: &'b Budget<'b>,
}

/// Per context and register: the writes that reached its calls, None when they are not known.
type Reached = HashMap<(usize, i64), Option<Rc<Vec<usize>>>>;

/// What reaches the `Gosub`s of a context: the bits of the flow ([`Flow::at`]) at all of them
/// together, and at those whose own context is the same, together, per such context. A
/// register's writes and caller's bits are then read from a few sets, not from each call.
struct Calls {
    gosubs: Vec<usize>,
    all: Vec<u64>,
    by_context: Vec<(usize, Vec<u64>)>,
}

impl<'b> Program<'b> {
    /// The program of `sql`: the main one, without the programs of triggers that `EXPLAIN` lists
    /// after it (their addresses start again at 0, and their registers and cursors are their
    /// own). None when SQLite cannot explain it, or reading it takes more than `budget`.
    pub(super) fn of(conn: &Connection, sql: &str, budget: &'b Budget<'b>) -> Option<Program<'b>> {
        if !budget.spend(QUERY) {
            return None;
        }
        let mut stmt = conn.prepare(&format!("EXPLAIN {sql}")).ok()?;
        let mut rows = stmt.raw_query();
        let mut ops = Vec::new();
        while let Some(r) = rows.next().ok()? {
            // A row of `EXPLAIN` costs some hundreds of nanoseconds: SQLite writes its operands as
            // text, read here into strings.
            if !budget.spend(200) {
                return None;
            }
            let addr: i64 = r.get(0).ok()?;
            if addr as usize != ops.len() {
                break;
            }
            let p4 = match r.get::<_, Value>(5).ok()? {
                Value::Text(t) => Some(t),
                Value::Integer(i) => Some(i.to_string()),
                _ => None,
            };
            ops.push(Op { code: r.get(1).ok()?, p1: r.get(2).ok()?, p2: r.get(3).ok()?, p3: r.get(4).ok()?, p4, p5: r.get(6).ok()? });
        }
        Program::new(ops, budget)
    }

    /// The program of the instructions `ops`; None when reading it takes more than `budget`.
    pub(super) fn new(ops: Vec<Op>, budget: &'b Budget<'b>) -> Option<Program<'b>> {
        let n = ops.len();
        let index = Index::of(&ops);
        let mut succs: Vec<Vec<(usize, Edge)>> = Vec::with_capacity(n);
        for (at, op) in ops.iter().enumerate() {
            let out: Vec<(usize, Edge)> =
                successors(&ops, &index, at, op).into_iter().filter_map(|(to, e)| usize::try_from(to).ok().filter(|&to| to < n).map(|to| (to, e))).collect();
            if !budget.spend(1 + out.len() as u64) {
                return None;
            }
            succs.push(out);
        }
        let mut returns: HashMap<usize, Vec<usize>> = HashMap::new();
        for (at, out) in succs.iter().enumerate() {
            for &(_, e) in out {
                if let Edge::Return { call } = e {
                    returns.entry(call).or_default().push(at);
                }
            }
        }
        let (context, contexts) = subroutines(&ops, &succs, budget)?;
        let writes: Vec<Writes> = ops.iter().map(Writes::of).collect();
        let mut openers = HashMap::new();
        for (at, op) in ops.iter().enumerate() {
            if OPENS.contains(&op.code.as_str()) {
                openers.entry(op.p1).or_insert(at);
            }
        }
        let origin = |cursor: i64| match openers.get(&cursor).map(|&o| &ops[o]) {
            Some(op) if op.code == "OpenDup" => op.p2,
            _ => cursor,
        };
        let mut inserts: HashMap<i64, Vec<usize>> = HashMap::new();
        for (at, op) in ops.iter().enumerate() {
            if ["IdxInsert", "Insert", "SorterInsert"].contains(&op.code.as_str()) {
                inserts.entry(origin(op.p1)).or_default().push(at);
            }
        }
        let read = read_registers(&ops, &writes);
        let returning = returning(&ops);
        Some(Program {
            ops,
            succs,
            context,
            contexts,
            returns,
            writes,
            read,
            returning,
            openers,
            inserts,
            flow: OnceCell::new(),
            reached: RefCell::default(),
            calls: RefCell::default(),
            at_calls: RefCell::default(),
            memo: RefCell::default(),
            busy: RefCell::default(),
            budget,
        })
    }

    /// Which writes of each register reach each instruction: found once, when first asked for.
    fn flow(&self) -> Option<&Flow> {
        self.flow.get_or_init(|| Flow::new(&self.ops, &self.succs, &self.writes, &self.returns, &self.read, self.budget)).as_ref()
    }

    /// The instructions that may have written register `reg` last when the one at `at` reads it:
    /// for one in a subroutine, also those that wrote it before the `Gosub`s that call it, when
    /// the subroutine may leave it as it was. None when that took too long to find, or a
    /// subroutine's callers are not known.
    fn writers(&self, at: usize, reg: i64) -> Option<Vec<usize>> {
        let (writes, caller) = self.flow()?.reaching(at, reg)?;
        if !caller {
            return Some(writes);
        }
        let mut found: BTreeSet<usize> = writes.into_iter().collect();
        found.extend(self.callers_writes(self.context[at], reg)?.iter().copied());
        Some(found.into_iter().collect())
    }

    /// The writes of register `reg` that reach the `Gosub`s of context `ctx`; for those of them
    /// in a subroutine that may leave it as it was, also the writes that reach their own calls,
    /// and so on. None when a subroutine's callers are not known, or the budget is spent.
    ///
    /// Each context is read once per register: nested subroutines share their callers' lists,
    /// and their calls can go round (a coroutine's caller is part of a subroutine of the
    /// coroutine), so the contexts that lead to each other are found as one group (Tarjan's
    /// strongly connected components) and all of them get what the group and the groups it leads
    /// to found.
    fn callers_writes(&self, ctx: usize, reg: i64) -> Option<Rc<Vec<usize>>> {
        if let Some(found) = self.reached.borrow().get(&(ctx, reg)) {
            return found.clone();
        }
        let found = self.gather_callers(ctx, reg);
        self.reached.borrow_mut().entry((ctx, reg)).or_insert_with(|| found.clone());
        found
    }

    /// What reaches the calls of context `ctx`, all of them together and by the contexts of the
    /// calls, found once. None for a context without calls, or once the budget is spent.
    fn calls(&self, ctx: usize) -> Option<Rc<Calls>> {
        if let Some(calls) = self.calls.borrow().get(&ctx) {
            return calls.clone();
        }
        let gosubs = &self.contexts[ctx];
        let calls = (!gosubs.is_empty()).then_some(()).and_then(|()| {
            let flow = self.flow()?;
            if !self.budget.spend((gosubs.len() * (1 + flow.words())) as u64) {
                return None;
            }
            let mut all = vec![0u64; flow.words()];
            let mut by_context: Vec<(usize, Vec<u64>)> = Vec::new();
            for &g in gosubs {
                let set = self.at_call(flow, g);
                let d = self.context[g];
                let i = match by_context.iter().position(|(c, _)| *c == d) {
                    Some(i) => i,
                    None => {
                        by_context.push((d, vec![0u64; set.len()]));
                        by_context.len() - 1
                    }
                };
                for ((a, b), s) in all.iter_mut().zip(by_context[i].1.iter_mut()).zip(set.iter()) {
                    *a |= s;
                    *b |= s;
                }
            }
            Some(Rc::new(Calls { gosubs: gosubs.clone(), all, by_context }))
        });
        self.calls.borrow_mut().insert(ctx, calls.clone());
        calls
    }

    /// The bits of the flow at the `Gosub` at `g` ([`Flow::at`]), found once: a call is part of
    /// many contexts.
    fn at_call(&self, flow: &Flow, g: usize) -> Rc<Vec<u64>> {
        self.at_calls.borrow_mut().entry(g).or_insert_with(|| Rc::new(flow.at(g))).clone()
    }

    /// See [`Program::callers_writes`]: the groups of contexts that `root` leads to, each put into
    /// `reached` once complete.
    fn gather_callers(&self, root: usize, reg: i64) -> Option<Rc<Vec<usize>>> {
        let flow = self.flow()?;
        /// A context on the way: its number in the walk, the lowest number it leads back to, the
        /// writes its calls see, and the contexts of those calls that may leave the register as
        /// their callers had it.
        struct Node {
            number: usize,
            low: usize,
            open: bool,
            writes: BTreeSet<usize>,
            next: Vec<usize>,
        }
        let read = |c: usize, number: usize| -> Option<Node> {
            let calls = self.calls(c)?;
            let mut node = Node { number, low: number, open: true, writes: BTreeSet::new(), next: Vec::new() };
            // A call that writes the register itself (its return address) is the write there.
            let own: Vec<usize> = calls.gosubs.iter().copied().filter(|&g| self.writes[g].touches(reg)).collect();
            if own.is_empty() {
                node.writes.extend(flow.in_set(&calls.all, reg)?.0);
                for (d, set) in &calls.by_context {
                    if flow.in_set(set, reg)?.1 {
                        node.next.push(*d);
                    }
                }
                return Some(node);
            }
            for &g in &calls.gosubs {
                if own.contains(&g) {
                    node.writes.insert(g);
                    continue;
                }
                let (writes, caller) = flow.reaching(g, reg)?;
                node.writes.extend(writes);
                if caller {
                    node.next.push(self.context[g]);
                }
            }
            node.next.sort_unstable();
            node.next.dedup();
            Some(node)
        };
        let mut nodes: HashMap<usize, Node> = HashMap::from([(root, read(root, 0)?)]);
        let mut group: Vec<usize> = vec![root];
        let mut way: Vec<(usize, usize)> = vec![(root, 0)];
        while let Some(&(c, i)) = way.last() {
            if let Some(&d) = nodes[&c].next.get(i) {
                way.last_mut().expect("on the way").1 += 1;
                if self.reached.borrow().contains_key(&(d, reg)) {
                    continue;
                }
                match nodes.get(&d) {
                    Some(n) => {
                        let number = n.number;
                        if n.open {
                            let node = nodes.get_mut(&c).expect("read");
                            node.low = node.low.min(number);
                        }
                    }
                    None => {
                        let node = read(d, nodes.len())?;
                        nodes.insert(d, node);
                        group.push(d);
                        way.push((d, 0));
                    }
                }
                continue;
            }
            way.pop();
            let (number, low) = (nodes[&c].number, nodes[&c].low);
            if let Some(&(up, _)) = way.last() {
                let node = nodes.get_mut(&up).expect("read");
                node.low = node.low.min(low);
            }
            if low != number {
                continue;
            }
            // `c` and the contexts above it on `group` lead to each other: all of them see the
            // same writes, theirs and those of the groups they lead to, which are complete.
            let at = group.iter().rposition(|&g| g == c).expect("on the group");
            let members: Vec<usize> = group.drain(at..).collect();
            let mut found = BTreeSet::new();
            let mut known = true;
            for m in &members {
                let node = nodes.get_mut(m).expect("read");
                node.open = false;
                found.extend(node.writes.iter().copied());
                for d in &node.next {
                    match self.reached.borrow().get(&(*d, reg)) {
                        Some(Some(w)) => found.extend(w.iter().copied()),
                        Some(None) => known = false,
                        // One of this group.
                        None => {}
                    }
                }
            }
            let found = known.then(|| Rc::new(found.into_iter().collect::<Vec<_>>()));
            let mut reached = self.reached.borrow_mut();
            for m in members {
                reached.insert((m, reg), found.clone());
            }
        }
        self.reached.borrow().get(&(root, reg)).cloned().flatten()
    }

    /// Where the value register `reg` holds when the instruction at `at` reads it comes from.
    pub(super) fn val(&self, at: usize, reg: i64) -> Val {
        if let Some(v) = self.memo.borrow().get(&(at, reg)) {
            return v.clone();
        }
        // A value that depends on itself (a recursive `WITH`) adds nothing more to itself; one
        // that depends on too many others is not followed.
        if self.busy.borrow().len() > DEPTH {
            return Val::Unknown;
        }
        if !self.busy.borrow_mut().insert((at, reg)) {
            return Val::Nothing;
        }
        if !self.budget.spend(1) {
            self.busy.borrow_mut().remove(&(at, reg));
            return Val::Unknown;
        }
        // Written at several places, it is a value the program chose between (a `CASE`'s
        // branches, a subquery's row or its NULL), which carries no collation even when each is
        // the same column. A `Move` that leaves the register NULL behind the value it moved
        // away is no such choice: a comparison of NULL is NULL by any collation, and the way the
        // walk finds from it to a comparison is one the program does not take (a coroutine's
        // end goes back to where it was last resumed, which the walk does not tell apart).
        let v = match self.writers(at, reg) {
            Some(writers) if !self.budget.spend(writers.len() as u64) => Val::Unknown,
            Some(writers) => {
                let writers: Vec<usize> = writers.into_iter().filter(|&w| !self.moved_away(w, reg)).collect();
                match Val::join(writers.iter().map(|&w| self.written(w, reg))) {
                    Val::Column(s) if writers.len() > 1 => Val::Computed(BTreeSet::from([s])),
                    v => v,
                }
            }
            None => Val::Unknown,
        };
        self.busy.borrow_mut().remove(&(at, reg));
        self.memo.borrow_mut().insert((at, reg), v.clone());
        v
    }

    /// Where the value register `reg` holds when the comparison at `at` reads it comes from, as
    /// the comparison sees it: in a `RETURNING` clause, a register of the row the statement just
    /// wrote is that column of its table, with the table column's collation, whatever the value
    /// was computed from (`SET z = excluded.z` puts another table's value there). Elsewhere as
    /// [`Program::val`] finds it.
    pub(super) fn operand(&self, at: usize, reg: i64) -> Val {
        for &(insert, end) in &self.returning {
            if !(insert < at && at < end) {
                continue;
            }
            let row = &self.ops[insert];
            let Some([maker]) = self.writers(insert, row.p2).as_deref().and_then(|w| <[usize; 1]>::try_from(w).ok()) else { continue };
            let record = &self.ops[maker];
            if record.code == "MakeRecord" && (record.p1..record.p1 + record.p2).contains(&reg) && self.writers(at, reg) == self.writers(maker, reg) {
                return Val::Column(Source { cursor: row.p1, column: reg - record.p1 });
            }
        }
        self.val(at, reg)
    }

    /// Whether the instruction at `at` is a `Move` that leaves register `reg` NULL, the value it
    /// held moved to another.
    fn moved_away(&self, at: usize, reg: i64) -> bool {
        let op = &self.ops[at];
        op.code == "Move" && (op.p1..op.p1 + op.p3).contains(&reg) && !(op.p2..op.p2 + op.p3).contains(&reg)
    }

    /// The value the instruction at `at` writes into register `reg`.
    fn written(&self, at: usize, reg: i64) -> Val {
        let op = &self.ops[at];
        match op.code.as_str() {
            "Column" => self.column(at, op.p1, op.p2),
            "SCopy" | "IntCopy" | "Copy" if reg >= op.p2 => self.val(at, op.p1 + (reg - op.p2)),
            "Move" if (op.p2..op.p2 + op.p3).contains(&reg) => self.val(at, op.p1 + (reg - op.p2)),
            "Integer" | "Int64" | "Real" | "String8" | "String" | "Blob" | "Null" | "SoftNull" | "BeginSubrtn" | "Variable" | "Move" => Val::Constant,
            "Concat" => Val::computed([self.val(at, op.p1), self.val(at, op.p2)]),
            "Function" | "PureFunc" => match op.p4.as_deref().and_then(text_function) {
                Some(n) => Val::computed((0..n).map(|i| self.val(at, op.p2 + i))),
                None => Val::Unknown,
            },
            _ => Val::Unknown,
        }
    }

    /// What `cursor` reads, from the instruction that opened it (a duplicate of a built table,
    /// `OpenDup`, reads what the original does).
    pub(super) fn cursor(&self, cursor: i64) -> Option<Cursor> {
        let op = self.opener(cursor)?;
        let keys = op.p4.as_deref().and_then(key_collations);
        match op.code.as_str() {
            "OpenAutoindex" | "OpenEphemeral" | "SorterOpen" => Some(Cursor::Built { keys }),
            "OpenDup" => self.cursor(op.p2),
            "OpenPseudo" => Some(Cursor::Pseudo { record: op.p2 }),
            _ => Some(Cursor::Stored { db: op.p3, root: op.p2, keys }),
        }
    }

    fn opener(&self, cursor: i64) -> Option<&Op> {
        self.openers.get(&cursor).map(|&at| &self.ops[at])
    }

    /// The cursor whose records `cursor` reads: itself, or the original of a duplicate.
    fn origin(&self, cursor: i64) -> i64 {
        match self.opener(cursor) {
            Some(op) if op.code == "OpenDup" => op.p2,
            _ => cursor,
        }
    }

    /// The collations of the key of the index `cursor` reads.
    pub(super) fn key_collations(&self, cursor: i64) -> Option<Vec<String>> {
        match self.cursor(cursor)? {
            Cursor::Stored { keys, .. } | Cursor::Built { keys } => keys,
            Cursor::Pseudo { .. } => None,
        }
    }

    /// The value the instruction at `at` reads as column `column` of `cursor`: for a table or
    /// index of the file that column; for one SQLite builds, what the records it inserted hold
    /// there; for a sort's row, what the sort was given.
    pub(super) fn column(&self, at: usize, cursor: i64, column: i64) -> Val {
        match self.cursor(cursor) {
            Some(Cursor::Stored { .. }) => Val::Column(Source { cursor, column }),
            Some(Cursor::Built { .. }) => Val::join(self.inserted(cursor, column)),
            Some(Cursor::Pseudo { record }) => match self.writers(at, record) {
                Some(writers) => Val::join(writers.into_iter().map(|w| {
                    let op = &self.ops[w];
                    if op.code == "SorterData" { Val::join(self.inserted(op.p1, column)) } else { Val::Unknown }
                })),
                None => Val::Unknown,
            },
            None => Val::Unknown,
        }
    }

    /// Per instruction that inserts a record into the built table, index or sort `cursor`: what
    /// the record holds as its column `column`, each once.
    pub(super) fn inserted(&self, cursor: i64, column: i64) -> Vec<Val> {
        let mut out: Vec<Val> = Vec::new();
        let inserts = self.inserts.get(&self.origin(cursor)).map_or(&[][..], Vec::as_slice);
        if !self.budget.spend(inserts.len() as u64) {
            return vec![Val::Unknown];
        }
        for &at in inserts {
            let v = self.field(at, self.ops[at].p2, column);
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }

    /// As [`Program::inserted`], with each value that is one of several the program chose between
    /// taken apart into them: the rows of a `UNION ALL` in a subquery come in one register,
    /// written by each arm, and a `DISTINCT`, `GROUP BY` or sort of them compares the values of
    /// one arm with those of the others.
    pub(super) fn inserted_choices(&self, cursor: i64, column: i64) -> Vec<Val> {
        let mut out: Vec<Val> = Vec::new();
        let inserts = self.inserts.get(&self.origin(cursor)).map_or(&[][..], Vec::as_slice);
        if !self.budget.spend(inserts.len() as u64) {
            return vec![Val::Unknown];
        }
        for &at in inserts {
            let record = self.ops[at].p2;
            let Some(writers) = self.writers(at, record) else { return vec![Val::Unknown] };
            for w in writers {
                let op = &self.ops[w];
                let choices = if op.code == "MakeRecord" && op.p3 == record && (0..op.p2).contains(&column) {
                    self.choices(w, op.p1 + column)
                } else {
                    vec![Val::Unknown]
                };
                for v in choices {
                    if !out.contains(&v) {
                        out.push(v);
                    }
                }
            }
        }
        out
    }

    /// The values register `reg` can hold when the instruction at `at` reads it, one for each
    /// place that writes it, through the copies between: the rows of each arm of a compound
    /// select that come through it, each branch of a `CASE`.
    pub(super) fn choices(&self, at: usize, reg: i64) -> Vec<Val> {
        self.choices_within(at, reg, 0)
    }

    fn choices_within(&self, at: usize, reg: i64, depth: usize) -> Vec<Val> {
        let Some(writers) = self.writers(at, reg) else { return vec![Val::Unknown] };
        let writers: Vec<usize> = writers.into_iter().filter(|&w| !self.moved_away(w, reg)).collect();
        if depth > DEPTH || !self.budget.spend(1 + writers.len() as u64) {
            return vec![Val::Unknown];
        }
        let mut out = Vec::new();
        for w in writers {
            let op = &self.ops[w];
            let from = match op.code.as_str() {
                "SCopy" | "IntCopy" | "Copy" if reg >= op.p2 => Some(op.p1 + (reg - op.p2)),
                "Move" if (op.p2..op.p2 + op.p3).contains(&reg) => Some(op.p1 + (reg - op.p2)),
                _ => None,
            };
            match from {
                Some(from) => out.extend(self.choices_within(w, from, depth + 1)),
                None => out.push(self.written(w, reg)),
            }
        }
        out
    }

    /// What field `k` of the record in register `record` holds when the instruction at `at`
    /// reads it, from the `MakeRecord` that made it.
    pub(super) fn field(&self, at: usize, record: i64, k: i64) -> Val {
        let Some(writers) = self.writers(at, record) else { return Val::Unknown };
        Val::join(writers.into_iter().map(|w| {
            let op = &self.ops[w];
            if op.code == "MakeRecord" && op.p3 == record && (0..op.p2).contains(&k) { self.val(w, op.p1 + k) } else { Val::Unknown }
        }))
    }
}

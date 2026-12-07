//! What the instructions of a statement's program do, as the walk through it needs to know: the
//! registers each writes, where each can go on to, which instructions are part of which
//! subroutine, which registers a comparison can come to ask for, and how `EXPLAIN` writes the
//! operands of the instructions that compare.

use std::collections::{HashMap, HashSet};

use super::budget::Budget;
use super::program::{Edge, Op};

/// The registers an instruction writes, as the walk backwards sees it: where it stops. An
/// instruction that changes a value's type alone (`Affinity`, `Cast`) keeps where it comes from.
#[derive(Clone, Copy)]
pub(super) enum Writes {
    Nothing,
    /// `n` registers from the first.
    Range(i64, i64),
    /// Two such ranges.
    Ranges((i64, i64), (i64, i64)),
    /// Any it names: an instruction not known here.
    Named([i64; 3]),
}

impl Writes {
    pub(super) fn of(op: &Op) -> Writes {
        let one = |r: i64| Writes::Range(r, 1);
        match op.code.as_str() {
            // Write their second operand.
            "Integer" | "Int64" | "Real" | "String8" | "String" | "Blob" | "Variable" | "BeginSubrtn" | "SCopy" | "IntCopy" | "Not" | "BitNot" | "IsTrue"
            | "ZeroOrNull" | "Rowid" | "IdxRowid" | "NewRowid" | "Sequence" | "Count" | "SorterData" | "RowData" | "VInitIn" | "GetSubtype" | "Param"
            | "OffsetLimit" | "ReadCookie" | "CreateBtree" | "Pagecount" | "MaxPgcnt" | "JournalMode" => one(op.p2),
            // Write their third.
            "Column" | "MakeRecord" | "Function" | "PureFunc" | "Concat" | "Add" | "Subtract" | "Multiply" | "Divide" | "Remainder" | "BitAnd" | "BitOr"
            | "ShiftLeft" | "ShiftRight" | "And" | "Or" | "Offset" | "VColumn" | "AggValue" | "AggStep" | "AggStep1" | "AggInverse" | "RowSetRead"
            | "Program" => one(op.p3),
            // Write their first (an address, a count, an accumulator's result).
            "SoftNull" | "Gosub" | "InitCoroutine" | "Yield" | "AggFinal" | "AddImm" | "IfPos" | "IfNotZero" | "DecrJumpZero" | "MemMax" | "MustBeInt"
            | "CollSeq" => one(op.p1),
            "Null" => Writes::Range(op.p2, (op.p3 - op.p2).max(0) + 1),
            "Copy" => Writes::Range(op.p2, op.p3 + 1),
            // Moves its first operands into its second and leaves them NULL.
            "Move" => Writes::Ranges((op.p2, op.p3), (op.p1, op.p3)),
            "Checkpoint" => Writes::Range(op.p3, 3),
            // `IfNullRow` makes its register NULL for a missing row of an outer join, which keeps
            // where its value comes from otherwise.
            code if KEEPS.contains(&code) => Writes::Nothing,
            _ => Writes::Named([op.p1, op.p2, op.p3]),
        }
    }

    /// The registers it writes.
    pub(super) fn registers(self) -> Vec<i64> {
        let range = |(from, n): (i64, i64)| from..from + n.max(0);
        match self {
            Writes::Nothing => Vec::new(),
            Writes::Range(from, n) => range((from, n)).collect(),
            Writes::Ranges(a, b) => range(a).chain(range(b)).collect(),
            Writes::Named(regs) => {
                let mut r = regs.to_vec();
                r.sort_unstable();
                r.dedup();
                r
            }
        }
    }

    pub(super) fn touches(self, reg: i64) -> bool {
        let within = |(from, n): (i64, i64)| (from..from + n.max(0)).contains(&reg);
        match self {
            Writes::Nothing => false,
            Writes::Range(from, n) => within((from, n)),
            Writes::Ranges(a, b) => within(a) || within(b),
            Writes::Named(regs) => regs.contains(&reg),
        }
    }
}

/// Per instruction, the `Gosub`s that call a subroutine it is part of, as an index into a list
/// of such lists, each kept once (the first empty). A subroutine's instructions are those its
/// start leads to up to its `Return`s, past the subroutines it calls (a `Gosub` goes on after
/// itself): found for all subroutines at once, a bit for each, which the program's flow carries
/// until no instruction's bits change. None when that takes more than `budget`.
pub(super) fn subroutines(ops: &[Op], succs: &[Vec<(usize, Edge)>], budget: &Budget<'_>) -> Option<(Vec<usize>, Vec<Vec<usize>>)> {
    let n = ops.len();
    let mut starts: Vec<usize> = Vec::new();
    let mut calls: HashMap<usize, (usize, Vec<usize>)> = HashMap::new();
    for (g, op) in ops.iter().enumerate() {
        if let Ok(start) = usize::try_from(op.p2)
            && op.code == "Gosub"
            && start < n
        {
            let k = starts.len();
            let (_, of) = calls.entry(start).or_insert_with(|| {
                starts.push(start);
                (k, Vec::new())
            });
            of.push(g);
        }
    }
    let words = starts.len().div_ceil(64).max(1);
    if !budget.spend((words * n) as u64) {
        return None;
    }
    let mut inside = vec![vec![0u64; words]; n];
    let mut queued = vec![false; n];
    let mut todo = std::collections::VecDeque::new();
    for (k, &start) in starts.iter().enumerate() {
        inside[start][k / 64] |= 1 << (k % 64);
        if !std::mem::replace(&mut queued[start], true) {
            todo.push_back(start);
        }
    }
    let mut bits = vec![0u64; words];
    while let Some(x) = todo.pop_front() {
        queued[x] = false;
        bits.copy_from_slice(&inside[x]);
        // A subroutine ends at its `Return`s, and goes on past a call of another one.
        let onward: Vec<usize> = match ops[x].code.as_str() {
            "Return" => Vec::new(),
            "Gosub" => (x + 1 < n).then_some(x + 1).into_iter().collect(),
            _ => succs[x].iter().map(|&(y, _)| y).collect(),
        };
        for y in onward {
            if !budget.spend(words as u64) {
                return None;
            }
            if bits.iter().zip(&inside[y]).any(|(b, i)| b & !i != 0) {
                for (i, b) in inside[y].iter_mut().zip(&bits) {
                    *i |= b;
                }
                if !std::mem::replace(&mut queued[y], true) {
                    todo.push_back(y);
                }
            }
        }
    }
    let mut contexts: Vec<Vec<usize>> = vec![Vec::new()];
    let mut known: HashMap<Vec<u64>, usize> = HashMap::from([(vec![0u64; words], 0)]);
    let context = inside
        .into_iter()
        .map(|set| {
            *known.entry(set).or_insert_with_key(|set| {
                let mut gosubs: Vec<usize> =
                    (0..starts.len()).filter(|k| set[k / 64] & (1 << (k % 64)) != 0).flat_map(|k| calls[&starts[k]].1.iter().copied()).collect();
                gosubs.sort_unstable();
                contexts.push(gosubs);
                contexts.len() - 1
            })
        })
        .collect();
    Some((context, contexts))
}

/// The stretches of `ops` where a `RETURNING` clause reads the row the statement wrote: from each
/// `Insert` into a table of the file (a cursor `OpenWrite` opened) to the next `Insert` into a
/// table SQLite builds whose rows a `ResultRow` hands out, with no other row written into a table
/// of the file between them.
pub(super) fn returning(ops: &[Op]) -> Vec<(usize, usize)> {
    // A cursor number can be opened more than once (to read a table, then to write it).
    let opened = |by: &str| -> HashSet<i64> { ops.iter().filter(|o| o.code == by).map(|o| o.p1).collect() };
    let (written, built) = (opened("OpenWrite"), opened("OpenEphemeral"));
    // The built tables whose rows a `ResultRow` hands out: read by a run of `Column`s that ends
    // in one.
    let mut handed: HashSet<i64> = HashSet::new();
    let mut run: Vec<i64> = Vec::new();
    for op in ops {
        match op.code.as_str() {
            "Column" => run.push(op.p1),
            "ResultRow" => handed.extend(run.drain(..).filter(|c| built.contains(c))),
            _ => run.clear(),
        }
    }
    let mut out = Vec::new();
    let mut row = None;
    for (at, op) in ops.iter().enumerate() {
        if op.code != "Insert" {
            continue;
        }
        if written.contains(&op.p1) {
            row = Some(at);
        } else if handed.contains(&op.p1)
            && let Some(row) = row.take()
        {
            out.push((row, at));
        }
    }
    out
}

/// The registers whose values the walk back from a comparison can ask for: those the
/// comparisons read, the records inserted into tables and sorts SQLite builds and the rows of
/// sorts, and what those are copied, computed or made from. Only their writes are followed
/// ([`Flow`]): a program has many more registers (addresses, counters, flags), and each would cost
/// bits at every instruction.
pub(super) fn read_registers(ops: &[Op], writes: &[Writes]) -> HashSet<i64> {
    let range = |from: i64, n: i64| from..from + n.max(0);
    let mut writers: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut todo: Vec<i64> = Vec::new();
    for (at, op) in ops.iter().enumerate() {
        for r in writes[at].registers() {
            writers.entry(r).or_default().push(at);
        }
        match op.code.as_str() {
            "Eq" | "Ne" | "Lt" | "Le" | "Gt" | "Ge" => todo.extend([op.p1, op.p3]),
            "Compare" => {
                for k in compared_fields(ops, at).unwrap_or_default() {
                    todo.extend([op.p1 + k, op.p2 + k]);
                }
            }
            "Function" | "PureFunc" => todo.extend(range(op.p2, compared_arguments(ops, at).unwrap_or(0))),
            "SeekGE" | "SeekGT" | "SeekLE" | "SeekLT" | "IdxGE" | "IdxGT" | "IdxLE" | "IdxLT" | "Found" | "NotFound" | "NoConflict" | "IfNoHope" => {
                let n = op.p4.as_deref().and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
                todo.extend(range(op.p3, n.max(1)));
            }
            "IdxInsert" | "Insert" | "SorterInsert" | "OpenPseudo" => todo.push(op.p2),
            _ => {}
        }
    }
    let mut read = HashSet::new();
    while let Some(r) = todo.pop() {
        if !read.insert(r) {
            continue;
        }
        for &w in writers.get(&r).map_or(&[][..], Vec::as_slice) {
            let op = &ops[w];
            match op.code.as_str() {
                "SCopy" | "IntCopy" | "Copy" if r >= op.p2 => todo.push(op.p1 + (r - op.p2)),
                "Move" if range(op.p2, op.p3).contains(&r) => todo.push(op.p1 + (r - op.p2)),
                "Concat" => todo.extend([op.p1, op.p2]),
                "Function" | "PureFunc" => todo.extend(op.p4.as_deref().and_then(text_function).map_or(0..0, |n| range(op.p2, n))),
                "MakeRecord" if op.p3 == r => todo.extend(range(op.p1, op.p2)),
                _ => {}
            }
        }
    }
    read
}

/// Instructions that write no register, or change one in place in a way that keeps where its
/// value comes from; their operands are cursors, addresses, counts and registers they read.
const KEEPS: &[&str] = &[
    "Affinity", "RealAffinity", "Cast", "TypeCheck", "ClrSubtype", "SetSubtype", "IfNullRow", "Eq", "Ne", "Lt", "Le", "Gt", "Ge", "ElseEq", "IsNull",
    "NotNull", "If", "IfNot", "IsType", "Filter", "FilterAdd", "SeekGE", "SeekGT", "SeekLE", "SeekLT", "SeekScan", "SeekHit", "SeekRowid", "NotExists",
    "IdxGE", "IdxGT", "IdxLE", "IdxLT", "Found", "NotFound", "NoConflict", "IfNoHope", "ResultRow", "IdxInsert", "SorterInsert", "Insert", "IdxDelete",
    "Delete", "Once", "Goto", "Init", "Halt", "HaltIfNull", "Rewind", "Next", "Prev", "Last", "SorterSort", "Sort", "SorterNext", "SorterCompare", "IfEmpty",
    "IfSizeBetween", "SequenceTest", "OpenRead", "OpenWrite", "ReopenIdx", "OpenAutoindex", "OpenEphemeral", "OpenDup", "OpenPseudo", "SorterOpen",
    "ColumnsUsed", "Explain", "Transaction", "DeferredSeek", "FinishSeek", "Compare", "Jump", "Noop", "Close", "NullRow", "Return", "EndCoroutine",
    "RowSetAdd", "RowSetTest", "ResetSorter", "ResetCount", "FkCounter", "FkIfZero", "FkCheck", "TableLock", "CursorHint", "CursorLock", "CursorUnlock",
    "ReleaseReg", "Abortable", "Trace", "Expire", "VFilter", "VNext", "VOpen", "VBegin", "Permutation", "IFindKey", "SeekEnd", "RowCell",
];

/// The instructions that open a cursor: its number is their first operand.
pub(super) const OPENS: &[&str] = &["OpenRead", "OpenWrite", "ReopenIdx", "OpenAutoindex", "OpenEphemeral", "OpenDup", "OpenPseudo", "SorterOpen"];

/// Instructions that may go on at their second operand instead of the next one (SQLite's `jump`
/// and `jump0` instructions, and the two it does not mark).
const JUMPS: &[&str] = &[
    "VFilter", "MustBeInt", "Once", "If", "IfNot", "IsType", "IfNullRow", "SeekLT", "SeekLE", "SeekGE", "SeekGT", "IfNoHope", "NoConflict", "NotFound",
    "Found", "SeekRowid", "NotExists", "Last", "IfSizeBetween", "SorterSort", "Sort", "Rewind", "IfEmpty", "SorterNext", "Prev", "Next", "IdxLE", "IdxGT",
    "IdxLT", "IdxGE", "IFindKey", "RowSetRead", "RowSetTest", "Program", "FkIfZero", "IsNull", "NotNull", "Ne", "Eq", "Gt", "Le", "Lt", "Ge", "ElseEq",
    "IfPos", "IfNotZero", "DecrJumpZero", "IncrVacuum", "VNext", "Filter", "SorterCompare", "SequenceTest",
];

/// Per register, the instructions that jump through it: the `Gosub`s that put a return address
/// there and the `Yield`s that swap one, and the coroutine `InitCoroutine` sets up in it. Each
/// `Return` and `Yield` looks up its own, so a program of many is not read once for each.
pub(super) struct Index {
    gosubs: HashMap<i64, Vec<usize>>,
    yields: HashMap<i64, Vec<usize>>,
    coroutines: HashMap<i64, std::ops::RangeInclusive<usize>>,
}

impl Index {
    pub(super) fn of(ops: &[Op]) -> Index {
        let mut gosubs: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut yields: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut ends: HashMap<i64, Vec<usize>> = HashMap::new();
        let mut starts: HashMap<i64, i64> = HashMap::new();
        for (at, op) in ops.iter().enumerate() {
            match op.code.as_str() {
                "Gosub" => gosubs.entry(op.p1).or_default().push(at),
                "Yield" => yields.entry(op.p1).or_default().push(at),
                "EndCoroutine" => ends.entry(op.p1).or_default().push(at),
                // The register's first `InitCoroutine` sets up its coroutine.
                "InitCoroutine" => {
                    starts.entry(op.p1).or_insert(op.p3);
                }
                _ => {}
            }
        }
        // A coroutine runs from where it starts up to its first `EndCoroutine` after that.
        let coroutines = starts
            .into_iter()
            .filter_map(|(reg, start)| {
                let start = usize::try_from(start).ok()?;
                let end = *ends.get(&reg)?.iter().find(|&&e| e >= start)?;
                Some((reg, start..=end))
            })
            .collect();
        Index { gosubs, yields, coroutines }
    }

    fn of_reg(map: &HashMap<i64, Vec<usize>>, reg: i64) -> &[usize] {
        map.get(&reg).map_or(&[][..], Vec::as_slice)
    }
}

/// The instructions that can run right after the one at `at`.
pub(super) fn successors(ops: &[Op], index: &Index, at: usize, op: &Op) -> Vec<(i64, Edge)> {
    let next = at as i64 + 1;
    let plain = |v: Vec<i64>| v.into_iter().map(|a| (a, Edge::Plain)).collect::<Vec<_>>();
    let yields = |reg: i64| Index::of_reg(&index.yields, reg).iter().map(|&y| (y, &ops[y]));
    match op.code.as_str() {
        "Goto" | "Init" => plain(vec![op.p2]),
        "Halt" => Vec::new(),
        "Jump" => plain(vec![op.p1, op.p2, op.p3]),
        "Gosub" => vec![(op.p2, Edge::Call)],
        "Return" => {
            let mut v: Vec<(i64, Edge)> = Index::of_reg(&index.gosubs, op.p1).iter().map(|&g| (g as i64 + 1, Edge::Return { call: g })).collect();
            if op.p3 == 1 {
                v.push((next, Edge::Plain));
            }
            v
        }
        "InitCoroutine" => plain(vec![if op.p2 != 0 { op.p2 } else { next }]),
        "Yield" => match index.coroutines.get(&op.p1).cloned() {
            // From the caller into the body, where it starts or after its last `Yield`.
            Some(body) if !body.contains(&at) => {
                plain(std::iter::once(*body.start() as i64).chain(yields(op.p1).filter(|(y, _)| body.contains(y)).map(|(y, _)| y as i64 + 1)).collect())
            }
            // From the body back to the caller, after the `Yield` that resumed it.
            Some(body) => plain(yields(op.p1).filter(|(y, _)| !body.contains(y)).map(|(y, _)| y as i64 + 1).collect()),
            None => plain(yields(op.p1).map(|(y, _)| y as i64 + 1).chain([next]).collect()),
        },
        // A coroutine's end goes on where its caller's `Yield` says.
        "EndCoroutine" => plain(yields(op.p1).filter(|(_, o)| o.p2 != 0).map(|(_, o)| o.p2).collect()),
        // Goes on after the search that follows it, or at that search's second operand.
        "SeekScan" => plain(vec![next, op.p2, ops.get(at + 1).map_or(next, |o| o.p2)]),
        code if JUMPS.contains(&code) && op.p2 > 0 => plain(vec![next, op.p2]),
        _ => plain(vec![next]),
    }
}

/// The number of arguments of a function `EXPLAIN` writes as `lower(1)`, when its result is its
/// arguments' text, changed or chosen: such a result is a value computed from them. Others
/// (`length`, `typeof`, an aggregate) are not followed.
pub(super) fn text_function(p4: &str) -> Option<i64> {
    let (name, rest) = p4.split_once('(')?;
    let n: i64 = rest.strip_suffix(')')?.parse().ok()?;
    const TEXT: &[&str] = &[
        "lower", "upper", "trim", "ltrim", "rtrim", "substr", "substring", "replace", "printf", "format", "concat", "concat_ws", "coalesce", "ifnull",
        "nullif", "iif", "if", "min", "max", "char", "unistr", "quote",
    ];
    (TEXT.contains(&name.to_ascii_lowercase().as_str()) && n > 0).then_some(n)
}

/// For the `Compare` at `at`: per key column, which register of the two rows it compares, from
/// the first of each. In order, or as the `Permutation` right before it says when the `Compare`
/// is permuted (`P5` 1: a compound select sorted by other columns than its first), which
/// `EXPLAIN` writes as `[1,0]`. None when that is not there.
pub(super) fn compared_fields(ops: &[Op], at: usize) -> Option<Vec<i64>> {
    let op = &ops[at];
    let n = usize::try_from(op.p3).ok()?;
    if op.p5 & 1 == 0 {
        return Some((0..n as i64).collect());
    }
    let before = ops.get(at.checked_sub(1)?).filter(|o| o.code == "Permutation")?;
    let fields: Vec<i64> = before.p4.as_deref()?.strip_prefix('[')?.strip_suffix(']')?.split(',').map(|f| f.trim().parse().ok()).collect::<Option<_>>()?;
    (fields.len() >= n).then(|| fields[..n].to_vec())
}

/// For the `Function` at `at`: how many arguments it compares with each other by the collation
/// of the `CollSeq` right before it, when it is a scalar `min`, `max` or `nullif` (the first
/// argument's collation that has one decides). `EXPLAIN` writes `nullif(2)` but `max(-3)`: the
/// arguments of `min` and `max` are the registers from `P2` on that hold a constant (`P1` has a
/// bit for each) or that the instructions just before write, each after the one before it (SQLite
/// computes them in order; a register written before the previous argument holds part of one).
pub(super) fn compared_arguments(ops: &[Op], at: usize) -> Option<i64> {
    let op = &ops[at];
    let (name, count) = op.p4.as_deref()?.split_once('(')?;
    if !["min", "max", "nullif"].iter().any(|f| f.eq_ignore_ascii_case(name)) || ops.get(at.checked_sub(1)?)?.code != "CollSeq" {
        return None;
    }
    if let Some(n) = count.strip_suffix(')').and_then(|n| n.parse::<i64>().ok()).filter(|&n| n > 0) {
        return Some(n);
    }
    // Per register: where the instructions before last write it.
    let from = at.saturating_sub(64);
    let mut last: HashMap<i64, usize> = HashMap::new();
    for (x, o) in ops[from..at - 1].iter().enumerate() {
        for r in Writes::of(o).registers() {
            last.insert(r, from + x);
        }
    }
    let mut after = from;
    let mut n = 0;
    loop {
        if n < 32 && op.p1 & (1 << n) != 0 {
            n += 1;
            continue;
        }
        match last.get(&(op.p2 + n)) {
            Some(&x) if x >= after => {
                after = x;
                n += 1;
            }
            _ => break,
        }
    }
    (n > 1).then_some(n)
}

/// The collations of an index key as `EXPLAIN` writes them: `k(3,ci,,-B)` for a key of three
/// columns by `ci`, by none (binary) and descending by `BINARY` (written `B`); `N.` before a name
/// is where NULLs sort.
pub(super) fn key_collations(p4: &str) -> Option<Vec<String>> {
    let inner = p4.strip_prefix("k(")?.strip_suffix(')')?;
    let mut parts = inner.split(',');
    parts.next()?;
    Some(
        parts
            .map(|p| {
                let p = p.trim_start_matches('-').trim_start_matches("N.");
                if p.is_empty() || p == "B" { "BINARY".to_string() } else { p.to_string() }
            })
            .collect(),
    )
}

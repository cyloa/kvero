//! Which writes of a register reach each instruction of a program ("reaching definitions"),
//! for every register at once: each write is a bit, and the program is followed forwards until
//! no instruction's set of bits changes.
//!
//! The sets are kept for the first instruction of each run of instructions that SQLite goes
//! through one after the other (a "block": no jump leads into it but to its first, none leaves
//! it but from its last). The set of an instruction inside one is its block's with the writes
//! of the instructions before it in the block, which a question about one register finds by
//! looking back over them.
//!
//! A subroutine is followed once for all its calls. What reaches its start is, per register, a
//! bit of its own ("the caller's"), which its `Return` turns back into the writes that reached the
//! `Gosub` it goes back to. So a value written before one call does not come out after another.

use std::collections::{HashMap, HashSet, VecDeque};

use super::budget::Budget;
use super::instructions::Writes;
use super::program::{Edge, Op};

/// How many words of bits all blocks may hold together: a few megabytes.
const WORDS: usize = 1 << 19;

/// The number of a register the flow does not follow.
const NONE: usize = usize::MAX;

/// The highest register the flow follows: SQLite numbers its registers from 1 up, a few for
/// each instruction at most.
const REGISTERS: i64 = 1 << 20;

pub(super) struct Flow {
    /// Per register: its number among those it follows, [`NONE`] for one it does not.
    index: Vec<usize>,
    /// Per register by that number: its writes, each `(bit, instruction)`.
    writes: Vec<Vec<(usize, usize)>>,
    /// Per instruction: the numbers of the registers it writes.
    written: Vec<Vec<usize>>,
    /// The first of the bits that stand for the caller's writes of each register.
    callers: usize,
    /// Per instruction: its block; per block: its first instruction.
    block: Vec<usize>,
    first: Vec<usize>,
    /// Per block: the bits that reach its first instruction.
    reach: Vec<Vec<u64>>,
}

/// The bits of a set.
fn has(set: &[u64], bit: usize) -> bool {
    set[bit / 64] & (1 << (bit % 64)) != 0
}

fn clear(set: &mut [u64], bit: usize) {
    set[bit / 64] &= !(1 << (bit % 64));
}

impl Flow {
    /// The flow of the registers `read` of the program `ops`, whose instructions go on to
    /// `succs`, write `writes`, and whose `Gosub`s return through `returns`. None when it would
    /// take more work than `budget` has left, or too much memory.
    pub(super) fn new(
        ops: &[Op],
        succs: &[Vec<(usize, Edge)>],
        writes: &[Writes],
        returns: &HashMap<usize, Vec<usize>>,
        read: &HashSet<i64>,
        budget: &Budget<'_>,
    ) -> Option<Flow> {
        let n = ops.len();
        let top = read.iter().copied().max().unwrap_or(0);
        if read.iter().any(|&r| r < 0) || top > REGISTERS {
            return None;
        }
        let mut index = vec![NONE; top as usize + 1];
        let mut regs: Vec<Vec<(usize, usize)>> = Vec::new();
        // Per instruction: the numbers of the registers it writes, and the bits of its writes.
        let mut written: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
        // Per bit of a write: the number of its register.
        let mut reg_of: Vec<usize> = Vec::new();
        for &r in read {
            index[r as usize] = regs.len();
            regs.push(Vec::new());
        }
        for (x, w) in writes.iter().enumerate() {
            for r in w.registers() {
                let Some(&ri) = usize::try_from(r).ok().and_then(|r| index.get(r)).filter(|&&ri| ri != NONE) else { continue };
                let bit = reg_of.len();
                regs[ri].push((bit, x));
                written[x].push((ri, bit));
                reg_of.push(ri);
            }
        }
        let (block, first) = blocks(succs);
        let blocks = first.len();
        let callers = reg_of.len();
        let words = (callers + regs.len()).div_ceil(64).max(1);
        if words.saturating_mul(blocks) > WORDS || !budget.spend((words * (n + blocks)) as u64) {
            return None;
        }
        let mut all_callers = vec![0u64; words];
        for ri in 0..regs.len() {
            all_callers[(callers + ri) / 64] |= 1 << ((callers + ri) % 64);
        }
        // The last instruction of each block.
        let last: Vec<usize> = (0..blocks).map(|b| first.get(b + 1).map_or(n, |&f| f) - 1).collect();
        // What leaves a block, into `o`: what reached it, and for each of its instructions in
        // turn, without the earlier writes of the registers it writes, and with its own.
        let out = |b: usize, reach: &[Vec<u64>], o: &mut Vec<u64>| {
            o.clear();
            o.extend_from_slice(&reach[b]);
            for w in &written[first[b]..=last[b]] {
                for &(ri, _) in w {
                    for &(bit, _) in &regs[ri] {
                        clear(o, bit);
                    }
                    clear(o, callers + ri);
                }
                for &(_, bit) in w {
                    o[bit / 64] |= 1 << (bit % 64);
                }
            }
        };
        let mut reach = vec![vec![0u64; words]; blocks];
        let mut queued = vec![true; blocks];
        let mut todo: VecDeque<usize> = (0..blocks).collect();
        let (mut o, mut from_call, mut back) = (Vec::with_capacity(words), Vec::with_capacity(words), vec![0u64; words]);
        let mut changed = Vec::new();
        while let Some(b) = todo.pop_front() {
            queued[b] = false;
            let x = last[b];
            if !budget.spend(((1 + last[b] - first[b] + succs[x].len()) * words) as u64) {
                return None;
            }
            out(b, &reach, &mut o);
            changed.clear();
            for &(y, edge) in &succs[x] {
                let add: &[u64] = match edge {
                    Edge::Plain => &o,
                    Edge::Call => &all_callers,
                    // Back from a subroutine: its own writes, and for each register it may leave
                    // as it was (its caller's bit reached the `Return`), what reached the call.
                    Edge::Return { call } => {
                        out(block[call], &reach, &mut from_call);
                        let mut kept = 0;
                        for i in 0..words {
                            let (mine, theirs, caller) = (o[i], from_call[i], all_callers[i]);
                            let mut w = (mine & !caller) | (theirs & caller & mine);
                            let mut writes = theirs & !caller;
                            while writes != 0 {
                                let bit = i * 64 + writes.trailing_zeros() as usize;
                                writes &= writes - 1;
                                kept += 1;
                                if has(&o, callers + reg_of[bit]) {
                                    w |= 1 << (bit % 64);
                                }
                            }
                            back[i] = w;
                        }
                        if !budget.spend(kept) {
                            return None;
                        }
                        &back
                    }
                };
                let to = &mut reach[block[y]];
                if add.iter().zip(to.iter()).any(|(a, r)| a & !r != 0) {
                    for (r, a) in to.iter_mut().zip(add) {
                        *r |= a;
                    }
                    changed.push(block[y]);
                }
            }
            // What reaches a `Gosub` goes on after it through its subroutine's `Return`s.
            if ops[x].code == "Gosub" {
                changed.extend(returns.get(&x).into_iter().flatten().map(|&r| block[r]));
            }
            for &c in &changed {
                if !std::mem::replace(&mut queued[c], true) {
                    todo.push_back(c);
                }
            }
        }
        let written = written.into_iter().map(|w| w.into_iter().map(|(ri, _)| ri).collect()).collect();
        Some(Flow { index, writes: regs, written, callers, block, first, reach })
    }

    /// The instructions whose writes of register `reg` reach the one at `at`, and whether the
    /// caller's do (`at` is in a subroutine that may leave the register as its caller had it).
    /// None for a register it does not follow.
    pub(super) fn reaching(&self, at: usize, reg: i64) -> Option<(Vec<usize>, bool)> {
        let ri = self.number(reg)?;
        let b = self.block[at];
        // Written before it in its block: that write alone.
        if let Some(x) = (self.first[b]..at).rev().find(|&x| self.written[x].contains(&ri)) {
            return Some((vec![x], false));
        }
        Some(self.of_register(&self.reach[b], ri))
    }

    /// The bits that reach the instruction at `at`: its block's, with the writes of the
    /// instructions before it there.
    pub(super) fn at(&self, at: usize) -> Vec<u64> {
        let b = self.block[at];
        let mut set = self.reach[b].clone();
        for x in self.first[b]..at {
            for &ri in &self.written[x] {
                for &(bit, w) in &self.writes[ri] {
                    if w == x {
                        set[bit / 64] |= 1 << (bit % 64);
                    } else {
                        clear(&mut set, bit);
                    }
                }
                clear(&mut set, self.callers + ri);
            }
        }
        set
    }

    /// In the bits `set` (of [`Flow::at`], or several of them together): the writes of register
    /// `reg`, and whether its caller's bit is there. None for a register it does not follow.
    pub(super) fn in_set(&self, set: &[u64], reg: i64) -> Option<(Vec<usize>, bool)> {
        Some(self.of_register(set, self.number(reg)?))
    }

    /// The number of a register it follows.
    fn number(&self, reg: i64) -> Option<usize> {
        usize::try_from(reg).ok().and_then(|r| self.index.get(r)).copied().filter(|&ri| ri != NONE)
    }

    fn of_register(&self, set: &[u64], ri: usize) -> (Vec<usize>, bool) {
        let found = self.writes[ri].iter().filter(|(bit, _)| has(set, *bit)).map(|&(_, x)| x).collect();
        (found, has(set, self.callers + ri))
    }

    /// How many words its sets have.
    pub(super) fn words(&self) -> usize {
        self.reach.first().map_or(0, Vec::len)
    }
}

/// The blocks of a program whose instructions go on to `succs`: per instruction its block, and
/// per block its first instruction. A block ends at an instruction that may go on elsewhere than
/// to the next one (or not at all), and before one that something other than the one before it
/// leads to.
fn blocks(succs: &[Vec<(usize, Edge)>]) -> (Vec<usize>, Vec<usize>) {
    let n = succs.len();
    let mut starts = vec![false; n];
    if n > 0 {
        starts[0] = true;
    }
    for (x, out) in succs.iter().enumerate() {
        if let [(y, Edge::Plain)] = out.as_slice()
            && *y == x + 1
        {
            continue;
        }
        if x + 1 < n {
            starts[x + 1] = true;
        }
        for &(y, _) in out {
            starts[y] = true;
        }
    }
    let mut block = Vec::with_capacity(n);
    let mut first = Vec::new();
    for (x, &s) in starts.iter().enumerate() {
        if s {
            first.push(x);
        }
        block.push(first.len() - 1);
    }
    (block, first)
}

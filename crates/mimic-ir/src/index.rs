//! The flat view of a function the analyses share (docs/plan/ir-framework.md):
//! every instruction and every region numbered in one walk, and what is
//! known of each value kept in arrays indexed by those numbers, not in
//! maps, nor found again by walking the function for each question.
//!
//! * An instruction's number ([`InstId`]) is its place in the walk: each
//!   instruction before the regions inside it, a region's instructions in
//!   order. So "earlier in the walk" is a comparison of two numbers.
//! * A region's number ([`RegionId`]): 0 is the function's body.
//! * For each value (values are numbered densely already, [`Val`]): the
//!   instruction defining it, and the places reading it, all of them in one
//!   array, each value's run of it found by an offset (no list of its own).
//!
//! It is built from a function as it stands and borrows it: a pass that
//! changes the function builds it again after (one walk, no maps).
//!
//! [`BitSet`] and [`Worklist`] are the pieces of the fixed-point analyses
//! built on it: a set of values or instructions one bit each, and a queue
//! of the values whose facts changed, each queued once at a time.

use crate::{Inst, Op, Region, Val};

/// An instruction's number in [`Index`].
pub type InstId = u32;
/// A region's number in [`Index`] (0: the function's body).
pub type RegionId = u32;

/// No instruction (a value with no defining instruction in the function:
/// a number past those it counts).
pub const NONE: u32 = u32::MAX;

/// Which of its owner's regions a region is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The function's body.
    Body,
    /// An `if`'s branch taken when its condition is true.
    Then,
    /// An `if`'s other branch.
    Else,
    /// A loop's region run when it ends (`done`).
    Done,
    /// A loop's step.
    Step,
}

/// A region of the function.
#[derive(Clone, Copy, Debug)]
pub struct RegionInfo<'f> {
    pub region: &'f Region,
    /// The instruction holding it ([`NONE`] for the body).
    pub owner: InstId,
    pub kind: Kind,
    /// The number the first instruction in it has, or would have (the next
    /// number after the instructions before it, when it is empty): where it
    /// starts in the walk.
    pub start: InstId,
}

/// A place reading a value: an instruction's operand, or what a region yields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum User {
    Inst(InstId),
    Result(RegionId),
}

/// The flat view of a function (see the module's text).
pub struct Index<'f> {
    /// Each instruction by its number.
    pub insts: Vec<&'f Inst>,
    /// The region each instruction is in.
    pub region_of: Vec<RegionId>,
    /// The number after the last instruction inside each instruction's
    /// regions: `k + 1 .. ends[k]` are the instructions inside `k`.
    pub ends: Vec<InstId>,
    /// The regions inside each instruction: an `if`'s branches (then,
    /// else), a loop's `done` ([`NONE`] when it has none) and step.
    pub inner: Vec<[RegionId; 2]>,
    /// Each region by its number.
    pub regions: Vec<RegionInfo<'f>>,
    /// The instruction defining each value ([`NONE`]: a value no instruction
    /// here defines). A loop defines its state and index too.
    def: Vec<InstId>,
    /// Value `v`'s readers are `users[at[v] .. at[v + 1]]`, in the walk's
    /// order (a region's result where the region starts).
    at: Vec<u32>,
    users: Vec<User>,
}

impl<'f> Index<'f> {
    /// The index of the function whose body is `body` and which numbers
    /// `values` values.
    pub fn new(body: &'f Region, values: u32) -> Index<'f> {
        let mut ix = Index { insts: Vec::new(), region_of: Vec::new(), ends: Vec::new(), inner: Vec::new(), regions: Vec::new(), def: vec![NONE; values as usize], at: Vec::new(), users: Vec::new() };
        // (each read as (value, reader), in the walk's order: a region's
        // result at its start, before its first instruction; then placed
        // by value, keeping that order)
        let mut reads: Vec<(u32, User)> = Vec::new();
        ix.walk(body, NONE, Kind::Body, &mut reads);
        let n = values as usize;
        let mut at = vec![0u32; n + 1];
        for &(v, _) in &reads {
            if (v as usize) < n {
                at[v as usize + 1] += 1;
            }
        }
        for k in 0..n {
            at[k + 1] += at[k];
        }
        let mut next = at.clone();
        let mut users = vec![User::Result(0); at[n] as usize];
        for &(v, u) in &reads {
            if let Some(k) = next.get_mut(v as usize).filter(|_| (v as usize) < n) {
                users[*k as usize] = u;
                *k += 1;
            }
        }
        ix.users = users;
        ix.at = at;
        ix
    }

    fn walk(&mut self, r: &'f Region, owner: InstId, kind: Kind, reads: &mut Vec<(u32, User)>) {
        let id = self.regions.len() as RegionId;
        let start = self.insts.len() as InstId;
        self.regions.push(RegionInfo { region: r, owner, kind, start });
        if let Some(v) = r.result {
            reads.push((v.0, User::Result(id)));
        }
        for i in &r.insts {
            let me = self.insts.len() as InstId;
            self.insts.push(i);
            self.region_of.push(id);
            self.ends.push(me + 1);
            self.inner.push([NONE, NONE]);
            self.define(i.dst, me);
            if let Op::Loop { var, index, .. } = &i.op {
                self.define(*var, me);
                if let Some(x) = index {
                    self.define(*x, me);
                }
            }
            i.op.each_operand(&mut |v| reads.push((v.0, User::Inst(me))));
            match &i.op {
                Op::If { then, els, .. } => {
                    self.inner[me as usize][0] = self.regions.len() as RegionId;
                    self.walk(then, me, Kind::Then, reads);
                    self.inner[me as usize][1] = self.regions.len() as RegionId;
                    self.walk(els, me, Kind::Else, reads);
                }
                Op::Loop { done, step, .. } => {
                    if let Some(d) = done {
                        self.inner[me as usize][0] = self.regions.len() as RegionId;
                        self.walk(d, me, Kind::Done, reads);
                    }
                    self.inner[me as usize][1] = self.regions.len() as RegionId;
                    self.walk(step, me, Kind::Step, reads);
                }
                _ => {}
            }
            self.ends[me as usize] = self.insts.len() as InstId;
        }
    }

    fn define(&mut self, v: Val, at: InstId) {
        if let Some(d) = self.def.get_mut(v.0 as usize) {
            *d = at;
        }
    }

    /// The instruction defining `v` ([`NONE`] when none here does).
    pub fn def(&self, v: Val) -> InstId {
        self.def.get(v.0 as usize).copied().unwrap_or(NONE)
    }

    /// The places reading `v`, in the walk's order (an instruction reading
    /// it twice is there twice).
    pub fn users(&self, v: Val) -> &[User] {
        match (self.at.get(v.0 as usize), self.at.get(v.0 as usize + 1)) {
            (Some(&a), Some(&b)) => &self.users[a as usize..b as usize],
            _ => &[],
        }
    }

    /// How many places read `v`.
    pub fn uses(&self, v: Val) -> usize {
        self.users(v).len()
    }

    /// How many values it counts.
    pub fn values(&self) -> usize {
        self.def.len()
    }
}

/// How many places read each value of `0 .. values` in `body` (an
/// operand read twice counts twice; what a region yields counts), without
/// an index built: [`Index::uses`] for a pass that needs only the counts.
pub fn use_counts(body: &Region, values: u32) -> Vec<u32> {
    fn bump(uses: &mut [u32], v: Val) {
        if let Some(n) = uses.get_mut(v.0 as usize) {
            *n += 1;
        }
    }
    fn walk(r: &Region, uses: &mut [u32]) {
        if let Some(v) = r.result {
            bump(uses, v);
        }
        for i in &r.insts {
            i.op.each_operand(&mut |v| bump(uses, v));
            i.op.any_region(&mut |g| {
                walk(g, uses);
                false
            });
        }
    }
    let mut uses = vec![0; values as usize];
    walk(body, &mut uses);
    uses
}

/// A set of small numbers (values, instructions), one bit each. Two sets
/// are equal when they hold the same numbers, whatever room each has.
#[derive(Clone, Debug, Default)]
pub struct BitSet {
    words: Vec<u64>,
}

impl PartialEq for BitSet {
    fn eq(&self, other: &BitSet) -> bool {
        let (short, long) = if self.words.len() <= other.words.len() { (&self.words, &other.words) } else { (&other.words, &self.words) };
        short.iter().zip(long.iter()).all(|(a, b)| a == b) && long[short.len()..].iter().all(|w| *w == 0)
    }
}

impl Eq for BitSet {}

impl BitSet {
    /// An empty set with room for `0 .. n` (it grows past that when asked).
    pub fn new(n: usize) -> BitSet {
        BitSet { words: vec![0; n.div_ceil(64)] }
    }

    pub fn contains(&self, k: u32) -> bool {
        self.words.get(k as usize / 64).is_some_and(|w| w >> (k % 64) & 1 == 1)
    }

    /// Adds `k`; whether it was not there.
    pub fn insert(&mut self, k: u32) -> bool {
        let w = k as usize / 64;
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        let bit = 1u64 << (k % 64);
        let new = self.words[w] & bit == 0;
        self.words[w] |= bit;
        new
    }

    /// Removes `k`; whether it was there.
    pub fn remove(&mut self, k: u32) -> bool {
        let Some(w) = self.words.get_mut(k as usize / 64) else { return false };
        let bit = 1u64 << (k % 64);
        let had = *w & bit != 0;
        *w &= !bit;
        had
    }

    /// Adds every member of `other`; whether any was new.
    pub fn union(&mut self, other: &BitSet) -> bool {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        let mut grew = false;
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            grew |= *b & !*a != 0;
            *a |= *b;
        }
        grew
    }

    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }

    /// The members, smallest first.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(k, &w)| {
            let mut w = w;
            std::iter::from_fn(move || {
                (w != 0).then(|| {
                    let b = w.trailing_zeros();
                    w &= w - 1;
                    k as u32 * 64 + b
                })
            })
        })
    }
}

/// The values still to visit in a fixed-point analysis: first in, first
/// out, each in it at most once at a time (one added again while waiting is
/// not added twice); `seen` is every value ever added.
#[derive(Clone, Debug, Default)]
pub struct Worklist {
    queue: std::collections::VecDeque<Val>,
    waiting: BitSet,
    seen: BitSet,
}

impl Worklist {
    pub fn new(values: usize) -> Worklist {
        Worklist { queue: std::collections::VecDeque::new(), waiting: BitSet::new(values), seen: BitSet::new(values) }
    }

    /// Queues `v` unless it is waiting already.
    pub fn push(&mut self, v: Val) {
        self.seen.insert(v.0);
        if self.waiting.insert(v.0) {
            self.queue.push_back(v);
        }
    }

    /// Queues `v` only if it was never queued (an analysis whose facts only
    /// grow, visiting each value once).
    pub fn push_new(&mut self, v: Val) {
        if !self.seen.contains(v.0) {
            self.push(v);
        }
    }

    pub fn pop(&mut self) -> Option<Val> {
        let v = self.queue.pop_front()?;
        self.waiting.remove(v.0);
        Some(v)
    }

    /// Every value ever queued.
    pub fn seen(&self) -> &BitSet {
        &self.seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inst, Ty};

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    #[test]
    fn numbers_and_readers_in_walk_order() {
        // %0 = 1; %1 = if %2 { %3 = %0 + %0 ; yield %3 } else { yield %0 }; %2 = true
        let add = inst(3, Ty::I64, Op::Bin(mimic_syntax::ast::BinOp::Add, Val(0), Val(0)));
        let then = Region { insts: vec![add], result: Some(Val(3)) };
        let els = Region { insts: vec![], result: Some(Val(0)) };
        let body = Region {
            insts: vec![inst(2, Ty::Bool, Op::Bool(true)), inst(0, Ty::I64, Op::Int(1)), inst(1, Ty::I64, Op::If { cond: Val(2), then, els })],
            result: Some(Val(1)),
        };
        let ix = Index::new(&body, 4);
        assert_eq!(ix.insts.len(), 4);
        assert_eq!(ix.regions.len(), 3);
        assert_eq!(ix.def(Val(3)), 3);
        assert_eq!(ix.region_of[3], 1);
        assert_eq!((ix.ends[2], ix.ends[3]), (4, 4));
        assert_eq!(ix.inner[2], [1, 2]);
        assert_eq!(ix.regions[1].kind, Kind::Then);
        assert_eq!(ix.regions[2].kind, Kind::Else);
        assert_eq!(ix.regions[2].owner, 2);
        assert_eq!(ix.users(Val(0)), &[User::Inst(3), User::Inst(3), User::Result(2)]);
        assert_eq!(ix.users(Val(1)), &[User::Result(0)]);
        assert_eq!(ix.uses(Val(2)), 1);
        assert_eq!(ix.def(Val(9)), NONE);
        assert!(ix.users(Val(9)).is_empty());
    }

    #[test]
    fn bitset_and_worklist() {
        let mut s = BitSet::new(10);
        assert!(s.insert(3) && s.insert(70) && !s.insert(3));
        assert!(s.contains(70) && !s.contains(4));
        assert_eq!(s.iter().collect::<Vec<_>>(), vec![3, 70]);
        let mut t = BitSet::new(0);
        t.insert(5);
        assert!(s.union(&t) && !s.union(&t));
        assert!(s.remove(3) && !s.remove(3));
        // (equal by what they hold, not by their room)
        let (mut a, mut b) = (BitSet::new(0), BitSet::new(640));
        assert_eq!(a, b);
        a.insert(7);
        b.insert(7);
        assert_eq!(a, b);
        b.insert(600);
        b.remove(600);
        assert_eq!(b, a);
        b.insert(9);
        assert_ne!(a, b);
        let mut w = Worklist::new(8);
        w.push(Val(1));
        w.push(Val(1));
        w.push(Val(2));
        assert_eq!(w.pop(), Some(Val(1)));
        w.push_new(Val(1));
        assert_eq!(w.pop(), Some(Val(2)));
        assert_eq!(w.pop(), None);
    }
}

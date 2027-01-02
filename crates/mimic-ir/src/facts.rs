//! Facts about the IR's values computed to a fixed point over the
//! function's [`Index`] (docs/plan/ir-framework.md, slice 3): one fact per
//! value, in an array; a worklist of the instructions whose operands'
//! facts changed, each revisited only then (not the whole function again);
//! at a loop's state, the fact of what it starts as joined with what its
//! step gives, widened after a few rounds so the loop's facts settle.
//!
//! The first fact is the range of a number (an `i64`): what the code
//! generator also computes while it emits a function (ir.rs `ir_range`),
//! there in one pass in order, by patterns at loops. The two are met
//! (each holds, so both do): where the pass knows nothing, as of what an
//! `if` or a loop gives, the fixed point may.

use crate::index::{Index, Kind, NONE, User};
use crate::{Function, Op, Ty, Val};
use mimic_syntax::ast::{BinOp, UnOp};

/// The smallest and largest value a number can take.
pub type Range = (i64, i64);

/// The range of `a op b`, when both are known (or the operator bounds it
/// alone, as `x % 8` does).
pub fn binary(op: BinOp, a: Option<Range>, b: Option<Range>) -> Option<Range> {
    use BinOp::*;
    match op {
        Add => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            Some((al.checked_add(bl)?, ah.checked_add(bh)?))
        }
        Sub => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            Some((al.checked_sub(bh)?, ah.checked_sub(bl)?))
        }
        Mul => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            let c = [al.checked_mul(bl)?, al.checked_mul(bh)?, ah.checked_mul(bl)?, ah.checked_mul(bh)?];
            Some((*c.iter().min()?, *c.iter().max()?))
        }
        // one side known bounds it on one side (`lo ⌈ x` is at least lo),
        // the other end an i64's own limit
        Max => match (a, b) {
            (Some((al, ah)), Some((bl, bh))) => Some((al.max(bl), ah.max(bh))),
            (Some((l, _)), None) | (None, Some((l, _))) => Some((l, i64::MAX)),
            _ => None,
        },
        Min => match (a, b) {
            (Some((al, ah)), Some((bl, bh))) => Some((al.min(bl), ah.min(bh))),
            (Some((_, h)), None) | (None, Some((_, h))) => Some((i64::MIN, h)),
            _ => None,
        },
        // floor division by a positive divisor keeps the order
        IntDiv => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            if bl <= 0 {
                return None;
            }
            let fl = |x: i64, d: i64| x.div_euclid(d);
            Some((fl(al, bl).min(fl(al, bh)), fl(ah, bl).max(fl(ah, bh))))
        }
        // `x % m`, m positive: 0..m-1 (floored, like Mimic's `%`), or x
        // itself when it is already in 0..m
        Mod => {
            let (bl, bh) = b?;
            if bl <= 0 {
                return None;
            }
            match a {
                Some((al, ah)) if al >= 0 && ah < bl => Some((al, ah)),
                // one number by one number: that remainder
                Some((al, ah)) if al == ah && bl == bh => Some((al.rem_euclid(bl), al.rem_euclid(bl))),
                _ => Some((0, bh - 1)),
            }
        }
        // `x & m`, m not negative: 0..m (and no more than x when x is not
        // negative)
        BitAnd => {
            let pos = |r: Option<Range>| r.filter(|r| r.0 >= 0);
            match (pos(a), pos(b)) {
                (Some((_, ah)), Some((_, bh))) => Some((0, ah.min(bh))),
                (Some((_, h)), _) | (_, Some((_, h))) => Some((0, h)),
                _ => None,
            }
        }
        // `x | y`, `x ^ y` of numbers not negative: below the next power of
        // two of the larger (no bit higher than either's highest)
        BitOr | BitXor => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            if al < 0 || bl < 0 {
                return None;
            }
            let top = ah.max(bh) as u64;
            let hi = if top == 0 { 0 } else { u64::MAX >> top.leading_zeros() };
            Some((if op == BitOr { al.max(bl) } else { 0 }, hi as i64))
        }
        // `x << k`, x not negative and k known: while nothing reaches the
        // sign bit
        Shl => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            if al < 0 || bl != bh || !(0..63).contains(&bl) || ah > (i64::MAX >> bl) {
                return None;
            }
            Some((al << bl, ah << bl))
        }
        // `x >>> k`, k at least 1: not negative, whatever x is
        UShr if a.is_none_or(|r| r.0 < 0) => {
            let (bl, bh) = b?;
            if bl < 1 || bh > 63 {
                return None;
            }
            // the top bits filled with zeros: at most u64::MAX >> k
            Some((0, (u64::MAX >> bl) as i64))
        }
        Shr | UShr => {
            let ((al, ah), (bl, bh)) = (a?, b?);
            if al < 0 || bl < 0 || bh > 63 {
                return None;
            }
            Some((al >> bh, ah >> bl))
        }
        _ => None,
    }
}

/// What is known of a number: nothing computed yet (`Bot`: no value has
/// reached it), a range, or anything (`Top`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fact {
    Bot,
    Is(i64, i64),
    Top,
}

impl Fact {
    fn of(r: Option<Range>) -> Fact {
        r.map_or(Fact::Top, |(a, b)| Fact::Is(a, b))
    }

    fn range(self) -> Option<Range> {
        match self {
            Fact::Is(a, b) => Some((a, b)),
            _ => None,
        }
    }

    fn join(self, other: Fact) -> Fact {
        match (self, other) {
            (Fact::Bot, x) | (x, Fact::Bot) => x,
            (Fact::Is(a, b), Fact::Is(c, d)) => Fact::Is(a.min(c), b.max(d)),
            _ => Fact::Top,
        }
    }

    /// `new` after `self` at a loop's state that keeps changing: an end
    /// that moved goes to an i64's limit, so the loop settles.
    fn widen(self, new: Fact) -> Fact {
        match (self, new) {
            (Fact::Is(a, b), Fact::Is(c, d)) => Fact::Is(if c < a { i64::MIN } else { a }, if d > b { i64::MAX } else { b }),
            (_, x) => x,
        }
    }
}

/// MIMIC_IR_FACTS=0: the code generator does not read these facts (only
/// what it finds itself as it emits a function).
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_IR_FACTS").as_deref() != Ok("0"))
}

/// Rounds a loop's state may change before it is widened.
const ROUNDS: u8 = 8;

/// What the engine asks of the code generator about the leaves it cannot
/// see into: each a question only (asked again, the same answer).
pub trait Leaves {
    /// The range of what a call of `callee` gives, its arguments' ranges
    /// these (`None`: not a number, or nothing known).
    fn call(&mut self, _callee: mimic_check::FnId, _args: &[Option<Range>]) -> Option<Range> {
        None
    }
    /// The range of the numbers the list `def` makes holds, where known
    /// whatever the path (a parameter's, a field's, a call's).
    fn elems(&mut self, _def: &crate::Inst) -> Option<Range> {
        None
    }
}

/// Nothing known of any leaf.
pub struct NoLeaves;
impl Leaves for NoLeaves {}

/// The ranges of a function's numbers (see the module's text).
pub struct Ranges {
    facts: Vec<Fact>,
}

impl Ranges {
    /// The range of `v`, when one is known.
    pub fn of(&self, v: Val) -> Option<Range> {
        self.facts.get(v.0 as usize).and_then(|f| f.range())
    }

    /// The ranges of `f`'s numbers. (Nothing known of any, where the
    /// worklist would run too long: a bound, never reached in practice.)
    pub fn new(f: &Function, leaves: &mut dyn Leaves) -> Ranges {
        let ix = Index::new(&f.body, f.values);
        let n = f.values as usize;
        let mut s = Solver { ix: &ix, leaves, facts: vec![Fact::Bot; n], rounds: vec![0; n], queue: std::collections::VecDeque::new(), waiting: crate::index::BitSet::new(ix.insts.len()) };
        for k in 0..ix.insts.len() as u32 {
            s.push(k);
        }
        let mut budget = 64 * ix.insts.len() + 1024;
        while let Some(k) = s.queue.pop_front() {
            s.waiting.remove(k);
            if budget == 0 {
                return Ranges { facts: vec![Fact::Top; n] };
            }
            budget -= 1;
            s.visit(k);
        }
        Ranges { facts: s.facts }
    }
}

struct Solver<'a, 'f> {
    ix: &'a Index<'f>,
    leaves: &'a mut dyn Leaves,
    facts: Vec<Fact>,
    /// how many times each loop's state changed
    rounds: Vec<u8>,
    queue: std::collections::VecDeque<u32>,
    waiting: crate::index::BitSet,
}

impl Solver<'_, '_> {
    fn push(&mut self, k: u32) {
        if self.waiting.insert(k) {
            self.queue.push_back(k);
        }
    }

    fn get(&self, v: Val) -> Fact {
        self.facts.get(v.0 as usize).copied().unwrap_or(Fact::Top)
    }

    /// `v`'s fact where region `g` reads it: narrowed by the tests of the
    /// `if`s whose branches hold `g` (`if i < n { … }`: `i` below `n`'s
    /// largest value there).
    fn get_in(&self, v: Val, mut g: crate::index::RegionId) -> Fact {
        let mut f = self.get(v);
        loop {
            let info = &self.ix.regions[g as usize];
            if info.owner == NONE {
                return f;
            }
            let owner = self.ix.insts[info.owner as usize];
            if let (Op::If { cond, .. }, Kind::Then | Kind::Else) = (&owner.op, info.kind) {
                f = self.narrow(f, v, *cond, info.kind == Kind::Then);
            }
            g = self.ix.region_of[info.owner as usize];
        }
    }

    /// `f`, the fact of `v`, where the test `cond` is `holds`.
    fn narrow(&self, f: Fact, v: Val, cond: Val, holds: bool) -> Fact {
        let Some(d) = self.ix.insts.get(self.ix.def(cond) as usize) else { return f };
        let Op::Bin(op, a, b) = d.op else { return f };
        // (an i64: made so, or a counted loop's index)
        let num = |x: Val| {
            self.ix.insts.get(self.ix.def(x) as usize).is_some_and(|i| match &i.op {
                Op::Loop { index: Some(n), .. } if *n == x => true,
                Op::Loop { var, .. } if *var == x => i.ty == Ty::I64,
                _ => i.dst == x && i.ty == Ty::I64,
            })
        };
        if d.dst != cond || !num(a) || !num(b) {
            return f;
        }
        use BinOp::*;
        // (as `v op other`)
        let (op, other) = match op {
            _ if a == v && b != v => (op, b),
            Lt | Le | Gt | Ge | Eq | Ne if b == v && a != v => (
                match op {
                    Lt => Gt,
                    Le => Ge,
                    Gt => Lt,
                    Ge => Le,
                    x => x,
                },
                a,
            ),
            _ => return f,
        };
        let op = match (op, holds) {
            (_, true) => op,
            (Lt, false) => Ge,
            (Le, false) => Gt,
            (Gt, false) => Le,
            (Ge, false) => Lt,
            (Eq, false) => Ne,
            (Ne, false) => Eq,
            _ => return f,
        };
        // (the other side not reached yet: nothing reaches here yet either)
        let (clo, chi) = match self.get(other) {
            Fact::Is(lo, hi) => (lo, hi),
            Fact::Bot => return Fact::Bot,
            Fact::Top => return f,
        };
        let (lo, hi) = match f {
            Fact::Bot => return f,
            Fact::Is(lo, hi) => (lo, hi),
            Fact::Top => (i64::MIN, i64::MAX),
        };
        let (lo, hi) = match op {
            Lt => (lo, hi.min(chi.saturating_sub(1))),
            Le => (lo, hi.min(chi)),
            Gt => (lo.max(clo.saturating_add(1)), hi),
            Ge => (lo.max(clo), hi),
            Eq => (lo.max(clo), hi.min(chi)),
            _ => return f,
        };
        match (lo, hi) {
            _ if lo > hi => Fact::Bot,
            (i64::MIN, i64::MAX) => Fact::Top,
            _ => Fact::Is(lo, hi),
        }
    }

    /// Sets `v`'s fact; its readers queued when it changed (an `if` or a
    /// loop whose region gives it, too).
    fn set(&mut self, v: Val, fact: Fact) {
        let Some(old) = self.facts.get_mut(v.0 as usize) else { return };
        if *old == fact {
            return;
        }
        *old = fact;
        for &u in self.ix.users(v) {
            match u {
                // (a tuple made of it: what reads the tuple's parts too)
                User::Inst(k) if matches!(self.ix.insts[k as usize].op, Op::Make(_)) => {
                    self.push(k);
                    let t = self.ix.insts[k as usize].dst;
                    for &w in self.ix.users(t) {
                        if let User::Inst(j) = w {
                            self.push(j);
                        }
                    }
                }
                // (a test of it: what the branches of the `if`s it decides
                // read, narrowed by it)
                User::Inst(k) if matches!(self.ix.insts[k as usize].op, Op::Bin(..)) && self.ix.insts[k as usize].ty == Ty::Bool => {
                    self.push(k);
                    let c = self.ix.insts[k as usize].dst;
                    for &w in self.ix.users(c) {
                        if let User::Inst(j) = w
                            && matches!(self.ix.insts[j as usize].op, Op::If { .. })
                        {
                            self.push(j);
                            for x in j + 1..self.ix.ends[j as usize] {
                                self.push(x);
                            }
                        }
                    }
                }
                User::Inst(k) => self.push(k),
                User::Result(g) => {
                    let info = &self.ix.regions[g as usize];
                    if info.owner != NONE && matches!(info.kind, Kind::Then | Kind::Else | Kind::Step) {
                        self.push(info.owner);
                    }
                }
            }
        }
    }

    fn visit(&mut self, k: u32) {
        let i = self.ix.insts[k as usize];
        let here = self.ix.region_of[k as usize];
        let num = i.ty == Ty::I64;
        let fact = match &i.op {
            Op::Loop { init, var, count, index, step, .. } => {
                if let Some(x) = index {
                    let fx = match count.map(|c| self.get(c)) {
                        Some(Fact::Bot) => Fact::Bot,
                        Some(Fact::Is(_, hi)) if hi >= 1 => Fact::Is(0, hi - 1),
                        _ => Fact::Top,
                    };
                    self.set(*x, fx);
                }
                let state = if num {
                    let old = self.get(*var);
                    let new = self.get(*init).join(step.result.map_or(Fact::Bot, |r| self.get(r)));
                    let r = &mut self.rounds[var.0 as usize];
                    if new != old && old != Fact::Bot {
                        *r = r.saturating_add(1);
                    }
                    if *r >= ROUNDS { old.widen(new) } else { new }
                } else {
                    Fact::Top
                };
                self.set(*var, state);
                self.get(*var)
            }
            _ if !num => Fact::Top,
            Op::Int(n) => Fact::Is(*n, *n),
            Op::Bin(o, a, b) => match (self.get_in(*a, here), self.get_in(*b, here)) {
                (Fact::Bot, _) | (_, Fact::Bot) => Fact::Bot,
                (x, y) => Fact::of(binary(*o, x.range(), y.range())),
            },
            Op::Un(UnOp::Neg, a) => match self.get_in(*a, here) {
                Fact::Is(lo, hi) => Fact::of(hi.checked_neg().zip(lo.checked_neg())),
                x => x,
            },
            Op::If { then, els, .. } => {
                let [t, e] = self.ix.inner[k as usize];
                let side = |r: Option<Val>, g| r.map_or(Fact::Bot, |v| self.get_in(v, g));
                side(then.result, t).join(side(els.result, e))
            }
            // a part of a tuple made here
            Op::Get(t, p) => match self.ix.insts.get(self.ix.def(*t) as usize).map(|d| &d.op) {
                Some(Op::Make(xs)) if self.ix.insts[self.ix.def(*t) as usize].dst == *t => xs.get(*p as usize).map_or(Fact::Top, |x| self.get(*x)),
                _ => Fact::Top,
            },
            Op::Call { callee, args, .. } => {
                let rs: Vec<Fact> = args.iter().map(|a| self.get_in(*a, here)).collect();
                if rs.contains(&Fact::Bot) {
                    Fact::Bot
                } else {
                    let rs: Vec<Option<Range>> = rs.iter().map(|r| r.range()).collect();
                    Fact::of(self.leaves.call(*callee, &rs))
                }
            }
            // an element of a list whose numbers' range is known
            Op::Index(l, ..) => match self.ix.insts.get(self.ix.def(*l) as usize) {
                Some(d) if d.dst == *l => Fact::of(self.leaves.elems(d)),
                _ => Fact::Top,
            },
            _ => Fact::Top,
        };
        self.set(i.dst, fact);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Inst, Region};

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    fn func(insts: Vec<Inst>, result: u32) -> Function {
        Function { name: "t".into(), params: vec![], ret: Ty::I64, body: Region { insts, result: Some(Val(result)) }, values: 16, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
    }

    #[test]
    fn an_unsigned_shift_of_any_number() {
        // (¯1 >>> 62 is 3, ¯1 >>> 1 is i64::MAX)
        assert_eq!(binary(BinOp::UShr, None, Some((62, 62))), Some((0, 3)));
        assert_eq!(binary(BinOp::UShr, Some((-1, -1)), Some((1, 1))), Some((0, i64::MAX)));
    }

    #[test]
    fn leaves_and_tuples_parts() {
        struct Calls;
        impl Leaves for Calls {
            fn call(&mut self, _: mimic_check::FnId, args: &[Option<Range>]) -> Option<Range> {
                args.first().copied().flatten().map(|(a, b)| (a, b + 1))
            }
        }
        // %3 = f(%2); %4 = (%1, %3); %5 = %4.1; %2 = 7 (made after: queued again)
        let call = Op::Call { site: 0, callee: 0, args: vec![Val(2)], takes: vec![false], moves: vec![false], ctx: 0, views: Vec::new() };
        let f = func(vec![inst(1, Ty::I64, Op::Int(1)), inst(3, Ty::I64, call), inst(4, Ty::Agg(0), Op::Make(vec![Val(1), Val(3)])), inst(5, Ty::I64, Op::Get(Val(4), 1)), inst(2, Ty::I64, Op::Int(7))], 5);
        let r = Ranges::new(&f, &mut Calls);
        assert_eq!(r.of(Val(3)), Some((7, 8)));
        assert_eq!(r.of(Val(5)), Some((7, 8)));
        assert_eq!(Ranges::new(&f, &mut NoLeaves).of(Val(5)), None);
    }

    #[test]
    fn a_test_narrows_its_branches() {
        // %5 = if %2 < %3 { %2 } else { %3 - 1 } with %2 anything, %3 = 10:
        // below 10 either way; %6 = %2 + 0 in the branch: up to 9 there
        let zero = inst(7, Ty::I64, Op::Int(0));
        let add = inst(6, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(7)));
        let then = Region { insts: vec![zero, add], result: Some(Val(2)) };
        let els = Region { insts: vec![inst(8, Ty::I64, Op::Int(1)), inst(9, Ty::I64, Op::Bin(BinOp::Sub, Val(3), Val(8)))], result: Some(Val(9)) };
        let call = Op::Call { site: 0, callee: 0, args: vec![], takes: vec![], moves: vec![], ctx: 0, views: Vec::new() };
        let f = func(vec![inst(2, Ty::I64, call), inst(4, Ty::Bool, Op::Bin(BinOp::Lt, Val(2), Val(3))), inst(5, Ty::I64, Op::If { cond: Val(4), then, els }), inst(3, Ty::I64, Op::Int(10))], 5);
        let r = Ranges::new(&f, &mut NoLeaves);
        assert_eq!(r.of(Val(2)), None);
        assert_eq!(r.of(Val(6)), Some((i64::MIN, 9)));
        assert_eq!(r.of(Val(5)), Some((i64::MIN, 9)));
    }

    #[test]
    fn an_if_gives_either_branch() {
        // %2 = if %0 { %3 = 1 } else { %4 = 5; %5 = %4 * 2 }; %6 = %2 + 1
        let then = Region { insts: vec![inst(3, Ty::I64, Op::Int(1))], result: Some(Val(3)) };
        let els = Region { insts: vec![inst(4, Ty::I64, Op::Int(5)), inst(5, Ty::I64, Op::Bin(BinOp::Mul, Val(4), Val(4)))], result: Some(Val(5)) };
        let f = func(vec![inst(0, Ty::Bool, Op::Bool(true)), inst(2, Ty::I64, Op::If { cond: Val(0), then, els }), inst(6, Ty::I64, Op::Bin(BinOp::Add, Val(2), Val(7))), inst(7, Ty::I64, Op::Int(1))], 6);
        let r = Ranges::new(&f, &mut NoLeaves);
        assert_eq!(r.of(Val(2)), Some((1, 25)));
        assert_eq!(r.of(Val(6)), Some((2, 26)));
        assert_eq!(r.of(Val(0)), None);
    }

    #[test]
    fn a_counter_is_anything_and_its_index_is_below_the_count() {
        // %1 = 0; %9 = 10; %2 = loop %3 = %1, %9 times, index %4 { %5 = 1; %6 = %3 + %5 }; %7 = %3 % 8 in the step
        let step = Region { insts: vec![inst(5, Ty::I64, Op::Int(1)), inst(6, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(5))), inst(7, Ty::I64, Op::Bin(BinOp::Mod, Val(3), Val(8))), inst(8, Ty::I64, Op::Int(8))], result: Some(Val(6)) };
        let lp = Op::Loop { init: Val(1), var: Val(3), count: Some(Val(9)), index: Some(Val(4)), done: None, step, moved: false, extra: vec![] };
        let f = func(vec![inst(1, Ty::I64, Op::Int(0)), inst(9, Ty::I64, Op::Int(10)), inst(2, Ty::I64, lp)], 2);
        let r = Ranges::new(&f, &mut NoLeaves);
        // (widened to the limit, where `%3 + 1` wraps: nothing known of the
        // counter itself; its index and a remainder of it are known)
        assert_eq!(r.of(Val(3)), None);
        assert_eq!(r.of(Val(2)), None);
        assert_eq!(r.of(Val(6)), None);
        assert_eq!(r.of(Val(4)), Some((0, 9)));
        assert_eq!(r.of(Val(7)), Some((0, 7)));
    }

    #[test]
    fn a_state_a_step_keeps_in_range_stays_there() {
        // %2 = loop %3 = 0 { %6 = (%3 + 1) % 4 }: 0 … 3, no widening needed
        let step = Region { insts: vec![inst(5, Ty::I64, Op::Int(1)), inst(4, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(5))), inst(8, Ty::I64, Op::Int(4)), inst(6, Ty::I64, Op::Bin(BinOp::Mod, Val(4), Val(8)))], result: Some(Val(6)) };
        let lp = Op::Loop { init: Val(1), var: Val(3), count: Some(Val(9)), index: None, done: None, step, moved: false, extra: vec![] };
        let f = func(vec![inst(1, Ty::I64, Op::Int(0)), inst(9, Ty::I64, Op::Int(100)), inst(2, Ty::I64, lp)], 2);
        let r = Ranges::new(&f, &mut NoLeaves);
        assert_eq!(r.of(Val(3)), Some((0, 3)));
        assert_eq!(r.of(Val(2)), Some((0, 3)));
    }
}

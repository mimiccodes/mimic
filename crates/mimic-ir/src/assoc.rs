//! Loops whose state only gathers: a counted loop (`for i in a ‥ b`, no
//! `break`, no `return`) whose every number of state changes as `s = s ⊕
//! e(i)`, `⊕` associative and commutative and `e(i)` reading no state, its
//! step free of effects. Such a loop is a reduction: its steps may run in
//! any grouping, so the code generator splits it over the cores as it does
//! the fused `+/` (each chunk of steps from the operator's identity, the
//! chunks' results combined in order).
//!
//! What counts as gathering, for each number of the state:
//! - `s + e`, `s - e` (adding `-e`), `s × e`, `s ⌈ e`, `s ⌊ e`, `s & e`,
//!   `s | e`, `s ^ e` on integers (wrapping, so every grouping gives the
//!   same number); `s + e`, `s - e` and `s × e` on floats (regrouped only
//!   at the chunks' edges, as the fused reductions are);
//! - one such operator applied several times (`s += a; s += b`);
//! - an `if` whose condition reads no state, each branch gathering with the
//!   same operator or leaving `s` as it is (`if p(i) { n += 1 }`).
//!
//! Nothing else may read the state, so no step sees another's running
//! value; what a loop computes along the way and keeps (a scan, `ys =
//! push(ys, s)`) is not such a loop.

use crate::{Function, Inst, Op, Region, Ty, Val};
use mimic_syntax::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// How a loop's state gathers: for each of its numbers (one for a state of
/// one number, else the tuple's in order), the operator (`Add` for `+` and
/// `-`) and whether it is a float.
#[derive(Clone, Debug, PartialEq)]
pub struct Assoc {
    pub parts: Vec<(BinOp, bool)>,
}

/// The loop instruction `i` as a reduction, if it is one. `pure`: whether
/// a user function is free of effects; `floats`: whether float sums and
/// products may be regrouped (not under `--strict-math`).
pub fn of(i: &Inst, pure: &mut dyn FnMut(mimic_check::FnId) -> bool, floats: bool) -> Option<Assoc> {
    let Op::Loop { var, count: Some(_), index, done: None, step, extra, .. } = &i.op else { return None };
    if !extra.is_empty() {
        return None;
    }
    let var = *var;
    // the state's numbers, and what the step makes of each
    let (tys, results): (Vec<bool>, Vec<Val>) = match i.ty {
        Ty::I64 | Ty::F64 => (vec![i.ty == Ty::F64], vec![step.result?]),
        Ty::Agg(t @ mimic_check::types::Ty::Tup(tid)) | Ty::Parts(t @ mimic_check::types::Ty::Tup(tid)) if crate::short_list(t).is_none() => {
            let es = mimic_check::types::tuple_elems(tid);
            let fl = es
                .iter()
                .map(|e| match e {
                    mimic_check::types::Ty::I64 => Some(false),
                    mimic_check::types::Ty::F64 => Some(true),
                    _ => None,
                })
                .collect::<Option<Vec<bool>>>()?;
            let r = step.result?;
            let made = step.insts.iter().find(|x| x.dst == r)?;
            let (Op::Make(xs) | Op::Pack { parts: xs, .. }) = &made.op else { return None };
            if xs.len() != fl.len() {
                return None;
            }
            (fl, xs.clone())
        }
        _ => return None,
    };
    if tys.iter().any(|f| *f) && !floats {
        return None;
    }
    // every instruction free of effects
    if !pure_region(step, pure) {
        return None;
    }
    // the instructions by the value they make, and the state's parts read
    let mut defs: HashMap<Val, &Inst> = HashMap::new();
    collect_defs(step, &mut defs);
    let part_of = |v: Val| -> Option<u32> {
        if i.ty == Ty::I64 || i.ty == Ty::F64 {
            return (v == var).then_some(0);
        }
        match defs.get(&v).map(|d| &d.op) {
            Some(Op::Get(b, k) | Op::Part(b, k)) if *b == var => Some(*k),
            _ => None,
        }
    };
    // the values that depend on the state
    let mut dep: HashSet<Val> = HashSet::new();
    dep.insert(var);
    depends(step, &mut dep);
    if index.is_some_and(|x| dep.contains(&x)) {
        return None;
    }
    // loops inside gathering one number themselves (a row's sum, added
    // to the whole's by starting from it)
    let mut inner: HashMap<Val, Assoc> = HashMap::new();
    for (v, d) in &defs {
        if let Some(a) = of(d, pure, floats) {
            inner.insert(*v, a);
        }
    }
    // each number's chain from what the step makes down to the state
    let mut chain: HashSet<Val> = HashSet::new();
    let mut parts = Vec::new();
    for (k, (&r, &float)) in results.iter().zip(&tys).enumerate() {
        let mut op = None;
        let w = Walk { defs: &defs, dep: &dep, part_of: &part_of, inner: &inner };
        if !w.walk(r, k as u32, float, &mut op, &mut chain) {
            return None;
        }
        // (a number the step leaves as it is: any operator does)
        parts.push((op.unwrap_or(BinOp::Add), float));
    }
    // nothing but the chains reads the state
    let made = if results.len() > 1 { step.result } else { None };
    if !only_chains(step, &dep, &chain, made, var, &part_of) {
        return None;
    }
    Some(Assoc { parts })
}

/// Every loop of `f` that is a reduction, by the value it makes.
pub fn loops(f: &Function, pure: &mut dyn FnMut(mimic_check::FnId) -> bool, floats: bool) -> HashMap<Val, Assoc> {
    fn go(r: &Region, pure: &mut dyn FnMut(mimic_check::FnId) -> bool, floats: bool, out: &mut HashMap<Val, Assoc>) {
        for i in &r.insts {
            if let Some(a) = of(i, pure, floats) {
                out.insert(i.dst, a);
            }
            for g in i.op.regions() {
                go(g, pure, floats, out);
            }
        }
    }
    let mut out = HashMap::new();
    go(&f.body, pure, floats, &mut out);
    out
}

/// Whether `f` is worth compiling through the IR for its loops that are
/// reductions alone (the old path would compile the rest as well): it has
/// one, and changes no map in place, which the old path does in fewer
/// instructions today (`mapcount`'s count per key: 5% more in the IR).
pub fn worth(f: &Function, pure: &mut dyn FnMut(mimic_check::FnId) -> bool) -> bool {
    fn maps(r: &Region) -> bool {
        r.insts.iter().any(|i| matches!(i.op, Op::MapCell { .. }) || i.op.regions().into_iter().any(maps))
    }
    !maps(&f.body) && !loops(f, pure, true).is_empty()
}

fn collect_defs<'a>(r: &'a Region, out: &mut HashMap<Val, &'a Inst>) {
    for i in &r.insts {
        out.insert(i.dst, i);
        for g in i.op.regions() {
            collect_defs(g, out);
        }
    }
}

/// Adds to `dep` every value of `r` (and its regions) computed from one in
/// it: an operand, or anything inside an operation's regions (an `if`
/// whose branches read the state gives a value that depends on it).
fn depends(r: &Region, dep: &mut HashSet<Val>) {
    for i in &r.insts {
        let mut d = i.op.operands().iter().any(|v| dep.contains(v));
        for g in i.op.regions() {
            depends(g, dep);
            d |= g.result.is_some_and(|v| dep.contains(&v)) || g.insts.iter().any(|x| dep.contains(&x.dst));
        }
        if d {
            dep.insert(i.dst);
        }
    }
}

/// What a chain is followed through.
struct Walk<'a> {
    defs: &'a HashMap<Val, &'a Inst>,
    dep: &'a HashSet<Val>,
    part_of: &'a dyn Fn(Val) -> Option<u32>,
    /// loops inside that gather (assoc::of)
    inner: &'a HashMap<Val, Assoc>,
}

impl Walk<'_> {
    /// Whether `v` is the state's part `k` gathered by one operator (set in
    /// `op`) with values that do not depend on the state; the values on
    /// the way added to `chain`.
    fn walk(&self, v: Val, k: u32, float: bool, op: &mut Option<BinOp>, chain: &mut HashSet<Val>) -> bool {
        if let Some(j) = (self.part_of)(v) {
            chain.insert(v);
            return j == k;
        }
        let Some(d) = self.defs.get(&v) else { return false };
        let join = |class: BinOp, op: &mut Option<BinOp>| {
            if op.is_some_and(|p| p != class) {
                return false;
            }
            *op = Some(class);
            true
        };
        match &d.op {
            Op::Bin(o, a, b) => {
                let class = match (o, float) {
                    (BinOp::Add | BinOp::Sub, _) => BinOp::Add,
                    (BinOp::Mul, _) => BinOp::Mul,
                    (BinOp::Max | BinOp::Min | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor, false) => *o,
                    _ => return false,
                };
                if !join(class, op) {
                    return false;
                }
                let next = match (self.dep.contains(a), self.dep.contains(b)) {
                    (true, false) => *a,
                    // (the state on the right: not of a difference)
                    (false, true) if *o != BinOp::Sub => *b,
                    _ => return false,
                };
                chain.insert(v);
                self.walk(next, k, float, op, chain)
            }
            Op::If { cond, then, els } => {
                if self.dep.contains(cond) {
                    return false;
                }
                chain.insert(v);
                [then, els].into_iter().all(|g| g.result.is_some_and(|r| self.walk(r, k, float, op, chain)))
            }
            // a part of what an `if` makes (`if p { n += 1; t += x }`, each
            // branch giving the variables it may change), its condition
            // reading no state: that part of each branch's tuple
            // a part of what a loop inside gathers, from a tuple of the
            // numbers (each its own part's chain) with the same operator
            Op::Get(x, j) if let Some(Op::Loop { init, count, .. }) = self.defs.get(x).map(|d| &d.op) => {
                let Some(&(o, fl)) = self.inner.get(x).and_then(|a| a.parts.get(*j as usize)) else { return false };
                if fl != float || count.is_some_and(|c| self.dep.contains(&c)) || !join(o, op) {
                    return false;
                }
                let Some(Op::Make(xs)) = self.defs.get(init).map(|d| &d.op) else { return false };
                chain.insert(v);
                chain.insert(*x);
                chain.insert(*init);
                xs.get(*j as usize).is_some_and(|y| self.walk(*y, k, float, op, chain))
            }
            Op::Get(x, j) => {
                let Some(Op::If { cond, then, els }) = self.defs.get(x).map(|d| &d.op) else { return false };
                if self.dep.contains(cond) {
                    return false;
                }
                chain.insert(v);
                chain.insert(*x);
                [then, els].into_iter().all(|g| {
                    let Some(r) = g.result else { return false };
                    let Some(Op::Make(xs)) = self.defs.get(&r).map(|d| &d.op) else { return false };
                    chain.insert(r);
                    xs.get(*j as usize).is_some_and(|y| self.walk(*y, k, float, op, chain))
                })
            }
            // a loop inside starting from the number and gathering it with
            // the same operator
            Op::Loop { init, count, .. } if self.inner.get(&v).is_some_and(|a| a.parts.len() == 1 && a.parts[0].1 == float) && !count.is_some_and(|c| self.dep.contains(&c)) => {
                if !join(self.inner[&v].parts[0].0, op) {
                    return false;
                }
                chain.insert(v);
                self.walk(*init, k, float, op, chain)
            }
            _ => false,
        }
    }
}

/// Whether every reader of a value depending on the state is a link of a
/// chain (or, for a tuple, the step's result made of the chains' ends),
/// and the state itself is read only as its parts.
fn only_chains(r: &Region, dep: &HashSet<Val>, chain: &HashSet<Val>, made: Option<Val>, var: Val, part_of: &dyn Fn(Val) -> Option<u32>) -> bool {
    for i in &r.insts {
        let reads_dep = i.op.operands().iter().any(|v| dep.contains(v));
        if reads_dep && !chain.contains(&i.dst) && Some(i.dst) != made {
            // (a part of the state read: only by a chain, or not at all)
            if !(matches!(i.op, Op::Get(b, _) | Op::Part(b, _) if b == var) && part_of(i.dst).is_some()) {
                return false;
            }
        }
        if let Op::Get(b, _) | Op::Part(b, _) = i.op
            && b == var
            && !chain.contains(&i.dst)
            && !unused(r, i.dst)
        {
            return false;
        }
        for g in i.op.regions() {
            // (a region gives a value depending on the state only as a
            // link of a chain: the `if` holding it is one)
            if g.result.is_some_and(|v| dep.contains(&v)) && !chain.contains(&i.dst) {
                return false;
            }
            if !only_chains(g, dep, chain, None, var, part_of) {
                return false;
            }
        }
    }
    true
}

fn unused(r: &Region, v: Val) -> bool {
    !r.mentions(v)
}

/// Whether the region's instructions (and their regions') have no effects
/// and only those operations the code generator can run in a kernel of
/// their own: numbers, reads of lists and records, branches, calls of pure
/// functions, reductions of what the IR holds, and loops over numbers.
fn pure_region(r: &Region, pure: &mut dyn FnMut(mimic_check::FnId) -> bool) -> bool {
    r.insts.iter().all(|i| {
        let ok = match &i.op {
            Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit | Op::Bin(..) | Op::Un(..) | Op::Get(..) | Op::GetAt(..) | Op::Len(_) | Op::Make(_) | Op::Check(..) | Op::Tag(_) => true,
            // (a map's key looked up, its value read: the map unchanged)
            Op::MapFind { .. } | Op::MapAt { .. } => true,
            // (a list's element: a number or a truth value, read in place)
            // (or a row of a list of lists, borrowed: `g[r][c]`)
            Op::Index(_, _, el, borrowed) => {
                use mimic_check::types::El;
                matches!(el, El::I64 | El::F64 | El::Bool | El::U8 | El::I32 | El::F32) || (*borrowed && matches!(el, El::Rows(_)))
            }
            Op::Field { borrow: true, take: false, .. } => matches!(i.ty, Ty::I64 | Ty::F64 | Ty::Bool),
            Op::Call { callee, .. } => matches!(i.ty, Ty::I64 | Ty::F64 | Ty::Bool) && pure(*callee),
            Op::Reduce(_, t, _) => tree_plain(t),
            Op::If { .. } => true,
            Op::Loop { extra, .. } => extra.is_empty() && matches!(i.ty, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Agg(_)),
            _ => false,
        };
        ok && i.op.regions().into_iter().all(|g| pure_region(g, pure))
    })
}

/// A tree the fused engine computes from the IR's own values alone (no
/// syntax compiled by the old path).
fn tree_plain(t: &crate::Tree) -> bool {
    use crate::Tree;
    match t {
        Tree::Ast { .. } => false,
        Tree::Bin(_, a, b) => tree_plain(a) && tree_plain(b),
        Tree::Un(_, a) => tree_plain(a),
        _ => true,
    }
}

/// The values a region (and its regions) reads that it does not make:
/// what a kernel running it must be handed.
pub fn free_vals(r: &Region, bound: &[Val]) -> Vec<Val> {
    fn made(r: &Region, out: &mut HashSet<Val>) {
        for i in &r.insts {
            out.insert(i.dst);
            if let Op::Loop { var, index, .. } = &i.op {
                out.insert(*var);
                out.extend(*index);
            }
            for g in i.op.regions() {
                made(g, out);
            }
        }
    }
    fn reads(r: &Region, out: &mut Vec<Val>) {
        for i in &r.insts {
            out.extend(i.op.operands());
            for g in i.op.regions() {
                reads(g, out);
            }
        }
        out.extend(r.result);
    }
    let mut inside: HashSet<Val> = bound.iter().copied().collect();
    made(r, &mut inside);
    let mut all = Vec::new();
    reads(r, &mut all);
    let mut seen = HashSet::new();
    all.into_iter().filter(|v| !inside.contains(v) && seen.insert(*v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Region, Tree};
    use mimic_check::types::El;
    use mimic_syntax::glyphs::Prim;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: mimic_syntax::Span::default() }
    }

    /// `for i in 0 ‥ n { s = s ⊕ i }` over xs: %0 n, %1 s0, %2 loop, %3 s,
    /// %4 i; the step's instructions given.
    fn lp(ty: Ty, step: Vec<Inst>, result: u32) -> Inst {
        let step = Region { insts: step, result: Some(Val(result)) };
        inst(2, ty, Op::Loop { init: Val(1), var: Val(3), count: Some(Val(0)), index: Some(Val(4)), done: None, step, moved: false, extra: vec![] })
    }

    fn yes(_: mimic_check::FnId) -> bool {
        true
    }

    #[test]
    fn a_sum_and_its_variants() {
        // s + i
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(4)))], 5);
        assert_eq!(of(&l, &mut yes, true), Some(Assoc { parts: vec![(BinOp::Add, false)] }));
        // i + s, then - 1: still a sum
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(4), Val(3))), inst(6, Ty::I64, Op::Int(1)), inst(7, Ty::I64, Op::Bin(BinOp::Sub, Val(5), Val(6)))], 7);
        assert!(of(&l, &mut yes, true).is_some());
        // i - s: not one
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Sub, Val(4), Val(3)))], 5);
        assert_eq!(of(&l, &mut yes, true), None);
        // s × s: reads the state twice
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Mul, Val(3), Val(3)))], 5);
        assert_eq!(of(&l, &mut yes, true), None);
        // s + i then × 2: two operators
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(4))), inst(6, Ty::I64, Op::Int(2)), inst(7, Ty::I64, Op::Bin(BinOp::Mul, Val(5), Val(6)))], 7);
        assert_eq!(of(&l, &mut yes, true), None);
        // the index read through the state: s + (s % 7)
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Int(7)), inst(6, Ty::I64, Op::Bin(BinOp::Mod, Val(3), Val(5))), inst(7, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(6)))], 7);
        assert_eq!(of(&l, &mut yes, true), None);
    }

    #[test]
    fn floats_only_add_and_multiply() {
        let l = lp(Ty::F64, vec![inst(5, Ty::F64, Op::Un(mimic_syntax::ast::UnOp::Neg, Val(1))), inst(6, Ty::F64, Op::Bin(BinOp::Add, Val(3), Val(5)))], 6);
        assert_eq!(of(&l, &mut yes, true), Some(Assoc { parts: vec![(BinOp::Add, true)] }));
        assert_eq!(of(&l, &mut yes, false), None);
        let l = lp(Ty::F64, vec![inst(5, Ty::F64, Op::Float(1.5)), inst(6, Ty::F64, Op::Bin(BinOp::Max, Val(3), Val(5)))], 6);
        assert_eq!(of(&l, &mut yes, true), None);
    }

    #[test]
    fn a_count_under_a_condition() {
        // if i % 3 == 0 { s + 1 } else { s }
        let then = Region { insts: vec![inst(8, Ty::I64, Op::Int(1)), inst(9, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(8)))], result: Some(Val(9)) };
        let els = Region { insts: vec![], result: Some(Val(3)) };
        let step = vec![inst(5, Ty::I64, Op::Int(3)), inst(6, Ty::I64, Op::Bin(BinOp::Mod, Val(4), Val(5))), inst(10, Ty::I64, Op::Int(0)), inst(7, Ty::Bool, Op::Bin(BinOp::Eq, Val(6), Val(10))), inst(11, Ty::I64, Op::If { cond: Val(7), then, els })];
        let l = lp(Ty::I64, step, 11);
        assert_eq!(of(&l, &mut yes, true), Some(Assoc { parts: vec![(BinOp::Add, false)] }));
        // the condition reads the state (`if i > s { s = i }`): not one
        let then = Region { insts: vec![], result: Some(Val(4)) };
        let els = Region { insts: vec![], result: Some(Val(3)) };
        let step = vec![inst(7, Ty::Bool, Op::Bin(BinOp::Gt, Val(4), Val(3))), inst(11, Ty::I64, Op::If { cond: Val(7), then, els })];
        assert_eq!(of(&lp(Ty::I64, step, 11), &mut yes, true), None);
    }

    #[test]
    fn calls_must_be_pure() {
        let call = |dst| inst(dst, Ty::I64, Op::Call { site: 0, callee: 0, args: vec![Val(4)], takes: vec![false], moves: vec![false], ctx: 0 });
        let l = lp(Ty::I64, vec![call(5), inst(6, Ty::I64, Op::Bin(BinOp::Max, Val(3), Val(5)))], 6);
        assert!(of(&l, &mut yes, true).is_some());
        assert_eq!(of(&l, &mut |_| false, true), None);
        // a map over the old path's syntax: not run apart
        let t = Tree::Ast { expr: std::ptr::null(), uses: vec![], lazies: vec![], ctx: 0 };
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Reduce(Prim::Sum, t, El::I64)), inst(6, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(5)))], 6);
        assert_eq!(of(&l, &mut yes, true), None);
    }

    #[test]
    fn free_values() {
        let l = lp(Ty::I64, vec![inst(5, Ty::I64, Op::Bin(BinOp::Add, Val(4), Val(0))), inst(6, Ty::I64, Op::Bin(BinOp::Add, Val(3), Val(5)))], 6);
        let Op::Loop { step, var, index, .. } = &l.op else { panic!() };
        assert_eq!(free_vals(step, &[*var, index.unwrap()]), vec![Val(0)]);
    }
}

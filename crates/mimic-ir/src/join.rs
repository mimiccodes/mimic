//! A list of numbers grown by a chain of `push`es and `concat`s from one
//! made whole ([`Op::Join`]: a list written out with numbers computed,
//! `[k, k * 2]`, or concats of short lists) is made whole at once: `let mut
//! xs = [k]; xs = push(xs, a); xs = push(xs, b)` becomes one list of
//! `k, a, b`, where it was made, then grown twice (perhaps moved each
//! time). The list then has a length known when compiling, which escape
//! analysis ([`crate::escape`]) can place on the stack.
//!
//! Only when each list of the chain but the last is read by nothing else:
//! the change then has no one to show the list before it to. Every piece
//! is a value already (the IR is in SSA form), so making the list where
//! the last change is reads the same numbers and lists.

use crate::{Function, Inst, Op, Piece, Region, Ty, Val};
use mimic_check::types::{El, Ty as C};
use mimic_syntax::ast::ExprKind;

/// Rewrites every such chain of the function.
pub fn function(f: &mut Function) {
    let mut uses = vec![0u32; f.values as usize];
    count(&f.body, &mut uses);
    let mut next = f.values;
    region(&mut f.body, &uses, &mut next);
    f.values = next;
}

fn i64_list() -> Ty {
    Ty::List(C::Arr(El::I64, 0))
}

fn region(r: &mut Region, uses: &[u32], next: &mut u32) {
    for inst in &mut r.insts {
        match &mut inst.op {
            Op::If { then, els, .. } => {
                region(then, uses, next);
                region(els, uses, next);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    region(d, uses, next);
                }
                region(step, uses, next);
            }
            _ => {}
        }
    }
    let mut k = 0;
    while k < r.insts.len() {
        k = one(r, k, uses, next);
    }
}

/// `r.insts[k]` folded into the list it changes when it is such a change;
/// the index of the instruction after it.
fn one(r: &mut Region, k: usize, uses: &[u32], next: &mut u32) -> usize {
    let (list, value, push) = match r.insts[k].op {
        Op::Push { list, value, .. } => (list, value, true),
        Op::Concat { list, value, .. } => (list, value, false),
        _ => return k + 1,
    };
    let n = |v: Val| uses.get(v.0 as usize).copied().unwrap_or(0);
    if r.insts[k].ty != i64_list() || n(list) != 1 || list == value {
        return k + 1;
    }
    let Some(j) = r.insts[..k].iter().position(|i| i.dst == list) else { return k + 1 };
    if r.insts[j].ty != i64_list() {
        return k + 1;
    }
    let mut ps = match &r.insts[j].op {
        Op::Join(ps) => ps.clone(),
        // a list of numbers written alone (`let mut xs = [0]`, the old
        // path's): its numbers, where it is
        // SAFETY: the syntax tree lives as long as the compile
        Op::Embed { expr, .. } => match &unsafe { &**expr }.kind {
            ExprKind::Array(xs) if !xs.is_empty() && xs.len() <= 64 && xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_))) => {
                let span = r.insts[j].span;
                let mut ps = Vec::new();
                let mut ints = Vec::new();
                for x in xs {
                    let ExprKind::Int(c) = x.kind else { unreachable!() };
                    let v = Val(*next);
                    *next += 1;
                    ints.push(Inst { dst: v, ty: Ty::I64, op: Op::Int(c), span });
                    ps.push(Piece::Num(v));
                }
                let added = ints.len();
                r.insts[j].op = Op::Join(ps);
                for (o, i) in ints.into_iter().enumerate() {
                    r.insts.insert(j + o, i);
                }
                // (looked at again, now a join)
                return k + added;
            }
            _ => return k + 1,
        },
        _ => return k + 1,
    };
    // the parts of a short list in registers read out where the concat is
    let mut gets = Vec::new();
    if push {
        ps.push(Piece::Num(value));
    } else {
        let Some(vt) = r.insts[..k].iter().find(|i| i.dst == value).map(|i| i.ty) else { return k + 1 };
        match vt {
            t if t == i64_list() => ps.push(Piece::Whole(value)),
            Ty::Agg(t) => match crate::short_list(t) {
                Some((El::I64, m)) => {
                    for p in 0..m {
                        let v = Val(*next);
                        *next += 1;
                        gets.push(Inst { dst: v, ty: Ty::I64, op: Op::Get(value, p), span: r.insts[k].span });
                        ps.push(Piece::Num(v));
                    }
                }
                _ => return k + 1,
            },
            _ => return k + 1,
        }
    }
    r.insts[k].op = Op::Join(ps);
    let added = gets.len();
    for (o, g) in gets.into_iter().enumerate() {
        r.insts.insert(k + o, g);
    }
    r.insts.remove(j);
    // (j < k: the join is now at k + added - 1)
    k + added
}

/// How many times each value is read (a region's result counts as a read).
fn count(r: &Region, uses: &mut [u32]) {
    for i in &r.insts {
        for a in i.op.operands() {
            if let Some(n) = uses.get_mut(a.0 as usize) {
                *n += 1;
            }
        }
        for g in i.op.regions() {
            count(g, uses);
        }
    }
    if let Some(v) = r.result
        && let Some(n) = uses.get_mut(v.0 as usize)
    {
        *n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    fn func(insts: Vec<Inst>, result: u32) -> Function {
        Function { name: "t".into(), params: vec![], ret: i64_list(), body: Region { insts, result: Some(Val(result)) }, values: 10, inlined: Vec::new(), stack: Vec::new() }
    }

    #[test]
    fn a_chain_of_pushes_is_one_list() {
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Int(1)),
                inst(1, i64_list(), Op::Join(vec![Piece::Num(Val(0))])),
                inst(2, Ty::I64, Op::Int(2)),
                inst(3, i64_list(), Op::Push { list: Val(1), value: Val(2), moved: false }),
                inst(4, i64_list(), Op::Push { list: Val(3), value: Val(0), moved: false }),
            ],
            4,
        );
        function(&mut f);
        assert_eq!(f.body.insts.len(), 3);
        let last = f.body.insts.last().unwrap();
        assert_eq!(last.dst, Val(4));
        assert!(matches!(&last.op, Op::Join(ps) if ps.len() == 3));
    }

    #[test]
    fn a_list_read_before_its_change_is_kept() {
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Int(1)),
                inst(1, i64_list(), Op::Join(vec![Piece::Num(Val(0))])),
                inst(2, Ty::I64, Op::Len(Val(1))),
                inst(3, i64_list(), Op::Push { list: Val(1), value: Val(2), moved: false }),
            ],
            3,
        );
        function(&mut f);
        assert!(matches!(f.body.insts[3].op, Op::Push { .. }));
    }
}

//! A list of numbers grown by a chain of `push`es and `concat`s from one
//! made whole ([`Op::Join`]: a list written out with numbers computed,
//! `[k, k * 2]`, or concats of short lists) is made whole at once: `let mut
//! xs = [k]; xs = push(xs, a); xs = push(xs, b)` becomes one list of
//! `k, a, b`, where it was made, then grown twice (perhaps moved each
//! time). The list then has a length known when compiling, which escape
//! analysis ([`crate::escape`]) can place on the stack.
//!
//! A list of `f64` is made whole the same way, of its numbers and pushes.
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
    let mut next = f.values;
    // (a chain joined in a branch may reach an `if` inside it in turn:
    // again while a list moves into branches, a few times at most)
    for _ in 0..4 {
        let before = next;
        split(&mut f.body, &mut next);
        let mut uses = vec![0u32; next as usize];
        count(&f.body, &mut uses);
        region(&mut f.body, &uses, &mut next);
        if next == before {
            break;
        }
    }
    f.values = next;
}

/// A list made whole that only an `if` after it reads (`let mut xs = [k]`,
/// then `if c { xs = push(xs, a) } else { xs = concat(xs, ys) }`): made in
/// each branch that reads it instead, where the chain of that branch joins
/// it in turn. Its pieces are values from before the `if`, read the same
/// in either branch; the branch not taken makes nothing.
fn split(r: &mut Region, next: &mut u32) {
    let mut j = 0;
    while j < r.insts.len() {
        let x = r.insts[j].dst;
        let made = matches!(r.insts[j].op, Op::Join(ref ps) if !ps.is_empty()) && (r.insts[j].ty == i64_list() || r.insts[j].ty == f64_list());
        // (who reads it asked only of a list made whole: asked of every
        // instruction, the walks made the pass quadratic)
        let users: Vec<usize> = if made { (0..r.insts.len()).filter(|&m| m != j && r.insts[m].op.mentions(x)).collect() } else { Vec::new() };
        let to_if = match users.as_slice() {
            [m] => matches!(&r.insts[*m].op, Op::If { cond, .. } if *cond != x),
            _ => false,
        };
        if !made || !to_if || r.result == Some(x) {
            j += 1;
            continue;
        }
        let def = r.insts.remove(j);
        let m = users[0] - 1;
        if let Op::If { then, els, .. } = &mut r.insts[m].op {
            for g in [then, els] {
                if !g.mentions(x) {
                    continue;
                }
                let y = Val(*next);
                *next += 1;
                let map: std::collections::HashMap<Val, Val> = std::iter::once((x, y)).collect();
                rename_in(g, &map);
                g.insts.insert(0, Inst { dst: y, ty: def.ty, op: def.op.clone(), span: def.span });
            }
        }
    }
    for i in &mut r.insts {
        match &mut i.op {
            Op::If { then, els, .. } => {
                split(then, next);
                split(els, next);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    split(d, next);
                }
                split(step, next);
            }
            _ => {}
        }
    }
}

/// `m`'s values renamed everywhere in `r`, its regions and result included.
fn rename_in(r: &mut Region, m: &std::collections::HashMap<Val, Val>) {
    for i in &mut r.insts {
        crate::reuse::rename(&mut i.op, m);
        match &mut i.op {
            Op::If { then, els, .. } => {
                rename_in(then, m);
                rename_in(els, m);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    rename_in(d, m);
                }
                rename_in(step, m);
            }
            _ => {}
        }
    }
    if let Some(v) = r.result
        && let Some(n) = m.get(&v)
    {
        r.result = Some(*n);
    }
}

fn i64_list() -> Ty {
    Ty::List(C::Arr(El::I64, 0))
}

fn f64_list() -> Ty {
    Ty::List(C::Arr(El::F64, 0))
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
    unboxed(r, next);
    let mut k = 0;
    while k < r.insts.len() {
        k = one(r, k, uses, next);
    }
}

/// A short list kept in registers made a list on the heap by naming it
/// (`embed(first=%1)`, the old path's): made whole of its numbers instead
/// ([`Op::Join`] of its parts), which the passes after see through (a
/// chain of pushes onto it, a loop grown from it, escape analysis).
fn unboxed(r: &mut Region, next: &mut u32) {
    let mut k = 0;
    while k < r.insts.len() {
        let i = &r.insts[k];
        let from = match &i.op {
            // SAFETY: the syntax tree lives as long as the compile
            Op::Embed { expr, uses, lazies, .. } if (i.ty == i64_list() || i.ty == f64_list()) && lazies.is_empty() && uses.len() == 1 && matches!(&unsafe { &**expr }.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == uses[0].0) => match uses[0].2 {
                Ty::Agg(t) => crate::short_list(t).filter(|s| Ty::List(C::Arr(s.0, 0)) == i.ty && s.1 <= 64).map(|s| (uses[0].1, s.1)),
                _ => None,
            },
            _ => None,
        };
        let Some((v, m)) = from else {
            k += 1;
            continue;
        };
        let span = r.insts[k].span;
        let nt = if r.insts[k].ty == f64_list() { Ty::F64 } else { Ty::I64 };
        let mut ps = Vec::new();
        let mut gets = Vec::new();
        for p in 0..m {
            let x = Val(*next);
            *next += 1;
            gets.push(Inst { dst: x, ty: nt, op: Op::Get(v, p), span });
            ps.push(Piece::Num(x));
        }
        r.insts[k].op = Op::Join(ps);
        let n = gets.len();
        for (o, g) in gets.into_iter().enumerate() {
            r.insts.insert(k + o, g);
        }
        k += n + 1;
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
    // (a list of f64: pushes of numbers alone)
    let lt = r.insts[k].ty;
    if !(lt == i64_list() || lt == f64_list() && push) || n(list) != 1 || list == value {
        return k + 1;
    }
    let Some(j) = r.insts[..k].iter().position(|i| i.dst == list) else { return k + 1 };
    if r.insts[j].ty != lt {
        return k + 1;
    }
    let mut ps = match &r.insts[j].op {
        // (not one holding a map: it would run later, past what is between)
        Op::Join(ps) if ps.iter().any(|p| matches!(p, Piece::Map(_))) => return k + 1,
        Op::Join(ps) => ps.clone(),
        // a list of numbers written alone (`let mut xs = [0]`, the old
        // path's): its numbers, where it is
        // SAFETY: the syntax tree lives as long as the compile
        Op::Embed { expr, .. } => match &unsafe { &**expr }.kind {
            ExprKind::Array(xs)
                if !xs.is_empty() && xs.len() <= 64 && (lt == i64_list() && xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_))) || lt == f64_list() && xs.iter().all(|x| matches!(x.kind, ExprKind::Float(_)))) =>
            {
                let span = r.insts[j].span;
                let mut ps = Vec::new();
                let mut ints = Vec::new();
                for x in xs {
                    let (ty, op) = match x.kind {
                        ExprKind::Int(c) => (Ty::I64, Op::Int(c)),
                        ExprKind::Float(c) => (Ty::F64, Op::Float(c)),
                        _ => unreachable!(),
                    };
                    let v = Val(*next);
                    *next += 1;
                    ints.push(Inst { dst: v, ty, op, span });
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
        Function { name: "t".into(), params: vec![], ret: i64_list(), body: Region { insts, result: Some(Val(result)) }, values: 10, inlined: Vec::new(), stack: Vec::new(), ret_block: None }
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
    fn a_list_grown_in_an_if_is_made_in_its_branches() {
        // %1 = [%0]; %5 = if %2 { push(%1, %0) } else { %1 }
        let then = Region { insts: vec![inst(3, i64_list(), Op::Push { list: Val(1), value: Val(0), moved: false })], result: Some(Val(3)) };
        let els = Region { insts: vec![], result: Some(Val(1)) };
        let mut f = func(
            vec![
                inst(0, Ty::I64, Op::Int(1)),
                inst(1, i64_list(), Op::Join(vec![Piece::Num(Val(0))])),
                inst(2, Ty::Bool, Op::Bool(true)),
                inst(5, i64_list(), Op::If { cond: Val(2), then, els }),
            ],
            5,
        );
        function(&mut f);
        assert!(!f.body.insts.iter().any(|i| i.dst == Val(1)));
        let Op::If { then, els, .. } = &f.body.insts.last().unwrap().op else { panic!() };
        assert!(matches!(&then.insts[..], [i] if matches!(&i.op, Op::Join(ps) if ps.len() == 2)));
        assert!(matches!(&els.insts[..], [i] if matches!(&i.op, Op::Join(ps) if ps.len() == 1) && els.result == Some(i.dst)));
    }

    #[test]
    fn a_chain_of_pushes_of_floats_is_one_list() {
        let fl = Ty::List(C::Arr(El::F64, 0));
        let mut f = func(
            vec![
                inst(0, Ty::F64, Op::Float(1.5)),
                inst(1, fl, Op::Join(vec![Piece::Num(Val(0))])),
                inst(2, fl, Op::Push { list: Val(1), value: Val(0), moved: false }),
            ],
            2,
        );
        function(&mut f);
        assert!(matches!(&f.body.insts.last().unwrap().op, Op::Join(ps) if ps.len() == 2));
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

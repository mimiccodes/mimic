//! Sinking: an instruction that cannot fail and has no effect, whose value
//! only one branch of a later `if` uses, moves into that branch, so it is
//! computed only when the branch runs. The old code generator gets this by
//! compiling a `let` where it is used; the IR defines every `let` where it
//! stands, and LLVM does not always move the work back (it may turn the
//! branch into selects instead and compute both sides: pip's edge test).
//!
//! Only into the branches of an `if`, never into a loop's regions (there
//! the work would run once per step instead of once).

use crate::{Function, Op, Region, Ty, Val};
use mimic_syntax::ast::BinOp;
use std::collections::HashMap;

/// Sinks what can be sunk in the whole function.
pub fn function(f: &mut Function) {
    let mut types = HashMap::new();
    types_in(&f.body, &mut types);
    region(&mut f.body, &types);
}

/// The type of each value the region (or one inside it) defines.
fn types_in(r: &Region, out: &mut HashMap<Val, Ty>) {
    for i in &r.insts {
        out.insert(i.dst, i.ty);
        for g in i.op.regions() {
            types_in(g, out);
        }
    }
}

fn region(r: &mut Region, types: &HashMap<Val, Ty>) {
    // from the last instruction back: what a sunk instruction reads is
    // then considered after it, and lands in front of it
    let mut i = r.insts.len();
    while i > 0 {
        i -= 1;
        let ok = match &r.insts[i].op {
            // (a number made narrower is checked: one it cannot hold stops
            // the program, so it stays where it is)
            Op::Convert(x) => types.get(x).is_some_and(|from| widens(from, &r.insts[i].ty)),
            op => movable(op),
        };
        if !ok {
            continue;
        }
        let v = r.insts[i].dst;
        if r.result == Some(v) {
            continue;
        }
        if let Some((j, arm)) = sole_branch(r, i + 1, v) {
            let inst = r.insts.remove(i);
            // the `if` was at `j`, after `i`: one place earlier now
            let Op::If { then, els, .. } = &mut r.insts[j - 1].op else { unreachable!() };
            let target = if arm { then } else { els };
            target.insts.insert(0, inst);
        }
    }
    for inst in &mut r.insts {
        match &mut inst.op {
            Op::If { then, els, .. } => {
                region(then, types);
                region(els, types);
            }
            Op::Loop { done, step, .. } => {
                if let Some(d) = done {
                    region(d, types);
                }
                region(step, types);
            }
            _ => {}
        }
    }
}

/// Whether every number of type `from` is one of type `to` (`u8` to
/// `i64`, `i32` to `f64`): converting one then never stops the program.
fn widens(from: &Ty, to: &Ty) -> bool {
    match (from, to) {
        (Ty::Int(a), Ty::Int(b)) => (a.signed() == b.signed() && b.width() >= a.width()) || (!a.signed() && b.signed() && b.width() > a.width()),
        (Ty::Int(a), Ty::I64) => a.signed() || a.width() < 64,
        (Ty::Int(_) | Ty::I64 | Ty::F32, Ty::F64) => true,
        _ => false,
    }
}

/// Whether the instruction can be computed anywhere it is visible, or not
/// at all, without changing what the program does (a `Convert`: see
/// [`widens`]).
fn movable(op: &Op) -> bool {
    match op {
        Op::Int(_) | Op::Float(_) | Op::Bool(_) | Op::Unit | Op::Un(..) | Op::Make(_) | Op::Get(..) | Op::Set(..) | Op::Len(_) => true,
        // a division by zero stops the program: it must stay where it is
        Op::Bin(op, ..) => !matches!(op, BinOp::Div | BinOp::Mod | BinOp::IntDiv),
        // (a reduction is work: it stays where the program does it)
        // (a record made, or a field taken, is owned: it stays)
        Op::Param(_) | Op::Take(_) | Op::Null | Op::Part(..) | Op::Share(_) | Op::Call { .. } | Op::If { .. } | Op::Index(..) | Op::GetAt(..) | Op::SetAt(..) | Op::Reduce(..) | Op::Map(_) | Op::Embed { .. } | Op::Loop { .. } | Op::Drop(_) | Op::Record { .. } | Op::Field { .. } | Op::With { .. } | Op::Put { .. } | Op::Push { .. } | Op::Concat { .. } | Op::Join(_) | Op::IsOk(_) | Op::TextIs(..) | Op::Route(..) | Op::RouteSpans(..) | Op::RouteCap(..) | Op::Tag(_) | Op::MapCell { .. } | Op::MapFind { .. } | Op::MapAt { .. } | Op::Payload(_) | Op::Pack { .. } | Op::Check(..) | Op::Convert(_) => false,
    }
}

/// The one `if` among `r.insts[from..]` (its index) whose one branch
/// (true: `then`) holds every use of `v`, when no other instruction there
/// reads it.
fn sole_branch(r: &Region, from: usize, v: Val) -> Option<(usize, bool)> {
    let mut found = None;
    for (k, inst) in r.insts.iter().enumerate().skip(from) {
        if reads(&inst.op, v) {
            return None;
        }
        let arms: Vec<(bool, &Region)> = match &inst.op {
            Op::If { then, els, .. } => vec![(true, then), (false, els)],
            Op::Loop { done, step, .. } => {
                if done.as_ref().is_some_and(|d| mentions(d, v)) || mentions(step, v) {
                    return None;
                }
                continue;
            }
            _ => continue,
        };
        for (arm, reg) in arms {
            if mentions(reg, v) {
                if found.is_some() {
                    return None;
                }
                found = Some((k, arm));
            }
        }
    }
    found
}

/// Whether the operation reads `v` itself (not inside its regions).
fn reads(op: &Op, v: Val) -> bool {
    op.operands().contains(&v)
}

/// Whether anything in `r` (nested regions included) reads `v`.
fn mentions(r: &Region, v: Val) -> bool {
    r.result == Some(v)
        || r.insts.iter().any(|i| {
            reads(&i.op, v)
                || match &i.op {
                    Op::If { then, els, .. } => mentions(then, v) || mentions(els, v),
                    Op::Loop { done, step, .. } => done.as_ref().is_some_and(|d| mentions(d, v)) || mentions(step, v),
                    _ => false,
                }
        })
}

#[cfg(test)]
mod tests {
    use crate::{Inst, Op, Region, Ty, Val};
    use mimic_syntax::ast::BinOp;

    fn inst(dst: u32, ty: Ty, op: Op) -> Inst {
        Inst { dst: Val(dst), ty, op, span: Default::default() }
    }

    #[test]
    fn sinks_into_the_one_branch_that_uses_it() {
        // %1 = %0 * %0; %2 = %0 > %0; if %2 { yield %1 } else { yield %0 }
        let mut r = Region {
            insts: vec![
                inst(1, Ty::I64, Op::Bin(BinOp::Mul, Val(0), Val(0))),
                inst(2, Ty::Bool, Op::Bin(BinOp::Gt, Val(0), Val(0))),
                inst(
                    3,
                    Ty::I64,
                    Op::If {
                        cond: Val(2),
                        then: Region { insts: vec![], result: Some(Val(1)) },
                        els: Region { insts: vec![], result: Some(Val(0)) },
                    },
                ),
            ],
            result: Some(Val(3)),
        };
        super::region(&mut r, &Default::default());
        assert_eq!(r.insts.len(), 2);
        let Op::If { then, .. } = &r.insts[1].op else { panic!("the if moved") };
        assert_eq!(then.insts.len(), 1);
        assert_eq!(then.insts[0].dst, Val(1));
    }

    #[test]
    fn a_division_stays() {
        let mut r = Region {
            insts: vec![
                inst(1, Ty::I64, Op::Bin(BinOp::IntDiv, Val(0), Val(0))),
                inst(
                    2,
                    Ty::I64,
                    Op::If {
                        cond: Val(0),
                        then: Region { insts: vec![], result: Some(Val(1)) },
                        els: Region { insts: vec![], result: Some(Val(0)) },
                    },
                ),
            ],
            result: Some(Val(2)),
        };
        super::region(&mut r, &Default::default());
        assert_eq!(r.insts.len(), 2);
    }

    #[test]
    fn a_narrowing_stays_a_widening_moves() {
        use mimic_check::types::Ik;
        let make = |to: Ty| Region {
            insts: vec![
                inst(1, to, Op::Convert(Val(0))),
                inst(
                    2,
                    Ty::I64,
                    Op::If {
                        cond: Val(3),
                        then: Region { insts: vec![], result: Some(Val(1)) },
                        els: Region { insts: vec![], result: Some(Val(0)) },
                    },
                ),
            ],
            result: Some(Val(2)),
        };
        // (`let b: u8 = x`: stops on 300 wherever the branch goes)
        let types = std::collections::HashMap::from([(Val(0), Ty::I64)]);
        let mut r = make(Ty::Int(Ik::U8));
        super::region(&mut r, &types);
        assert_eq!(r.insts.len(), 2);
        // (a u8 made an i64: never stops)
        let types = std::collections::HashMap::from([(Val(0), Ty::Int(Ik::U8))]);
        let mut r = make(Ty::I64);
        super::region(&mut r, &types);
        assert_eq!(r.insts.len(), 1);
    }
}

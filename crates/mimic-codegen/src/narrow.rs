//! Narrow versions of a map's function: 32-bit machine code with the same
//! `i64` result, for a kernel writing bytes (`bytes::from(⍳ n ¨ (i => …))`).
//!
//! A 64-bit multiply, a division by a constant (a high multiply) and a
//! shift take twice the room of 32-bit ones in a vector, and LLVM narrows
//! them only where the result is cut to a byte and no operation needs the
//! high bits (`i >> 3` does), so a kernel making an image computed in 64
//! bits runs half as many elements per instruction as C's `int` loop (an
//! image generator in C: 0.63 s with `long`, 0.34 s with `int`).
//!
//! Each value of the narrow version is a 32-bit number that is either
//! *exact* (the value itself: its range, worked out by range.rs, fits in
//! 32 bits) or only its *low 32 bits* (wrapping `+ - ×`, `<<` and bitwise
//! operations keep the low bits exact whatever the high ones). A remainder
//! by a power of two (`% 2147483648`, `% 256`) and `& m` with a small mask
//! take only low bits, so they make an exact value from any; a division, a
//! remainder by another number, a shift right, a comparison, `⌊ ⌈ ∣` need
//! exact operands (and ones that are not negative where the 32-bit
//! instruction would differ from Mimic's floored division). The result
//! must be exact; anything else (a call, an index, a float) and there is
//! no narrow version: the kernel calls the function as before.

use super::*;
use crate::range::Range;
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, Stmt, UnOp};

const LO: i64 = i32::MIN as i64;
const HI: i64 = i32::MAX as i64;

fn fits(r: Option<Range>) -> bool {
    r.is_some_and(|(lo, hi)| lo >= LO && hi <= HI)
}

/// A value of the narrow version: a 32-bit number (`exact` or its low 32
/// bits), or a truth value.
#[derive(Clone, Copy)]
enum Nv<'ctx> {
    Int(IntValue<'ctx>, bool),
    Bool(IntValue<'ctx>),
}

struct Scope<'ctx> {
    /// names and their ranges (range.rs's environment)
    ranges: Vec<(String, Option<Range>)>,
    vals: Vec<(String, Nv<'ctx>)>,
}

impl<'ctx> Cg<'ctx, '_> {
    /// The narrow version of the map function `lambda` (made as `like`,
    /// taking its one number and its captures `caps`, all numbers, the
    /// number in `param`), when every step of it can be one.
    pub(crate) fn narrow_lambda(&mut self, lambda: &Expr, caps: &[(String, Ty)], param: Range, like: FunctionValue<'ctx>) -> Option<FunctionValue<'ctx>> {
        let ExprKind::Lambda { params, body } = &lambda.kind else { return None };
        if params.len() != 1 || caps.iter().any(|(_, t)| *t != Ty::I64) || like.count_params() as usize != 1 + caps.len() {
            return None;
        }
        let (pts, rt) = self.cur_spec.as_ref()?.lambdas.get(&id(lambda)).cloned()?;
        if pts != [Ty::I64] || rt != Ty::I64 {
            return None;
        }
        let mut ranges = vec![(params[0].clone(), Some(param))];
        for (n, _) in caps {
            ranges.push((n.clone(), self.lookup(n).and_then(|l| l.range)));
        }
        let name = format!("{}.narrow", like.get_name().to_string_lossy());
        let f = self.module.add_function(&name, like.get_type(), Some(Linkage::Internal));
        let made = self.in_new_fn(f, |cg| {
            let i32t = cg.ctx.i32_type();
            let mut vals = Vec::new();
            for (k, (n, r)) in ranges.iter().enumerate() {
                let p = f.get_nth_param(k as u32).unwrap().into_int_value();
                let v = cg.b.build_int_truncate(p, i32t, n).s()?;
                vals.push((n.clone(), Nv::Int(v, fits(*r))));
            }
            let mut sc = Scope { ranges: ranges.clone(), vals };
            let Some(Nv::Int(v, true)) = cg.n32_expr(body, &mut sc) else { return Ok(false) };
            let w = cg.b.build_int_s_extend(v, cg.ctx.i64_type(), "").s()?;
            cg.b.build_return(Some(&w)).s()?;
            Ok(true)
        });
        if made.unwrap_or(false) {
            Some(f)
        } else {
            // SAFETY: nothing calls it yet
            unsafe { f.delete() };
            None
        }
    }

    fn range_env(&self, e: &Expr, ranges: &[(String, Option<Range>)]) -> Option<Range> {
        self.range_in(e, ranges, crate::range::DEPTH)
    }

    fn n32_block(&mut self, b: &Block, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let mark = (sc.ranges.len(), sc.vals.len());
        for s in &b.stmts {
            match s {
                Stmt::Let { name, mutable: false, ty: None, value, .. } => {
                    let r = self.range_env(value, &sc.ranges);
                    let v = self.n32_expr(value, sc)?;
                    sc.ranges.push((name.clone(), r));
                    sc.vals.push((name.clone(), v));
                }
                // `let (x, y) = (i % w, i div w)`
                Stmt::LetTuple { names, value, .. } => {
                    let ExprKind::Tuple(xs) = &value.kind else { return None };
                    if xs.len() != names.len() {
                        return None;
                    }
                    let mut got = Vec::new();
                    for x in xs {
                        got.push((self.range_env(x, &sc.ranges), self.n32_expr(x, sc)?));
                    }
                    for (n, (r, v)) in names.iter().zip(got) {
                        sc.ranges.push((n.clone(), r));
                        sc.vals.push((n.clone(), v));
                    }
                }
                _ => return None,
            }
        }
        let v = self.n32_expr(b.tail.as_deref()?, sc);
        sc.ranges.truncate(mark.0);
        sc.vals.truncate(mark.1);
        v
    }

    fn n32_expr(&mut self, e: &Expr, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let i32t = self.ctx.i32_type();
        let konst = |cg: &Self, k: i64| cg.ctx.i32_type().const_int(k as u64, true);
        let range = self.range_env(e, &sc.ranges);
        match &e.kind {
            ExprKind::Int(k) => Some(Nv::Int(i32t.const_int(*k as u64, true), (LO..=HI).contains(k))),
            ExprKind::Bool(b) => Some(Nv::Bool(self.ctx.bool_type().const_int(*b as u64, false))),
            ExprKind::Path(p) if p.len() == 1 => sc.vals.iter().rev().find(|(n, _)| *n == p[0]).map(|(_, v)| *v),
            // a call giving one number whatever it is given (`w()`): it
            ExprKind::Call { .. } => match range {
                Some((lo, hi)) if lo == hi && fits(range) => Some(Nv::Int(konst(self, lo), true)),
                _ => None,
            },
            ExprKind::Block(b) => self.n32_block(b, sc),
            ExprKind::If { cond, then, els: Some(els) } => {
                let Nv::Bool(c) = self.n32_expr(cond, sc)? else { return None };
                let a = self.n32_block(then, sc)?;
                let b = self.n32_expr(els, sc)?;
                match (a, b) {
                    (Nv::Int(x, ex), Nv::Int(y, ey)) => Some(Nv::Int(self.b.build_select(c, x, y, "").ok()?.into_int_value(), ex && ey)),
                    (Nv::Bool(x), Nv::Bool(y)) => Some(Nv::Bool(self.b.build_select(c, x, y, "").ok()?.into_int_value())),
                    _ => None,
                }
            }
            ExprKind::Unary { op, expr } => {
                let a = self.n32_expr(expr, sc)?;
                match (op, a) {
                    (UnOp::Not, Nv::Bool(x)) => Some(Nv::Bool(self.b.build_not(x, "").ok()?)),
                    (UnOp::Neg, Nv::Int(x, ex)) => Some(Nv::Int(self.b.build_int_neg(x, "").ok()?, ex && fits(range))),
                    (UnOp::BitNot, Nv::Int(x, ex)) => Some(Nv::Int(self.b.build_not(x, "").ok()?, ex)),
                    (UnOp::Abs, Nv::Int(x, true)) if fits(range) => {
                        let neg = self.b.build_int_neg(x, "").ok()?;
                        let lt = self.b.build_int_compare(IntPredicate::SLT, x, i32t.const_zero(), "").ok()?;
                        Some(Nv::Int(self.b.build_select(lt, neg, x, "").ok()?.into_int_value(), true))
                    }
                    _ => None,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.n32_binary(*op, lhs, rhs, range, sc),
            _ => None,
        }
    }

    fn n32_binary(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr, range: Option<Range>, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let i32t = self.ctx.i32_type();
        let ra = self.range_env(lhs, &sc.ranges);
        let rb = self.range_env(rhs, &sc.ranges);
        // a constant right operand (a divisor, a shift, a mask)
        let kb = match (&rhs.kind, rb) {
            (ExprKind::Int(k), _) => Some(*k),
            (_, Some((lo, hi))) if lo == hi => Some(lo),
            _ => None,
        };
        let a = self.n32_expr(lhs, sc)?;
        let b = self.n32_expr(rhs, sc)?;
        let nonneg = |r: Option<Range>| r.is_some_and(|(lo, _)| lo >= 0);
        let b_ = &self.b;
        match (a, b) {
            (Nv::Bool(x), Nv::Bool(y)) => match op {
                BinOp::And => Some(Nv::Bool(b_.build_and(x, y, "").ok()?)),
                BinOp::Or => Some(Nv::Bool(b_.build_or(x, y, "").ok()?)),
                BinOp::Eq => Some(Nv::Bool(b_.build_int_compare(IntPredicate::EQ, x, y, "").ok()?)),
                BinOp::Ne => Some(Nv::Bool(b_.build_int_compare(IntPredicate::NE, x, y, "").ok()?)),
                _ => None,
            },
            (Nv::Int(x, ex), Nv::Int(y, ey)) => {
                let both = ex && ey;
                Some(match op {
                    BinOp::Add => Nv::Int(b_.build_int_add(x, y, "").ok()?, both && fits(range)),
                    BinOp::Sub => Nv::Int(b_.build_int_sub(x, y, "").ok()?, both && fits(range)),
                    BinOp::Mul => Nv::Int(b_.build_int_mul(x, y, "").ok()?, both && fits(range)),
                    BinOp::BitOr => Nv::Int(b_.build_or(x, y, "").ok()?, both),
                    BinOp::BitXor => Nv::Int(b_.build_xor(x, y, "").ok()?, both),
                    // a mask in 0 … 2^31 - 1 keeps only low bits: exact
                    BinOp::BitAnd => Nv::Int(b_.build_and(x, y, "").ok()?, both || (ey && kb.is_some_and(|k| (0..=HI).contains(&k))) || (ex && nonneg(ra) && ra.is_some_and(|(_, h)| h <= HI))),
                    BinOp::Shl => {
                        let k = kb.filter(|k| (0..32).contains(k))?;
                        Nv::Int(b_.build_left_shift(x, konst32(i32t, k), "").ok()?, ex && fits(range))
                    }
                    BinOp::Shr if ex => {
                        let k = kb.filter(|k| (0..32).contains(k))?;
                        Nv::Int(b_.build_right_shift(x, konst32(i32t, k), true, "").ok()?, true)
                    }
                    BinOp::UShr if ex && nonneg(ra) => {
                        let k = kb.filter(|k| (0..32).contains(k))?;
                        Nv::Int(b_.build_right_shift(x, konst32(i32t, k), false, "").ok()?, true)
                    }
                    // a floored remainder by 2^k (k ≤ 31) is the low k bits,
                    // whatever the sign and the high bits
                    BinOp::Mod if kb.is_some_and(|k| k > 0 && k <= 1 << 31 && (k & (k - 1)) == 0) => {
                        let m = kb? - 1;
                        Nv::Int(b_.build_and(x, konst32(i32t, m), "").ok()?, true)
                    }
                    // by another number above 0, of a number not negative:
                    // the unsigned instructions, as floored division is then
                    BinOp::Mod if ex && nonneg(ra) && kb.is_some_and(|k| k > 0 && k <= HI) => Nv::Int(b_.build_int_unsigned_rem(x, y, "").ok()?, true),
                    BinOp::IntDiv if ex && nonneg(ra) && kb.is_some_and(|k| k > 0 && k <= HI) => Nv::Int(b_.build_int_unsigned_div(x, y, "").ok()?, true),
                    BinOp::Max | BinOp::Min if both => {
                        let p = if op == BinOp::Max { IntPredicate::SGT } else { IntPredicate::SLT };
                        let c = b_.build_int_compare(p, x, y, "").ok()?;
                        Nv::Int(b_.build_select(c, x, y, "").ok()?.into_int_value(), true)
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge if both => {
                        let p = match op {
                            BinOp::Eq => IntPredicate::EQ,
                            BinOp::Ne => IntPredicate::NE,
                            BinOp::Lt => IntPredicate::SLT,
                            BinOp::Le => IntPredicate::SLE,
                            BinOp::Gt => IntPredicate::SGT,
                            _ => IntPredicate::SGE,
                        };
                        return Some(Nv::Bool(b_.build_int_compare(p, x, y, "").ok()?));
                    }
                    _ => return None,
                })
            }
            _ => None,
        }
    }
}

fn konst32(t: inkwell::types::IntType<'_>, k: i64) -> IntValue<'_> {
    t.const_int(k as u64, true)
}

//! Narrow versions of a map's function: 16- or 32-bit machine code with
//! the same `i64` result, for a kernel writing bytes (`bytes::from(⍳ n ¨
//! (i => …))`, `bytes::from(img ¨ (p => …))`).
//!
//! A 64-bit multiply, a division by a constant (a high multiply) and a
//! shift take twice the room of 32-bit ones in a vector, and four times
//! that of 16-bit ones, and LLVM narrows them only where the result is cut
//! to a byte and no operation needs the high bits (`i >> 3` does), so a
//! kernel making an image computed in 64 bits runs half as many elements
//! per instruction as C's `int` loop (an image generator in C: 0.63 s with
//! `long`, 0.34 s with `int`).
//!
//! The version is made in the narrowest width, 16 bits then 32, where every
//! step of it can be. Each of its values is a number of that width that is
//! either *exact* (the value itself: its range, worked out by range.rs,
//! fits in the width, read as unsigned where it is not negative and as
//! signed where it is) or only its *low bits* (wrapping `+ - ×`, `<<` and
//! bitwise operations keep the low bits right whatever the high ones;
//! `x >> k` keeps all but k of them). A remainder by a power of two
//! (`% 256`) and `& m` with a small mask need only low bits, so they make
//! an exact value from enough of them; a division, a remainder by another
//! number, a comparison, `⌊ ⌈ ∣` need exact operands (unsigned
//! instructions where they are not negative, which is Mimic's floored
//! division there). The result must be exact; anything else (a call, an
//! index, a float) and there is no narrow version: the kernel calls the
//! function as before.

use super::*;
use crate::range::Range;
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, Stmt, UnOp};

/// Whether numbers in `r` fit in `w` bits, read as unsigned (none
/// negative) or as signed.
fn fits_in(r: Range, w: u32) -> bool {
    let (lo, hi) = r;
    let top = 1i64 << w;
    (lo >= 0 && hi < top) || (lo >= -(top >> 1) && hi < top >> 1)
}

/// The number of bits up to the highest set in `k` (not negative).
fn bits(k: i64) -> u32 {
    64 - (k as u64).leading_zeros()
}

/// A value of the narrow version: a number of the version's width (exact,
/// with its range, or only its `low` bits right), or a truth value.
#[derive(Clone, Copy)]
enum Nv<'ctx> {
    Int { v: IntValue<'ctx>, exact: Option<Range>, low: u32 },
    Bool(IntValue<'ctx>),
}

struct Scope<'ctx> {
    /// names and their ranges (range.rs's environment)
    ranges: Vec<(String, Option<Range>)>,
    vals: Vec<(String, Nv<'ctx>)>,
    /// the width, in bits
    w: u32,
}

impl<'ctx> Cg<'ctx, '_> {
    /// The narrow version of the map function `lambda` (made as `like`,
    /// taking its one number and its captures `caps`, all numbers, the
    /// number in `param`), when every step of it can be one: in 16 bits
    /// where they all can, else in 32.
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
            // (a `mut` capture's range is not its value's for certain)
            ranges.push((n.clone(), self.lookup(n).filter(|l| !l.mutable).and_then(|l| l.range)));
        }
        for w in [16, 32] {
            let name = format!("{}.narrow{w}", like.get_name().to_string_lossy());
            let f = self.module.add_function(&name, like.get_type(), Some(Linkage::Internal));
            let made = self.in_new_fn(f, |cg| {
                let t = cg.int_w(w);
                let mut vals = Vec::new();
                for (k, (n, r)) in ranges.iter().enumerate() {
                    let p = f.get_nth_param(k as u32).unwrap().into_int_value();
                    let v = cg.b.build_int_truncate(p, t, n).s()?;
                    vals.push((n.clone(), Nv::Int { v, exact: r.filter(|r| fits_in(*r, w)), low: w }));
                }
                let mut sc = Scope { ranges: ranges.clone(), vals, w };
                let Some(Nv::Int { v, exact: Some((lo, _)), .. }) = cg.nw_expr(body, &mut sc) else { return Ok(false) };
                let i64t = cg.ctx.i64_type();
                let r = if lo >= 0 { cg.b.build_int_z_extend(v, i64t, "") } else { cg.b.build_int_s_extend(v, i64t, "") };
                cg.b.build_return(Some(&r.s()?)).s()?;
                Ok(true)
            });
            if made.unwrap_or(false) {
                return Some(f);
            }
            // SAFETY: nothing calls it yet
            unsafe { f.delete() };
        }
        None
    }

    /// The integer type of `w` bits (16 or 32).
    fn int_w(&self, w: u32) -> inkwell::types::IntType<'ctx> {
        if w == 16 { self.ctx.i16_type() } else { self.ctx.i32_type() }
    }

    fn range_env(&self, e: &Expr, ranges: &[(String, Option<Range>)]) -> Option<Range> {
        self.range_in(e, ranges, crate::range::DEPTH)
    }

    fn nw_block(&mut self, b: &Block, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let mark = (sc.ranges.len(), sc.vals.len());
        for s in &b.stmts {
            match s {
                Stmt::Let { name, mutable: false, ty: None, value, .. } => {
                    let r = self.range_env(value, &sc.ranges);
                    let v = self.nw_expr(value, sc)?;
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
                        got.push((self.range_env(x, &sc.ranges), self.nw_expr(x, sc)?));
                    }
                    for (n, (r, v)) in names.iter().zip(got) {
                        sc.ranges.push((n.clone(), r));
                        sc.vals.push((n.clone(), v));
                    }
                }
                _ => return None,
            }
        }
        let v = self.nw_expr(b.tail.as_deref()?, sc);
        sc.ranges.truncate(mark.0);
        sc.vals.truncate(mark.1);
        v
    }

    /// `v`, a number whose `low` bits are right and whose value lies in
    /// `range`: exact when the range fits in those bits (the bits above
    /// them made right: cleared, or copies of the sign), else its low bits.
    fn nw_settle(&self, v: IntValue<'ctx>, low: u32, range: Option<Range>, w: u32) -> Option<Nv<'ctx>> {
        let low = low.min(w);
        let Some(r) = range.filter(|r| fits_in(*r, low)) else { return Some(Nv::Int { v, exact: None, low }) };
        if low == w {
            return Some(Nv::Int { v, exact: Some(r), low });
        }
        let t = v.get_type();
        let v = if r.0 >= 0 {
            self.b.build_and(v, t.const_int((1u64 << low) - 1, false), "").ok()?
        } else {
            let k = t.const_int((w - low) as u64, false);
            let up = self.b.build_left_shift(v, k, "").ok()?;
            self.b.build_right_shift(up, k, true, "").ok()?
        };
        Some(Nv::Int { v, exact: Some(r), low: w })
    }

    fn nw_expr(&mut self, e: &Expr, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let w = sc.w;
        let t = self.int_w(w);
        let range = self.range_env(e, &sc.ranges);
        let exact = |v: Option<Nv<'ctx>>| v.filter(|v| matches!(v, Nv::Int { exact: Some(_), .. }));
        match &e.kind {
            ExprKind::Int(k) => self.nw_settle(t.const_int(*k as u64, true), w, Some((*k, *k)), w),
            ExprKind::Bool(b) => Some(Nv::Bool(self.ctx.bool_type().const_int(*b as u64, false))),
            ExprKind::Path(p) if p.len() == 1 => sc.vals.iter().rev().find(|(n, _)| *n == p[0]).map(|(_, v)| *v),
            // a call giving one number whatever it is given (`w()`): it
            ExprKind::Call { .. } => match range {
                Some((lo, hi)) if lo == hi => exact(self.nw_settle(t.const_int(lo as u64, true), w, range, w)),
                _ => None,
            },
            ExprKind::Block(b) => self.nw_block(b, sc),
            ExprKind::If { cond, then, els: Some(els) } => {
                let Nv::Bool(c) = self.nw_expr(cond, sc)? else { return None };
                let a = self.nw_block(then, sc)?;
                let b = self.nw_expr(els, sc)?;
                match (a, b) {
                    (Nv::Int { v: x, exact: ex, low: lx }, Nv::Int { v: y, exact: ey, low: ly }) => {
                        let v = self.b.build_select(c, x, y, "").ok()?.into_int_value();
                        // exact both ways and read the same way: exact
                        let both = match (ex, ey) {
                            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))).filter(|r| fits_in(*r, w)),
                            _ => None,
                        };
                        Some(Nv::Int { v, exact: both, low: if both.is_some() { w } else { lx.min(ly) } })
                    }
                    (Nv::Bool(x), Nv::Bool(y)) => Some(Nv::Bool(self.b.build_select(c, x, y, "").ok()?.into_int_value())),
                    _ => None,
                }
            }
            ExprKind::Unary { op, expr } => {
                let a = self.nw_expr(expr, sc)?;
                match (op, a) {
                    (UnOp::Not, Nv::Bool(x)) => Some(Nv::Bool(self.b.build_not(x, "").ok()?)),
                    (UnOp::Neg, Nv::Int { v, low, .. }) => self.nw_settle(self.b.build_int_neg(v, "").ok()?, low, range, w),
                    (UnOp::BitNot, Nv::Int { v, exact, low }) => {
                        let r = exact.map(|(lo, hi)| (-hi - 1, -lo - 1));
                        self.nw_settle(self.b.build_not(v, "").ok()?, low, r, w)
                    }
                    (UnOp::Abs, Nv::Int { exact: Some((lo, _)), .. }) if lo >= 0 => Some(a),
                    (UnOp::Abs, Nv::Int { v, exact: Some(_), .. }) => {
                        let neg = self.b.build_int_neg(v, "").ok()?;
                        let lt = self.b.build_int_compare(IntPredicate::SLT, v, t.const_zero(), "").ok()?;
                        let v = self.b.build_select(lt, neg, v, "").ok()?.into_int_value();
                        exact(self.nw_settle(v, w, range, w))
                    }
                    _ => None,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.nw_binary(*op, lhs, rhs, range, sc),
            _ => None,
        }
    }

    fn nw_binary(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr, range: Option<Range>, sc: &mut Scope<'ctx>) -> Option<Nv<'ctx>> {
        let w = sc.w;
        let t = self.int_w(w);
        let rb = self.range_env(rhs, &sc.ranges);
        // a constant right operand (a divisor, a shift, a mask)
        let kb = match (&rhs.kind, rb) {
            (ExprKind::Int(k), _) => Some(*k),
            (_, Some((lo, hi))) if lo == hi => Some(lo),
            _ => None,
        };
        let a = self.nw_expr(lhs, sc)?;
        let b = self.nw_expr(rhs, sc)?;
        let b_ = &self.b;
        let (Nv::Int { v: x, exact: ex, low: lx }, Nv::Int { v: y, exact: ey, low: ly }) = (a, b) else {
            let (Nv::Bool(x), Nv::Bool(y)) = (a, b) else { return None };
            return Some(Nv::Bool(match op {
                BinOp::And => b_.build_and(x, y, "").ok()?,
                BinOp::Or => b_.build_or(x, y, "").ok()?,
                BinOp::Eq => b_.build_int_compare(IntPredicate::EQ, x, y, "").ok()?,
                BinOp::Ne => b_.build_int_compare(IntPredicate::NE, x, y, "").ok()?,
                _ => return None,
            }));
        };
        let low = lx.min(ly);
        let nonneg = |r: Option<Range>| r.is_some_and(|(lo, _)| lo >= 0);
        // both exact and read the same way: unsigned (neither negative) or
        // signed (both fit so)
        let half = 1i64 << (w - 1);
        let signed_fit = |r: Option<Range>| r.is_some_and(|(lo, hi)| lo >= -half && hi < half);
        let same = match (ex, ey) {
            (Some(_), Some(_)) if nonneg(ex) && nonneg(ey) => Some(false),
            (Some(_), Some(_)) if signed_fit(ex) && signed_fit(ey) => Some(true),
            _ => None,
        };
        let konst = |k: i64| t.const_int(k as u64, true);
        match op {
            BinOp::Add => self.nw_settle(b_.build_int_add(x, y, "").ok()?, low, range, w),
            BinOp::Sub => self.nw_settle(b_.build_int_sub(x, y, "").ok()?, low, range, w),
            BinOp::Mul => self.nw_settle(b_.build_int_mul(x, y, "").ok()?, low, range, w),
            BinOp::BitOr => self.nw_settle(b_.build_or(x, y, "").ok()?, low, range, w),
            BinOp::BitXor => self.nw_settle(b_.build_xor(x, y, "").ok()?, low, range, w),
            // an exact side not negative clears every bit above its own
            // highest: right there whatever the other side's, so the
            // result is right in all bits where the other's are right up
            // to that one
            BinOp::BitAnd => {
                let v = b_.build_and(x, y, "").ok()?;
                let mask = |e: Option<Range>, other: u32| e.filter(|r| r.0 >= 0).filter(|r| other >= bits(r.1)).map(|_| w);
                let low = mask(ey, lx).or(mask(ex, ly)).unwrap_or(low);
                self.nw_settle(v, low, range, w)
            }
            BinOp::Shl => {
                let k = kb.filter(|k| (0..w as i64).contains(k))?;
                self.nw_settle(b_.build_left_shift(x, konst(k), "").ok()?, low + k as u32, range, w)
            }
            // of an exact number; of low bits, all but k of them
            BinOp::Shr | BinOp::UShr => {
                let k = kb.filter(|k| (0..w as i64).contains(k))?;
                match ex {
                    Some((lo, _)) if lo >= 0 => self.nw_settle(b_.build_right_shift(x, konst(k), false, "").ok()?, w, range, w),
                    Some(_) if op == BinOp::Shr => self.nw_settle(b_.build_right_shift(x, konst(k), true, "").ok()?, w, range, w),
                    None if lx > k as u32 => self.nw_settle(b_.build_right_shift(x, konst(k), false, "").ok()?, lx - k as u32, range, w),
                    _ => None,
                }
            }
            // a floored remainder by 2^k is the low k bits, whatever the
            // sign and the high bits
            BinOp::Mod if kb.is_some_and(|k| k > 0 && (k & (k - 1)) == 0 && k.trailing_zeros() <= lx) => {
                let v = b_.build_and(x, konst(kb? - 1), "").ok()?;
                self.nw_settle(v, w, range, w)
            }
            // by another number above 0, of a number not negative: the
            // unsigned instructions, as floored division is then
            // (by the constant itself: the right operand's narrow value is
            // only known to be exact where its range says so)
            BinOp::Mod | BinOp::IntDiv if nonneg(ex) && kb.is_some_and(|k| k > 0 && k < (1i64 << w)) => {
                let k = konst(kb?);
                let v = if op == BinOp::Mod { b_.build_int_unsigned_rem(x, k, "").ok()? } else { b_.build_int_unsigned_div(x, k, "").ok()? };
                self.nw_settle(v, w, range, w)
            }
            BinOp::Max | BinOp::Min => {
                let signed = same?;
                let p = match (op, signed) {
                    (BinOp::Max, true) => IntPredicate::SGT,
                    (BinOp::Max, false) => IntPredicate::UGT,
                    (_, true) => IntPredicate::SLT,
                    (_, false) => IntPredicate::ULT,
                };
                let c = b_.build_int_compare(p, x, y, "").ok()?;
                self.nw_settle(b_.build_select(c, x, y, "").ok()?.into_int_value(), w, range, w)
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let signed = same?;
                let p = match (op, signed) {
                    (BinOp::Eq, _) => IntPredicate::EQ,
                    (BinOp::Ne, _) => IntPredicate::NE,
                    (BinOp::Lt, true) => IntPredicate::SLT,
                    (BinOp::Le, true) => IntPredicate::SLE,
                    (BinOp::Gt, true) => IntPredicate::SGT,
                    (BinOp::Ge, true) => IntPredicate::SGE,
                    (BinOp::Lt, false) => IntPredicate::ULT,
                    (BinOp::Le, false) => IntPredicate::ULE,
                    (BinOp::Gt, false) => IntPredicate::UGT,
                    _ => IntPredicate::UGE,
                };
                Some(Nv::Bool(b_.build_int_compare(p, x, y, "").ok()?))
            }
            _ => None,
        }
    }
}

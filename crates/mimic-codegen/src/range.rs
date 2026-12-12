//! Ranges of integer expressions known when compiling:
//! `clamp(y, 0, h() - 1) * w() + clamp(x, 0, w() - 1)` lies in 0..=2073599 whatever `x` and `y`
//! are. An index whose range is known is checked against the list's length
//! by its largest value, a check that is the same at every step of a loop
//! (and so made once, before it), the exact check kept for when it fails.

use crate::{Cg, OrStr, R};
use inkwell::IntPredicate;
use inkwell::values::{IntValue, PointerValue};
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, Type, UnOp};
use mimic_syntax::glyphs::Prim;

/// The smallest and largest value an expression can take.
pub type Range = (i64, i64);

/// A range known only when running, as `src[y0 * w + x0]`'s in a map over
/// `⍳ (w2 * h2)`: its ends computed from values that are the same at every
/// step of the kernel (its captures, the size of the `⍳` it maps over), so
/// computed once, before its loop. `ok` is false when an end could not be
/// (an overflow, a divisor that is not positive): the exact check then.
#[derive(Clone, Copy)]
pub(crate) struct Rt<'ctx> {
    pub lo: IntValue<'ctx>,
    pub hi: IntValue<'ctx>,
    pub ok: IntValue<'ctx>,
}

/// What is known of an index against its list's length.
#[derive(Clone, Copy)]
pub(crate) enum Bound<'ctx> {
    Unknown,
    /// 0 … this: checked by it, the same at every step
    Max(i64),
    /// its ends computed before the loop: checked by them, as `Max`
    Rt(Rt<'ctx>),
    /// always below the length (`xs[c]` in `⍳ (≢ xs) ¨ (c => …)`): only
    /// the list's kind checked, and not that when it was checked before
    /// the kernel
    Proven { kinded: bool },
    /// checked by its largest value before the loop it is read in (the
    /// list made before the loop): that check's result, so a step tests
    /// a register, and the exact check only when it failed
    Pre(IntValue<'ctx>),
}

/// How deep calls are followed (`at` calling `clamp` calling nothing).
pub(crate) const DEPTH: u32 = 4;

/// How deep a runtime range follows expressions and `let`s.
const RT_DEPTH: u32 = 24;

impl<'ctx> Cg<'ctx, '_> {
    /// The range of `e`, an `i64` expression, when it is known.
    pub(crate) fn range_of(&self, e: &Expr) -> Option<Range> {
        self.range_in(e, &[], DEPTH)
    }

    /// `env`: the parameters of a function followed into, by name (they
    /// hide the caller's variables).
    pub(crate) fn range_in(&self, e: &Expr, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        match &e.kind {
            ExprKind::Int(v) => Some((*v, *v)),
            ExprKind::Path(p) if p.len() == 1 => {
                if let Some((_, r)) = env.iter().rev().find(|(n, _)| *n == p[0]) {
                    return *r;
                }
                if !env.is_empty() {
                    return None;
                }
                self.lookup(&p[0]).filter(|l| !l.mutable)?.range
            }
            ExprKind::Unary { op: UnOp::Neg, expr } => {
                let (lo, hi) = self.range_in(expr, env, depth)?;
                Some((hi.checked_neg()?, lo.checked_neg()?))
            }
            // ∣ x: 0 … the larger of ∣ lo and ∣ hi (lo … hi when lo ≥ 0)
            ExprKind::Unary { op: UnOp::Abs, expr } => {
                let (lo, hi) = self.range_in(expr, env, depth)?;
                if lo >= 0 {
                    Some((lo, hi))
                } else if hi <= 0 {
                    Some((hi.checked_neg()?, lo.checked_neg()?))
                } else {
                    Some((0, lo.checked_neg()?.max(hi)))
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                if *op == BinOp::Add
                    && let Some(r) = self.lerp_range(lhs, rhs, env, depth)
                {
                    return Some(r);
                }
                let a = self.range_in(lhs, env, depth);
                let b = self.range_in(rhs, env, depth);
                binary(*op, a, b)
            }
            ExprKind::Block(b) => self.block_range(b, env, depth),
            // a byte of a list of bytes (of this function's own
            // expressions: a function followed into has no types here, but
            // its parameters of type `[u8]` are marked in `env`)
            ExprKind::Index { base, .. } if !followed(env) && self.ty_of(e) == crate::Ty::I64 && matches!(self.ty_of(base), crate::Ty::Arr(mimic_check::types::El::U8, _)) => Some((0, 255)),
            ExprKind::Index { base, index } if byte_param(base, env) && self.range_in(index, env, depth).is_some() => Some((0, 255)),
            // an element: the range of the numbers its list holds (elems.rs;
            // a list of this function's own, not one `env` names; never in
            // a function followed into, whose names are not the caller's)
            ExprKind::Index { base, .. } if !followed(env) && (env.is_empty() || matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && !env.iter().any(|(n, _)| *n == p[0] || *n == format!("{}{BYTES}", p[0])))) => self.elems_of(base),
            // `⍳ n ¨ (j => e) ▷ +/`: n times e's range, at most
            ExprKind::Prim { prim: Prim::Sum, args } if args.len() == 1 => {
                let ExprKind::Prim { prim: Prim::Each, args: each } = &args[0].kind else { return None };
                let (ExprKind::Prim { prim: Prim::Iota, args: n }, ExprKind::Lambda { params, body }) = (&each[0].kind, &each.get(1)?.kind) else { return None };
                let ([n], [j]) = (&n[..], &params[..]) else { return None };
                let (nl, nh) = self.range_in(n, env, depth)?;
                if nl < 0 {
                    return None;
                }
                if nh == 0 {
                    return Some((0, 0));
                }
                let mut inner = env.to_vec();
                inner.push((j.clone(), Some((0, nh - 1))));
                let (lo, hi) = self.range_in(body, &inner, depth)?;
                let lo = if lo < 0 { lo.checked_mul(nh)? } else { lo.checked_mul(nl)? };
                let hi = if hi > 0 { hi.checked_mul(nh)? } else { hi.checked_mul(nl)? };
                Some((lo, hi))
            }
            ExprKind::Call { callee, args } if depth > 0 => {
                let ExprKind::Path(path) = &callee.kind else { return None };
                if path.len() == 1 && (env.iter().any(|(n, _)| *n == path[0]) || self.lookup(&path[0]).is_some()) {
                    return None;
                }
                let Ok(mimic_check::Resolved::Fn(f)) = self.p.resolve(self.cur_mod, path) else { return None };
                // inside a function followed into, only calls of no
                // arguments (the types of the others are not known there);
                // elsewhere numbers and lists of bytes
                if !args.is_empty() && followed(env) {
                    return None;
                }
                let bytes = |a: &Expr| matches!(self.ty_of(a), crate::Ty::Arr(mimic_check::types::El::U8, _));
                if args.iter().any(|a| self.ty_of(a) != crate::Ty::I64 && !bytes(a)) {
                    return None;
                }
                let rs: Vec<Arg> = args.iter().map(|a| if bytes(a) { Arg::Bytes } else { Arg::Int(self.range_in(a, env, depth)) }).collect();
                self.call_range_of(f, &rs, depth - 1)
            }
            _ => None,
        }
    }

    /// What is known of `index` against the length of `base` (a list read
    /// by it): proven below it (facts on the variables), or a range.
    pub(crate) fn bound_of(&self, base: &Expr, index: &Expr) -> R<Bound<'ctx>> {
        if self.index_proven(base, index) {
            let kinded = self.fixed_slot(base).is_some_and(|l| self.kinded.contains(&l));
            return Ok(Bound::Proven { kinded });
        }
        Ok(match self.range_of(index) {
            Some((lo, hi)) if lo >= 0 && hi < i64::MAX => Bound::Max(hi),
            Some(_) => Bound::Unknown,
            None => self.rt_range(index, RT_DEPTH)?.map_or(Bound::Unknown, Bound::Rt),
        })
    }

    /// The range of `e` as values computed when running (see `Rt`), in a
    /// kernel's lambda: its leaves are numbers, ranges known when
    /// compiling, the lambda's captures (the same at every step) and its
    /// index (`c` in `⍳ n ¨ (c => …)`: 0 … n - 1); a `let` (not `mut`) of
    /// the lambda stands for its expression. `None` for anything else.
    pub(crate) fn rt_range(&self, e: &Expr, depth: u32) -> R<Option<Rt<'ctx>>> {
        let i64t = self.ctx.i64_type();
        let yes = self.ctx.bool_type().const_int(1, false);
        let k = |v: i64| i64t.const_int(v as u64, true);
        // a capture: its value itself, the same at every step, before any
        // range known when compiling (`lo = max(0, k - (m - 1))` is only
        // 0 … i64::MAX when compiling; taken as 0, `b[k - i]` over
        // `lo ‥ hi` was checked by k, not k - lo, and failed for half the
        // ks of `polynomial`, which then took the slow loop)
        if let ExprKind::Path(p) = &e.kind
            && p.len() == 1
            && let Some(l) = self.lookup(&p[0]).filter(|l| !l.mutable && l.ty == crate::Ty::I64)
            && self.rt_caps.contains(&l.slot)
            && self.iota_param.as_ref().is_none_or(|(slot, _, _)| *slot != l.slot)
        {
            let v = self.b.build_load(i64t, l.slot, "").s()?.into_int_value();
            return Ok(Some(Rt { lo: v, hi: v, ok: yes }));
        }
        if let Some((lo, hi)) = self.range_of(e) {
            return Ok(Some(Rt { lo: k(lo), hi: k(hi), ok: yes }));
        }
        if depth == 0 || self.rt_caps.is_empty() && self.iota_param.is_none() {
            return Ok(None);
        }
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => {
                let Some(l) = self.lookup(&p[0]).filter(|l| !l.mutable && l.ty == crate::Ty::I64) else { return Ok(None) };
                if let Some((slot, a, n)) = &self.iota_param
                    && *slot == l.slot
                {
                    let Some(n) = self.rt_range(n, depth - 1)? else { return Ok(None) };
                    // (n's largest value at most i64::MIN: wraps to the
                    // largest, a check that fails)
                    let hi = self.b.build_int_sub(n.hi, k(1), "").s()?;
                    // `a ‥ n`: from a's smallest value (empty when a ≥ n:
                    // no step runs, whatever the check says)
                    let Some(a) = a else { return Ok(Some(Rt { lo: k(0), hi, ok: n.ok })) };
                    let Some(a) = self.rt_range(a, depth - 1)? else { return Ok(None) };
                    let ok = self.b.build_and(a.ok, n.ok, "").s()?;
                    return Ok(Some(Rt { lo: a.lo, hi, ok }));
                }
                if let Some(d) = self.defs.get(&l.slot) {
                    return self.rt_range(&d.clone(), depth - 1);
                }
                if !self.rt_caps.contains(&l.slot) {
                    return Ok(None);
                }
                let v = self.b.build_load(i64t, l.slot, "").s()?.into_int_value();
                Ok(Some(Rt { lo: v, hi: v, ok: yes }))
            }
            ExprKind::Unary { op: UnOp::Neg, expr } => {
                let Some(a) = self.rt_range(expr, depth - 1)? else { return Ok(None) };
                let (lo, o1) = self.rt_ovf("llvm.ssub.with.overflow", k(0), a.hi)?;
                let (hi, o2) = self.rt_ovf("llvm.ssub.with.overflow", k(0), a.lo)?;
                Ok(Some(Rt { lo, hi, ok: self.rt_all(&[a.ok, o1, o2])? }))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.rt_range(lhs, depth - 1)?;
                let b = self.rt_range(rhs, depth - 1)?;
                // `x >> k`, `x >>> k`: k known when compiling
                let shift = self.range_of(rhs).filter(|r| r.0 == r.1 && (0..64).contains(&r.0)).map(|r| r.0);
                self.rt_binary(*op, a, b, shift)
            }
            _ => Ok(None),
        }
    }

    /// `a op b` of runtime ranges (see `binary` for the rules).
    fn rt_binary(&self, op: BinOp, a: Option<Rt<'ctx>>, b: Option<Rt<'ctx>>, shift: Option<i64>) -> R<Option<Rt<'ctx>>> {
        use BinOp::*;
        let i64t = self.ctx.i64_type();
        let k = |v: i64| i64t.const_int(v as u64, true);
        let bd = &self.b;
        let lt = |x: IntValue<'ctx>, y: IntValue<'ctx>| bd.build_int_compare(IntPredicate::SLT, x, y, "").s();
        let min = |x: IntValue<'ctx>, y: IntValue<'ctx>| -> R<IntValue<'ctx>> { Ok(bd.build_select(lt(x, y)?, x, y, "").s()?.into_int_value()) };
        let max = |x: IntValue<'ctx>, y: IntValue<'ctx>| -> R<IntValue<'ctx>> { Ok(bd.build_select(lt(x, y)?, y, x, "").s()?.into_int_value()) };
        let pos = |r: &Rt<'ctx>| lt(k(0), r.lo);
        Ok(Some(match op {
            Add | Sub => {
                let (Some(a), Some(b)) = (a, b) else { return Ok(None) };
                let (f, (bl, bh)) = if op == Add { ("llvm.sadd.with.overflow", (b.lo, b.hi)) } else { ("llvm.ssub.with.overflow", (b.hi, b.lo)) };
                let (lo, o1) = self.rt_ovf(f, a.lo, bl)?;
                let (hi, o2) = self.rt_ovf(f, a.hi, bh)?;
                Rt { lo, hi, ok: self.rt_all(&[a.ok, b.ok, o1, o2])? }
            }
            Mul => {
                let (Some(a), Some(b)) = (a, b) else { return Ok(None) };
                let mut ps = Vec::new();
                let mut oks = vec![a.ok, b.ok];
                for (x, y) in [(a.lo, b.lo), (a.lo, b.hi), (a.hi, b.lo), (a.hi, b.hi)] {
                    let (p, o) = self.rt_ovf("llvm.smul.with.overflow", x, y)?;
                    ps.push(p);
                    oks.push(o);
                }
                let lo = min(min(ps[0], ps[1])?, min(ps[2], ps[3])?)?;
                let hi = max(max(ps[0], ps[1])?, max(ps[2], ps[3])?)?;
                Rt { lo, hi, ok: self.rt_all(&oks)? }
            }
            Min => match (a, b) {
                (Some(a), Some(b)) => Rt { lo: min(a.lo, b.lo)?, hi: min(a.hi, b.hi)?, ok: bd.build_and(a.ok, b.ok, "").s()? },
                (Some(r), None) | (None, Some(r)) => Rt { lo: k(i64::MIN), hi: r.hi, ok: r.ok },
                _ => return Ok(None),
            },
            Max => match (a, b) {
                (Some(a), Some(b)) => Rt { lo: max(a.lo, b.lo)?, hi: max(a.hi, b.hi)?, ok: bd.build_and(a.ok, b.ok, "").s()? },
                (Some(r), None) | (None, Some(r)) => Rt { lo: r.lo, hi: k(i64::MAX), ok: r.ok },
                _ => return Ok(None),
            },
            // floored, by a positive divisor: the order kept, the ends at
            // the corners. Divided as f64s and corrected exactly, not by an
            // integer division: one can trap, and so is never moved out of
            // the loop (|x| and d below 2^52, else not ok and 0 and 1
            // divided instead)
            IntDiv => {
                let (Some(a), Some(b)) = (a, b) else { return Ok(None) };
                let big = k(1 << 52);
                let small = |x: IntValue<'ctx>| -> R<IntValue<'ctx>> {
                    let up = lt(x, big)?;
                    let down = lt(k(-(1 << 52)), x)?;
                    bd.build_and(up, down, "").s()
                };
                let ok = self.rt_all(&[a.ok, b.ok, pos(&b)?, small(b.hi)?, small(a.lo)?, small(a.hi)?])?;
                let pick = |x: IntValue<'ctx>, or: i64| -> R<IntValue<'ctx>> { Ok(bd.build_select(ok, x, k(or), "").s()?.into_int_value()) };
                let (xl, xh, dl, dh) = (pick(a.lo, 0)?, pick(a.hi, 0)?, pick(b.lo, 1)?, pick(b.hi, 1)?);
                let f64t = self.ctx.f64_type();
                let floor = inkwell::intrinsics::Intrinsic::find("llvm.floor").and_then(|i| i.get_declaration(&self.module, &[f64t.into()])).ok_or("cannot declare llvm.floor")?;
                let fl = |x: IntValue<'ctx>, d: IntValue<'ctx>| -> R<IntValue<'ctx>> {
                    let fx = bd.build_signed_int_to_float(x, f64t, "").s()?;
                    let fd = bd.build_signed_int_to_float(d, f64t, "").s()?;
                    let q = bd.build_float_div(fx, fd, "").s()?;
                    let q = bd.build_call(floor, &[q.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value();
                    let q = bd.build_float_to_signed_int(q, i64t, "").s()?;
                    // rounded up to n when just below it: one less
                    let over = lt(x, bd.build_int_mul(q, d, "").s()?)?;
                    let over = bd.build_int_z_extend(over, i64t, "").s()?;
                    bd.build_int_sub(q, over, "").s()
                };
                let lo = min(fl(xl, dl)?, fl(xl, dh)?)?;
                let hi = max(fl(xh, dl)?, fl(xh, dh)?)?;
                Rt { lo, hi, ok }
            }
            // floored, by a positive m: 0 … m - 1, or x when it is already
            // in 0 … m
            Mod => {
                let Some(b) = b else { return Ok(None) };
                let p = pos(&b)?;
                let (lo, hi) = (k(0), bd.build_int_sub(b.hi, k(1), "").s()?);
                let (lo, hi) = match a {
                    Some(a) => {
                        let inside = self.rt_all(&[a.ok, bd.build_not(lt(a.lo, k(0))?, "").s()?, lt(a.hi, b.lo)?])?;
                        (bd.build_select(inside, a.lo, lo, "").s()?.into_int_value(), bd.build_select(inside, a.hi, hi, "").s()?.into_int_value())
                    }
                    None => (lo, hi),
                };
                Rt { lo, hi, ok: bd.build_and(b.ok, p, "").s()? }
            }
            // `x & m`, m not negative: 0 … m
            BitAnd => {
                let Some(m) = b.or(a) else { return Ok(None) };
                let nn = bd.build_not(lt(m.lo, k(0))?, "").s()?;
                Rt { lo: k(0), hi: m.hi, ok: bd.build_and(m.ok, nn, "").s()? }
            }
            // by a k known when compiling: the order kept (`>>>` of a value
            // not negative)
            Shr | UShr => {
                let (Some(a), Some(s)) = (a, shift) else { return Ok(None) };
                let mut ok = a.ok;
                if op == UShr {
                    let nn = bd.build_not(lt(a.lo, k(0))?, "").s()?;
                    ok = bd.build_and(ok, nn, "").s()?;
                }
                let lo = bd.build_right_shift(a.lo, k(s), true, "").s()?;
                let hi = bd.build_right_shift(a.hi, k(s), true, "").s()?;
                Rt { lo, hi, ok }
            }
            _ => return Ok(None),
        }))
    }

    /// `x div y`, `x % y`: whether x is not negative and y positive, known
    /// when compiling (a constant) or computed before the kernel's loop.
    pub(crate) fn div_known(&self, x: &Expr, y: &Expr) -> R<Option<IntValue<'ctx>>> {
        let bt = self.ctx.bool_type();
        if let (Some(a), Some(b)) = (self.range_of(x), self.range_of(y))
            && a.0 >= 0
            && b.0 > 0
        {
            return Ok(Some(bt.const_int(1, false)));
        }
        let (Some(a), Some(b)) = (self.rt_range(x, RT_DEPTH)?, self.rt_range(y, RT_DEPTH)?) else { return Ok(None) };
        let i64t = self.ctx.i64_type();
        let xp = self.b.build_int_compare(IntPredicate::SGE, a.lo, i64t.const_zero(), "").s()?;
        let yp = self.b.build_int_compare(IntPredicate::SGT, b.lo, i64t.const_zero(), "").s()?;
        Ok(Some(self.rt_all(&[a.ok, b.ok, xp, yp])?))
    }

    /// `f(x, y)` of an `llvm.s*.with.overflow` intrinsic: the result, and
    /// whether it did not overflow.
    fn rt_ovf(&self, f: &str, x: IntValue<'ctx>, y: IntValue<'ctx>) -> R<(IntValue<'ctx>, IntValue<'ctx>)> {
        let i = inkwell::intrinsics::Intrinsic::find(f).ok_or_else(|| format!("missing LLVM intrinsic {f}"))?;
        let d = i.get_declaration(&self.module, &[self.ctx.i64_type().into()]).ok_or_else(|| format!("cannot declare {f}"))?;
        let r = self.b.build_call(d, &[x.into(), y.into()], "").s()?.try_as_basic_value().basic().unwrap().into_struct_value();
        let v = self.b.build_extract_value(r, 0, "").s()?.into_int_value();
        let o = self.b.build_extract_value(r, 1, "").s()?.into_int_value();
        Ok((v, self.b.build_not(o, "").s()?))
    }

    fn rt_all(&self, xs: &[IntValue<'ctx>]) -> R<IntValue<'ctx>> {
        let mut acc = xs[0];
        for x in &xs[1..] {
            acc = self.b.build_and(acc, *x, "").s()?;
        }
        Ok(acc)
    }

    /// The slot of the variable (not `mut`) that `e` names.
    pub(crate) fn fixed_slot(&self, e: &Expr) -> Option<PointerValue<'ctx>> {
        let ExprKind::Path(p) = &e.kind else { return None };
        if p.len() != 1 {
            return None;
        }
        self.lookup(&p[0]).filter(|l| !l.mutable).map(|l| l.slot)
    }

    /// `a >= b` (or `a > b`, `b <= a`, `b < a`) of two variables: (a, b),
    /// a fact in the branch it guards.
    pub(crate) fn ge_fact(&self, cond: &Expr) -> Option<(PointerValue<'ctx>, PointerValue<'ctx>)> {
        let ExprKind::Binary { op, lhs, rhs } = &cond.kind else { return None };
        let (a, b) = match op {
            BinOp::Ge | BinOp::Gt => (lhs, rhs),
            BinOp::Le | BinOp::Lt => (rhs, lhs),
            _ => return None,
        };
        Some((self.fixed_slot(a)?, self.fixed_slot(b)?))
    }

    /// `xs[c]` with `c` below `≢ xs`, or `xs[c - w]` with that, `c >= w`
    /// and `w` not negative. The facts are kept by the variables' slots, so
    /// a name bound again inside (a slot of its own) has none of them.
    fn index_proven(&self, base: &Expr, index: &Expr) -> bool {
        let Some(l) = self.fixed_slot(base) else { return false };
        match &index.kind {
            ExprKind::Path(_) => self.fixed_slot(index).is_some_and(|c| self.below.contains(&(c, l))),
            ExprKind::Binary { op: BinOp::Sub, lhs, rhs } => {
                let (Some(c), Some(w)) = (self.fixed_slot(lhs), self.fixed_slot(rhs)) else { return false };
                self.below.contains(&(c, l)) && self.ge.contains(&(c, w)) && self.range_of(rhs).is_some_and(|r| r.0 >= 0)
            }
            _ => false,
        }
    }

    /// The range of what `f` returns, given the ranges of its arguments
    /// (numbers): followed into when it takes and returns only numbers, so
    /// nothing wraps as a narrower type would.
    pub(crate) fn call_range(&self, f: mimic_check::FnId, args: &[Option<Range>], depth: u32) -> Option<Range> {
        let args: Vec<Arg> = args.iter().map(|r| Arg::Int(*r)).collect();
        self.call_range_of(f, &args, depth)
    }

    /// As `call_range`, its arguments numbers or lists of bytes (a
    /// parameter `[u8]`: its elements 0 … 255, `img[k]` in `at`).
    fn call_range_of(&self, f: mimic_check::FnId, args: &[Arg], depth: u32) -> Option<Range> {
        let mimic_check::FnKind::User(d) = &self.p.fns[f].kind else { return None };
        let int = |t: &Option<Type>| match t {
            None => true,
            Some(Type::Named(n, _)) => n == "i64",
            _ => false,
        };
        let bytes = |t: &Option<Type>| matches!(t, Some(Type::Array(e, _)) if matches!(&**e, Type::Named(n, _) if n == "u8"));
        let fits = |t: &Option<Type>, a: &Arg| match a {
            Arg::Int(_) => int(t),
            Arg::Bytes => bytes(t),
        };
        if d.params.len() != args.len() || !d.type_params.is_empty() || !int(&d.ret) || !d.params.iter().zip(args).all(|(p, a)| fits(&p.ty, a)) {
            return None;
        }
        // (marked as followed into: its names are its own)
        let env: Vec<(String, Option<Range>)> = std::iter::once((FOLLOWED.to_string(), None))
            .chain(d.params.iter().zip(args).map(|(p, a)| match a {
                Arg::Int(r) => (p.name.clone(), *r),
                Arg::Bytes => (format!("{}{BYTES}", p.name), None),
            }))
            .collect();
        // (never empty: with no parameters its body still names nothing
        // of the caller's)
        self.block_range(&d.body, &env, depth)
    }

    /// The range of the numbers the list `base` holds, when known: a
    /// variable's (set where it is bound), or a record field's.
    pub(crate) fn elems_of(&self, base: &Expr) -> Option<Range> {
        // (a list of integers in this specialisation only)
        if !matches!(self.ty_of(base), crate::Ty::Arr(mimic_check::types::El::I64, _)) {
            return None;
        }
        match &base.kind {
            ExprKind::Path(p) if p.len() == 1 => self.lookup(&p[0]).filter(|l| !l.mutable).and_then(|l| self.elem_slots.get(&l.slot).copied()),
            ExprKind::Field { base: b, name } => match self.ty_of(b) {
                crate::Ty::Obj(t) => {
                    let t = mimic_check::types::obj_tid(t);
                    let k = self.p.types.get(t)?.field_index(name)?;
                    self.elems.get(crate::elems::FKey::Field(t as u32, k))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `a × (k - f) + b × f` with `f` in 0 … k (a blend of `a` and `b`, as
    /// bilinear scaling weighs neighbouring pixels): between the smaller
    /// of `a`'s and `b`'s least values times k and the larger of their
    /// largest times k, where the sides' ranges alone give twice that.
    fn lerp_range(&self, lhs: &Expr, rhs: &Expr, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        fn factors(e: &Expr) -> Option<[(&Expr, &Expr); 2]> {
            match &e.kind {
                ExprKind::Binary { op: BinOp::Mul, lhs, rhs } => Some([(&**lhs, &**rhs), (&**rhs, &**lhs)]),
                _ => None,
            }
        }
        let name = |e: &Expr| match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => Some(p[0].clone()),
            _ => None,
        };
        let (fl, fr) = (factors(lhs)?, factors(rhs)?);
        for (w1, a) in fl {
            for (w2, b) in fr {
                // one weight `k - f`, the other `f`, either way round
                for (kf, f) in [(w1, w2), (w2, w1)] {
                    let ExprKind::Binary { op: BinOp::Sub, lhs: k, rhs: f2 } = &kf.kind else { continue };
                    let ExprKind::Int(k) = k.kind else { continue };
                    let Some(n) = name(f) else { continue };
                    if name(f2).as_ref() != Some(&n) {
                        continue;
                    }
                    let Some((lo, hi)) = self.range_in(f, env, depth) else { continue };
                    if lo < 0 || hi > k {
                        continue;
                    }
                    let (Some((al, ah)), Some((bl, bh))) = (self.range_in(a, env, depth), self.range_in(b, env, depth)) else { continue };
                    return Some((al.min(bl).checked_mul(k)?, ah.max(bh).checked_mul(k)?));
                }
            }
        }
        None
    }

    /// The range of a map's function `lambda` (its one parameter in
    /// `param`, its captures `caps`), when known.
    pub(crate) fn lambda_range(&self, lambda: &Expr, caps: &[(String, crate::Ty)], param: Option<Range>) -> Option<Range> {
        let ExprKind::Lambda { params, body } = &lambda.kind else { return None };
        let [p] = &params[..] else { return None };
        // (its number captures; a list it captures is read through the
        // enclosing function's variable, `elems_of`)
        let mut env = vec![(p.clone(), param)];
        for (n, t) in caps {
            if *t == crate::Ty::I64 {
                env.push((n.clone(), self.lookup(n).filter(|l| !l.mutable).and_then(|l| l.range)));
            }
        }
        self.range_in(body, &env, DEPTH)
    }

    /// A block of nothing but `let`s of numbers and a value.
    fn block_range(&self, b: &Block, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        let mut env = env.to_vec();
        for s in &b.stmts {
            match s {
                mimic_syntax::ast::Stmt::Let { name, mutable: false, value, .. } => {
                    let r = self.range_in(value, &env, depth);
                    env.push((name.clone(), r));
                }
                // `let (x, y) = (i % w, i div w)`
                mimic_syntax::ast::Stmt::LetTuple { names, value, .. } => {
                    let ExprKind::Tuple(xs) = &value.kind else { return None };
                    if xs.len() != names.len() {
                        return None;
                    }
                    let rs: Vec<Option<Range>> = xs.iter().map(|x| self.range_in(x, &env, depth)).collect();
                    env.extend(names.iter().cloned().zip(rs));
                }
                _ => return None,
            }
        }
        // (with `let`s, the caller's variables are no longer looked up: a
        // range unknown, never a wrong one)
        self.range_in(b.tail.as_ref()?, &env, depth)
    }
}

/// An argument of a call followed into: a number (its range, when known)
/// or a list of bytes.
enum Arg {
    Int(Option<Range>),
    Bytes,
}

/// Marks a parameter `[u8]` in an environment of ranges (`img` is there as
/// `img` followed by this): no name has it.
const BYTES: &str = "\u{0}[u8]";

/// Marks an environment of ranges as a function's followed into (no name
/// has it): its expressions have no types here, and a name not in it is
/// not the caller's variable.
const FOLLOWED: &str = "\u{0}followed";

fn followed(env: &[(String, Option<Range>)]) -> bool {
    env.iter().any(|(n, _)| n == FOLLOWED)
}

/// Whether `base` names a parameter `[u8]` of a function followed into
/// (the last of `env`'s entries for its name is the mark).
fn byte_param(base: &Expr, env: &[(String, Option<Range>)]) -> bool {
    let ExprKind::Path(p) = &base.kind else { return false };
    if p.len() != 1 {
        return false;
    }
    let marked = format!("{}{BYTES}", p[0]);
    env.iter().rev().find(|(n, _)| *n == p[0] || *n == marked).is_some_and(|(n, _)| *n == marked)
}

/// The range of `a op b`, when both are known (or the operator bounds it
/// alone, as `x % 8` does).
pub(crate) fn binary(op: BinOp, a: Option<Range>, b: Option<Range>) -> Option<Range> {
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
            Some((0, i64::MAX >> bl))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators() {
        use BinOp::*;
        assert_eq!(binary(Mod, None, Some((8, 8))), Some((0, 7)));
        assert_eq!(binary(Mod, Some((2, 5)), Some((8, 8))), Some((2, 5)));
        assert_eq!(binary(Mod, None, Some((0, 8))), None);
        assert_eq!(binary(IntDiv, Some((-7, 7)), Some((2, 2))), Some((-4, 3)));
        assert_eq!(binary(IntDiv, Some((0, 24)), Some((5, 5))), Some((0, 4)));
        assert_eq!(binary(Mul, Some((-2, 3)), Some((4, 5))), Some((-10, 15)));
        assert_eq!(binary(Sub, Some((0, 10)), Some((1, 1))), Some((-1, 9)));
        assert_eq!(binary(BitAnd, None, Some((255, 255))), Some((0, 255)));
        assert_eq!(binary(BitAnd, None, Some((-1, -1))), None);
        assert_eq!(binary(Shr, Some((0, 1024)), Some((8, 8))), Some((0, 4)));
        assert_eq!(binary(Shr, None, Some((8, 8))), None);
        assert_eq!(binary(Min, Some((0, 10)), Some((3, 3))), Some((0, 3)));
        assert_eq!(binary(Max, Some((-5, 10)), Some((0, 0))), Some((0, 10)));
        // clamp(x, 0, 99) = (0 ⌈ x) ⌊ 99, x unknown
        assert_eq!(binary(Min, binary(Max, Some((0, 0)), None), Some((99, 99))), Some((0, 99)));
        assert_eq!(binary(Mul, binary(Max, Some((0, 0)), None), Some((2, 2))), None);
        assert_eq!(binary(Mul, Some((i64::MAX, i64::MAX)), Some((2, 2))), None);
        assert_eq!(binary(UShr, None, Some((1, 1))), Some((0, i64::MAX >> 1)));
    }
}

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
                // (a function followed into names nothing of the caller's;
                // anything else not in `env` is the function's variable)
                if followed(env) {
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
                if *op == BinOp::IntDiv
                    && let Some(r) = self.ratio_range(lhs, rhs, env, depth, &[])
                {
                    return Some(r);
                }
                // two numbers that differ by a constant (same.rs: `q[4] - p`
                // reading the same pixel)
                if *op == BinOp::Sub
                    && !followed(env)
                    && self.ty_of(e) == crate::Ty::I64
                    && let Some(d) = self.same_diff(lhs, rhs, env)
                {
                    return Some((d, d));
                }
                let a = self.range_in(lhs, env, depth);
                let b = self.range_in(rhs, env, depth);
                binary(*op, a, b)
            }
            ExprKind::Block(b) => self.block_range(b, env, depth),
            // each branch with what the condition leaves its variables
            // (`if d > ¯3 and d < 2 { (d + 2) << 4 } else { … }`)
            ExprKind::If { cond, then, els: Some(els) } => {
                let t = self.block_range(then, &self.branch_env(cond, env, true, depth), depth)?;
                let f = self.range_in(els, &self.branch_env(cond, env, false, depth), depth)?;
                Some((t.0.min(f.0), t.1.max(f.1)))
            }
            // a byte of a list of bytes (of this function's own
            // expressions: a function followed into has no types here, but
            // its parameters of type `[u8]` are marked in `env`)
            ExprKind::Index { base, .. } if !followed(env) && self.ty_of(e) == crate::Ty::I64 && matches!(self.ty_of(base), crate::Ty::Arr(mimic_check::types::El::U8, _)) => Some((0, 255)),
            ExprKind::Index { base, index } if byte_param(base, env) && self.is_num(index, env, depth) => Some((0, 255)),
            // an element: of a literal of numbers at places known (`g[j
            // div 5]` with `j` known, the numbers there), else the range of
            // the numbers its list holds (never in a function followed
            // into, whose names are not the caller's)
            ExprKind::Index { base, index } if !followed(env) && self.ty_of(e) == crate::Ty::I64 => {
                if let Some(xs) = self.const_list_of(base, env)
                    && let Some((lo, hi)) = self.range_in(index, env, depth)
                {
                    // (a place outside the list stops the program: only
                    // those inside count)
                    let (a, b) = (lo.max(0), hi.min(xs.len() as i64 - 1));
                    if a <= b {
                        let part = &xs[a as usize..=b as usize];
                        return Some((*part.iter().min()?, *part.iter().max()?));
                    }
                }
                self.list_elems(base, env, depth)
            }
            // `⍳ n ¨ (j => e) ▷ +/`: n times e's range, at most
            ExprKind::Prim { prim: Prim::Sum, args } if args.len() == 1 => {
                // (a list named: what it was made by, read where it was)
                let (arg, env) = match &args[0].kind {
                    ExprKind::Path(p) if p.len() == 1 && last_entry(env, &p[0]).is_none() && !followed(env) => match self.list_def(&p[0]) {
                        Some(d) => (d, &[][..]),
                        None => (&args[0], env),
                    },
                    _ => (&args[0], env),
                };
                let ExprKind::Prim { prim: Prim::Each, args: each } = &arg.kind else {
                    // `+/ xs`: its length times the range of its numbers
                    let (nl, nh) = self.list_len(arg, env, depth)?;
                    let (lo, hi) = self.list_elems(arg, env, depth)?;
                    if nl < 0 {
                        return None;
                    }
                    let lo = if lo < 0 { lo.checked_mul(nh)? } else { lo.checked_mul(nl)? };
                    let hi = if hi > 0 { hi.checked_mul(nh)? } else { hi.checked_mul(nl)? };
                    return Some((lo, hi));
                };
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
                // n known and small: each term's range with `j` that number
                // (`g[j div 5] × g[j % 5] × v`, weights read from a
                // literal: their sum, not n times the largest)
                if nl == nh && nh <= TERMS {
                    let mut acc = Some((0i64, 0i64));
                    for k in 0..nh {
                        inner.push((j.clone(), Some((k, k))));
                        let t = self.range_in(body, &inner, depth);
                        inner.pop();
                        acc = match (acc, t) {
                            (Some((al, ah)), Some((tl, th))) => al.checked_add(tl).zip(ah.checked_add(th)),
                            _ => None,
                        };
                    }
                    if acc.is_some() {
                        return acc;
                    }
                }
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
                let Some(mimic_check::Resolved::Fn(f)) = self.p.lookup(self.cur_mod, path) else { return None };
                // inside a function followed into (no types there), calls
                // whose arguments are numbers by their form (`is_num`) or
                // its `[u8]` parameters; elsewhere numbers and lists of
                // bytes by their types
                let fol = followed(env);
                let bytes = |a: &Expr| if fol { byte_param(a, env) } else { matches!(self.ty_of(a), crate::Ty::Arr(mimic_check::types::El::U8, _)) };
                if args.iter().any(|a| !bytes(a) && if fol { !self.is_num(a, env, depth) } else { self.ty_of(a) != crate::Ty::I64 }) {
                    return None;
                }
                let rs: Vec<Arg> = args.iter().map(|a| if bytes(a) { Arg::Bytes } else { Arg::Int(self.range_in(a, env, depth)) }).collect();
                self.call_range_of(f, &rs, depth - 1)
            }
            _ => None,
        }
    }

    /// `env` with what `cond` leaves its variables when it holds (or does
    /// not): comparisons of a variable with a number of known range,
    /// joined by `and` (when it holds) or `or` (when it does not). A
    /// branch no value reaches leaves nothing known (never a wrong range).
    fn branch_env(&self, cond: &Expr, env: &[(String, Option<Range>)], holds: bool, depth: u32) -> Vec<(String, Option<Range>)> {
        let mut out = env.to_vec();
        self.narrow_by(cond, &mut out, holds, depth);
        out
    }

    fn narrow_by(&self, cond: &Expr, env: &mut Vec<(String, Option<Range>)>, holds: bool, depth: u32) {
        let ExprKind::Binary { op, lhs, rhs } = &cond.kind else { return };
        match (op, holds) {
            (BinOp::And, true) | (BinOp::Or, false) => {
                self.narrow_by(lhs, env, holds, depth);
                self.narrow_by(rhs, env, holds, depth);
                return;
            }
            (BinOp::And | BinOp::Or, _) => return,
            _ => {}
        }
        let flip = |o: BinOp| match o {
            BinOp::Lt => BinOp::Gt,
            BinOp::Le => BinOp::Ge,
            BinOp::Gt => BinOp::Lt,
            BinOp::Ge => BinOp::Le,
            o => o,
        };
        let name = |x: &Expr| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 && (!followed(env) || last_entry(env, &p[0]).is_some()) => Some(p[0].clone()),
            _ => None,
        };
        let (var, op, other) = match (name(lhs), name(rhs)) {
            (Some(n), _) if self.range_in(rhs, env, depth).is_some() => (n, *op, rhs),
            (_, Some(n)) => (n, flip(*op), lhs),
            _ => return,
        };
        // (an immutable number variable only, or a name `env` binds: one
        // assigned in the branch would not keep the range; a comparison of
        // lists is elementwise)
        let var_e = if name(lhs).as_deref() == Some(var.as_str()) { lhs } else { rhs };
        if last_entry(env, &var).is_none() {
            if followed(env) {
                return;
            }
            match self.lookup(&var) {
                Some(l) if !l.mutable && self.ty_of(var_e) == crate::Ty::I64 => {}
                _ => return,
            }
        }
        let Some((cl, ch)) = self.range_in(other, env, depth) else { return };
        let path = Expr { kind: ExprKind::Path(vec![var.clone()]), span: cond.span };
        let (lo, hi) = self.range_in(&path, env, depth).unwrap_or((i64::MIN, i64::MAX));
        let op = if holds {
            op
        } else {
            match op {
                BinOp::Lt => BinOp::Ge,
                BinOp::Le => BinOp::Gt,
                BinOp::Gt => BinOp::Le,
                BinOp::Ge => BinOp::Lt,
                BinOp::Ne => BinOp::Eq,
                _ => return,
            }
        };
        let (lo, hi) = match op {
            BinOp::Lt => (lo, hi.min(ch.saturating_sub(1))),
            BinOp::Le => (lo, hi.min(ch)),
            BinOp::Gt => (lo.max(cl.saturating_add(1)), hi),
            BinOp::Ge => (lo.max(cl), hi),
            BinOp::Eq => (lo.max(cl), hi.min(ch)),
            _ => return,
        };
        let r = if lo > hi || (lo == i64::MIN && hi == i64::MAX) { None } else { Some((lo, hi)) };
        env.push((var, r));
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
            // (an IR list a map's body reads, while its range is worked out:
            // that name is the IR's value there, whatever the old path's
            // scopes hold)
            ExprKind::Path(p) if p.len() == 1 && let Some(r) = self.ast_elems.borrow().iter().rev().find(|(n, _)| *n == p[0]).map(|(_, r)| *r) => Some(r),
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
        // each `let`'s value, by name, with the length `env` had before it
        // and where its entry is (`ratio_range` reads the sums it names)
        let mut defs: Vec<Def> = Vec::new();
        for s in &b.stmts {
            match s {
                mimic_syntax::ast::Stmt::Let { name, mutable: false, value, .. } => {
                    let before = env.len();
                    let r = self.div_range(value, &env, depth, &defs).or_else(|| self.range_in(value, &env, depth));
                    env.push((name.clone(), r));
                    // a list: the range of its numbers, as an entry of its
                    // own (no name has it)
                    if !followed(&env)
                        && matches!(self.ty_of(value), crate::Ty::Arr(mimic_check::types::El::I64 | mimic_check::types::El::U8, _))
                        && let Some(r) = self.list_elems(value, &env[..before], depth)
                    {
                        env.push((format!("{name}{ELEMS}"), Some(r)));
                    }
                    // (in a function followed into: a value not a number
                    // by its form is marked so, `is_num`)
                    if followed(&env) && !self.is_num(value, &env[..before], depth) {
                        env.push((format!("{name}{NOTNUM}"), None));
                    }
                    defs.push(Def { name: name.clone(), value, before, at: env.len() - 1 });
                }
                // `let (x, y) = (i % w, i div w)`
                mimic_syntax::ast::Stmt::LetTuple { names, value, .. } => {
                    let ExprKind::Tuple(xs) = &value.kind else { return None };
                    if xs.len() != names.len() {
                        return None;
                    }
                    let rs: Vec<Option<Range>> = xs.iter().map(|x| self.range_in(x, &env, depth)).collect();
                    let nums: Vec<bool> = xs.iter().map(|x| !followed(&env) || self.is_num(x, &env, depth)).collect();
                    for ((n, r), num) in names.iter().zip(rs).zip(nums) {
                        env.push((n.clone(), r));
                        if !num {
                            env.push((format!("{n}{NOTNUM}"), None));
                        }
                    }
                }
                _ => return None,
            }
        }
        // (with `let`s, the caller's variables are no longer looked up: a
        // range unknown, never a wrong one)
        let tail = b.tail.as_ref()?;
        self.div_range(tail, &env, depth, &defs).or_else(|| self.range_in(tail, &env, depth))
    }

    /// `n div d` by `ratio_range`, its names read through `defs`.
    fn div_range<'a>(&self, e: &'a Expr, env: &[(String, Option<Range>)], depth: u32, defs: &[Def<'a>]) -> Option<Range> {
        let ExprKind::Binary { op: BinOp::IntDiv, lhs, rhs } = &e.kind else { return None };
        if defs.is_empty() {
            return None;
        }
        self.ratio_range(lhs, rhs, env, depth, defs)
    }

    /// A weighted mean: `(+/ (w × q)) div (+/ w)`, or with `(+/ w) div 2`
    /// added before dividing (rounded), `w`'s numbers not negative. The sum
    /// of the weights `d` is positive (0 stops the program at the division)
    /// and the sum of products lies between `d` times `q`'s least number and
    /// `d` times its largest, so the quotient lies in `q`'s range (an i64
    /// holds both sums: `w` × `q` at most 2¹⁷ and no list longer than 2⁴⁵).
    /// `n` and `d` may be names of `let`s of the block (`defs`).
    fn ratio_range<'a>(&self, lhs: &'a Expr, rhs: &'a Expr, env: &[(String, Option<Range>)], depth: u32, defs: &[Def<'a>]) -> Option<Range> {
        if followed(env) {
            return None;
        }
        // `n + d div 2`, either way round, `d` the divisor
        let same = |a: &Expr, b: &Expr| matches!((&a.kind, &b.kind), (ExprKind::Path(x), ExprKind::Path(y)) if x.len() == 1 && x == y);
        let mut num = lhs;
        if let ExprKind::Binary { op: BinOp::Add, lhs: a, rhs: b } = &lhs.kind {
            let half = |h: &Expr| matches!(&h.kind, ExprKind::Binary { op: BinOp::IntDiv, lhs: d2, rhs: two } if matches!(two.kind, ExprKind::Int(2)) && same(d2, rhs));
            if half(b) {
                num = a;
            } else if half(a) {
                num = b;
            } else {
                return None;
            }
        }
        // (a name of the block: its value, with the names it saw)
        let def = |e: &'a Expr| -> (&'a Expr, usize) {
            if let ExprKind::Path(p) = &e.kind
                && p.len() == 1
                && let Some(d) = defs.iter().rev().find(|d| d.name == p[0])
                && last_entry(env, &p[0]) == Some(d.at)
            {
                return (d.value, d.before);
            }
            (e, env.len())
        };
        let (n, nenv) = def(num);
        let (d, denv) = def(rhs);
        let ExprKind::Prim { prim: Prim::Sum, args: na } = &n.kind else { return None };
        let ExprKind::Prim { prim: Prim::Sum, args: da } = &d.kind else { return None };
        let ([prod], [w]) = (&na[..], &da[..]) else { return None };
        let ExprKind::Binary { op: BinOp::Mul, lhs: x, rhs: y } = &prod.kind else { return None };
        let ExprKind::Path(wp) = &w.kind else { return None };
        let int_list = |e: &Expr| matches!(self.ty_of(e), crate::Ty::Arr(mimic_check::types::El::I64, _));
        if wp.len() != 1 || !int_list(w) {
            return None;
        }
        for (w2, q) in [(x, y), (y, x)] {
            // the same list both sums read: the same name, bound by the same
            // entry (or by none: the function's variable, not `mut`)
            if !same(w2, w) || last_entry(&env[..nenv], &wp[0]) != last_entry(&env[..denv], &wp[0]) || !int_list(q) {
                continue;
            }
            if last_entry(&env[..denv], &wp[0]).is_none() && self.lookup(&wp[0]).is_some_and(|l| l.mutable) {
                continue;
            }
            let Some((wl, wh)) = self.list_elems(w, &env[..denv], depth) else { continue };
            let Some((ql, qh)) = self.list_elems(q, &env[..nenv], depth) else { continue };
            let m = ql.checked_abs()?.max(qh.checked_abs()?);
            if wl < 0 || wh.checked_mul(m).is_none_or(|p| p > 1 << 17) {
                continue;
            }
            return Some((ql, qh));
        }
        None
    }

    /// The numbers of the list `base` names when they are a literal written
    /// out: a variable bound to one (`let g = [1 4 6 4 1]`), or one about to
    /// be read where it is used.
    fn const_list_of(&self, base: &Expr, env: &[(String, Option<Range>)]) -> Option<std::rc::Rc<[i64]>> {
        match &base.kind {
            ExprKind::Array(_) => const_list(base).map(Into::into),
            ExprKind::Path(p) if p.len() == 1 && last_entry(env, &p[0]).is_none() => {
                if let Some(e) = self.lazy_expr(&p[0]) {
                    return const_list(e).map(Into::into);
                }
                self.lookup(&p[0]).filter(|l| !l.mutable).and_then(|l| self.const_slots.get(&l.slot).cloned())
            }
            _ => None,
        }
    }

    /// Whether `e`, in a function followed into (no types there), is a
    /// number by its form: a literal, a parameter or `let` of a number,
    /// arithmetic on numbers, a byte of a `[u8]` parameter at a number, a
    /// call of a function giving an `i64` (or untyped, its value a number
    /// by its form) with numbers and `[u8]` parameters, a block of these.
    fn is_num(&self, e: &Expr, env: &[(String, Option<Range>)], depth: u32) -> bool {
        use BinOp::*;
        match &e.kind {
            ExprKind::Int(_) => true,
            // (a parameter taking a number, or a `let` of one: its last
            // entry has the name itself, not a mark)
            ExprKind::Path(p) if p.len() == 1 => env.iter().rposition(|(n, _)| *n == p[0] || n.strip_suffix(NOTNUM) == Some(p[0].as_str()) || n.strip_suffix(BYTES) == Some(p[0].as_str())).is_some_and(|k| env[k].0 == p[0]),
            ExprKind::Unary { op: UnOp::Neg | UnOp::Abs, expr } => self.is_num(expr, env, depth),
            ExprKind::Binary { op: Add | Sub | Mul | IntDiv | Mod | Max | Min | BitAnd | BitOr | BitXor | Shl | Shr | UShr, lhs, rhs } => self.is_num(lhs, env, depth) && self.is_num(rhs, env, depth),
            ExprKind::Index { base, index } => byte_param(base, env) && self.is_num(index, env, depth),
            ExprKind::Block(b) => self.is_num_block(b, env, depth),
            ExprKind::Call { callee, args } if depth > 0 => {
                let ExprKind::Path(path) = &callee.kind else { return false };
                if path.len() == 1 && env.iter().any(|(n, _)| *n == path[0]) {
                    return false;
                }
                let Some(mimic_check::Resolved::Fn(f)) = self.p.lookup(self.cur_mod, path) else { return false };
                let mimic_check::FnKind::User(d) = &self.p.fns[f].kind else { return false };
                if d.params.len() != args.len() || !d.type_params.is_empty() {
                    return false;
                }
                let mut fenv: Vec<(String, Option<Range>)> = vec![(FOLLOWED.to_string(), None)];
                for (p, a) in d.params.iter().zip(args) {
                    if byte_param(a, env) {
                        fenv.push((format!("{}{BYTES}", p.name), None));
                    } else if self.is_num(a, env, depth) {
                        fenv.push((p.name.clone(), None));
                    } else {
                        return false;
                    }
                }
                match &d.ret {
                    Some(Type::Named(n, _)) => n == "i64",
                    None => self.is_num_block(&d.body, &fenv, depth - 1),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_num_block(&self, b: &Block, env: &[(String, Option<Range>)], depth: u32) -> bool {
        let mut env = env.to_vec();
        for s in &b.stmts {
            let mimic_syntax::ast::Stmt::Let { name, mutable: false, value, .. } = s else { return false };
            let num = self.is_num(value, &env, depth);
            env.push((name.clone(), None));
            if !num {
                env.push((format!("{name}{NOTNUM}"), None));
            }
        }
        b.tail.as_ref().is_some_and(|t| self.is_num(t, &env, depth))
    }

    /// What the list variable `name` (not `mut`) was made by, when known:
    /// a map about to be computed where it is used, or a `let`'s value
    /// (same.rs).
    fn list_def(&self, name: &str) -> Option<&Expr> {
        if let Some(x) = self.lazy_expr(name) {
            return Some(x);
        }
        let l = self.lookup(name).filter(|l| !l.mutable && matches!(l.ty, crate::Ty::Arr(..)))?;
        self.let_expr(l.slot)
    }

    /// The range of the length of the list `e`, when known: a map over
    /// `⍳ n` (n's range) or over a list (its length), arithmetic on lists
    /// (either's), a literal, a list named (what it was made by).
    fn list_len(&self, e: &Expr, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        if followed(env) || depth == 0 {
            return None;
        }
        match &e.kind {
            ExprKind::Array(xs) => Some((xs.len() as i64, xs.len() as i64)),
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 => match &args[0].kind {
                ExprKind::Prim { prim: Prim::Iota, args: n } if n.len() == 1 => self.range_in(&n[0], env, depth).filter(|r| r.0 >= 0),
                _ => self.list_len(&args[0], env, depth - 1),
            },
            ExprKind::Binary { lhs, rhs, .. } => {
                let list = |x: &Expr| matches!(self.ty_of(x), crate::Ty::Arr(..));
                match (list(lhs), list(rhs)) {
                    (true, true) => self.list_len(lhs, env, depth - 1).or_else(|| self.list_len(rhs, env, depth - 1)),
                    (true, false) => self.list_len(lhs, env, depth - 1),
                    (false, true) => self.list_len(rhs, env, depth - 1),
                    _ => None,
                }
            }
            ExprKind::Path(p) if p.len() == 1 && last_entry(env, &p[0]).is_none() => self.list_len(self.list_def(&p[0])?, &[], depth - 1),
            _ => None,
        }
    }

    /// The range of the numbers the list `e` holds, when known: a list of
    /// bytes, a name of the block (its entry), a variable's (`elems_of`), a
    /// literal, a map (its function's range), a sorted or reversed list
    /// (its list's), a list arithmetic makes (the operator on the ranges).
    /// Only in this function's own expressions (their types known).
    pub(crate) fn list_elems(&self, e: &Expr, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        use mimic_check::types::El;
        if followed(env) {
            return None;
        }
        match self.ty_of(e) {
            crate::Ty::Arr(El::U8, _) => return Some((0, 255)),
            crate::Ty::Arr(El::I64, _) => {}
            _ => return None,
        }
        match &e.kind {
            ExprKind::Path(p) if p.len() == 1 => match env.iter().rev().find(|(n, _)| *n == p[0] || n.strip_suffix(ELEMS) == Some(p[0].as_str())) {
                Some((n, r)) if *n != p[0] => *r,
                Some(_) => None,
                None => {
                    if let Some(xs) = self.lazy_expr(&p[0]).and_then(const_list) {
                        return Some((*xs.iter().min()?, *xs.iter().max()?));
                    }
                    // (a map about to be computed where it is used: its
                    // function's range, read where the map was written)
                    if let Some(x) = self.lazy_expr(&p[0]) {
                        return self.list_elems(x, &[], depth);
                    }
                    // (else the variable's: set where it was bound, or what
                    // it was bound to)
                    self.elems_of(e).or_else(|| self.list_elems(self.list_def(&p[0])?, &[], depth))
                }
            },
            ExprKind::Field { .. } => self.elems_of(e),
            ExprKind::Array(xs) => {
                let mut acc: Option<Range> = None;
                for x in xs {
                    let (l, h) = self.range_in(x, env, depth)?;
                    acc = Some(acc.map_or((l, h), |(a, b)| (a.min(l), b.max(h))));
                }
                acc
            }
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 => {
                let ExprKind::Lambda { params, body } = &args[1].kind else { return None };
                let [j] = &params[..] else { return None };
                let r = match &args[0].kind {
                    ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1 => match self.range_in(&ia[0], env, depth) {
                        Some((_, hi)) if hi >= 1 => (0, hi - 1),
                        Some(_) => return None,
                        None => (0, i64::MAX - 1),
                    },
                    _ => self.list_elems(&args[0], env, depth)?,
                };
                let mut inner = env.to_vec();
                inner.push((j.clone(), Some(r)));
                self.range_in(body, &inner, depth)
            }
            ExprKind::Prim { prim: Prim::Reverse, args } if args.len() == 1 => self.list_elems(&args[0], env, depth),
            ExprKind::Call { .. } => self.list_elems(self.sort_call_arg(e)?, env, depth),
            ExprKind::Binary { op, lhs, rhs } => {
                let side = |x: &Expr| if matches!(self.ty_of(x), crate::Ty::Arr(..)) { self.list_elems(x, env, depth) } else { self.range_in(x, env, depth) };
                binary(*op, side(lhs), side(rhs))
            }
            _ => None,
        }
    }

}

/// A `let` of a block (`block_range`): its value, the length the
/// environment had before it, and its entry's place there.
struct Def<'e> {
    name: String,
    value: &'e Expr,
    before: usize,
    at: usize,
}

/// Marks a `let` of a function followed into whose value is not a number
/// by its form (`is_num`): no name has it.
const NOTNUM: &str = "\u{0}notnum";

/// How many terms `⍳ n ¨ (j => e) ▷ +/` is worked out one by one.
const TERMS: i64 = 64;

/// Marks the range of a list's numbers in an environment of ranges (`q`
/// is there as `q` followed by this): no name has it.
const ELEMS: &str = "\u{0}elems";

/// Where the last entry for `name` (or its list's numbers) is in `env`.
fn last_entry(env: &[(String, Option<Range>)], name: &str) -> Option<usize> {
    env.iter().rposition(|(n, _)| n == name || n.strip_suffix(ELEMS) == Some(name) || n.strip_suffix(BYTES) == Some(name))
}

/// The numbers of a literal written out of numbers: `[1 4 6 4 1]`,
/// `[¯1 0 1]` (not empty).
pub(crate) fn const_list(e: &Expr) -> Option<Vec<i64>> {
    let ExprKind::Array(xs) = &e.kind else { return None };
    if xs.is_empty() || xs.len() > 4096 {
        return None;
    }
    xs.iter()
        .map(|x| match &x.kind {
            ExprKind::Int(v) => Some(*v),
            ExprKind::Unary { op: UnOp::Neg, expr } => match expr.kind {
                ExprKind::Int(v) => v.checked_neg(),
                _ => None,
            },
            _ => None,
        })
        .collect()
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

/// A dividend in 0 … 2^32 - 1 and a divisor in 1 … 2^32 - 1: floored
/// division is then a 32-bit unsigned one (lib.rs: so emitted). Not when
/// the dividend is below twice the divisor: the quotient is then 0 or 1,
/// and LLVM makes the 64-bit division a compare and a select (a sum kept
/// below a modulus, `(v - x + p) % p`), where the 32-bit one leaves a
/// truncation and a mask on every element (gauss +14% on x86).
pub(crate) fn fits32(x: Range, y: Range) -> bool {
    const TOP: i64 = 1 << 32;
    x.0 >= 0 && x.1 < TOP && y.0 > 0 && y.1 < TOP && x.1 >= y.0.saturating_mul(2)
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
        assert_eq!(binary(Mod, Some((13, 13)), Some((5, 5))), Some((3, 3)));
        assert_eq!(binary(Mod, Some((-7, -7)), Some((5, 5))), Some((3, 3)));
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
        assert_eq!(binary(UShr, None, Some((1, 1))), Some((0, i64::MAX)));
        assert_eq!(binary(UShr, Some((-1, -1)), Some((62, 62))), Some((0, 3)));
    }

    #[test]
    fn division_widths() {
        // a quotient that may pass 1: a 32-bit division
        assert!(fits32((0, 99_999), (7, 7)));
        // below twice the divisor (0 or 1): left to LLVM's compare
        assert!(!fits32((1, 2_000_000_013), (1_000_000_007, 1_000_000_007)));
        assert!(!fits32((-1, 10), (3, 3)));
        assert!(!fits32((0, 1 << 32), (3, 3)));
    }
}

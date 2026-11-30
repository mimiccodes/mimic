//! Ranges of integer expressions known when compiling:
//! `clamp(y, 0, h() - 1) * w() + clamp(x, 0, w() - 1)` lies in 0..=2073599 whatever `x` and `y`
//! are. An index whose range is known is checked against the list's length
//! by its largest value, a check that is the same at every step of a loop
//! (and so made once, before it), the exact check kept for when it fails.

use crate::Cg;
use inkwell::values::PointerValue;
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, Type, UnOp};

/// The smallest and largest value an expression can take.
pub type Range = (i64, i64);

/// What is known of an index against its list's length.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Bound {
    Unknown,
    /// 0 … this: checked by it, the same at every step
    Max(i64),
    /// always below the length (`xs[c]` in `⍳ (≢ xs) ¨ (c => …)`): only
    /// the list's kind checked, and not that when it was checked before
    /// the kernel
    Proven { kinded: bool },
}

/// How deep calls are followed (`at` calling `clamp` calling nothing).
pub(crate) const DEPTH: u32 = 4;

impl<'ctx> Cg<'ctx, '_> {
    /// The range of `e`, an `i64` expression, when it is known.
    pub(crate) fn range_of(&self, e: &Expr) -> Option<Range> {
        self.range_in(e, &[], DEPTH)
    }

    /// `env`: the parameters of a function followed into, by name (they
    /// hide the caller's variables).
    fn range_in(&self, e: &Expr, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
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
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.range_in(lhs, env, depth);
                let b = self.range_in(rhs, env, depth);
                binary(*op, a, b)
            }
            ExprKind::Block(b) => self.block_range(b, env, depth),
            ExprKind::Call { callee, args } if depth > 0 => {
                let ExprKind::Path(path) = &callee.kind else { return None };
                if path.len() == 1 && (env.iter().any(|(n, _)| *n == path[0]) || self.lookup(&path[0]).is_some()) {
                    return None;
                }
                let Ok(mimic_check::Resolved::Fn(f)) = self.p.resolve(self.cur_mod, path) else { return None };
                // inside a function followed into, only calls of no
                // arguments (the types of the others are not known there)
                if !args.is_empty() && (!env.is_empty() || args.iter().any(|a| self.ty_of(a) != crate::Ty::I64)) {
                    return None;
                }
                let rs: Vec<Option<Range>> = args.iter().map(|a| self.range_in(a, env, depth)).collect();
                self.call_range(f, &rs, depth - 1)
            }
            _ => None,
        }
    }

    /// What is known of `index` against the length of `base` (a list read
    /// by it): proven below it (facts on the variables), or a range.
    pub(crate) fn bound_of(&self, base: &Expr, index: &Expr) -> Bound {
        if self.index_proven(base, index) {
            let kinded = self.fixed_slot(base).is_some_and(|l| self.kinded.contains(&l));
            return Bound::Proven { kinded };
        }
        match self.range_of(index) {
            Some((lo, hi)) if lo >= 0 && hi < i64::MAX => Bound::Max(hi),
            _ => Bound::Unknown,
        }
    }

    /// The slot of the variable (not `mut`) that `e` names.
    fn fixed_slot(&self, e: &Expr) -> Option<PointerValue<'ctx>> {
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
        let mimic_check::FnKind::User(d) = &self.p.fns[f].kind else { return None };
        let int = |t: &Option<Type>| match t {
            None => true,
            Some(Type::Named(n, _)) => n == "i64",
            _ => false,
        };
        if d.params.len() != args.len() || !d.type_params.is_empty() || !int(&d.ret) || !d.params.iter().all(|p| int(&p.ty)) {
            return None;
        }
        let env: Vec<(String, Option<Range>)> = d.params.iter().zip(args).map(|(p, r)| (p.name.clone(), *r)).collect();
        if env.is_empty() {
            // no parameters: its body names nothing of the caller's
            return self.block_range(&d.body, &[(String::new(), None)], depth);
        }
        self.block_range(&d.body, &env, depth)
    }

    /// A block of nothing but `let`s of numbers and a value.
    fn block_range(&self, b: &Block, env: &[(String, Option<Range>)], depth: u32) -> Option<Range> {
        let mut env = env.to_vec();
        for s in &b.stmts {
            let mimic_syntax::ast::Stmt::Let { name, mutable: false, value, .. } = s else { return None };
            let r = self.range_in(value, &env, depth);
            env.push((name.clone(), r));
        }
        // (with `let`s, the caller's variables are no longer looked up: a
        // range unknown, never a wrong one)
        self.range_in(b.tail.as_ref()?, &env, depth)
    }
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

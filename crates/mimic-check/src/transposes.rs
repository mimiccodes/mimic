//! A transpose bound by a `let` and used once, as an operand of `⊠`.
//!
//! Code generation reads `⍉ a ⊠ b` and `a ⊠ ⍉ b` with the product's
//! transpose flags, never making the transposed copy. Written in two steps,
//!
//! ```text
//! let xt = ⍉ x
//! let dw = xt ⊠ dy
//! ```
//!
//! the `let` is folded into its one use (`let dw = ⍉ x ⊠ dy`) so the same
//! holds: when `xt` appears nowhere else in its block, the matrix under `⍉`
//! is a name (or a field of one) that nothing between assigns or binds
//! again, and the use is an operand of a `⊠` reached through plain
//! operators, calls and fields (not inside a nested block or function).
//! Every value is immutable but by assignment, so the moved `⍉ x` reads the
//! same `x`; and `⍉` has no effect but its result, which is now never made.

use crate::{FnKind, Program};
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;

pub fn inline(p: &mut Program) {
    // each function on its own, on all threads
    mimic_syntax::par::map_mut(&mut p.fns, |_, f| {
        let FnKind::User(d) = &mut f.kind else { return };
        block(&mut d.body);
        d.body.walk_mut(&mut |e| match &mut e.kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } | ExprKind::If { then: b, .. } => block(b),
            _ => {}
        });
    });
}

fn block(b: &mut Block) {
    for s in &mut b.stmts {
        match s {
            Stmt::While { body, .. } => block(body),
            Stmt::LetElse { els, .. } => block(els),
            _ => {}
        }
    }
    let mut i = 0;
    while i < b.stmts.len() {
        if let Some(at) = foldable(b, i) {
            let Stmt::Let { name, value, .. } = b.stmts.remove(i) else { unreachable!() };
            let mut value = Some(value);
            let mut put = |e: &mut Expr| {
                if matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name)
                    && let Some(v) = value.take()
                {
                    *e = v;
                }
            };
            match at {
                Some(j) => stmt_exprs_mut(&mut b.stmts[j - 1], &mut put),
                None => b.tail.as_deref_mut().into_iter().for_each(|t| t.walk_mut(&mut put)),
            }
            continue;
        }
        i += 1;
    }
}

/// Where statement `i` (`let t = ⍉ x`) folds into: `Some(Some(j))` the
/// statement j, `Some(None)` the block's tail.
fn foldable(b: &Block, i: usize) -> Option<Option<usize>> {
    let Stmt::Let { name: t, mutable: false, ty: None, value, .. } = &b.stmts[i] else { return None };
    let ExprKind::Prim { prim: Prim::Transpose, args } = &value.kind else { return None };
    let [x] = args.as_slice() else { return None };
    let r = root(x)?;
    if r == t {
        return None;
    }
    let is_t = |e: &Expr| matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == *t);
    // `t` once in the rest of the block
    let mut uses = 0;
    let mut count = |e: &Expr| uses += usize::from(is_t(e));
    for s in &b.stmts[i + 1..] {
        stmt_exprs(s, &mut count);
    }
    if let Some(tail) = &b.tail {
        tail.walk(&mut count);
    }
    if uses != 1 {
        return None;
    }
    for (j, s) in b.stmts.iter().enumerate().skip(i + 1) {
        if assigns(s, r) {
            return None;
        }
        let mut found = false;
        stmt_exprs_top(s, &mut |e| found |= operand(e, &is_t));
        if found {
            return Some(Some(j));
        }
        // a name bound here would be another `x` (or `t`) below
        let binds = match s {
            Stmt::Let { name, .. } | Stmt::LetElse { name, .. } => name == r || name == t,
            Stmt::LetTuple { names, .. } => names.iter().any(|n| n == r || n == t),
            _ => false,
        };
        if binds {
            return None;
        }
    }
    let tail = b.tail.as_deref()?;
    operand(tail, &is_t).then_some(None)
}

/// The name a matrix is read from: `x` or `x.field…`.
fn root(e: &Expr) -> Option<&String> {
    match &e.kind {
        ExprKind::Path(p) if p.len() == 1 => Some(&p[0]),
        ExprKind::Field { base, .. } => root(base),
        _ => None,
    }
}

/// Is `t` (by `is_t`) an operand of a `⊠` in `e`, reached through plain
/// operators, calls, fields and indexing (evaluated where `e` is)?
fn operand(e: &Expr, is_t: &dyn Fn(&Expr) -> bool) -> bool {
    match &e.kind {
        ExprKind::Prim { prim: Prim::MatMul, args } if args.len() == 2 && args.iter().any(is_t) => true,
        ExprKind::Prim { args, .. } | ExprKind::Array(args) | ExprKind::Tuple(args) => args.iter().any(|a| operand(a, is_t)),
        ExprKind::Call { callee, args } => operand(callee, is_t) || args.iter().any(|a| operand(a, is_t)),
        ExprKind::Binary { lhs, rhs, .. } => operand(lhs, is_t) || operand(rhs, is_t),
        ExprKind::Unary { expr, .. } | ExprKind::Field { base: expr, .. } => operand(expr, is_t),
        ExprKind::Index { base, index } => operand(base, is_t) || operand(index, is_t),
        _ => false,
    }
}

/// Does `s` assign `r` anywhere inside it?
fn assigns(s: &Stmt, r: &str) -> bool {
    fn in_block(b: &Block, r: &str) -> bool {
        b.stmts.iter().any(|s| assigns(s, r))
    }
    let mut found = match s {
        Stmt::Assign { name, .. } => name == r,
        Stmt::While { body, .. } => in_block(body, r),
        Stmt::LetElse { els, .. } => in_block(els, r),
        _ => false,
    };
    stmt_exprs(s, &mut |e| {
        if let ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } | ExprKind::If { then: b, .. } = &e.kind {
            found |= in_block(b, r);
        }
    });
    found
}

/// Every expression of a statement, nested ones too.
fn stmt_exprs(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    match s {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) => value.walk(f),
        Stmt::Assign { index, value, .. } => {
            if let Some(i) = index {
                i.walk(f);
            }
            value.walk(f);
        }
        Stmt::Return(Some(e), _) => e.walk(f),
        Stmt::LetElse { value, els, .. } => {
            value.walk(f);
            els.walk(f);
        }
        Stmt::While { cond, body, .. } => {
            cond.walk(f);
            body.walk(f);
        }
        Stmt::Return(None, _) | Stmt::Break(_) => {}
    }
}

/// The expressions a statement evaluates where it stands (its value, an
/// assignment's index): not its nested blocks.
fn stmt_exprs_top(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    match s {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::LetElse { value, .. } => f(value),
        Stmt::Assign { index, value, .. } => {
            if let Some(i) = index {
                f(i);
            }
            f(value);
        }
        Stmt::Return(Some(e), _) => f(e),
        Stmt::While { cond, .. } => f(cond),
        Stmt::Return(None, _) | Stmt::Break(_) => {}
    }
}

fn stmt_exprs_mut(s: &mut Stmt, f: &mut dyn FnMut(&mut Expr)) {
    match s {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::LetElse { value, .. } => value.walk_mut(f),
        Stmt::Assign { index, value, .. } => {
            if let Some(i) = index {
                i.walk_mut(f);
            }
            value.walk_mut(f);
        }
        Stmt::Return(Some(e), _) => e.walk_mut(f),
        Stmt::While { cond, .. } => cond.walk_mut(f),
        Stmt::Return(None, _) | Stmt::Break(_) => {}
    }
}

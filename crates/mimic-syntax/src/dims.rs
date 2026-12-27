//! Named dimensions: `fn mul(a: [f64 × n × k], b: [f64 × k × m]) -> [f64 × n × m]`.
//!
//! A name in a parameter's type is the size of that dimension of the
//! argument. The same name in two places says the sizes agree, and the
//! name is a value (`i64`) in the body. The parser writes this as
//! statements at the start of the body, which every pass already knows:
//!
//! - `let n = ≢ a` (`(⍴ a)[k]` for a dimension past the first) for each
//!   name, where it first appears;
//! - `if (⍴ b)[0] != k { panic(…) }` for each other place it appears: one
//!   check per place, as the function starts, naming both sizes.
//!
//! The checker sees the names in the types too: where the sizes are known
//! when checking, a mismatch is an error there (E0217), and the result's
//! names are the arguments' sizes. A name in the result is one a parameter
//! binds.

use super::*;

/// The names of `t`'s dimensions, each with its place (0 the first).
fn names(t: &Type) -> Vec<(usize, &str)> {
    match t {
        Type::Shaped(_, dims, _) => dims.iter().enumerate().filter_map(|(k, d)| if let Dim::Name(n) = d { Some((k, n.as_str())) } else { None }).collect(),
        _ => Vec::new(),
    }
}

fn e(kind: ExprKind, span: Span) -> Expr {
    Expr { kind, span }
}

fn path(n: &str, s: Span) -> Expr {
    e(ExprKind::Path(vec![n.to_string()]), s)
}

/// Dimension `k` of parameter `p` of rank `rank`: `≢ p` for the first
/// (a list's length), `(⍴ p)[k]` for another.
fn dim(p: &str, k: usize, s: Span) -> Expr {
    if k == 0 {
        return e(ExprKind::Prim { prim: Prim::Len, args: vec![path(p, s)] }, s);
    }
    let shape = e(ExprKind::Prim { prim: Prim::Shape, args: vec![path(p, s)] }, s);
    e(ExprKind::Index { base: Box::new(shape), index: Box::new(e(ExprKind::Int(k as i64), s)) }, s)
}

/// Where a dimension is, for messages: "in `a` (dimension 1)", "in `v`
/// (its length)".
fn place(p: &str, k: usize, rank: usize) -> String {
    if rank == 1 { format!("in `{p}` (its length)") } else { format!("in `{p}` (dimension {k})") }
}

/// Whether the block names `n` anywhere (as a value).
fn mentions(b: &Block, n: &str) -> bool {
    let mut found = false;
    b.walk(&mut |x| {
        if matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == n) {
            found = true;
        }
    });
    found
}

/// The statements binding and checking `f`'s named dimensions, put at the
/// start of its body; an error for a name in the result no parameter
/// binds, or a name that is also a parameter's.
pub(crate) fn prologue(f: &str, params: &[Param], ret: Option<&Type>, body: &mut Block) -> Result<(), Diag> {
    // name → (parameter, dimension, rank) where it first appears
    let mut first: Vec<(&str, &str, usize, usize)> = Vec::new();
    let mut stmts: Vec<Stmt> = Vec::new();
    let mut checks: Vec<Stmt> = Vec::new();
    for prm in params {
        let Some(t) = &prm.ty else { continue };
        let rank = if let Type::Shaped(_, d, _) = t { d.len() } else { 0 };
        let s = t.span();
        for (k, n) in names(t) {
            if params.iter().any(|q| q.name == n) {
                return Err(Diag::new(&C::DUPLICATE_ENTRY, format!("`{n}` names both a parameter and a dimension of `{}`: rename one", prm.name), s));
            }
            match first.iter().find(|x| x.0 == n) {
                None => first.push((n, &prm.name, k, rank)),
                Some(&(_, p0, k0, r0)) => {
                    // if dimension k of this parameter is not the size bound
                    // to `n`, stop with both sizes
                    let bound = path(&hidden(n), s);
                    let here = dim(&prm.name, k, s);
                    let cond = e(ExprKind::Binary { op: BinOp::Ne, lhs: Box::new(here.clone()), rhs: Box::new(bound.clone()) }, s);
                    let msg = vec![
                        InterpPart::Text(format!("in a call of `{f}`, the size `{n}` is ")),
                        InterpPart::Expr(bound),
                        InterpPart::Text(format!(" {} but ", place(p0, k0, r0))),
                        InterpPart::Expr(here),
                        InterpPart::Text(format!(" {}", place(&prm.name, k, rank))),
                    ];
                    let stop = e(ExprKind::Call { callee: Box::new(path("panic", s)), args: vec![e(ExprKind::Interp(msg), s)] }, s);
                    let then = Block { stmts: vec![Stmt::Expr(stop)], tail: None, span: s };
                    checks.push(Stmt::Expr(e(ExprKind::If { cond: Box::new(cond), then, els: None }, s)));
                }
            }
        }
    }
    if let Some(rt) = ret {
        for (_, n) in names(rt) {
            if !first.iter().any(|x| x.0 == n) {
                return Err(Diag::new(&C::BAD_SIZED_LIST, format!("`{n}` in the result of `{f}` is not the name of a parameter's dimension: name it in a parameter's type (`[f64 × {n} × _]`), or write `_`"), rt.span()));
            }
        }
    }
    if first.is_empty() {
        return Ok(());
    }
    for &(n, p, k, _) in &first {
        let s = params.iter().find(|q| q.name == p).and_then(|q| q.ty.as_ref()).map(|t| t.span()).unwrap_or(body.span);
        stmts.push(Stmt::Let { name: hidden(n), mutable: false, ty: None, value: dim(p, k, s), span: s });
    }
    stmts.extend(checks);
    // the name as a value in the body (only where it is used, so a name
    // that only says two sizes agree is not an unused variable)
    for &(n, ..) in &first {
        if mentions(body, n) {
            stmts.push(Stmt::Let { name: n.to_string(), mutable: false, ty: None, value: path(&hidden(n), body.span), span: body.span });
        }
    }
    stmts.append(&mut body.stmts);
    body.stmts = stmts;
    Ok(())
}

/// The hidden local holding a dimension's size (`_dim_n`: a leading `_`,
/// so not reported unused).
fn hidden(n: &str) -> String {
    format!("_dim_{n}")
}

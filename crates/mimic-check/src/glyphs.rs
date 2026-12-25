//! The array core's glyphs (0.4.5) after their types are known.
//!
//! `⍋ ⍒ ⍸ ∊ ⊐ ⊇ ⌸ » « ⊖ ⊤ ⊥ √ ≡`, and 0.4.6's `⊗ †`, an index that is a list (`xs[is]`,
//! `xs[a ‥ b]`) and an assignment through one (`xs[is] = vs`) become calls
//! of the standard library's `__glyph_*` functions (in the prelude, written
//! in Mimic with `¨`, `⌿` and loops), chosen by the types of their
//! arguments: `x ∊ ys` for one value or for each of a list, `»`'s fill (0,
//! 0.0, `false`, `""`) from the list's elements. Every later phase (the IR,
//! fusion, ownership, code generation) then sees calls it already knows.
//! `∘. ∙ ⍤ ⌹` are lowered by the `products` module, which also checks them.
//! The glyphs that parse but do not run yet are refused before this, with
//! E0203 (see [`not_yet`]).

use crate::types::{El, Ty, TypeInfo, id, is_index_list};
use crate::{FnKind, Program};
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;
use mimic_syntax::Span;
use std::collections::{HashMap, HashSet};

/// Glyphs that parse, format and have manual pages, but whose meaning is
/// still to come in 0.4.5: `mimic check` refuses them (E0203).
pub fn not_yet(p: Prim) -> bool {
    let _ = p;
    false
}

/// Is `p` one of the array core's glyphs (0.4.5)?
fn core(p: Prim) -> bool {
    p as u8 >= Prim::GradeUp as u8
}

/// The expressions whose types decide a rewrite: a glyph's two first
/// arguments, an index and what it indexes, an assignment's index and value.
fn wanted(p: &Program) -> HashSet<usize> {
    fn assigns(b: &Block, want: &mut HashSet<usize>) {
        for s in &b.stmts {
            match s {
                Stmt::Assign { index: Some(i), value, .. } => {
                    want.insert(id(i));
                    want.insert(id(value));
                }
                Stmt::While { body, .. } => assigns(body, want),
                Stmt::LetElse { els, .. } => assigns(els, want),
                _ => {}
            }
        }
    }
    let mut want = HashSet::new();
    for f in &p.fns {
        let FnKind::User(d) = &f.kind else { continue };
        assigns(&d.body, &mut want);
        let mut on_expr = |e: &Expr| match &e.kind {
            ExprKind::Prim { prim, args } if core(*prim) || *prim == Prim::Transpose => want.extend(args.iter().map(id)),
            ExprKind::Index { base, index } => {
                want.insert(id(&**base));
                want.insert(id(&**index));
            }
            // concat(a, b, axis: k)
            ExprKind::Call { callee, args } if is_concat_axis(callee) => want.extend(args.iter().map(id)),
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } => assigns(b, &mut want),
            ExprKind::If { then, .. } => assigns(then, &mut want),
            _ => {}
        };
        d.body.walk(&mut on_expr);
        for x in d.requires.iter().chain(d.ensures.iter()) {
            x.walk(&mut on_expr);
        }
    }
    want
}

/// Rewrite the glyphs of the array core into calls, using the types `info`
/// found (every specialisation of a function: where they disagree, the
/// generic form, which works for any).
pub fn lower(p: &mut Program, info: &TypeInfo) {
    let want = wanted(p);
    if want.is_empty() {
        return;
    }
    let mut tys: HashMap<usize, Ty> = HashMap::new();
    for s in info.specs.values() {
        for (&k, &t) in &s.exprs {
            if want.contains(&k) {
                tys.entry(k)
                    .and_modify(|u| {
                        if *u != t {
                            *u = Ty::Dyn
                        }
                    })
                    .or_insert(t);
            }
        }
    }
    let ty = |e: &Expr| tys.get(&id(e)).copied().unwrap_or(Ty::Dyn);
    for f in &mut p.fns {
        let FnKind::User(d) = &mut f.kind else { continue };
        for x in d.requires.iter_mut().chain(d.ensures.iter_mut()) {
            x.walk_mut(&mut |e| {
                if !crate::glyph_runs::expr(e, &ty) {
                    expr(e, &ty)
                }
            });
        }
        d.body.walk_mut(&mut |e| {
            // assignments in blocks inside this expression (theirs are
            // rewritten before the expression around them moves them)
            match &mut e.kind {
                ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } => stmts(b, &ty),
                ExprKind::If { then, .. } => stmts(then, &ty),
                _ => {}
            }
            // ⍷ ↕ ⌺, ⌸'s reductions, the first matches, ∊ against a range,
            // slices (mimic_check::glyph_runs)
            if !crate::glyph_runs::expr(e, &ty) {
                expr(e, &ty)
            }
        });
        stmts(&mut d.body, &ty);
    }
    // `let xt = ⍉ x` used once, by `⊠`: `⍉ x` there, read in place
    crate::transposes::inline(p);
}

fn call(name: &str, args: Vec<Expr>, span: Span) -> ExprKind {
    let callee = Expr { kind: ExprKind::Path(vec![name.to_string()]), span };
    ExprKind::Call { callee: Box::new(callee), args }
}

/// A scalar: a number, a truth value, a string, a record (not a list).
fn one(t: Ty) -> bool {
    !matches!(t, Ty::Arr(..) | Ty::Shaped(..) | Ty::Dyn | Ty::Never) || t == Ty::Arr(El::Char, 0)
}

fn text(t: Ty) -> bool {
    t == Ty::Arr(El::Char, 0)
}

/// `»` and `«` fill with the zero of the list's elements.
fn zero(t: Ty, span: Span) -> Expr {
    let kind = match t {
        Ty::Arr(El::F64 | El::F32, _) => ExprKind::Float(0.0),
        Ty::Arr(El::Bool, _) => ExprKind::Bool(false),
        Ty::Arr(El::Str, _) => ExprKind::Str(String::new()),
        _ => ExprKind::Int(0),
    };
    Expr { kind, span }
}

/// `xs[is] = vs` and `xs[is] = v` (`is` a list of indices): the list with
/// those elements written, assigned back.
fn stmts(b: &mut Block, ty: &dyn Fn(&Expr) -> Ty) {
    for s in &mut b.stmts {
        match s {
            Stmt::Assign { index: Some(i), value, span, name } if is_index_list(ty(i)) => {
                let f = if matches!(ty(value), Ty::Arr(..)) && !text(ty(value)) { "__glyph_scatter" } else { "__glyph_scatter_one" };
                let at = *span;
                let target = Expr { kind: ExprKind::Path(vec![name.clone()]), span: at };
                let i = std::mem::replace(i, Expr { kind: ExprKind::Int(0), span: at });
                let v = std::mem::replace(value, Expr { kind: ExprKind::Int(0), span: at });
                *value = Expr { kind: call(f, vec![target, i, v], at), span: at };
                let Stmt::Assign { index, .. } = s else { unreachable!() };
                *index = None;
            }
            Stmt::While { body, .. } => stmts(body, ty),
            Stmt::LetElse { els, .. } => stmts(els, ty),
            _ => {}
        }
    }
}

fn expr(e: &mut Expr, ty: &dyn Fn(&Expr) -> Ty) {
    let span = e.span;
    // `xs[is]`, `xs[a ‥ b]`: the elements at those indices (`xs ⊇ is`)
    if let ExprKind::Index { base, index } = &e.kind {
        if is_index_list(ty(index)) && matches!(ty(base), Ty::Arr(..)) && !text(ty(base)) {
            let ExprKind::Index { base, index } = std::mem::replace(&mut e.kind, ExprKind::Int(0)) else { unreachable!() };
            e.kind = call("__glyph_select", vec![*base, *index], span);
        }
        return;
    }
    if concat_columns(e, ty) {
        return;
    }
    let ExprKind::Prim { prim, args } = &e.kind else { return };
    let prim = *prim;
    // `⍉` of a list of rows (typed): its columns as rows (the runtime's
    // `⍉` turns matrices made by `⥊`, and gave a list of rows back as it was)
    if prim == Prim::Transpose && args.len() == 1 && matches!(ty(&args[0]), Ty::Arr(El::Rows(_), _)) {
        let ExprKind::Prim { args, .. } = std::mem::replace(&mut e.kind, ExprKind::Int(0)) else { unreachable!() };
        e.kind = call("__glyph_transpose_rows", args, span);
        return;
    }
    if !core(prim) || not_yet(prim) {
        return;
    }
    let a = args.first().map(ty).unwrap_or(Ty::Dyn);
    let b = args.get(1).map(ty).unwrap_or(Ty::Dyn);
    // ∘. ∙ ⍤ ⌹ (crate::products), from all their arguments' types
    let all: Vec<Ty> = args.iter().map(ty).collect();
    let ExprKind::Prim { args, .. } = std::mem::replace(&mut e.kind, ExprKind::Int(0)) else { unreachable!() };
    if matches!(prim, Prim::Outer | Prim::Inner | Prim::Rank | Prim::Solve) {
        e.kind = crate::products::lower(prim, args, &all, span);
        return;
    }
    let mut args = args;
    let name = match prim {
        Prim::GradeUp => "__glyph_grade_up",
        Prim::GradeDown => "__glyph_grade_down",
        Prim::Where => "__glyph_where",
        Prim::In if one(a) => "__glyph_in_one",
        Prim::In if text(b) => "__glyph_in_text",
        Prim::In => "__glyph_in",
        Prim::IndexOf if one(b) => "__glyph_index_of_one",
        Prim::IndexOf => "__glyph_index_of",
        // one index: an element, as `xs[i]`
        Prim::Select if matches!(b, Ty::I64 | Ty::I32) => {
            let i = args.pop().unwrap();
            let xs = args.pop().unwrap();
            e.kind = ExprKind::Index { base: Box::new(xs), index: Box::new(i) };
            return;
        }
        Prim::Select => "__glyph_select",
        // the standard library's own (`group(keys, values)`, its word)
        Prim::Group => "group",
        Prim::ShiftRight | Prim::ShiftLeft => {
            let by = args.pop().unwrap();
            // `xs » (n, fill)`
            let (n, fill) = match by.kind {
                ExprKind::Tuple(mut pair) if pair.len() == 2 => {
                    let fill = pair.pop().unwrap();
                    (pair.pop().unwrap(), fill)
                }
                kind if matches!(b, Ty::Tup(_)) => {
                    let pair = Expr { kind, span: by.span };
                    let part = |k: &str| Expr { kind: ExprKind::Field { base: Box::new(pair.clone()), name: k.into() }, span };
                    (part("0"), part("1"))
                }
                kind => (Expr { kind, span: by.span }, zero(a, span)),
            };
            // (the left shift is the right one by −n)
            let n = if prim == Prim::ShiftLeft { Expr { kind: ExprKind::Unary { op: UnOp::Neg, expr: Box::new(n) }, span } } else { n };
            args.push(n);
            args.push(fill);
            "__glyph_shift"
        }
        Prim::Rotate => "__glyph_rotate",
        Prim::Encode if matches!(b, Ty::Arr(..)) => "__glyph_encode_each",
        Prim::Encode => "__glyph_encode",
        Prim::Decode if matches!(a, Ty::I64 | Ty::I32) => "__glyph_decode_base",
        Prim::Decode => "__glyph_decode_mixed",
        Prim::Sqrt => "__glyph_sqrt",
        // the runtime's structural equality, NaN equal to nothing
        Prim::DeepEqual => "__deep_equal",
        // two numbers: their product
        Prim::Kron if a.is_scalar() && b.is_scalar() => {
            let rhs = args.pop().unwrap();
            let lhs = args.pop().unwrap();
            e.kind = ExprKind::Binary { op: BinOp::Mul, lhs: Box::new(lhs), rhs: Box::new(rhs) };
            return;
        }
        Prim::Kron => "__glyph_kron",
        Prim::Adjoint => "__glyph_adjoint",
        _ => unreachable!("{prim:?} is lowered"),
    };
    e.kind = call(name, args, span);
}

fn is_concat_axis(callee: &Expr) -> bool {
    matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "__concat_axis")
}

/// `concat(a, b, axis: 1)` of two lists of the same kind of rows: each pair
/// of rows joined, typed (`__concat_columns`), not through the runtime's
/// general `__concat_axis`. Whether it rewrote `e`.
fn concat_columns(e: &mut Expr, ty: &dyn Fn(&Expr) -> Ty) -> bool {
    let ExprKind::Call { callee, args } = &mut e.kind else { return false };
    if !is_concat_axis(callee) || args.len() != 3 || !matches!(args[2].kind, ExprKind::Int(1)) {
        return false;
    }
    let (a, b) = (ty(&args[0]), ty(&args[1]));
    if !matches!(a, Ty::Arr(El::Rows(_), _)) || a != b {
        return false;
    }
    args.pop();
    callee.kind = ExprKind::Path(vec!["__concat_columns".into()]);
    true
}

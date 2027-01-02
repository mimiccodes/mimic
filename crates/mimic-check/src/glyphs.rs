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

use crate::types::{El, IdMap, IdSet, Ty, TypeInfo, id, is_index_list};
use crate::{FnKind, Program};
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;
use mimic_syntax::Span;
use std::collections::HashMap;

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
fn wanted(d: &FnDecl) -> IdMap<usize, Span> {
    fn assigns(b: &Block, want: &mut IdMap<usize, Span>) {
        for s in &b.stmts {
            match s {
                Stmt::Assign { index: Some(i), value, .. } => {
                    want.insert(id(i), i.span);
                    want.insert(id(value), value.span);
                }
                Stmt::While { body, .. } => assigns(body, want),
                Stmt::LetElse { els, .. } => assigns(els, want),
                _ => {}
            }
        }
    }
    let mut want = IdMap::default();
    {
        assigns(&d.body, &mut want);
        let mut on_expr = |e: &Expr| match &e.kind {
            ExprKind::Prim { prim, args } if core(*prim) || *prim == Prim::Transpose => want.extend(args.iter().map(|a| (id(a), a.span))),
            ExprKind::Index { base, index } => {
                want.insert(id(&**base), base.span);
                want.insert(id(&**index), index.span);
            }
            // concat(a, b, axis: k)
            ExprKind::Call { callee, args } if is_concat_axis(callee) => want.extend(args.iter().map(|a| (id(a), a.span))),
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

/// The ids of what is indexed (`xs` of `xs[i]`), and of every index
/// (`i`, and an assignment's).
fn index_parts(d: &FnDecl) -> (IdSet<usize>, IdSet<usize>) {
    fn assigns(b: &Block, out: &mut (IdSet<usize>, IdSet<usize>)) {
        for s in &b.stmts {
            match s {
                Stmt::Assign { index: Some(i), .. } => {
                    out.1.insert(id(i));
                }
                Stmt::While { body, .. } => assigns(body, out),
                Stmt::LetElse { els, .. } => assigns(els, out),
                _ => {}
            }
        }
    }
    let mut out = (IdSet::default(), IdSet::default());
    {
        assigns(&d.body, &mut out);
        d.body.walk(&mut |e: &Expr| match &e.kind {
            ExprKind::Index { base, index } => {
                out.0.insert(id(&**base));
                out.1.insert(id(&**index));
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } => assigns(b, &mut out),
            ExprKind::If { then, .. } => assigns(then, &mut out),
            _ => {}
        });
    }
    out
}

/// Rewrite the glyphs of the array core into calls, using the types `info`
/// found (every specialisation of a function: where they disagree, the
/// generic form, which works for any).
pub fn lower(p: &mut Program, info: &TypeInfo) {
    // What the rewrites before the last one replace stays allocated until
    // that one has read the types: `info` has them by address ([`id`]),
    // and an expression made at the address of one freed took the freed
    // one's type (a swizzle's new index typed as the list it indexed: a
    // gather, and the function compiled the slow way, in some builds only,
    // as the heap gave the freed block back or not: 4 builds in 30 on
    // Windows)
    let mut kept: Vec<ExprKind> = Vec::new();
    // color literals where four floats are declared: floats ÷ 255
    if !info.colors.is_empty() {
        for f in &mut p.fns {
            let FnKind::User(d) = &mut f.kind else { continue };
            d.body.walk_mut(&mut |e| {
                if let Some(&wide) = info.colors.get(&id(e))
                    && let Some(c) = color_of(e)
                {
                    let floats = color_floats(c, if wide { "f64" } else { "f32" }, e.span);
                    kept.push(std::mem::replace(e, floats).kind);
                }
            });
        }
    }
    // first, as they move only expressions no later rewrite asks for
    small_vectors(p, info, &mut kept);
    // (each function's, on all threads)
    let wants: Vec<IdMap<usize, Span>> = mimic_syntax::par::map(&p.fns, |_, f| match &f.kind {
        FnKind::User(d) => wanted(d),
        _ => IdMap::default(),
    });
    if wants.iter().all(HashMap::is_empty) {
        return;
    }
    // the specialisations of each function (a function's expressions are
    // typed only by its own)
    let mut specs: Vec<Vec<&crate::types::Spec>> = vec![Vec::new(); p.fns.len()];
    for (k, s) in &info.specs {
        specs[k.0].push(s);
    }
    // (an index and what it indexes, where specialisations disagree on the
    // list: of one kind, a list of it (`[i64]` declared, `[1 2 3]` of a
    // known length handed); of indices in each, a list of indices; else a
    // list still, so that `xs[a ‥ b]` and `xs[is]` take their generic form)
    let join = |indexed: &(IdSet<usize>, IdSet<usize>), tys: &mut IdMap<usize, Ty>, k: usize, t: Ty| {
        tys.entry(k)
            .and_modify(|u| {
                if *u != t {
                    *u = match (*u, t) {
                        _ if !indexed.0.contains(&k) && !indexed.1.contains(&k) => Ty::Dyn,
                        // (lists of one kind, of lengths known or not)
                        (Ty::Arr(a, _), Ty::Arr(b, _)) if a == b && a != El::Dyn => Ty::Arr(a, 0),
                        (a, b) if indexed.1.contains(&k) && is_index_list(a) && is_index_list(b) => Ty::Arr(El::I64, 0),
                        (Ty::Arr(a, _), Ty::Arr(b, _)) if indexed.0.contains(&k) && a != El::Char && b != El::Char && a != El::Dyn && b != El::Dyn => Ty::Arr(El::Dyn, 0),
                        _ => Ty::Dyn,
                    }
                }
            })
            .or_insert(t);
    };
    // each function on its own, on all threads: the types its
    // specialisations give what is wanted, joined (in any order, as the
    // specialisations' table has none), then its rewrites
    mimic_syntax::par::map_mut(&mut p.fns, |fi, f| {
        let FnKind::User(d) = &mut f.kind else { return };
        crate::glyph_runs::restart_names();
        let want = &wants[fi];
        let indexed = if want.is_empty() { Default::default() } else { index_parts(d) };
        let mut tys: IdMap<usize, Ty> = IdMap::default();
        for s in &specs[fi] {
            for k in want.keys() {
                if let Some(&t) = s.exprs.get(k) {
                    join(&indexed, &mut tys, *k, t);
                }
            }
        }
        // (an expression the rewrites below make, at the address of one
        // they freed, is not the one typed there: one of the same place
        // in the source only, as an expression rewritten where it stands)
        let ty = |e: &Expr| if want.get(&id(e)) == Some(&e.span) { tys.get(&id(e)).copied().unwrap_or(Ty::Dyn) } else { Ty::Dyn };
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
    });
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
        Prim::Select if b.is_int() => {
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
        Prim::Decode if a.is_int() => "__glyph_decode_base",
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

/// Swizzles (`v.zyx`, `v.xy = w`) as indices, and the arguments of `ui::`
/// functions given as before 0.4.7 (a color as text, a size as a number)
/// converted (see [`crate::types::UiArg`]).
fn small_vectors(p: &mut Program, info: &TypeInfo, kept: &mut Vec<ExprKind>) {
    // (each function's, on all threads)
    let wants = mimic_syntax::par::map(&p.fns, |_, f| {
        let mut want = Vec::new();
        if let FnKind::User(d) = &f.kind {
            d.body.walk(&mut |e| match &e.kind {
                ExprKind::Field { base, name } if swizzle(name).is_some() => want.push(id(&**base)),
                ExprKind::With { base, fields } if fields.iter().all(|(f, _, _)| swizzle(f).is_some()) => want.push(id(&**base)),
                _ => {}
            });
        }
        want
    });
    // what a swizzle reads: a list of numbers in every specialisation, its
    // elements' type when they agree
    let mut lists: IdMap<usize, Option<El>> = IdMap::default();
    let mut not_list: IdSet<usize> = IdSet::default();
    // (by each specialisation's function: its expressions are typed only
    // by its own)
    for (key, s) in info.specs.iter().filter(|(key, _)| !wants[key.0].is_empty()) {
        for &k in &wants[key.0] {
            let Some(&t) = s.exprs.get(&k) else { continue };
            match t {
                Ty::Arr(el, _) if crate::types::numeric_el(el) => {
                    lists.entry(k).and_modify(|u| if *u != Some(el) { *u = None }).or_insert(Some(el));
                }
                Ty::Never => {}
                _ => {
                    not_list.insert(k);
                }
            }
        }
    }
    lists.retain(|k, _| !not_list.contains(k));
    let mut fresh = 0usize;
    for f in p.fns.iter_mut().filter(|_| !lists.is_empty()) {
        let FnKind::User(d) = &mut f.kind else { continue };
        d.body.walk_mut(&mut |e| swizzles(e, &lists, &mut fresh, kept));
    }
    if !info.ui_args.is_empty() {
        for fid in 0..p.fns.len() {
            let m = &p.mods[p.fns[fid].module];
            let inside = m.name == "ui" && m.package == "std";
            let FnKind::User(d) = &mut p.fns[fid].kind else { continue };
            let path = |n: &str, span: Span| Expr { kind: ExprKind::Path(if inside { vec![n.into()] } else { vec!["ui".into(), n.into()] }), span };
            let mut fresh = 0usize;
            d.body.walk_mut(&mut |e| {
                // a size as a number: so many pixels
                if info.ui_args.get(&id(e)) == Some(&crate::types::UiArg::Pixels) {
                    let span = e.span;
                    let arg = std::mem::replace(e, Expr { kind: ExprKind::Int(0), span });
                    e.kind = ExprKind::Call { callee: Box::new(path("px", span)), args: vec![arg] };
                    return;
                }
                // a call given colors as text: each read by `__color_of_text`,
                // and the node made given, by `__css_text`, the text that is
                // no color it reads, for the page's CSS (as before 0.4.7)
                let span = e.span;
                let ExprKind::Call { args, .. } = &mut e.kind else { return };
                let mut lets = Vec::new();
                let mut texts = Vec::new();
                for a in args.iter_mut() {
                    let Some(crate::types::UiArg::TextColor(prop)) = info.ui_args.get(&id(&*a)).copied() else { continue };
                    let sp = a.span;
                    let t = if matches!(&a.kind, ExprKind::Str(_)) || matches!(&a.kind, ExprKind::Path(p) if p.len() == 1) {
                        a.clone()
                    } else {
                        fresh += 1;
                        let n = format!("__uicolor{}_{fresh}", sp.start);
                        let v = std::mem::replace(a, Expr { kind: ExprKind::Int(0), span: sp });
                        lets.push(Stmt::Let { name: n.clone(), mutable: false, ty: None, value: v, span: sp });
                        Expr { kind: ExprKind::Path(vec![n]), span: sp }
                    };
                    *a = Expr { kind: ExprKind::Call { callee: Box::new(path("__color_of_text", sp)), args: vec![t.clone()] }, span: sp };
                    texts.push((prop, t));
                }
                if texts.is_empty() {
                    return;
                }
                let mut node = std::mem::replace(e, Expr { kind: ExprKind::Int(0), span });
                for (prop, t) in texts {
                    let prop = Expr { kind: ExprKind::Str(prop.into()), span };
                    node = Expr { kind: ExprKind::Call { callee: Box::new(path("__css_text", span)), args: vec![node, prop, t] }, span };
                }
                *e = if lets.is_empty() { node } else { Expr { kind: ExprKind::Block(Block { stmts: lets, tail: Some(Box::new(node)), span }), span } };
            });
        }
    }
}

/// `v.zyx` as `[v[2] v[1] v[0]]` and `{ v with xy: w }` as
/// `put(put(v, 0, w[0]), 1, w[1])`, on a list of numbers (`lists`: what a
/// swizzle reads, its elements' type when known). Indices written as
/// numbers: on a short list in registers, the elements themselves. What
/// it replaces goes to `kept` (see [`lower`]).
fn swizzles(e: &mut Expr, lists: &IdMap<usize, Option<El>>, fresh: &mut usize, kept: &mut Vec<ExprKind>) {
    let span = e.span;
    let path = |n: &str| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
    let int = |i: usize| Expr { kind: ExprKind::Int(i as i64), span };
    let at = |b: &Expr, i: usize| Expr { kind: ExprKind::Index { base: Box::new(b.clone()), index: Box::new(int(i)) }, span };
    // a name for `x` (itself when it is one), the `let` that binds it
    fn name(x: Expr, what: &str, lets: &mut Vec<Stmt>, fresh: &mut usize) -> Expr {
        if matches!(&x.kind, ExprKind::Path(p) if p.len() == 1) {
            return x;
        }
        let span = x.span;
        *fresh += 1;
        let n = format!("__sw{what}{}_{}", span.start, *fresh);
        lets.push(Stmt::Let { name: n.clone(), mutable: false, ty: None, value: x, span });
        Expr { kind: ExprKind::Path(vec![n]), span }
    }
    match &mut e.kind {
        ExprKind::Field { base, name: field } => {
            let (Some(el), Some(ix)) = (lists.get(&id(&**base)), swizzle(field)) else { return };
            let el = *el;
            let base = std::mem::replace(&mut **base, int(0));
            if ix.len() == 1 {
                kept.push(std::mem::replace(&mut e.kind, ExprKind::Index { base: Box::new(base), index: Box::new(int(ix[0])) }));
                return;
            }
            let mut lets = Vec::new();
            let b = name(base, "b", &mut lets, fresh);
            let list = Expr { kind: ExprKind::Array(ix.iter().map(|&i| at(&b, i)).collect()), span };
            // (of the list's own element type: `c.rgb` of a `[u8 × 4]` is a `[u8 × 3]`)
            let tail = match el {
                Some(el) if !matches!(el, El::I64 | El::F64 | El::Bool) => {
                    *fresh += 1;
                    let n = format!("__swr{}_{}", span.start, *fresh);
                    let t = Ty::Arr(el, 0).to_string();
                    let elt = Type::Named(t.trim_start_matches('[').trim_end_matches(']').to_string(), span);
                    lets.push(Stmt::Let { name: n.clone(), mutable: false, ty: Some(Type::Sized(Box::new(elt), ix.len() as u64, span)), value: list, span });
                    path(&n)
                }
                _ => list,
            };
            kept.push(std::mem::replace(&mut e.kind, if lets.is_empty() { tail.kind } else { ExprKind::Block(Block { stmts: lets, tail: Some(Box::new(tail)), span }) }));
        }
        ExprKind::With { base, fields } => {
            if !lists.contains_key(&id(&**base)) || !fields.iter().all(|(f, _, _)| swizzle(f).is_some()) {
                return;
            }
            let base = std::mem::replace(&mut **base, int(0));
            let mut lets = Vec::new();
            let mut out = name(base, "b", &mut lets, fresh);
            // (copies: the fields stay where they were typed, in `kept`)
            for (f, v, _) in fields.iter() {
                let ix = swizzle(f).unwrap_or_default();
                let v = if ix.len() == 1 { v.clone() } else { name(v.clone(), "v", &mut lets, fresh) };
                for (k, &i) in ix.iter().enumerate() {
                    let x = if ix.len() == 1 { v.clone() } else { at(&v, k) };
                    let put = path("put");
                    out = Expr { kind: ExprKind::Call { callee: Box::new(put), args: vec![out, int(i), x] }, span };
                }
            }
            kept.push(std::mem::replace(&mut e.kind, if lets.is_empty() { out.kind } else { ExprKind::Block(Block { stmts: lets, tail: Some(Box::new(out)), span }) }));
        }
        _ => {}
    }
}

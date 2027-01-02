//! Rewrites run after parsing, before checking.
//!
//! `arms (lo = 0, hi = n) { … arm(a, b) … }` becomes a hidden function of the
//! enclosing module: its parameters are the `arms` parameters plus the outer
//! variables the body uses (captured by value), and `arm(…)` calls it. Being an
//! ordinary named function, a pure `arms` body compiles to interaction nets
//! like any other pure function, so its recursive calls run in parallel.

use crate::ast::*;
use crate::codes as C;
use crate::{Diag, Span};

/// Lift every `arms` in the file (nested modules and nested `arms` included),
/// and split `|` arms that bind names into one arm per alternative.
pub fn lift_arms(file: &mut File) -> Result<(), Diag> {
    lift_items(&mut file.module.items)?;
    text_builders(file);
    split_or_items(&mut file.module.items)
}

fn split_or_items(items: &mut [Item]) -> Result<(), Diag> {
    // each item on its own (on all threads); the first error in the items'
    // order is the one reported
    crate::par::map_mut(items, |_, item| split_or_item(item)).into_iter().collect()
}

fn split_or_item(item: &mut Item) -> Result<(), Diag> {
    match item {
        Item::Module(m) => split_or_items(&mut m.items),
        Item::Fn(f) => {
            let mut err = None;
            f.body.walk_mut(&mut |e| {
                if err.is_some() {
                    return;
                }
                if let ExprKind::Match { arms, .. } = &mut e.kind
                    && let Err(d) = split_or_arms(arms)
                {
                    err = Some(d);
                }
            });
            err.map_or(Ok(()), Err)
        }
        _ => Ok(()),
    }
}

/// `A(x) | B(x) => body` → `A(x) => body`, `B(x) => body`. Alternatives that
/// bind nothing stay one arm (one test, no duplicated body).
fn split_or_arms(arms: &mut Vec<Arm>) -> Result<(), Diag> {
    let mut out = Vec::with_capacity(arms.len());
    for arm in arms.drain(..) {
        nested_or_check(&arm.pat, true)?;
        // `(A | B) as v` keeps its `as` on each alternative
        let (inner, as_name) = match &arm.pat {
            Pattern::As(p, n, s) => (&**p, Some((n.clone(), *s))),
            p => (p, None),
        };
        let Pattern::Or(alts, span) = inner else {
            out.push(arm);
            continue;
        };
        let names = |p: &Pattern| {
            let mut v = Vec::new();
            p.bound_names(&mut v);
            v.sort();
            v
        };
        let first = names(&alts[0]);
        for a in &alts[1..] {
            if names(a) != first {
                return Err(Diag::new(&C::OR_BINDINGS, "every alternative of a `|` pattern must bind the same names", *span)
                    .note(format!("the first alternative binds [{}], this one binds [{}]", first.join(", "), names(a).join(", "))));
            }
        }
        if first.is_empty() {
            out.push(arm);
            continue;
        }
        for a in alts.clone() {
            let pat = match &as_name {
                Some((n, s)) => Pattern::As(Box::new(a), n.clone(), *s),
                None => a,
            };
            out.push(Arm { pat, guard: arm.guard.clone(), body: arm.body.clone(), span: arm.span });
        }
    }
    *arms = out;
    Ok(())
}

/// Alternatives below the top of a pattern may not bind names.
fn nested_or_check(p: &Pattern, top: bool) -> Result<(), Diag> {
    let kids: Vec<&Pattern> = match p {
        Pattern::Or(alts, span) => {
            if !top {
                let mut v = Vec::new();
                p.bound_names(&mut v);
                if !v.is_empty() {
                    return Err(Diag::new(&C::OR_BINDINGS, "alternatives inside a pattern cannot bind names yet", *span)
                        .help("split the alternatives into separate arms"));
                }
            }
            return alts.iter().try_for_each(|a| nested_or_check(a, false));
        }
        Pattern::As(inner, _, _) => return nested_or_check(inner, top),
        Pattern::Variant { args, .. } | Pattern::Tuple(args, _) => args.iter().collect(),
        Pattern::Record { fields, .. } => fields.iter().map(|(_, p)| p).collect(),
        Pattern::Array { elems, .. } => elems.iter().collect(),
        _ => Vec::new(),
    };
    kids.into_iter().try_for_each(|k| nested_or_check(k, false))
}

fn lift_items(items: &mut Vec<Item>) -> Result<(), Diag> {
    let mut lifted = Vec::new();
    let mut counter = 0usize;
    // the modules inside, each on its own (on all threads); the first
    // error in the items' order is the one reported
    let mut inner = crate::par::map_mut(items, |_, item| match item {
        Item::Module(m) => lift_items(&mut m.items),
        _ => Ok(()),
    })
    .into_iter();
    for item in items.iter_mut() {
        inner.next().unwrap()?;
        if let Item::Fn(f) = item {
            lift_fn(f, &mut counter, &mut lifted)?;
        }
    }
    // a lifted body may hold further `arms` written in terms of its own locals
    let mut i = 0;
    while i < lifted.len() {
        let mut f: FnDecl = lifted[i].clone();
        let mut more = Vec::new();
        lift_fn(&mut f, &mut counter, &mut more)?;
        lifted[i] = f;
        lifted.extend(more);
        i += 1;
    }
    items.extend(lifted.into_iter().map(Item::Fn));
    tuple_updates(items);
    // `let f = (a, b) => …` called only as `f(x, y)`: a hidden function too
    let mut hidden = Vec::new();
    for item in items.iter_mut() {
        if let Item::Fn(f) = item {
            lift_let_lambdas(f, &mut counter, &mut hidden);
        }
    }
    items.extend(hidden.into_iter().map(Item::Fn));
    specialise_fn_args(items, &mut counter);
    for item in items.iter_mut() {
        if let Item::Fn(f) = item {
            let mut n = 0;
            blocks_mut(&mut f.body, &mut |b| hoist_copy_reads(b, &mut n));
            sink_with(&mut f.body);
            f.body.walk_mut(&mut |e| {
                if let ExprKind::Block(b) | ExprKind::Unsafe(b) = &mut e.kind {
                    sink_with(b);
                }
                if let ExprKind::If { then, .. } = &mut e.kind {
                    sink_with(then);
                }
            });
        }
    }
    Ok(())
}

/// `let out = if c { push(s.out, x) } else { concat(s.out, ys) }` followed
/// by `{ s with k: s.k + 2, out: out }` as the block's result: the update
/// moves into each branch, `if c { { s with k: s.k + 2, out: push(s.out, x) } }
/// else { … }`, where a record held once has its list taken out and changed
/// in place (codegen's steals) instead of copied at every step (a list
/// grown in a loop's state took time growing with the square of its
/// length). The same values in the same order: the branch's value first,
/// then the other fields (it is listed first). Only when `out` is used nowhere else, no branch
/// binds a name the other fields read, and some branch reads `s.out`.
fn sink_with(b: &mut Block) {
    let Some(tail) = &b.tail else { return };
    let ExprKind::With { base, fields } = &tail.kind else { return };
    let ExprKind::Path(bp) = &base.kind else { return };
    if bp.len() != 1 {
        return;
    }
    let Some(Stmt::Let { name: v, mutable: false, ty: None, value, .. }) = b.stmts.last() else { return };
    if !matches!(value.kind, ExprKind::If { .. }) || bp[0] == *v {
        return;
    }
    let is_v = |e: &Expr| matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == *v);
    let at: Vec<usize> = fields.iter().enumerate().filter(|(_, (_, x, _))| is_v(x)).map(|(i, _)| i).collect();
    let [k] = at[..] else { return };
    let field = fields[k].0.clone();
    // `v` read nowhere else (the other fields, or inside the branches)
    let mut names = vec![bp[0].clone()];
    for (i, (_, x, _)) in fields.iter().enumerate() {
        if i == k {
            continue;
        }
        x.walk(&mut |e| {
            if let ExprKind::Path(p) = &e.kind
                && p.len() == 1
            {
                names.push(p[0].clone());
            }
        });
    }
    if names.contains(v) {
        return;
    }
    // the branches: each a block with a result, the last an `else`
    let mut branches: Vec<&Block> = Vec::new();
    let mut cur = value;
    loop {
        let ExprKind::If { then, els, .. } = &cur.kind else { return };
        branches.push(then);
        match els.as_deref() {
            Some(e) if matches!(e.kind, ExprKind::If { .. }) => cur = e,
            Some(Expr { kind: ExprKind::Block(eb), .. }) => {
                branches.push(eb);
                break;
            }
            _ => return,
        }
    }
    if branches.len() > 4 {
        return;
    }
    let mut reads_field = false;
    for br in &branches {
        let Some(t) = &br.tail else { return };
        let mut bound = Vec::new();
        br.bound_names(&mut bound);
        t.walk(&mut |e| match &e.kind {
            ExprKind::Lambda { params, .. } => bound.extend(params.iter().cloned()),
            ExprKind::Field { base, name } if *name == field && matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == bp[0]) => reads_field = true,
            _ => {}
        });
        if bound.iter().any(|n| names.contains(n) || n == v) {
            return;
        }
        let mut uses_v = false;
        t.walk(&mut |e| uses_v |= is_v(e));
        for st in &br.stmts {
            if let Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::Assign { value, .. } = st {
                value.walk(&mut |e| uses_v |= is_v(e));
            }
        }
        if uses_v {
            return;
        }
    }
    if !reads_field {
        return;
    }
    // rewrite: each branch's result becomes the record update
    let Some(Stmt::Let { value, .. }) = b.stmts.pop() else { unreachable!() };
    let tail = b.tail.take().unwrap();
    let ExprKind::With { base, fields } = tail.kind else { unreachable!() };
    let span = tail.span;
    fn put(e: &mut Expr, base: &Expr, fields: &[(String, Expr, crate::Span)], k: usize, span: crate::Span) {
        let ExprKind::If { then, els, .. } = &mut e.kind else { return };
        let wrap = |bl: &mut Block| {
            let r = bl.tail.take().unwrap();
            // (the branch's value listed first: the fields are computed in
            // their order, and it came first as written)
            let mut fs = fields.to_vec();
            let mut f = fs.remove(k);
            f.1 = *r;
            fs.insert(0, f);
            bl.tail = Some(Box::new(Expr { kind: ExprKind::With { base: Box::new(base.clone()), fields: fs }, span }));
        };
        wrap(then);
        match els.as_deref_mut() {
            Some(x) if matches!(x.kind, ExprKind::If { .. }) => put(x, base, fields, k, span),
            Some(Expr { kind: ExprKind::Block(eb), .. }) => wrap(eb),
            _ => {}
        }
    }
    let mut value = value;
    put(&mut value, &base, &fields, k, span);
    b.tail = Some(Box::new(value));
}

/// Every block in `b` (itself included, inner ones first).
fn blocks_mut(b: &mut Block, f: &mut dyn FnMut(&mut Block)) {
    fn expr(e: &mut Expr, f: &mut dyn FnMut(&mut Block)) {
        match &mut e.kind {
            ExprKind::If { cond, then, els } => {
                expr(cond, f);
                blocks_mut(then, f);
                if let Some(x) = els {
                    expr(x, f);
                }
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => blocks_mut(b, f),
            ExprKind::Match { scrut, arms } => {
                expr(scrut, f);
                for a in arms {
                    expr(&mut a.body, f);
                }
            }
            ExprKind::Lambda { body, .. } => expr(body, f),
            ExprKind::Call { callee, args } => {
                expr(callee, f);
                args.iter_mut().for_each(|a| expr(a, f));
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                expr(lhs, f);
                expr(rhs, f);
            }
            ExprKind::Unary { expr: x, .. } => expr(x, f),
            _ => {}
        }
    }
    for st in &mut b.stmts {
        match st {
            Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::Assign { value, .. } => expr(value, f),
            Stmt::Return(Some(e), _) => expr(e, f),
            Stmt::LetElse { value, els, .. } => {
                expr(value, f);
                blocks_mut(els, f);
            }
            Stmt::Return(None, _) => {}
            Stmt::While { cond, body, .. } => {
                expr(cond, f);
                blocks_mut(body, f);
            }
            Stmt::Break(_) => {}
        }
    }
    if let Some(t) = &mut b.tail {
        expr(t, f);
    }
    f(b);
}

/// `let mut s = h` followed straight away by `s[i] = h[j]` `s[j] = h[i]`:
/// the indices and values are computed first, into hidden `let`s, then the
/// copy is made and changed. The values are the same (they read `h`, never
/// `s`), but `h` is now used last where it is copied, so a list `h` held
/// once is changed in place instead of copied at every swap (a hand-written
/// heap swapped a million-element list at every step). Only when every
/// index and value is plain (names, numbers, indexing, fields, arithmetic:
/// nothing a reordering could make observable) and reads `h`.
fn hoist_copy_reads(b: &mut Block, n: &mut usize) {
    fn plain(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Path(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Index { base, index } => plain(base) && plain(index),
            ExprKind::Field { base, .. } => plain(base),
            ExprKind::Binary { lhs, rhs, .. } => plain(lhs) && plain(rhs),
            ExprKind::Unary { expr, .. } => plain(expr),
            _ => false,
        }
    }
    fn mentions(e: &Expr, name: &str) -> bool {
        let mut found = false;
        e.walk(&mut |x| {
            if matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) {
                found = true;
            }
        });
        found
    }
    let mut i = 0;
    while i < b.stmts.len() {
        let (copy, from) = match &b.stmts[i] {
            Stmt::Let { name, mutable: true, ty: None, value, .. } => match &value.kind {
                ExprKind::Path(p) if p.len() == 1 && p[0] != *name => (name.clone(), p[0].clone()),
                // (or a part of it: `let mut rest = h ↑ (n - 1)`)
                ExprKind::Prim { prim: crate::glyphs::Prim::Take | crate::glyphs::Prim::Drop, args }
                    if args.len() == 2 && plain(&args[1]) && matches!(&args[0].kind, ExprKind::Path(p) if p.len() == 1 && p[0] != *name) =>
                {
                    let ExprKind::Path(p) = &args[0].kind else { unreachable!() };
                    (name.clone(), p[0].clone())
                }
                _ => {
                    i += 1;
                    continue;
                }
            },
            _ => {
                i += 1;
                continue;
            }
        };
        let assign_ok = |st: &Stmt| {
            matches!(st, Stmt::Assign { name, index: Some(idx), value, .. }
                if *name == copy && plain(idx) && plain(value) && !mentions(idx, &copy) && !mentions(value, &copy))
        };
        // `if c { s[i] = h[j] }`, c plain and not reading `s`, no else
        let guarded_ok = |st: &Stmt| {
            matches!(st, Stmt::Expr(Expr { kind: ExprKind::If { cond, then, els: None }, .. })
                if plain(cond) && !mentions(cond, &copy) && then.tail.is_none() && !then.stmts.is_empty() && then.stmts.iter().all(assign_ok))
        };
        let mut end = i + 1;
        while let Some(st) = b.stmts.get(end)
            && (assign_ok(st) || guarded_ok(st))
        {
            end += 1;
        }
        let reads_of = |st: &Stmt| matches!(st, Stmt::Assign { index: Some(idx), value, .. } if mentions(idx, &from) || mentions(value, &from));
        let reads = b.stmts[i + 1..end].iter().any(|st| match st {
            Stmt::Expr(Expr { kind: ExprKind::If { then, .. }, .. }) => then.stmts.iter().any(reads_of),
            st => reads_of(st),
        });
        if end == i + 1 || !reads {
            i = end.max(i + 1);
            continue;
        }
        let mut hoisted = Vec::new();
        for st in &mut b.stmts[i + 1..end] {
            match st {
                Stmt::Assign { index: Some(idx), value, span, .. } => {
                    for e in [idx, value] {
                        let t = format!("\0read{n}");
                        *n += 1;
                        let sp = e.span;
                        let old = std::mem::replace(e, Expr { kind: ExprKind::Path(vec![t.clone()]), span: sp });
                        hoisted.push(Stmt::Let { name: t, mutable: false, ty: None, value: old, span: *span });
                    }
                }
                // guarded: read only when the guard holds, as a list of
                // nothing or the value (`if c { [h[j]] } else { [] }`), and
                // taken from it inside the same guard: never a read the
                // program would not have made
                Stmt::Expr(Expr { kind: ExprKind::If { cond, then, .. }, .. }) => {
                    for inner in &mut then.stmts {
                        let Stmt::Assign { index: Some(idx), value, span, .. } = inner else { unreachable!() };
                        for e in [idx, value] {
                            // (only what reads the list: a constant index stays)
                            if !mentions(e, &from) {
                                continue;
                            }
                            let t = format!("\0read{n}");
                            *n += 1;
                            let sp = e.span;
                            let at = |kind| Expr { kind, span: sp };
                            let old = std::mem::replace(e, at(ExprKind::Index { base: Box::new(at(ExprKind::Path(vec![t.clone()]))), index: Box::new(at(ExprKind::Int(0))) }));
                            let some = Block { stmts: Vec::new(), tail: Some(Box::new(at(ExprKind::Array(vec![old])))), span: sp };
                            let none = at(ExprKind::Block(Block { stmts: Vec::new(), tail: Some(Box::new(at(ExprKind::Array(Vec::new())))), span: sp }));
                            let value = at(ExprKind::If { cond: cond.clone(), then: some, els: Some(Box::new(none)) });
                            hoisted.push(Stmt::Let { name: t, mutable: false, ty: None, value, span: *span });
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        let k = hoisted.len();
        b.stmts.splice(i..i, hoisted);
        i = end + k;
    }
    hoist_call_reads(b, n);
}

/// `sift_up(push(h, v), ≢ h)`: a later argument that only measures a
/// variable an earlier one uses is computed first, into a hidden `let`, so
/// the earlier one is the variable's last use (`push` then grows `h` in
/// place instead of copying it at every push). Only arguments that cannot
/// fail or do anything (names, numbers, fields, `≢`, `+ - ×` of those), in a
/// call that is a statement's value or a block's result.
fn hoist_call_reads(b: &mut Block, n: &mut usize) {
    fn quiet(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Path(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Field { base, .. } => quiet(base),
            ExprKind::Prim { prim: crate::glyphs::Prim::Len, args } => args.iter().all(quiet),
            ExprKind::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul, lhs, rhs } => quiet(lhs) && quiet(rhs),
            _ => false,
        }
    }
    fn names(e: &Expr) -> Vec<String> {
        let mut out = Vec::new();
        e.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
            {
                out.push(p[0].clone());
            }
        });
        out
    }
    // (the call and where its hidden `let`s go)
    let mut i = 0;
    while i <= b.stmts.len() {
        let mut call = if i < b.stmts.len() {
            match &mut b.stmts[i] {
                Stmt::Let { value, .. } | Stmt::Expr(value) | Stmt::Return(Some(value), _) => Some(value),
                _ => None,
            }
        } else {
            b.tail.as_deref_mut()
        };
        let mut hoisted = Vec::new();
        if let Some(c) = call.as_deref_mut() {
            first_arg_reads(c, &mut hoisted, n);
        }
        if let Some(Expr { kind: ExprKind::Call { args, .. }, .. }) = call {
            for j in 1..args.len() {
                let a = &args[j];
                if matches!(a.kind, ExprKind::Path(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_)) || !quiet(a) {
                    continue;
                }
                // (only beside an earlier argument that may take the
                // variable over, a call such as `push(h, v)`: plain
                // arithmetic on numbers, `f(zr * zr - zi * zi, 2.0 * zr * zi)`,
                // gains nothing and its order is better left alone)
                let earlier: Vec<String> = args[..j].iter().filter(|x| !quiet(x)).flat_map(names).collect();
                if !names(a).iter().any(|x| earlier.contains(x)) {
                    continue;
                }
                let t = format!("\0read{n}");
                *n += 1;
                let sp = args[j].span;
                let old = std::mem::replace(&mut args[j], Expr { kind: ExprKind::Path(vec![t.clone()]), span: sp });
                hoisted.push(Stmt::Let { name: t, mutable: false, ty: None, value: old, span: sp });
            }
        }
        let k = hoisted.len();
        let at = i.min(b.stmts.len());
        b.stmts.splice(at..at, hoisted);
        i += k + 1;
    }
}

/// `put(xs, j + 1, xs[j])`, also as the first argument of a call
/// (`insert(put(xs, j + 1, xs[j]), j - 1, v)`): an element of the list given
/// first, read by a later argument, is read first into a hidden `let`, so
/// the list is handed over and changed in place instead of copied at every
/// call (a hand-written insertion sort copied its list at every shift).
/// Only `name[i]` with `i` and the arguments between quiet, so what runs
/// before it is unchanged: nothing that can fail or do anything.
fn first_arg_reads(e: &mut Expr, hoisted: &mut Vec<Stmt>, n: &mut usize) {
    fn quiet(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Path(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Field { base, .. } => quiet(base),
            ExprKind::Prim { prim: crate::glyphs::Prim::Len, args } => args.iter().all(quiet),
            ExprKind::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul, lhs, rhs } => quiet(lhs) && quiet(rhs),
            _ => false,
        }
    }
    let ExprKind::Call { args, .. } = &mut e.kind else { return };
    let Some(first) = args.first_mut() else { return };
    if matches!(first.kind, ExprKind::Call { .. }) {
        first_arg_reads(first, hoisted, n);
        return;
    }
    let ExprKind::Path(p) = &first.kind else { return };
    if p.len() != 1 {
        return;
    }
    let name = p[0].clone();
    for j in 1..args.len() {
        let read = match &args[j].kind {
            ExprKind::Index { base, index } => matches!(&base.kind, ExprKind::Path(q) if q.len() == 1 && q[0] == name) && quiet(index),
            _ => false,
        };
        if read {
            let t = format!("\0read{n}");
            *n += 1;
            let sp = args[j].span;
            let old = std::mem::replace(&mut args[j], Expr { kind: ExprKind::Path(vec![t.clone()]), span: sp });
            hoisted.push(Stmt::Let { name: t, mutable: false, ty: None, value: old, span: sp });
        } else if !quiet(&args[j]) {
            return;
        }
    }
}

/// `let f = (a, b) => body` that the rest of its block only calls, `f(x, y)`,
/// becomes a hidden function of the module, `body`'s outer variables passed
/// as extra arguments (as `arms` does): each call is then a direct call of a
/// function specialised on its argument types, not a call of a function
/// value with every argument boxed (`integral` called such a helper 32
/// million times: 24 s, 0.6 s as a named function). Only when that changes
/// nothing: `f` is never used as a value, neither `f` nor what the lambda
/// uses is bound again after it in the block, and nothing it uses is ever
/// reassigned (a lambda sees a variable's value when it is made).
fn lift_let_lambdas(f: &mut FnDecl, counter: &mut usize, out: &mut Vec<FnDecl>) {
    let mut locals: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
    f.body.bound_names(&mut locals);
    let mut changing = Vec::new();
    mutated_names(&f.body, &mut changing);
    let owner = f.name.clone();
    let type_params = f.type_params.clone();
    let mut each = |b: &mut Block| lift_in_block(b, &owner, &type_params, &locals, &changing, counter, out);
    f.body.walk_mut(&mut |e| match &mut e.kind {
        ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } => each(b),
        _ => {}
    });
    each(&mut f.body);
}

/// Names declared `let mut` or assigned anywhere in the block.
fn mutated_names(b: &Block, out: &mut Vec<String>) {
    let mut blocks = vec![b];
    while let Some(b) = blocks.pop() {
        for s in &b.stmts {
            match s {
                Stmt::Let { name, mutable: true, .. } | Stmt::Assign { name, .. } => out.push(name.clone()),
                Stmt::LetElse { els, .. } => blocks.push(els),
                _ => {}
            }
        }
        b.walk(&mut |e| {
            if let ExprKind::Block(inner) | ExprKind::Unsafe(inner) | ExprKind::If { then: inner, .. } = &e.kind {
                for s in &inner.stmts {
                    if let Stmt::Let { name, mutable: true, .. } | Stmt::Assign { name, .. } = s {
                        out.push(name.clone());
                    }
                }
            }
        });
    }
}

fn lift_in_block(b: &mut Block, owner: &str, type_params: &[String], locals: &[String], changing: &[String], counter: &mut usize, out: &mut Vec<FnDecl>) {
    let mut i = 0;
    while i < b.stmts.len() {
        let Stmt::Let { name, mutable: false, ty: None, value, span } = &b.stmts[i] else {
            i += 1;
            continue;
        };
        let ExprKind::Lambda { params, body } = &value.kind else {
            i += 1;
            continue;
        };
        let (name, params, body, span) = (name.clone(), params.clone(), (**body).clone(), *span);
        let body_block = Block { stmts: vec![], tail: Some(Box::new(body.clone())), span };
        // what the lambda uses from outside: its captured variables
        let mut inside = params.clone();
        body_block.bound_names(&mut inside);
        let mut caps: Vec<String> = Vec::new();
        body.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && locals.contains(&p[0])
                && !inside.contains(&p[0])
                && !caps.contains(&p[0])
            {
                caps.push(p[0].clone());
            }
        });
        // the rest of the block: only calls of `name`, nothing bound again
        let rest = Block { stmts: b.stmts[i + 1..].to_vec(), tail: b.tail.clone(), span: b.span };
        let mut again = Vec::new();
        rest.bound_names(&mut again);
        let (mut uses, mut calls) = (0usize, 0usize);
        rest.walk(&mut |x| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] == name => uses += 1,
            ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) && args.len() == params.len() => calls += 1,
            _ => {}
        });
        // an assignment or a `return` inside the lambda: left alone, so its
        // own diagnostics (a captured variable assigned, …) stay as they are
        let mut plain = true;
        body_block.walk(&mut |x| {
            if let ExprKind::Block(inner) | ExprKind::Unsafe(inner) | ExprKind::If { then: inner, .. } = &x.kind
                && inner.stmts.iter().any(|s| matches!(s, Stmt::Assign { .. } | Stmt::Return(..)))
            {
                plain = false;
            }
        });
        let liftable = plain
            && calls > 0
            && uses == calls
            && !again.contains(&name)
            && !changing.contains(&name)
            && caps.iter().all(|c| !again.contains(c) && !changing.contains(c));
        if !liftable {
            i += 1;
            continue;
        }
        *counter += 1;
        let hidden = format!("lambda_{owner}_{counter}");
        let path = |n: &str, span: Span| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
        let mut rewrite = |x: &mut Expr| {
            if let ExprKind::Call { callee, args } = &mut x.kind
                && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name)
            {
                callee.kind = ExprKind::Path(vec![hidden.clone()]);
                for c in &caps {
                    args.push(path(c, x.span));
                }
            }
        };
        let mut tail = b.tail.take();
        let mut later: Vec<Stmt> = b.stmts.drain(i + 1..).collect();
        {
            let mut tmp = Block { stmts: std::mem::take(&mut later), tail: tail.take(), span: b.span };
            tmp.walk_mut(&mut rewrite);
            later = tmp.stmts;
            tail = tmp.tail;
        }
        b.stmts.remove(i);
        b.stmts.extend(later);
        b.tail = tail;
        let mut fparams: Vec<Param> = params.iter().map(|n| Param { name: n.clone(), ty: None, default: None, span }).collect();
        fparams.extend(caps.iter().map(|c| Param { name: c.clone(), ty: None, default: None, span }));
        out.push(FnDecl { is_const: false, name: hidden, type_params: type_params.to_vec(), is_pub: false, params: fparams, ret: None, body: body_block, export_c: false, requires: vec![], ensures: vec![], span });
    }
}

fn lift_fn(f: &mut FnDecl, counter: &mut usize, out: &mut Vec<FnDecl>) -> Result<(), Diag> {
    // every name the function binds: what an `arms` body may capture
    let mut locals: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
    f.body.bound_names(&mut locals);
    let owner = f.name.clone();
    let mut err: Option<Diag> = None;
    f.body.walk_mut(&mut |e| {
        if err.is_some() {
            return;
        }
        let ExprKind::Arms { params, body } = &mut e.kind else { return };
        *counter += 1;
        let name = format!("arms_{owner}_{counter}");
        let pnames: Vec<String> = params.iter().map(|(n, _)| n.clone()).collect();
        // captured: outer locals the body uses that it does not bind itself
        let mut inside = Vec::new();
        body.bound_names(&mut inside);
        let mut caps: Vec<String> = Vec::new();
        body.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && locals.contains(&p[0])
                && !pnames.contains(&p[0])
                && !inside.contains(&p[0])
                && !caps.contains(&p[0])
            {
                caps.push(p[0].clone());
            }
        });
        let path = |n: &str, span: Span| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
        // `arm(a, b)` → `name(a, b, captures…)`
        let mut body = body.clone();
        body.walk_mut(&mut |x| {
            if err.is_some() {
                return;
            }
            if let ExprKind::Call { callee, args } = &mut x.kind
                && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "arm")
            {
                if args.len() != pnames.len() {
                    err = Some(Diag::new(
                        &C::ARG_COUNT,
                        format!("`arm` takes {} argument(s) (one per `arms` parameter), got {}", pnames.len(), args.len()),
                        x.span,
                    ));
                    return;
                }
                callee.kind = ExprKind::Path(vec![name.clone()]);
                for c in &caps {
                    args.push(path(c, x.span));
                }
            }
        });
        let span = e.span;
        let mut fparams: Vec<Param> = pnames.iter().map(|n| Param { name: n.clone(), ty: None, default: None, span }).collect();
        fparams.extend(caps.iter().map(|c| Param { name: c.clone(), ty: None, default: None, span }));
        out.push(FnDecl { is_const: false, name: name.clone(), type_params: f.type_params.clone(), is_pub: false, params: fparams, ret: None, body, export_c: false, requires: vec![], ensures: vec![], span });
        // the `arms` expression itself: the first call
        let mut args: Vec<Expr> = params.iter().map(|(_, x)| x.clone()).collect();
        args.extend(caps.iter().map(|c| path(c, span)));
        e.kind = ExprKind::Call { callee: Box::new(path(&name, span)), args };
    });
    match err {
        Some(d) => Err(d),
        None => Ok(()),
    }
}

// ---- contracts ------------------------------------------------------------------

/// `requires` and `ensures`. With `on` (debug builds and tests), a function
/// with contracts becomes a wrapper: it checks each `requires`, calls the
/// original body (moved to a hidden function `name·body`, so a `return`
/// inside it still passes the checks below), checks each `ensures` with
/// `result` bound to the value, and returns it. A failed check stops the
/// program with the condition, the function and the line. Without `on`
/// (release builds) the contracts are dropped and cost nothing.
pub fn contracts(file: &mut File, src: &str, on: bool) {
    contract_items(&mut file.module.items, src, on);
}

fn contract_items(items: &mut Vec<Item>, src: &str, on: bool) {
    let mut added = Vec::new();
    for item in items.iter_mut() {
        match item {
            Item::Module(m) => contract_items(&mut m.items, src, on),
            Item::Fn(f) if !f.requires.is_empty() || !f.ensures.is_empty() => {
                // (they stay on the declaration, for signatures in hovers and docs)
                let (requires, ensures) = (f.requires.clone(), f.ensures.clone());
                if on {
                    added.push(checked(f, requires, ensures, src));
                }
            }
            _ => {}
        }
    }
    items.extend(added.into_iter().map(Item::Fn));
}

fn checked(f: &mut FnDecl, requires: Vec<Expr>, ensures: Vec<Expr>, src: &str) -> FnDecl {
    let span = f.span;
    let p = |n: &str| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
    let text = |e: &Expr| src.get(e.span.start..e.span.end).unwrap_or("…").split_whitespace().collect::<Vec<_>>().join(" ");
    let fail = |msg: Vec<InterpPart>, at: Span| -> Stmt {
        let call = Expr {
            kind: ExprKind::Call { callee: Box::new(Expr { kind: ExprKind::Path(vec!["contract_failed".into()]), span: at }), args: vec![Expr { kind: ExprKind::Interp(msg), span: at }] },
            span: at,
        };
        Stmt::Expr(call)
    };
    let check = |cond: &Expr, msg: Vec<InterpPart>| -> Stmt {
        let not = Expr { kind: ExprKind::Unary { op: UnOp::Not, expr: Box::new(cond.clone()) }, span: cond.span };
        Stmt::Expr(Expr {
            kind: ExprKind::If { cond: Box::new(not), then: Block { stmts: vec![fail(msg, cond.span)], tail: None, span: cond.span }, els: None },
            span: cond.span,
        })
    };
    let name = f.name.clone();
    let inner = format!("{name}·body");
    let mut stmts = Vec::new();
    for r in &requires {
        stmts.push(check(r, vec![InterpPart::Text(format!("`{name}` requires {} (line {}), and the call broke it", text(r), r.span.line))]));
    }
    let call = Expr { kind: ExprKind::Call { callee: Box::new(p(&inner)), args: f.params.iter().map(|q| p(&q.name)).collect() }, span };
    stmts.push(Stmt::Let { name: "result".into(), mutable: false, ty: f.ret.clone(), value: call, span });
    for e in &ensures {
        stmts.push(check(e, vec![InterpPart::Text(format!("`{name}` ensures {} (line {}), but it returned ", text(e), e.span.line)), InterpPart::Expr(p("result"))]));
    }
    let body = Block { stmts, tail: Some(Box::new(p("result"))), span: f.body.span };
    let original = std::mem::replace(&mut f.body, body);
    FnDecl {
        is_const: false,
        name: inner,
        type_params: f.type_params.clone(),
        is_pub: false,
        params: f.params.iter().map(|q| Param { name: q.name.clone(), ty: q.ty.clone(), default: None, span: q.span }).collect(),
        ret: f.ret.clone(),
        body: original,
        export_c: false,
        requires: vec![],
        ensures: vec![],
        span,
    }
}

// ---- property tests ---------------------------------------------------------

/// The generator and shrinker of a parameter type, or `None` when property
/// tests cannot generate it.
fn prop_kind(t: &Type) -> Option<(&'static str, &'static str)> {
    match t {
        Type::Named(n, _) => match n.as_str() {
            "i64" => Some(("prop_int(k)", "prop_shrink_int")),
            "f64" => Some(("prop_float(k)", "prop_shrink_float")),
            "bool" => Some(("prop_bool(k)", "prop_shrink_bool")),
            "str" => Some(("prop_str(k)", "prop_shrink_str")),
            _ => None,
        },
        Type::Array(el, _) | Type::Sized(el, _, _) => match &**el {
            Type::Named(n, _) => match n.as_str() {
                "i64" => Some(("prop_ints(k)", "prop_shrink_list_int")),
                "f64" => Some(("prop_floats(k)", "prop_shrink_list_float")),
                "bool" => Some(("prop_bools(k)", "prop_shrink_list")),
                "str" => Some(("prop_strs(k)", "prop_shrink_list")),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// `test "name" for x: i64, xs: [i64] { … }`: the body runs for 100
/// generated inputs (seeded from the name, so every run is the same). When
/// one fails, its inputs are shrunk, one parameter at a time, to the
/// smallest that still fails; the body then runs once more out loud, so the
/// failed `expect` shows its sides, and the case is reported.
pub fn properties(file: &mut File) -> Result<(), Diag> {
    prop_items(&mut file.module.items)
}

fn prop_items(items: &mut Vec<Item>) -> Result<(), Diag> {
    let mut added = Vec::new();
    for item in items.iter_mut() {
        match item {
            Item::Module(m) => prop_items(&mut m.items)?,
            Item::Fn(f) if f.name.starts_with("test ") && !f.params.is_empty() => added.extend(property(f)?),
            _ => {}
        }
    }
    items.extend(added);
    Ok(())
}

fn property(f: &mut FnDecl) -> Result<Vec<Item>, Diag> {
    let name = f.name["test ".len()..].to_string();
    let id: String = format!("{:x}", crate::fnv1a(name.as_bytes()));
    let mut kinds = Vec::new();
    for p in &f.params {
        let ty = p.ty.as_ref().expect("property parameters have types");
        let Some(k) = prop_kind(ty) else {
            return Err(Diag::new(&C::UNSUPPORTED_SYNTAX, format!("property tests generate i64, f64, bool, str and lists of them, not `{ty}`"), p.span));
        };
        kinds.push((p.name.clone(), ty.to_string(), k));
    }
    let names: Vec<&str> = kinds.iter().map(|(n, ..)| n.as_str()).collect();
    let typed: Vec<String> = kinds.iter().map(|(n, t, _)| format!("{n}: {t}")).collect();
    let tuple_ty = if kinds.len() == 1 { kinds[0].1.clone() } else { format!("({})", kinds.iter().map(|(_, t, _)| t.clone()).collect::<Vec<_>>().join(", ")) };
    let tuple = |xs: &[String]| if xs.len() == 1 { xs[0].clone() } else { format!("({})", xs.join(", ")) };
    let args = names.join(", ");
    let body_fn = format!("prop_{id}_body");
    let fails_fn = format!("prop_{id}_fails");
    let search_fn = format!("prop_{id}_search");
    let shrink_fn = format!("prop_{id}_shrink");
    let gens: String = kinds.iter().map(|(n, _, (g, _))| format!("    let {n} = {g}\n")).collect();
    // shrinking: the first parameter that has a smaller failing value
    let mut steps = String::new();
    for (i, (n, _, (_, shrink))) in kinds.iter().enumerate() {
        let mut call: Vec<String> = names.iter().map(|x| x.to_string()).collect();
        call[i] = "prop_candidate".into();
        let mut next: Vec<String> = names.iter().map(|x| x.to_string()).collect();
        next[i] = format!("prop_smaller{i}[0]");
        steps += &format!(
            "    let prop_smaller{i} = {shrink}({n}) ⌿ ({shrink}({n}) ¨ (prop_candidate => {fails_fn}({})))\n    if ≢ prop_smaller{i} > 0 {{\n        return {shrink_fn}({}, rounds - 1)\n    }}\n",
            call.join(", "),
            next.join(", ")
        );
    }
    let shown: Vec<String> = kinds.iter().map(|(n, ..)| format!("{n} = {{{n}}}")).collect();
    let unpack = if kinds.len() == 1 { format!("let {} = case", names[0]) } else { format!("let ({}) = case", args) };
    let run_fn = format!("prop_{id}_run");
    let text = format!(
        "module generated\n\n\
fn {fails_fn}({typed}) -> bool {{\n    let before = expect_failures()\n    {body_fn}({args})\n    expect_failures() != before\n}}\n\n\
fn {search_fn}(k: i64) -> Option[{tuple_ty}] {{\n    if k == 100 {{ return None }}\n{gens}    if {fails_fn}({args}) {{ Some({tuple_args}) }} else {{ {search_fn}(k + 1) }}\n}}\n\n\
fn {shrink_fn}({typed}, rounds: i64) -> {tuple_ty} {{\n    if rounds == 0 {{ return {tuple_args} }}\n{steps}    {tuple_args}\n}}\n\n\
fn {run_fn}() {{\n    random::seed({seed})\n    expect_quiet(true)\n    let start = expect_failures()\n    let found = {search_fn}(0)\n    match found {{\n        None => {{\n            expect_forgive(start)\n            expect_quiet(false)\n        }},\n        Some(first) => {{\n            let case = {shrink_fn}({first_args}, 200)\n            {unpack}\n            expect_forgive(start)\n            expect_quiet(false)\n            {body_fn}({args})\n            prop_failed(\"{shown}\", {line})\n        }},\n    }}\n}}\n",
        typed = typed.join(", "),
        tuple_args = tuple(&names.iter().map(|x| x.to_string()).collect::<Vec<_>>()),
        run_fn = run_fn,
        seed = crate::fnv1a(name.as_bytes()) as i64 & 0x7fff_ffff,
        first_args = if kinds.len() == 1 { "first".to_string() } else { (0..kinds.len()).map(|i| format!("first.{i}")).collect::<Vec<_>>().join(", ") },
        shown = shown.join(", "),
        line = f.span.line,
    );
    let generated = crate::parser::parse_file(&text).map_err(|d| Diag::new(&C::UNSUPPORTED_SYNTAX, format!("internal: the property test could not be generated: {}", d.msg), f.span))?;
    // the body becomes a function of the parameters; the test runs the search
    let body = FnDecl {
        is_const: false,
        name: body_fn,
        type_params: vec![],
        is_pub: false,
        params: std::mem::take(&mut f.params),
        ret: None,
        body: std::mem::take(&mut f.body),
        export_c: false,
        requires: vec![],
        ensures: vec![],
        span: f.span,
    };
    let span = f.span;
    let call = Expr { kind: ExprKind::Call { callee: Box::new(Expr { kind: ExprKind::Path(vec![format!("prop_{id}_run")]), span }), args: vec![] }, span };
    f.body = Block { stmts: vec![Stmt::Expr(call)], tail: None, span };
    let mut out = vec![Item::Fn(body)];
    out.extend(generated.module.items);
    Ok(out)
}

// ---- a record update after a tuple chosen by an `if` -------------------------

/// `let (bytes, op) = chunk(p, prev)` (a small helper of this module whose
/// result is a tuple chosen by `if`s) followed by `{ s with out: concat(s.out,
/// bytes), ops: put(s.ops, op, …) }` as the block's result: the helper is
/// inlined and the update moved into each branch, after `let bytes = …`
/// `let op = …` there. Each branch then appends a list of known length (in
/// registers) to the record's own list, changed in place, where the tuple
/// and its list were allocated and freed at every step (a QOI encoder's
/// pixel). The same values in the same order: the arguments, the helper's
/// statements, its branch, then the update.
fn tuple_updates(items: &mut [Item]) {
    let defines_concat = items.iter().any(|it| matches!(it, Item::Fn(f) if matches!(f.name.as_str(), "concat" | "push" | "put")));
    let helpers: Vec<FnDecl> = items.iter().filter_map(|it| if let Item::Fn(f) = it { tuple_helper(f).then(|| f.clone()) } else { None }).collect();
    let mut n = 0usize;
    for it in items.iter_mut() {
        let Item::Fn(f) = it else { continue };
        // innermost first: rewriting a block replaces or moves what it
        // holds (`regroup_concats` moves the arguments of a `concat`, an
        // `if` written there with its blocks), so the blocks inside it must
        // be done by then and never reached again. `walk_mut` calls its
        // function after a node's children, so the order it finds the
        // blocks in is already innermost first; the body itself comes last.
        // (Taken outermost first, a block inside a moved `concat` argument
        // was then read where it had been: freed memory, and a compiler
        // that sometimes stopped asking for terabytes on Windows.)
        let mut blocks: Vec<*mut Block> = Vec::new();
        f.body.walk_mut(&mut |e| match &mut e.kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) => blocks.push(b as *mut Block),
            ExprKind::If { then, .. } => blocks.push(then as *mut Block),
            _ => {}
        });
        blocks.push(&mut f.body as *mut Block);
        for b in blocks {
            // SAFETY: the pointers come from one walk of `f.body`, which
            // nothing else touches meanwhile; each block is still where the
            // walk found it, as only blocks inside it (done before) or
            // blocks not holding it (siblings, or outside it, done after)
            // have been rewritten
            let b = unsafe { &mut *b };
            if !defines_concat {
                regroup_concats(b);
            }
            // (copied only when there is a call to inline: a copy of every
            // block, the body's too, was a twentieth of a debug build)
            let mut c = if tuple_call(b, &helpers).is_some() { Some(b.clone()) } else { None };
            if let Some(mut c) = c.take_if(|c| inline_tuple_call(c, &helpers, &mut n) && sink_tuple(c)) {
                if !defines_concat {
                    regroup_concats_in_tail(&mut c);
                }
                *b = c;
            } else if sink_tuple(b) && !defines_concat {
                regroup_concats_in_tail(b);
            }
        }
    }
}

/// A helper worth inlining: not generic, every parameter plain, a body of at
/// most 200 nodes without `return`, `match`, lambdas or a call of itself,
/// whose result is a tuple chosen by `if`s.
fn tuple_helper(f: &FnDecl) -> bool {
    if !f.type_params.is_empty() || f.export_c || !f.requires.is_empty() || !f.ensures.is_empty() || f.params.iter().any(|p| p.default.is_some()) {
        return false;
    }
    let Some(t) = &f.body.tail else { return false };
    if tuple_arity(t).is_none() {
        return false;
    }
    let mut ok = true;
    let mut size = 0;
    for st in &f.body.stmts {
        if !matches!(st, Stmt::Let { .. } | Stmt::LetTuple { .. }) {
            ok = false;
        }
    }
    f.body.walk(&mut |e| {
        size += 1;
        match &e.kind {
            ExprKind::Match { .. } | ExprKind::Lambda { .. } | ExprKind::Arms { .. } | ExprKind::Named { .. } => ok = false,
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                if b.stmts.iter().any(|st| !matches!(st, Stmt::Let { .. } | Stmt::LetTuple { .. })) {
                    ok = false;
                }
            }
            ExprKind::If { then, .. } => {
                if then.stmts.iter().any(|st| !matches!(st, Stmt::Let { .. } | Stmt::LetTuple { .. })) {
                    ok = false;
                }
            }
            ExprKind::Call { callee, .. } if matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == f.name) => ok = false,
            _ => {}
        }
    });
    ok && size <= 200
}

/// The number of elements of the tuples an expression's branches all end in.
fn tuple_arity(e: &Expr) -> Option<usize> {
    match &e.kind {
        ExprKind::Tuple(xs) => Some(xs.len()),
        ExprKind::Block(b) => tuple_arity(b.tail.as_deref()?),
        ExprKind::If { then, els: Some(els), .. } => {
            let a = tuple_arity(then.tail.as_deref()?)?;
            (tuple_arity(els)? == a).then_some(a)
        }
        _ => None,
    }
}

/// How many tuples an expression's branches end in.
fn tuple_leaves(e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Block(b) => b.tail.as_deref().map_or(0, tuple_leaves),
        ExprKind::If { then, els: Some(els), .. } => then.tail.as_deref().map_or(0, tuple_leaves) + tuple_leaves(els),
        _ => 1,
    }
}

/// A record update of a variable that changes one of its lists in place:
/// `{ s with out: concat(s.out, …) }` (or `push`, `put`).
fn in_place_update(e: &Expr) -> Option<&str> {
    let ExprKind::With { base, fields } = &e.kind else { return None };
    let ExprKind::Path(bp) = &base.kind else { return None };
    if bp.len() != 1 {
        return None;
    }
    let changes = fields.iter().any(|(_, x, _)| {
        let mut x = x;
        loop {
            let ExprKind::Call { callee, args } = &x.kind else { return false };
            if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && matches!(p[0].as_str(), "concat" | "push" | "put")) {
                return false;
            }
            let Some(a) = args.first() else { return false };
            match &a.kind {
                ExprKind::Field { base, .. } => return matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == bp[0]),
                _ => x = a,
            }
        }
    });
    changes.then_some(bp[0].as_str())
}

/// `let (a, b) = helper(x, y)` as the last statement before an in-place
/// update: the helper's body in its place, its parameters and locals renamed
/// (hidden names), the arguments bound first.
/// The helper whose call [`inline_tuple_call`] would inline in `b`, if any
/// (nothing changed: the block is copied only when there is one).
fn tuple_call<'a>(b: &Block, helpers: &'a [FnDecl]) -> Option<&'a FnDecl> {
    if helpers.is_empty() || b.tail.as_deref().and_then(in_place_update).is_none() {
        return None;
    }
    let Some(Stmt::LetTuple { names, value, .. }) = b.stmts.last() else { return None };
    let ExprKind::Call { callee, args } = &value.kind else { return None };
    let ExprKind::Path(p) = &callee.kind else { return None };
    if p.len() != 1 {
        return None;
    }
    let h = helpers.iter().find(|h| h.name == p[0])?;
    if h.params.len() != args.len() || args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. })) {
        return None;
    }
    if tuple_arity(h.body.tail.as_deref().unwrap()) != Some(names.len()) || tuple_leaves(h.body.tail.as_deref().unwrap()) > 6 {
        return None;
    }
    Some(h)
}

fn inline_tuple_call(b: &mut Block, helpers: &[FnDecl], n: &mut usize) -> bool {
    let Some(h) = tuple_call(b, helpers) else { return false };
    *n += 1;
    let k = *n;
    let mut bound: Vec<String> = h.params.iter().map(|p| p.name.clone()).collect();
    h.body.bound_names(&mut bound);
    let rename = |x: &str| format!("\0in{k}_{x}");
    let mut body = h.body.clone();
    rename_block(&mut body, &bound, &rename);
    let Some(Stmt::LetTuple { names, value, span }) = b.stmts.pop() else { unreachable!() };
    let ExprKind::Call { args, .. } = value.kind else { unreachable!() };
    for (prm, a) in h.params.iter().zip(args) {
        b.stmts.push(Stmt::Let { name: rename(&prm.name), mutable: false, ty: prm.ty.clone(), value: a, span });
    }
    b.stmts.extend(body.stmts);
    b.stmts.push(Stmt::LetTuple { names, value: *body.tail.unwrap(), span });
    true
}

/// Every name of `names` bound or used in `b` renamed.
fn rename_block(b: &mut Block, names: &[String], rename: &dyn Fn(&str) -> String) {
    fn stmts(b: &mut Block, names: &[String], rename: &dyn Fn(&str) -> String) {
        for st in &mut b.stmts {
            match st {
                Stmt::Let { name, .. } | Stmt::Assign { name, .. } | Stmt::LetElse { name, .. } if names.contains(name) => *name = rename(name),
                Stmt::LetTuple { names: ns, .. } => {
                    for x in ns.iter_mut() {
                        if names.contains(x) {
                            *x = rename(x);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    stmts(b, names, rename);
    b.walk_mut(&mut |e| match &mut e.kind {
        ExprKind::Path(p) if p.len() == 1 && names.contains(&p[0]) => p[0] = rename(&p[0]),
        ExprKind::Block(x) | ExprKind::Unsafe(x) => stmts(x, names, rename),
        ExprKind::If { then, .. } => stmts(then, names, rename),
        _ => {}
    });
}

/// `let (a, b) = if c { …; (x, y) } else { … }` then `{ s with … }` (an
/// in-place update) as the block's result: each branch ends in `let a = x`
/// `let b = y` and the update. At most 6 branches; no branch binds a name
/// the update reads.
fn sink_tuple(b: &mut Block) -> bool {
    let Some(tail) = b.tail.as_deref() else { return false };
    if in_place_update(tail).is_none() {
        return false;
    }
    let Some(Stmt::LetTuple { names, value, .. }) = b.stmts.last() else { return false };
    if !matches!(value.kind, ExprKind::If { .. }) || tuple_arity(value) != Some(names.len()) || tuple_leaves(value) > 6 {
        return false;
    }
    // the update's names, other than the tuple's, are bound by no branch
    let mut reads = Vec::new();
    tail.walk(&mut |e| {
        if let ExprKind::Path(p) = &e.kind
            && p.len() == 1
            && !names.contains(&p[0])
        {
            reads.push(p[0].clone());
        }
    });
    let mut bound = Vec::new();
    value.walk(&mut |e| match &e.kind {
        ExprKind::Block(x) | ExprKind::Unsafe(x) => x.bound_names(&mut bound),
        ExprKind::If { then, .. } => then.bound_names(&mut bound),
        ExprKind::Lambda { params, .. } => bound.extend(params.iter().cloned()),
        _ => {}
    });
    if bound.iter().any(|x| reads.contains(x) || names.contains(x)) {
        return false;
    }
    let Some(Stmt::LetTuple { names, value, span }) = b.stmts.pop() else { unreachable!() };
    let update = *b.tail.take().unwrap();
    fn place(e: Expr, names: &[String], update: &Expr, span: crate::Span) -> Expr {
        let sp = e.span;
        match e.kind {
            ExprKind::Tuple(xs) => {
                let stmts = names
                    .iter()
                    .zip(xs)
                    .map(|(n, x)| if n == "_" { Stmt::Expr(x) } else { Stmt::Let { name: n.clone(), mutable: false, ty: None, value: x, span } })
                    .collect();
                Expr { kind: ExprKind::Block(Block { stmts, tail: Some(Box::new(update.clone())), span: sp }), span: sp }
            }
            ExprKind::Block(bl) => Expr { kind: ExprKind::Block(place_block(bl, names, update, span)), span: sp },
            ExprKind::If { cond, then, els } => Expr {
                kind: ExprKind::If { cond, then: place_block(then, names, update, span), els: els.map(|x| Box::new(place(*x, names, update, span))) },
                span: sp,
            },
            _ => unreachable!("checked by tuple_arity"),
        }
    }
    fn place_block(mut bl: Block, names: &[String], update: &Expr, span: crate::Span) -> Block {
        let t = *bl.tail.take().unwrap();
        bl.tail = Some(Box::new(place(t, names, update, span)));
        bl
    }
    b.tail = Some(Box::new(place(value, &names, &update, span)));
    true
}

/// `concat(s.out, concat(flush, bytes))` in a record update's fields as
/// `concat(concat(s.out, flush), bytes)`: the same list (concatenation
/// groups either way) with the same values in the same order, but built by
/// growing `s.out` in place rather than by a new list for the inner part.
fn regroup_concats(b: &mut Block) {
    if let Some(t) = b.tail.as_deref_mut() {
        regroup_update(t);
    }
}

fn regroup_concats_in_tail(b: &mut Block) {
    if let Some(t) = b.tail.as_deref_mut() {
        t.walk_mut(&mut |e| regroup_update(e));
    }
}

fn regroup_update(e: &mut Expr) {
    if in_place_update(e).is_none() && !matches!(&e.kind, ExprKind::With { base, .. } if matches!(&base.kind, ExprKind::Path(p) if p.len() == 1)) {
        return;
    }
    let ExprKind::With { base, fields } = &mut e.kind else { return };
    let ExprKind::Path(bp) = &base.kind else { return };
    let s = bp[0].clone();
    let is_concat = |x: &Expr| matches!(&x.kind, ExprKind::Call { callee, args } if args.len() == 2 && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "concat"));
    for (name, x, _) in fields.iter_mut() {
        // concat(s.f, concat(y, z)) → concat(concat(s.f, y), z), repeatedly
        loop {
            if !is_concat(x) {
                break;
            }
            let ExprKind::Call { args, .. } = &x.kind else { unreachable!() };
            let own = matches!(&args[0].kind, ExprKind::Field { base, name: f } if f == name && matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == s))
                || is_concat(&args[0]);
            if !own || !is_concat(&args[1]) {
                break;
            }
            let ExprKind::Call { callee, mut args } = std::mem::replace(&mut x.kind, ExprKind::Bool(false)) else { unreachable!() };
            let inner = args.pop().unwrap();
            let a = args.pop().unwrap();
            let ExprKind::Call { callee: c2, args: mut yz } = inner.kind else { unreachable!() };
            let z = yz.pop().unwrap();
            let y = yz.pop().unwrap();
            let left = Expr { kind: ExprKind::Call { callee: c2, args: vec![a, y] }, span: inner.span };
            x.kind = ExprKind::Call { callee, args: vec![left, z] };
        }
    }
}


/// A function given another function as an argument, which it only calls
/// (`fn run(b: [u8], p: i64, more: fn(i64) -> bool)`, `more(b[q])`), maps
/// with (`xs ¨ more`), or hands on unchanged to itself, and called in this
/// module with a lambda or a function of the module there, or a variable
/// bound once to one (`let f = x => x * k`, never changed, nor what it
/// captures): a copy of it made for that argument, the
/// parameter gone and its calls calling the function directly (a lambda
/// lifted to a hidden function, its captured variables passed as extra
/// arguments). The copy is an ordinary typed function, compiled like any
/// other, where the function value made every call through it a dynamic one
/// (`tokenize`'s scanner: a boxed closure called per character). The
/// original stays for every other call. (Names with `·` cannot be written
/// in a program: `run·spec3`, `run·fn3`; the audit counts `run` as used.)
/// (Calls of a function of another module, and of the standard library's:
/// `mimic_check`'s `specialise_across_modules`, with these same pieces.)
fn specialise_fn_args(items: &mut Vec<Item>, counter: &mut usize) {
    // (rounds: a copy may itself have another such parameter, or call one)
    let mut made = 0usize;
    let mut by_name: Vec<((String, usize, String), String)> = Vec::new();
    {
        let fns: Vec<&FnDecl> = items.iter().filter_map(|it| if let Item::Fn(f) = it { Some(f) } else { None }).collect();
        let names: Vec<String> = fns.iter().map(|f| f.name.clone()).collect();
        let cands: Vec<(String, Vec<usize>, usize)> = fns.iter().map(|g| (g.name.clone(), fn_params_called(g), g.params.len())).filter(|(_, v, _)| !v.is_empty()).collect();
        if !cands.is_empty() {
            let cand = |cp: &[String], n: usize| {
                if cp.len() != 1 {
                    return None;
                }
                cands.iter().find(|(c, _, np)| *c == cp[0] && *np == n).map(|(_, pos, _)| pos.clone())
            };
            let is_fn = |p: &[String]| p.len() == 1 && names.contains(&p[0]);
            for item in items.iter_mut() {
                if let Item::Fn(f) = item {
                    inline_fn_lets(f, &cand, &is_fn);
                }
            }
        }
    }
    for _ in 0..4 {
        let names: Vec<String> = items.iter().filter_map(|it| if let Item::Fn(f) = it { Some(f.name.clone()) } else { None }).collect();
        let cands: Vec<(String, Vec<usize>)> =
            items.iter().filter_map(|it| if let Item::Fn(g) = it { Some((g.name.clone(), fn_params_called(g))) } else { None }).filter(|(_, v)| !v.is_empty()).collect();
        if cands.is_empty() {
            return;
        }
        // (a copy of the functions that may be specialised, as they are
        // before this round: the loop below changes the items; copying every
        // function took most of the time desugaring a large file)
        let fns: Vec<FnDecl> =
            items.iter().filter_map(|it| if let Item::Fn(f) = it && cands.iter().any(|(n, _)| *n == f.name) { Some(f.clone()) } else { None }).collect();
        let mut new_fns: Vec<FnDecl> = Vec::new();
        for item in items.iter_mut() {
            let Item::Fn(f) = item else { continue };
            let mut locals: Vec<String> = f.params.iter().map(|q| q.name.clone()).collect();
            f.body.bound_names(&mut locals);
            let caller_tp = f.type_params.clone();
            f.body.walk_mut(&mut |e| {
                if made >= 64 {
                    return;
                }
                let ExprKind::Call { callee, args } = &mut e.kind else { return };
                let ExprKind::Path(cp) = &callee.kind else { return };
                if cp.len() != 1 || locals.contains(&cp[0]) || args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. })) {
                    return;
                }
                let Some((gname, pos)) = cands.iter().find(|(n, _)| *n == cp[0]) else { return };
                let Some(g) = fns.iter().find(|f| f.name == *gname) else { return };
                if args.len() != g.params.len() {
                    return;
                }
                let mut g_locals: Vec<String> = g.params.iter().map(|q| q.name.clone()).collect();
                g.body.bound_names(&mut g_locals);
                for &i in pos {
                    // what is passed: a function of this module, or a lambda
                    // (a variable bound to one: see inline_fn_lets)
                    let src: Expr = args[i].clone();
                    let (target, caps): (Option<String>, Vec<String>) = match &src.kind {
                        ExprKind::Path(hp) if hp.len() == 1 && names.contains(&hp[0]) && !locals.contains(&hp[0]) && !g_locals.contains(&hp[0]) => (Some(hp[0].clone()), vec![]),
                        ExprKind::Lambda { params, body } => match lambda_captures(params, body, src.span, &locals) {
                            Some(caps) => (None, caps),
                            None => continue,
                        },
                        _ => continue,
                    };
                    let span = args[i].span;
                    let path = |n: &str| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
                    let key = target.as_ref().map(|h| (gname.clone(), i, h.clone()));
                    let copy_name = match key.as_ref().and_then(|k| by_name.iter().find(|(kk, _)| kk == k)) {
                        Some((_, n)) => n.clone(),
                        None => {
                            *counter += 1;
                            made += 1;
                            let copy_name = format!("{gname}·spec{counter}");
                            let cap_params: Vec<String> = (0..caps.len()).map(|k| format!("fncap·{counter}·{k}")).collect();
                            // the function called in place of the parameter
                            let called = match &target {
                                Some(h) => h.clone(),
                                None => {
                                    let ExprKind::Lambda { params, body } = &src.kind else { unreachable!() };
                                    let lifted = format!("{gname}·fn{counter}·{}", g.params[i].name);
                                    new_fns.push(lift_arg_lambda(g, i, &lifted, params, body, &caps, caller_tp.clone(), src.span, |_| true));
                                    lifted
                                }
                            };
                            new_fns.push(fn_arg_copy(g, i, &copy_name, vec![called], &cap_params, &format!("fnarg·{counter}"), span));
                            if let Some(k) = key {
                                by_name.push((k, copy_name.clone()));
                            }
                            copy_name
                        }
                    };
                    callee.kind = ExprKind::Path(vec![copy_name]);
                    args.remove(i);
                    args.extend(caps.iter().map(|c| path(c)));
                    return;
                }
            });
        }
        if new_fns.is_empty() {
            return;
        }
        items.extend(new_fns.into_iter().map(Item::Fn));
    }
}

/// What a lambda given as an argument captures: the caller's `locals` it
/// reads, in order of first reading; `None` when it cannot become a
/// function of its own (it assigns or returns inside a block).
pub fn lambda_captures(params: &[String], body: &Expr, span: crate::Span, locals: &[String]) -> Option<Vec<String>> {
    let body_block = Block { stmts: vec![], tail: Some(Box::new(body.clone())), span };
    let mut inside = params.to_vec();
    body_block.bound_names(&mut inside);
    let mut plain = true;
    body_block.walk(&mut |x| {
        if let ExprKind::Block(inner) | ExprKind::Unsafe(inner) | ExprKind::If { then: inner, .. } = &x.kind
            && inner.stmts.iter().any(|s| matches!(s, Stmt::Assign { .. } | Stmt::Return(..)))
        {
            plain = false;
        }
    });
    if !plain {
        return None;
    }
    let mut caps: Vec<String> = Vec::new();
    body.walk(&mut |x| {
        if let ExprKind::Path(p) = &x.kind
            && p.len() == 1
            && locals.contains(&p[0])
            && !inside.contains(&p[0])
            && !caps.contains(&p[0])
        {
            caps.push(p[0].clone());
        }
    });
    Some(caps)
}

/// The hidden function a lambda given to `g`'s parameter `i` becomes:
/// its parameters, then its captured variables. Named for the parameter
/// (`apply·fn3·f`, for messages) and typed as that parameter declares,
/// when it says so without `g`'s own type parameters and `typable` takes
/// each type named in it, so a lambda giving another type is reported
/// where it is written.
#[allow(clippy::too_many_arguments)]
pub fn lift_arg_lambda(g: &FnDecl, i: usize, name: &str, params: &[String], body: &Expr, caps: &[String], type_params: Vec<String>, span: crate::Span, typable: impl Fn(&Type) -> bool) -> FnDecl {
    let (ptys, rty) = match &g.params[i].ty {
        Some(t @ Type::Fn(ps, r, _)) if ps.len() == params.len() && !mentions_any(t, &g.type_params) && typable(t) => (ps.iter().cloned().map(Some).collect(), r.as_deref().cloned()),
        _ => (vec![None; params.len()], None),
    };
    let mut fparams: Vec<Param> = params.iter().zip(ptys).map(|(n, ty)| Param { name: n.clone(), ty, default: None, span }).collect();
    fparams.extend(caps.iter().map(|c| Param { name: c.clone(), ty: None, default: None, span }));
    let body_block = Block { stmts: vec![], tail: Some(Box::new(body.clone())), span };
    FnDecl { is_const: false, name: name.to_string(), type_params, is_pub: false, params: fparams, ret: rty, body: body_block, export_c: false, requires: vec![], ensures: vec![], span }
}

/// `g`'s copy for its parameter `i`: the parameter gone, the captured
/// values `cap_params` added at the end, and the parameter's uses calling
/// `called` (a path, as seen from `g`'s module) with them: `f(x)` →
/// `called(x, caps…)`, `xs ¨ f` → `xs ¨ (fresh => called(fresh, caps…))`
/// (a lambda even without captures: its call is typed by the elements,
/// where a function passed as a value would not be), and `g(…, f, …)`
/// handed on to itself → the copy.
pub fn fn_arg_copy(g: &FnDecl, i: usize, copy_name: &str, called: Vec<String>, cap_params: &[String], fresh: &str, span: crate::Span) -> FnDecl {
    let path = |n: &str| Expr { kind: ExprKind::Path(vec![n.to_string()]), span };
    let m = g.params[i].name.clone();
    let mut copy = g.clone();
    copy.name = copy_name.to_string();
    copy.is_pub = false;
    copy.params.remove(i);
    copy.params.extend(cap_params.iter().map(|c| Param { name: c.clone(), ty: None, default: None, span }));
    let cap_args: Vec<Expr> = cap_params.iter().map(|c| path(c)).collect();
    let (gn, nparams) = (g.name.clone(), g.params.len());
    copy.body.walk_mut(&mut |x| {
        if let ExprKind::Prim { prim: crate::glyphs::Prim::Each, args } = &mut x.kind
            && args.len() == 2
            && matches!(&args[1].kind, ExprKind::Path(p) if p.len() == 1 && p[0] == m)
        {
            let sp = args[1].span;
            let mut cargs = vec![path(fresh)];
            cargs.extend(cap_args.iter().cloned());
            let call = Expr { kind: ExprKind::Call { callee: Box::new(Expr { kind: ExprKind::Path(called.clone()), span: sp }), args: cargs }, span: sp };
            args[1] = Expr { kind: ExprKind::Lambda { params: vec![fresh.to_string()], body: Box::new(call) }, span: sp };
            return;
        }
        let ExprKind::Call { callee, args } = &mut x.kind else { return };
        let ExprKind::Path(cp) = &callee.kind else { return };
        if cp.len() != 1 {
            return;
        }
        if cp[0] == m {
            callee.kind = ExprKind::Path(called.clone());
            args.extend(cap_args.iter().cloned());
        } else if cp[0] == gn && args.len() == nparams && matches!(&args[i].kind, ExprKind::Path(p) if p.len() == 1 && p[0] == m) {
            callee.kind = ExprKind::Path(vec![copy_name.to_string()]);
            args.remove(i);
            args.extend(cap_args.iter().cloned());
        }
    });
    copy
}

/// `let g = x => x * k` (or `let g = sq`, a function) read once, later in
/// its own block, as the function argument of a call [`specialise_fn_args`]
/// rewrites (`apply(xs, g)`): the lambda (or the function) written at the
/// call instead and the `let` gone, so the call is rewritten as for a
/// lambda written there. Only when that changes nothing: the name is no
/// function (that is an error the checker reports), bound nowhere else in
/// the function and never assigned, and what the lambda captures neither
/// (a lambda sees its captures' values when it is made). A use anywhere
/// else (outside the block, a second one) leaves the `let` as it is, for
/// the checker to see. `cand(callee, args)`: the positions a call's
/// function is copied for; `is_fn(path)`: whether a path names a function.
pub fn inline_fn_lets(f: &mut FnDecl, cand: &dyn Fn(&[String], usize) -> Option<Vec<usize>>, is_fn: &dyn Fn(&[String]) -> bool) {
    let mut locals: Vec<String> = f.params.iter().map(|q| q.name.clone()).collect();
    f.body.bound_names(&mut locals);
    let mut changing = Vec::new();
    mutated_names(&f.body, &mut changing);
    let once = |n: &str| locals.iter().filter(|m| *m == n).count() == 1 && !changing.iter().any(|m| m == n);
    let fits = |n: &str, v: &Expr| {
        if is_fn(&[n.to_string()]) || !once(n) {
            return false;
        }
        match &v.kind {
            ExprKind::Path(p) => !(p.len() == 1 && locals.contains(&p[0])) && is_fn(p),
            ExprKind::Lambda { params, body } => {
                let mut ok = !params.iter().any(|q| q == n);
                body.walk(&mut |x| {
                    if let ExprKind::Path(p) = &x.kind
                        && p.len() == 1
                        && locals.contains(&p[0])
                        && !params.contains(&p[0])
                        && !once(&p[0])
                    {
                        ok = false;
                    }
                });
                ok
            }
            _ => false,
        }
    };
    // (the call `c(…, n, …)` of a function rewritten for its argument there)
    let passes = |x: &Expr, n: &str| {
        let ExprKind::Call { callee, args } = &x.kind else { return None };
        let ExprKind::Path(cp) = &callee.kind else { return None };
        if (cp.len() == 1 && locals.contains(&cp[0])) || args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. })) {
            return None;
        }
        let pos = cand(cp, args.len())?;
        pos.iter().copied().find(|&k| matches!(&args[k].kind, ExprKind::Path(p) if p.len() == 1 && p[0] == n))
    };
    blocks_mut(&mut f.body, &mut |b| {
        let mut i = 0;
        while i < b.stmts.len() {
            let Stmt::Let { name, mutable: false, ty: None, value, .. } = &b.stmts[i] else {
                i += 1;
                continue;
            };
            if !fits(name, value) {
                i += 1;
                continue;
            }
            let (name, value) = (name.clone(), value.clone());
            let mut rest = Block { stmts: b.stmts[i + 1..].to_vec(), tail: b.tail.clone(), span: b.span };
            let (mut reads, mut calls) = (0usize, 0usize);
            rest.walk(&mut |x| {
                if matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) {
                    reads += 1;
                }
                if passes(x, &name).is_some() {
                    calls += 1;
                }
            });
            if reads != 1 || calls != 1 {
                i += 1;
                continue;
            }
            rest.walk_mut(&mut |x| {
                if let Some(k) = passes(x, &name)
                    && let ExprKind::Call { args, .. } = &mut x.kind
                {
                    args[k] = value.clone();
                }
            });
            b.stmts.truncate(i);
            b.stmts.extend(rest.stmts);
            b.tail = rest.tail;
        }
    });
}

/// Whether type `t` names any of `names` (a function's type parameters).
fn mentions_any(t: &Type, names: &[String]) -> bool {
    match t {
        Type::Named(n, _) => names.contains(n),
        Type::App(n, ts, _) => names.contains(n) || ts.iter().any(|x| mentions_any(x, names)),
        Type::Array(x, _) | Type::Sized(x, _, _) | Type::Shaped(x, _, _) | Type::Ptr(x, _) => mentions_any(x, names),
        Type::Map(a, b, _) => mentions_any(a, names) || mentions_any(b, names),
        Type::Tuple(ts, _) => ts.iter().any(|x| mentions_any(x, names)),
        Type::Fn(ps, r, _) => ps.iter().any(|x| mentions_any(x, names)) || r.as_deref().is_some_and(|x| mentions_any(x, names)),
    }
}

/// The parameters of `g` (by position) it only calls, or hands on unchanged
/// in the same place to itself: never bound again, never stored, returned
/// or given elsewhere, no default, not a constant or an exported function.
pub fn fn_params_called(g: &FnDecl) -> Vec<usize> {
    if g.is_const || g.export_c || !g.requires.is_empty() || !g.ensures.is_empty() {
        return vec![];
    }
    let mut bound = Vec::new();
    g.body.bound_names(&mut bound);
    let mut out = Vec::new();
    for (i, q) in g.params.iter().enumerate() {
        if q.default.is_some() || bound.contains(&q.name) {
            continue;
        }
        let m = &q.name;
        let is_m = |e: &Expr| matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == *m);
        let (mut all, mut called, mut passed) = (0usize, 0usize, 0usize);
        g.body.walk(&mut |x| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] == *m => all += 1,
            ExprKind::Prim { prim: crate::glyphs::Prim::Each, args } if args.len() == 2 && is_m(&args[1]) => called += 1,
            ExprKind::Call { callee, args } => {
                if is_m(callee) {
                    called += 1;
                }
                if matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == g.name) && args.len() == g.params.len() && is_m(&args[i]) {
                    passed += 1;
                }
            }
            _ => {}
        });
        if called > 0 && all == called + passed {
            out.push(i);
        }
    }
    out
}

// ---- texts built from a list of pieces -------------------------------------

/// A list of texts only pushed onto and then joined with `""` is one text
/// appended to: in a private function whose parameter `acc: [str]`
///
/// - is handed to the function itself as `push(acc, e)` (`push(push(acc,
///   a), b)` too, or `acc` as it is),
/// - is joined, `join(acc, "")` (`acc ▷ join("")`), or is the function's
///   result where every call from outside is joined that way,
/// - and is given `[]` by every call from outside,
///
/// `acc` becomes a `str`: `push(acc, e)` is `acc + e` (appended in place
/// where nothing else holds it), the join is `acc` itself and `[]` is `""`.
/// (`random_word`'s letters and `build`'s pieces in `textstats`, and the 10
/// million one-letter texts `caesar` pushes and then joins, were each a
/// list of references, each piece held and released, then copied once
/// more by the join.)
pub fn text_builders(file: &mut File) {
    let mut names: Vec<String> = Vec::new();
    collect_fn_names(&file.module.items, &mut names);
    // (a name defined twice anywhere, in two modules: left as it is)
    let mut seen = std::collections::HashMap::new();
    for n in &names {
        *seen.entry(n.clone()).or_insert(0usize) += 1;
    }
    let mut plans: Vec<(String, usize, bool)> = Vec::new();
    find_builders(&file.module.items, &seen, &mut plans, file);
    for (name, p, joined_outside) in plans {
        rewrite_builder(&mut file.module.items, &name, p, joined_outside);
    }
}

fn collect_fn_names(items: &[Item], out: &mut Vec<String>) {
    for item in items {
        match item {
            Item::Module(m) => collect_fn_names(&m.items, out),
            Item::Fn(f) => out.push(f.name.clone()),
            _ => {}
        }
    }
}

fn is_name(e: &Expr, n: &str) -> bool {
    matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == n)
}

fn is_callee(e: &Expr, n: &str) -> bool {
    matches!(&e.kind, ExprKind::Call { callee, .. } if is_name(callee, n))
}

fn is_str_list(t: &Option<Type>) -> bool {
    matches!(t, Some(Type::Array(inner, _)) if matches!(&**inner, Type::Named(n, _) if n == "str"))
}

fn is_empty_text(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Str(s) if s.is_empty())
}

/// `join(x, "")`: its `x`
fn joined(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Call { callee, args } if is_name(callee, "join") && args.len() == 2 && is_empty_text(&args[1]) => Some(&args[0]),
        _ => None,
    }
}

/// `push(…push(acc, a)…, b)` with `acc` the root and the pieces not reading
/// it: how many pushes (0 for `acc` itself)
fn push_chain(e: &Expr, acc: &str) -> Option<usize> {
    if is_name(e, acc) {
        return Some(0);
    }
    match &e.kind {
        ExprKind::Call { callee, args } if is_name(callee, "push") && args.len() == 2 && !mentions_name(&args[1], acc) => push_chain(&args[0], acc).map(|k| k + 1),
        _ => None,
    }
}

fn mentions_name(e: &Expr, n: &str) -> bool {
    let mut found = false;
    e.walk(&mut |x| {
        if is_name(x, n) {
            found = true;
        }
    });
    found
}

/// The expressions a block gives as its value, through `if`, `match` and
/// blocks (`None`: a `return` or a block without a value, not followed)
fn tails<'a>(b: &'a Block, out: &mut Vec<&'a Expr>) -> bool {
    if b.stmts.iter().any(|s| matches!(s, Stmt::Return(..))) {
        return false;
    }
    let Some(t) = b.tail.as_deref() else { return false };
    tails_expr(t, out)
}

fn tails_expr<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) -> bool {
    match &e.kind {
        ExprKind::If { then, els: Some(els), .. } => tails(then, out) && tails_expr(els, out),
        ExprKind::Block(b) => tails(b, out),
        ExprKind::Match { arms, .. } => arms.iter().all(|a| tails_expr(&a.body, out)),
        _ => {
            out.push(e);
            true
        }
    }
}

fn find_builders(items: &[Item], seen: &std::collections::HashMap<String, usize>, plans: &mut Vec<(String, usize, bool)>, file: &File) {
    for item in items {
        match item {
            Item::Module(m) => find_builders(&m.items, seen, plans, file),
            Item::Fn(f) => {
                if f.is_pub || f.export_c || !f.type_params.is_empty() || seen.get(&f.name).copied().unwrap_or(0) != 1 || !f.requires.is_empty() || !f.ensures.is_empty() {
                    continue;
                }
                for (p, prm) in f.params.iter().enumerate() {
                    if !is_str_list(&prm.ty) || prm.default.is_some() {
                        continue;
                    }
                    if let Some(outside) = builder_param(f, p, &prm.name, file) {
                        plans.push((f.name.clone(), p, outside));
                        break;
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether parameter `p` (`acc`) of `f` is a text builder (see
/// text_builders); `Some(true)` when it is `f`'s result, joined by every
/// caller outside.
fn builder_param(f: &FnDecl, p: usize, acc: &str, file: &File) -> Option<bool> {
    let mut bound = Vec::new();
    f.body.bound_names(&mut bound);
    if bound.iter().any(|b| b == acc) || f.params.iter().filter(|q| q.name == acc).count() != 1 {
        return None;
    }
    // every use of `acc` accounted for
    let mut uses = 0usize;
    let mut accounted = 0usize;
    let mut bad = false;
    let mut self_calls = Vec::new();
    f.body.walk(&mut |e| {
        if is_name(e, acc) {
            uses += 1;
        }
        if let ExprKind::Call { callee, args } = &e.kind
            && is_name(callee, &f.name)
        {
            self_calls.push(e as *const Expr);
            match args.get(p).and_then(|a| push_chain(a, acc)) {
                Some(_) => accounted += 1,
                None => bad = true,
            }
        }
        if let Some(x) = joined(e)
            && is_name(x, acc)
        {
            accounted += 1;
        }
    });
    if bad {
        return None;
    }
    // the result: `acc` in some tail, then every tail is `acc` or a call of
    // `f` itself, and every call of `f` inside is such a tail
    let mut ts = Vec::new();
    let whole = tails(&f.body, &mut ts);
    let returned = ts.iter().filter(|t| is_name(t, acc)).count();
    let outside_joined = returned > 0;
    if outside_joined {
        if !whole || !is_str_list(&f.ret) {
            return None;
        }
        let tail_calls = ts.iter().filter(|t| is_callee(t, &f.name)).count();
        if returned + tail_calls != ts.len() || tail_calls != self_calls.len() {
            return None;
        }
        accounted += returned;
    }
    if uses != accounted {
        return None;
    }
    // the calls from outside: `[]` for `acc` (and joined, when it is the
    // result), and no other mention of `f` anywhere
    let mut mentions = 0usize;
    let mut good = 0usize;
    let mut visit = |e: &Expr| {
        mentions += count_name_shallow(e, &f.name);
        let call = if outside_joined { joined(e) } else { Some(e) };
        if let Some(c) = call
            && let ExprKind::Call { callee, args } = &c.kind
            && is_name(callee, &f.name)
            && args.len() == f.params.len()
            && matches!(&args[p].kind, ExprKind::Array(xs) if xs.is_empty())
        {
            good += 1;
        }
    };
    walk_items(&file.module.items, &f.name, &mut visit);
    (mentions == good && good > 0).then_some(outside_joined)
}

/// 1 when `e` is a path naming `n` (each node counted once by the walk)
fn count_name_shallow(e: &Expr, n: &str) -> usize {
    usize::from(matches!(&e.kind, ExprKind::Path(p) if p.last().is_some_and(|l| l == n)))
}

/// Every expression of every function in the file (the function `skip`'s
/// own body too: its calls of itself are counted apart)
fn walk_items(items: &[Item], skip: &str, f: &mut dyn FnMut(&Expr)) {
    for item in items {
        match item {
            Item::Module(m) => walk_items(&m.items, skip, f),
            Item::Fn(g) => {
                // (its own body left out: only the calls from outside)
                if g.name != skip {
                    g.body.walk(f);
                }
                for e in g.requires.iter().chain(&g.ensures) {
                    e.walk(f);
                }
                for q in &g.params {
                    if let Some(d) = &q.default {
                        d.walk(f);
                    }
                }
            }
            _ => {}
        }
    }
}

fn rewrite_builder(items: &mut [Item], name: &str, p: usize, outside_joined: bool) {
    for item in items.iter_mut() {
        match item {
            Item::Module(m) => rewrite_builder(&mut m.items, name, p, outside_joined),
            Item::Fn(f) => {
                if f.name == name {
                    let acc = f.params[p].name.clone();
                    let span = f.params[p].span;
                    f.params[p].ty = Some(Type::Named("str".into(), span));
                    if outside_joined {
                        let rs = match &f.ret {
                            Some(Type::Array(_, s)) => *s,
                            _ => span,
                        };
                        f.ret = Some(Type::Named("str".into(), rs));
                    }
                    f.body.walk_mut(&mut |e| {
                        // (bottom-up: an inner push already a `+`)
                        let rooted = |x: &Expr| {
                            let mut x = x;
                            loop {
                                match &x.kind {
                                    ExprKind::Path(q) if q.len() == 1 && q[0] == acc => return true,
                                    ExprKind::Binary { op: BinOp::Add, lhs, .. } => x = lhs,
                                    _ => return false,
                                }
                            }
                        };
                        let new = match &e.kind {
                            ExprKind::Call { callee, args } if is_name(callee, "push") && args.len() == 2 && rooted(&args[0]) => {
                                Some(ExprKind::Binary { op: BinOp::Add, lhs: Box::new(args[0].clone()), rhs: Box::new(args[1].clone()) })
                            }
                            _ => match joined(e) {
                                Some(x) if is_name(x, &acc) => Some(x.kind.clone()),
                                _ => None,
                            },
                        };
                        if let Some(k) = new {
                            e.kind = k;
                        }
                    });
                } else {
                    rewrite_calls(&mut f.body, name, p, outside_joined);
                }
            }
            _ => {}
        }
    }
}

/// The calls from outside: `[]` → `""`, and `join(f(…), "")` → `f(…)`
fn rewrite_calls(b: &mut Block, name: &str, p: usize, outside_joined: bool) {
    b.walk_mut(&mut |e| {
        if let ExprKind::Call { callee, args } = &mut e.kind
            && is_name(callee, name)
            && let Some(a) = args.get_mut(p)
            && matches!(&a.kind, ExprKind::Array(xs) if xs.is_empty())
        {
            a.kind = ExprKind::Str(String::new());
        }
        if outside_joined
            && let Some(x) = joined(e)
            && is_callee(x, name)
        {
            e.kind = x.kind.clone();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `concat(s.out, concat(y, z))` left anywhere in `e` (one `regroup_update` missed).
    fn nested_concat_left(e: &Expr) -> bool {
        let is_concat = |x: &Expr| matches!(&x.kind, ExprKind::Call { callee, args } if args.len() == 2 && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "concat"));
        let mut left = false;
        e.walk(&mut |x| {
            if let ExprKind::With { fields, .. } = &x.kind {
                for (_, v, _) in fields {
                    if let ExprKind::Call { args, .. } = &v.kind
                        && is_concat(v)
                        && matches!(args[0].kind, ExprKind::Field { .. })
                        && is_concat(&args[1])
                    {
                        left = true;
                    }
                }
            }
        });
        left
    }

    /// A block whose update moves an `if` (an argument of its `concat`),
    /// inside a block of its own: the `if`'s blocks are rewritten before
    /// they move, never where they were (freed memory). (Only the syntax
    /// matters here: the `if`'s branch updates a record of its own so that
    /// its rewrite can be seen.)
    #[test]
    fn blocks_inside_a_moved_concat_are_rewritten_first() {
        let src = "module main
type St = { i: i64, out: [i64] }
fn f(s: St, c: bool, d: bool) -> St {
    if d {
        s
    } else {
        { s with out: concat(s.out, concat(if c { { s with out: concat(s.out, concat([1], [2])) } } else { s }, [3])) }
    }
}
";
        let mut file = crate::parser::parse_file(src).unwrap();
        lift_arms(&mut file).unwrap();
        let f = file.module.items.iter().find_map(|it| if let Item::Fn(f) = it { (f.name == "f").then_some(f) } else { None }).unwrap();
        let body = Expr { kind: ExprKind::Block(f.body.clone()), span: f.body.span };
        assert!(!nested_concat_left(&body), "{body:?}");
    }
}

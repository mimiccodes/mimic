//! Runs, windows, neighbourhoods and grouped reductions of the array core
//! (0.4.5), after their types are known: `⍷` (occurs), `↕` (sliding), `⌺`
//! (stencil), `⌸` followed by a reduction, `⍸ … ↑ k` (the first matches,
//! stopping early), `∊` against a range or a literal set, and slices,
//! `xs[a ‥ b]`.
//!
//! Each is written out as the loop a programmer would write by hand, so
//! fusion, ownership and code generation see forms they already know:
//!
//! * `img ⌺ (3, nb => …)` is a map over the pixels whose neighbourhood is a
//!   literal list of the nine reads (each clamped to the edge), bound to
//!   `nb`: a list of a length the compiler knows, kept in registers, and
//!   a reduction over it fuses into the pixel's loop.
//! * `xs ↕ n ¨ (w => …)` is a map over the window starts, the window a
//!   literal list of reads (or `⍳ n` of them), never made as a list of
//!   lists; `xs ↕ n` alone makes them.
//! * `pat ⍷ xs` is a map comparing each start up to the first difference;
//!   `⍸ (pat ⍷ xs) ↑ k` (and `⍸ (xs ¨ f) ↑ k`, `⍸ (⍳ n ¨ f) ↑ k`) is a
//!   loop of rounds, each four times as long as the last, whose test is a
//!   map split among the cores; it stops after the round that finds `k`.
//! * `keys ⌸ values ▷ +/` (`⌈/ ⌊/ ×/`) is the runtime's `group_reduce`:
//!   a table per part of the lists, each made on its own core, merged in
//!   order at the end; `keys ⌸ 1 ▷ +/` counts.
//! * `xs[a ‥ b]` is a map reading `xs` at an offset, so what reads the
//!   slice reads `xs` itself (a sum of a slice copies nothing); a text's
//!   is `slice`.
//! * `x ∊ lo ‥ hi` is two comparisons and `x ∊ [a b c]` (numbers or
//!   characters written in the program) one comparison each, which LLVM
//!   turns into a bit test or a small table.
//!
//! Called by [`crate::glyphs::lower`] for every expression, its children
//! first: a child glyph is already a call when its parent is seen.

use crate::types::{El, Ty};
use mimic_syntax::Span;
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;

/// The longest neighbourhood or window written out read by read (as long
/// as a list whose length types carry, so it stays in registers).
const UNROLL: i64 = crate::types::MAX_FIXED as i64;

thread_local! {
    /// Names of the values a rewrite binds, unique per rewrite (`__s7`), so a
    /// glyph inside another's function does not see the outer one's.
    /// Counted within each function (restart_names), on the thread
    /// rewriting it: a function's names never depend on the threads or on
    /// the other functions, so its code is the same from one build to the
    /// next (machine code is cached by a hash of it, debug builds).
    static FRESH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The names of the values rewrites bind counted from 0 again: called
/// before each function is rewritten.
pub(crate) fn restart_names() {
    FRESH.with(|f| f.set(0));
}

fn path(name: &str, span: Span) -> Expr {
    Expr { kind: ExprKind::Path(vec![name.to_string()]), span }
}

fn call(name: &str, args: Vec<Expr>, span: Span) -> ExprKind {
    ExprKind::Call { callee: Box::new(path(name, span)), args }
}

fn int_lit(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Int(k) => Some(*k),
        ExprKind::Unary { op: UnOp::Neg, expr } => int_lit(expr).map(|k| -k),
        _ => None,
    }
}

/// `src` parsed, every span set to `span`, and each `__a0`, `__a1`, … put
/// back as the expression given for it (each written once in `src`).
/// `$` in `src` stands for this rewrite's suffix.
fn template(src: &str, args: Vec<Expr>, span: Span) -> Expr {
    let n = FRESH.with(|f| f.replace(f.get() + 1));
    let src = src.replace('$', &n.to_string());
    let mut e = mimic_syntax::parser::parse_expr(&src).unwrap_or_else(|d| panic!("glyph template {src}: {}", d.msg));
    // (a block of nothing but its value is that value)
    if let ExprKind::Block(b) = &mut e.kind
        && b.stmts.is_empty()
        && let Some(t) = b.tail.take()
    {
        e = *t;
    }
    let mut args: Vec<Option<Expr>> = args.into_iter().map(Some).collect();
    e.walk_mut(&mut |x| {
        x.span = span;
        if let ExprKind::Path(p) = &x.kind
            && let [name] = p.as_slice()
            && let Some(k) = name.strip_prefix("__a").and_then(|k| k.parse::<usize>().ok())
            && let Some(a) = args.get_mut(k).and_then(Option::take)
        {
            *x = a;
        }
    });
    e
}

/// `f` applied to `x`: a one-parameter lambda as `{ let p = x; body }`
/// (what its body reads becomes a lazy, fused list), anything else a call.
fn apply(f: Expr, x: Expr, span: Span) -> Expr {
    match f.kind {
        ExprKind::Lambda { mut params, body } if params.len() == 1 => {
            let name = params.pop().unwrap();
            let stmt = Stmt::Let { name, mutable: false, ty: None, value: x, span };
            Expr { kind: ExprKind::Block(Block { stmts: vec![stmt], tail: Some(body), span }), span }
        }
        kind => Expr { kind: ExprKind::Call { callee: Box::new(Expr { kind, span: f.span }), args: vec![x] }, span },
    }
}

/// Rewrite `e` if it is one of this module's forms; `false` leaves it to
/// [`crate::glyphs`].
pub(crate) fn expr(e: &mut Expr, ty: &dyn Fn(&Expr) -> Ty) -> bool {
    let span = e.span;
    // `xs[a ‥ b]` on a list, and on a text (`slice`: a text)
    if let ExprKind::Index { base, index } = &e.kind
        && matches!(&index.kind, ExprKind::Prim { prim: Prim::Range, args } if args.len() == 2)
        && matches!(ty(base), Ty::Arr(..))
        // (of lists of kinds stored differently in different
        // specialisations: the generic selection, `crate::glyphs`)
        && !matches!(ty(base), Ty::Arr(crate::types::El::Dyn, _))
    {
        let text = is_text(ty(base));
        // (of bytes: bytes, copied at once, or read in place by the IR when
        // only measured and indexed)
        let bytes = matches!(ty(base), Ty::Arr(crate::types::El::U8, _));
        let ExprKind::Index { base, index } = std::mem::replace(&mut e.kind, ExprKind::Int(0)) else { unreachable!() };
        let ExprKind::Prim { args, .. } = index.kind else { unreachable!() };
        let [lo, hi] = take2_vec(args);
        *e = if text {
            Expr { kind: call("__glyph_text_slice", vec![*base, lo, hi], span), span }
        } else if bytes {
            Expr { kind: call("__bytes_slice", vec![*base, lo, hi], span), span }
        } else {
            slice(*base, lo, hi, span)
        };
        return true;
    }
    let ExprKind::Prim { prim, args } = &mut e.kind else { return false };
    let new = match *prim {
        Prim::Find if args.len() == 2 => {
            let [pat, xs] = take2(args);
            Expr { kind: call("__glyph_occurs", vec![pat, xs], span), span }
        }
        Prim::Windows if args.len() == 2 => {
            let f = if is_text(ty(&args[0])) { "__glyph_windows_text" } else { "__glyph_windows" };
            let [xs, n] = take2(args);
            Expr { kind: call(f, vec![xs, n], span), span }
        }
        Prim::Stencil if args.len() == 2 => {
            let rows = matches!(ty(&args[0]), Ty::Arr(El::Rows(_), _));
            let three = match ty(&args[1]) {
                Ty::Tup(id) => crate::types::tuple_elems(id).len() == 3,
                _ => false,
            };
            let [img, by] = take2(args);
            let (k, f, fill) = parts(by, three, span);
            if rows { stencil2(img, k, f, fill, span) } else { stencil1(img, k, f, fill, span) }
        }
        // `img ⌺ (k, f) ¨ g`, `g` a function of a row with no effects
        // (`r => bytes::from(r)`): `g` of each row as it is made, so a row
        // of bytes is written straight from the neighbourhoods, never made
        // first as a row of numbers
        Prim::Each if args.len() == 2 && stencil_rows(&args[0]) && row_fn(&args[1]) => {
            let [st, g] = take2(args);
            rows_then(st, g, span)
        }
        // `xs ↕ n ¨ f`: f of each window, the windows never made
        Prim::Each if args.len() == 2 && called(&args[0], &["__glyph_windows", "__glyph_windows_text"]).is_some() => {
            let [ws, f] = take2(args);
            let (name, mut wargs) = called_parts(ws);
            let n = wargs.pop().unwrap();
            let xs = wargs.pop().unwrap();
            windows_each(xs, n, f, name == "__glyph_windows_text", span)
        }
        // `keys ⌸ values ▷ +/`: a reduction per key
        Prim::Sum | Prim::Maximum | Prim::Minimum | Prim::Product if args.len() == 1 && called(&args[0], &["group"]).is_some_and(|n| n == 2) => {
            let op_n = match *prim {
                Prim::Sum => 0,
                Prim::Maximum => 1,
                Prim::Minimum => 2,
                _ => 3,
            };
            let ExprKind::Call { args: kv, .. } = &args[0].kind else { unreachable!() };
            let vt = ty(&kv[1]);
            let scalar = !matches!(vt, Ty::Arr(..) | Ty::Shaped(..) | Ty::Dyn | Ty::Never) || vt == Ty::Arr(El::Char, 0);
            let count = op_n == 0 && matches!(kv[1].kind, ExprKind::Int(1));
            let (_, mut kv) = called_parts(args.pop().unwrap());
            let vs = kv.pop().unwrap();
            let ks = kv.pop().unwrap();
            let op = |k: i64| Expr { kind: ExprKind::Int(k), span };
            if count {
                Expr { kind: call("__glyph_group_reduce", vec![ks, op(0), op(4)], span), span }
            } else if scalar {
                // one value for every key
                template("{ let __k$ = __a0\n let __v$ = __a1\n __glyph_group_reduce(__k$, __k$ ¨ (__x$ => __v$), __a2) }", vec![ks, vs, op(op_n)], span)
            } else {
                Expr { kind: call("__glyph_group_reduce", vec![ks, vs, op(op_n)], span), span }
            }
        }
        // `⍸ m ↑ k`: the first k matches, the search stopping once found
        Prim::Take if args.len() == 2 && int_lit(&args[1]).is_some_and(|k| k >= 0) && called(&args[0], &["__glyph_where"]).is_some_and(|n| n == 1) => {
            let ExprKind::Call { args: m, .. } = &args[0].kind else { unreachable!() };
            let occurs = called(&m[0], &["__glyph_occurs"]).is_some_and(|n| n == 2);
            let each = matches!(&m[0].kind, ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2);
            if !occurs && !each {
                return false;
            }
            let [w, k] = take2(args);
            let (_, mut m) = called_parts(w);
            let m = m.pop().unwrap();
            if occurs {
                let (_, mut pv) = called_parts(m);
                let xs = pv.pop().unwrap();
                let pat = pv.pop().unwrap();
                template(&first("let __p$ = __a2\n let __s$ = __a0\n let __n$ = ≢ __s$", "__glyph_run_at(__p$, __s$, __j$)"), vec![xs, k, pat], span)
            } else {
                let ExprKind::Prim { args, .. } = m.kind else { unreachable!() };
                let [xs, f] = take2_vec(args);
                match xs.kind {
                    // `⍳ n ¨ f`: f of each index
                    ExprKind::Prim { prim: Prim::Iota, args: mut n } if n.len() == 1 => {
                        let n = n.pop().unwrap();
                        bind(template(&first("let __n$ = __a0", "__nb_slot(__j$)"), vec![n, k], span), f, span)
                    }
                    kind => {
                        let xs = Expr { kind, span };
                        bind(template(&first("let __s$ = __a0\n let __n$ = ≢ __s$", "__nb_slot(__s$[__j$])"), vec![xs, k], span), f, span)
                    }
                }
            }
        }
        // `x ∊ lo ‥ hi`, `x ∊ [a b c]`: comparisons
        Prim::In if args.len() == 2 && small_set(&args[1]) && ty(&args[0]).is_int() => {
            let [x, set] = take2(args);
            in_set(x, set, span)
        }
        _ => return false,
    };
    *e = new;
    true
}

/// The first `__a1` indices `__j$` below `__n$` where `test` holds (the
/// lets bind `__n$`): rounds of growing length, each a map of the test and
/// a `⍸` over the whole round (split among the cores as any map is), the
/// search stopping after the round where enough are found. Written out in
/// place, the test compiled into the round's loop (no function value).
fn first(lets: &str, test: &str) -> String {
    format!(
        "{{ {lets}\n let __k$ = __a1\n let mut __found$ = ⍳ 0\n let mut __lo$ = 0\n let mut __size$ = 16384\n \
         while __lo$ < __n$ and (≢ __found$) < __k$ {{\n let __hi$ = (__lo$ + __size$) ⌊ __n$\n \
         __found$ = __glyph_concat(__found$, __glyph_where(⍳ (__hi$ - __lo$) ¨ (__d$ => {{\n let __j$ = __lo$ + __d$\n {test} }})) + __lo$)\n \
         __lo$ = __hi$\n __size$ = __size$ × 4\n }}\n __found$ ↑ (__k$ ⌊ (≢ __found$)) }}"
    )
}

fn take2(args: &mut Vec<Expr>) -> [Expr; 2] {
    take2_vec(std::mem::take(args))
}

fn take2_vec(mut args: Vec<Expr>) -> [Expr; 2] {
    let b = args.pop().unwrap();
    let a = args.pop().unwrap();
    [a, b]
}

fn is_text(t: Ty) -> bool {
    t == Ty::Arr(El::Char, 0)
}

/// `e` is a call of one of `names` (a plain path): its argument count.
fn called(e: &Expr, names: &[&str]) -> Option<usize> {
    let ExprKind::Call { callee, args } = &e.kind else { return None };
    let ExprKind::Path(p) = &callee.kind else { return None };
    (p.len() == 1 && names.contains(&p[0].as_str())).then_some(args.len())
}

fn called_parts(e: Expr) -> (String, Vec<Expr>) {
    let ExprKind::Call { callee, args } = e.kind else { unreachable!() };
    let ExprKind::Path(mut p) = callee.kind else { unreachable!() };
    (p.pop().unwrap(), args)
}

/// `(k, f)`, or a pair held elsewhere (its fields).
fn pair(by: Expr, span: Span) -> (Expr, Expr) {
    match by.kind {
        ExprKind::Tuple(mut v) if v.len() == 2 => {
            let f = v.pop().unwrap();
            (v.pop().unwrap(), f)
        }
        kind => {
            let p = Expr { kind, span: by.span };
            let part = |k: &str| Expr { kind: ExprKind::Field { base: Box::new(p.clone()), name: k.into() }, span };
            (part("0"), part("1"))
        }
    }
}

/// `(k, f)` or `(k, f, fill)` (`three`), or one held elsewhere (its
/// fields).
fn parts(by: Expr, three: bool, span: Span) -> (Expr, Expr, Option<Expr>) {
    match by.kind {
        ExprKind::Tuple(mut v) if v.len() == 3 => {
            let fill = v.pop().unwrap();
            let f = v.pop().unwrap();
            (v.pop().unwrap(), f, Some(fill))
        }
        kind if three => {
            let p = Expr { kind, span: by.span };
            let part = |k: &str| Expr { kind: ExprKind::Field { base: Box::new(p.clone()), name: k.into() }, span };
            (part("0"), part("1"), Some(part("2")))
        }
        kind => {
            let (k, f) = pair(Expr { kind, span: by.span }, span);
            (k, f, None)
        }
    }
}

/// ` + d` or ` - d`: an offset written into a template.
fn off(d: i64) -> String {
    if d < 0 { format!(" - {}", -d) } else { format!(" + {d}") }
}

/// `xs ⌺ (k, f)` on a list: f of each element's k neighbours (the element
/// in the middle; reads past an end take the end's element, or `fill`
/// when one is given).
fn stencil1(xs: Expr, k: Expr, f: Expr, fill: Option<Expr>, span: Span) -> Expr {
    let filled = fill.is_some();
    let nb = match int_lit(&k) {
        Some(k) if (1..=UNROLL).contains(&k) => {
            let r = k / 2;
            let reads: Vec<String> = (0..k)
                .map(|j| match j - r {
                    0 => "__s$[__i$]".to_string(),
                    // (one test: the side the read can fall past)
                    d if filled && d < 0 => format!("(if __i$ >= {} {{ __s$[__i$ - {}] }} else {{ __f$ }})", -d, -d),
                    d if filled => format!("(if __i$ + {d} < __n$ {{ __s$[__i$ + {d}] }} else {{ __f$ }})"),
                    d => format!("__s$[((0 ⌈ (__i${})) ⌊ (__n$ - 1))]", off(d)),
                })
                .collect();
            format!("[{}]", reads.join(" "))
        }
        _ if filled => "⍳ __k$ ¨ (__j$ => {\n let __at$ = __i$ + __j$ - __k$ div 2\n if __at$ >= 0 and __at$ < __n$ { __s$[__at$] } else { __f$ } })".to_string(),
        _ => "⍳ __k$ ¨ (__j$ => __s$[((0 ⌈ (__i$ + __j$ - __k$ div 2)) ⌊ (__n$ - 1))])".to_string(),
    };
    let fill_let = if filled { "\n let __f$ = __a2" } else { "" };
    let src = format!("{{ let __s$ = __a0\n let __k$ = __a1{fill_let}\n let __n$ = ≢ __s$\n ⍳ __n$ ¨ (__i$ => __nb_slot({nb})) }}");
    bind(template(&src, [xs, k].into_iter().chain(fill).collect(), span), f, span)
}

/// `img ⌺ (k, f)` on a list of rows: f of each element's k×k
/// neighbourhood, row by row (`nb[dy × k + dx]`), reads past an edge taking
/// the edge's element (or `fill` when one is given); each row's length is
/// the middle row's.
fn stencil2(img: Expr, k: Expr, f: Expr, fill: Option<Expr>, span: Span) -> Expr {
    if let Some(fill) = fill {
        return stencil2_fill(img, k, f, fill, span);
    }
    let src = match int_lit(&k) {
        // the k rows read once per row, the columns' clamps once per element
        Some(k) if (1..=UNROLL).contains(&(k * k)) => {
            let r = k / 2;
            let rows: Vec<String> = (0..k)
                .map(|j| match j - r {
                    0 => format!("let __r{j}_$ = __img$[__y$]"),
                    d => format!("let __r{j}_$ = __img$[((0 ⌈ (__y${})) ⌊ (__h$ - 1))]", off(d)),
                })
                .collect();
            let cols: Vec<String> = (0..k).filter(|j| j - r != 0).map(|j| format!("let __c{j}_$ = ((0 ⌈ (__x${})) ⌊ (__w$ - 1))", off(j - r))).collect();
            let mut reads = Vec::new();
            for dy in 0..k {
                for dx in 0..k {
                    let c = if dx == r { "__x$".to_string() } else { format!("__c{dx}_$") };
                    reads.push(format!("__r{dy}_$[{c}]"));
                }
            }
            format!(
                "{{ let __img$ = __a0\n let __h$ = ≢ __img$\n ⍳ __h$ ¨ (__y$ => {{\n {}\n let __w$ = ≢ __r{r}_$\n ⍳ __w$ ¨ (__x$ => {{\n {}\n __nb_slot([{}]) }}) }}) }}",
                rows.join("\n "),
                cols.join("\n "),
                reads.join(" "),
            )
        }
        // (a size written in the program: its numbers in the reads, so
        // the divisions are multiplications and the loop unrolls)
        k => {
            let (kk, k2, r) = match k {
                Some(k) if k > 0 => (format!("{k}"), format!("{}", k * k), format!("{}", k / 2)),
                _ => ("__k$".to_string(), "(__k$ × __k$)".to_string(), "(__k$ div 2)".to_string()),
            };
            format!("{{ let __img$ = __a0\n let __k$ = __a1\n let __h$ = ≢ __img$\n ⍳ __h$ ¨ (__y$ => {{\n let __w$ = ≢ __img$[__y$]\n ⍳ __w$ ¨ (__x$ => __nb_slot(⍳ {k2} ¨ (__j$ => __img$[((0 ⌈ (__y$ + __j$ div {kk} - {r})) ⌊ (__h$ - 1))][((0 ⌈ (__x$ + __j$ % {kk} - {r})) ⌊ (__w$ - 1))]))) }}) }}")
        }
    };
    bind(template(&src, vec![img, k], span), f, span)
}

/// [`stencil2`] with a fill: the rows and columns clamped as there (so
/// every read is in range), each read past an edge replaced by the fill
/// (a test per row read and per column, made once each).
fn stencil2_fill(img: Expr, k: Expr, f: Expr, fill: Expr, span: Span) -> Expr {
    let src = match int_lit(&k) {
        Some(k) if (1..=UNROLL).contains(&(k * k)) => {
            let r = k / 2;
            let inside = |v: &str, n: &str, d: i64| if d < 0 { format!("{v} >= {}", -d) } else { format!("{v} + {d} < {n}") };
            let mut rows = Vec::new();
            for j in (0..k).filter(|j| j - r != 0) {
                let d = j - r;
                rows.push(format!("let __r{j}_$ = __img$[((0 ⌈ (__y${})) ⌊ (__h$ - 1))]", off(d)));
                rows.push(format!("let __iy{j}_$ = {}", inside("__y$", "__h$", d)));
            }
            rows.push(format!("let __r{r}_$ = __img$[__y$]"));
            let mut cols = Vec::new();
            for j in (0..k).filter(|j| j - r != 0) {
                let d = j - r;
                cols.push(format!("let __c{j}_$ = ((0 ⌈ (__x${})) ⌊ (__w$ - 1))", off(d)));
                cols.push(format!("let __ix{j}_$ = {}", inside("__x$", "__w$", d)));
            }
            let mut reads = Vec::new();
            for dy in 0..k {
                for dx in 0..k {
                    let c = if dx == r { "__x$".to_string() } else { format!("__c{dx}_$") };
                    let read = format!("__r{dy}_$[{c}]");
                    let test: Vec<String> = [(dy != r).then(|| format!("__iy{dy}_$")), (dx != r).then(|| format!("__ix{dx}_$"))].into_iter().flatten().collect();
                    reads.push(if test.is_empty() { read } else { format!("(if {} {{ {read} }} else {{ __f$ }})", test.join(" and ")) });
                }
            }
            format!(
                "{{ let __img$ = __a0\n let __f$ = __a2\n let __h$ = ≢ __img$\n ⍳ __h$ ¨ (__y$ => {{\n {}\n let __w$ = ≢ __r{r}_$\n ⍳ __w$ ¨ (__x$ => {{\n {}\n __nb_slot([{}]) }}) }}) }}",
                rows.join("\n "),
                cols.join("\n "),
                reads.join(" "),
            )
        }
        k => {
            let (kk, k2, r) = match k {
                Some(k) if k > 0 => (format!("{k}"), format!("{}", k * k), format!("{}", k / 2)),
                _ => ("__k$".to_string(), "(__k$ × __k$)".to_string(), "(__k$ div 2)".to_string()),
            };
            format!(
                "{{ let __img$ = __a0\n let __k$ = __a1\n let __f$ = __a2\n let __h$ = ≢ __img$\n ⍳ __h$ ¨ (__y$ => {{\n let __w$ = ≢ __img$[__y$]\n ⍳ __w$ ¨ (__x$ => __nb_slot(⍳ {k2} ¨ (__j$ => {{\n let __yy$ = __y$ + __j$ div {kk} - {r}\n let __xx$ = __x$ + __j$ % {kk} - {r}\n if __yy$ >= 0 and __yy$ < __h$ and __xx$ >= 0 and __xx$ < __w$ {{ __img$[__yy$][__xx$] }} else {{ __f$ }} }}))) }}) }}"
            )
        }
    };
    bind(template(&src, vec![img, k, fill], span), f, span)
}

/// The map over the rows [`stencil2`] writes (its image bound first, as
/// `__img…`).
fn stencil_rows(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Block(b) if matches!(b.stmts.first(), Some(Stmt::Let { name, .. }) if name.starts_with("__img")))
}

/// A one-parameter function with no effects: no call but `bytes::from`,
/// no `¨` of a function by name.
fn row_fn(g: &Expr) -> bool {
    let ExprKind::Lambda { params, body } = &g.kind else { return false };
    if params.len() != 1 {
        return false;
    }
    let mut ok = true;
    body.walk(&mut |x| match &x.kind {
        ExprKind::Call { callee, .. } => ok &= matches!(&callee.kind, ExprKind::Path(p) if p.len() == 2 && p[0] == "bytes" && p[1] == "from"),
        ExprKind::Prim { prim: Prim::Each, args } => ok &= !matches!(args.get(1).map(|a| &a.kind), Some(ExprKind::Path(_))),
        _ => {}
    });
    ok
}

/// [`stencil2`]'s map over the rows with `g` applied to each row where it
/// is made: the parameter replaced by the row's map when read once (so
/// `bytes::from(⍳ w ¨ …)` is one loop writing bytes), else bound to it.
fn rows_then(mut st: Expr, g: Expr, span: Span) -> Expr {
    let ExprKind::Lambda { mut params, body } = g.kind else { unreachable!() };
    let p = params.pop().unwrap();
    let ExprKind::Block(b) = &mut st.kind else { unreachable!() };
    let Some(tail) = b.tail.as_mut() else { unreachable!() };
    let ExprKind::Prim { prim: Prim::Each, args } = &mut tail.kind else { unreachable!() };
    let ExprKind::Lambda { body: row, .. } = &mut args[1].kind else { unreachable!() };
    let ExprKind::Block(rb) = &mut row.kind else { unreachable!() };
    let made = *rb.tail.take().unwrap();
    let mut reads = 0;
    let mut shadowed = false;
    body.walk(&mut |x| match &x.kind {
        ExprKind::Path(q) if q.len() == 1 && q[0] == p => reads += 1,
        ExprKind::Lambda { params, .. } if params.contains(&p) => shadowed = true,
        _ => {}
    });
    let new = if reads == 1 && !shadowed && !has_let_of(&body, &p) {
        let mut body = *body;
        let mut made = Some(made);
        body.walk_mut(&mut |x| {
            if matches!(&x.kind, ExprKind::Path(q) if q.len() == 1 && q[0] == p)
                && let Some(m) = made.take()
            {
                *x = m;
            }
        });
        body
    } else {
        let g = Expr { kind: ExprKind::Lambda { params: vec![p], body }, span };
        apply(g, made, span)
    };
    rb.tail = Some(Box::new(new));
    st
}

/// Does `e` bind `name` with a `let` anywhere in it?
fn has_let_of(e: &Expr, name: &str) -> bool {
    let mut found = false;
    e.walk(&mut |x| {
        if let ExprKind::Block(b) = &x.kind {
            found |= b.stmts.iter().any(|s| matches!(s, Stmt::Let { name: n, .. } if n == name) || matches!(s, Stmt::LetTuple { names, .. } if names.iter().any(|n| n == name)));
        }
    });
    found
}

/// `xs ↕ n ¨ f`: f of each window, a literal list of reads when n is
/// written in the program and short.
fn windows_each(xs: Expr, n: Expr, f: Expr, text: bool, span: Span) -> Expr {
    let nb = match int_lit(&n) {
        _ if text => "__glyph_text_slice(__s$, __i$, __i$ + __k$)".to_string(),
        Some(k) if (1..=UNROLL).contains(&k) => {
            let reads: Vec<String> = (0..k).map(|j| if j == 0 { "__s$[__i$]".to_string() } else { format!("__s$[__i$ + {j}]") }).collect();
            format!("[{}]", reads.join(" "))
        }
        _ => "⍳ __k$ ¨ (__j$ => __s$[__i$ + __j$])".to_string(),
    };
    let mut src = format!("{{ let __s$ = __a0\n let __k$ = __a1\n ⍳ ((≢ __s$) - __k$ + 1 + ((≢ __s$) < __k$) × (__k$ - 1 - (≢ __s$))) ¨ (__i$ => __nb_slot({nb})) }}");
    // (the count is 0 when the list is shorter than a window, written as
    // arithmetic, not `0 ⌈ …`, which hid from range analysis that every
    // read is inside the list: 3× the instructions.) A list held in a
    // variable and a length written in the program: no block around the
    // map, so what follows it fuses with it
    let mut args = vec![xs, n];
    inline_simple(&mut src, &mut args, 0, "__s$");
    inline_simple(&mut src, &mut args, 1, "__k$");
    bind(template(&src, args, span), f, span)
}

/// In a template's `src`, `let var = __aI` dropped and `var` written as
/// the argument itself when that is a variable or a number written in the
/// program: a template left with no `let` is no block, and what follows
/// it fuses with it.
fn inline_simple(src: &mut String, args: &mut [Expr], i: usize, var: &str) {
    let text = match &args[i].kind {
        ExprKind::Path(p) if p.len() == 1 && !p[0].starts_with("__") => p[0].clone(),
        _ => match int_lit(&args[i]) {
            Some(k) => format!("({k})"),
            None => return,
        },
    };
    let def = format!("let {var} = __a{i}\n ");
    if !src.contains(&def) {
        return;
    }
    *src = src.replace(&def, "").replace(var, &text);
    args[i] = Expr { kind: ExprKind::Int(0), span: args[i].span };
}

/// `xs[a ‥ b]`: the elements from `a` up to `b`, read from `xs` where they
/// are used (a map at an offset), not copied first; fused with what reads
/// them, a sum of a slice is a loop over `xs` itself.
fn slice(xs: Expr, lo: Expr, hi: Expr, span: Span) -> Expr {
    let mut src = "{ let __s$ = __a0\n let __lo$ = __a1\n let __hi$ = __a2\n ⍳ (__hi$ - __lo$ + (__hi$ < __lo$) × (__lo$ - __hi$)) ¨ (__j$ => __s$[__lo$ + __j$]) }".to_string();
    let mut args = vec![xs, lo, hi];
    inline_simple(&mut src, &mut args, 0, "__s$");
    inline_simple(&mut src, &mut args, 1, "__lo$");
    inline_simple(&mut src, &mut args, 2, "__hi$");
    template(&src, args, span)
}

/// The call `__nb_slot(nb)` a template wrote becomes `f` applied to `nb`.
fn bind(mut e: Expr, f: Expr, span: Span) -> Expr {
    let mut f = Some(f);
    e.walk_mut(&mut |x| {
        let ExprKind::Call { callee, args } = &mut x.kind else { return };
        if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "__nb_slot") || args.len() != 1 {
            return;
        }
        let Some(f) = f.take() else { return };
        let nb = args.pop().unwrap();
        *x = apply(f, nb, span);
    });
    e
}

/// A set written in the program that `∊` compares against: a range
/// `lo ‥ hi`, or up to 16 numbers (characters are numbers: `` `a` ``).
fn small_set(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Prim { prim: Prim::Range, args } => args.len() == 2,
        ExprKind::Array(xs) => !xs.is_empty() && xs.len() <= 16 && xs.iter().all(|x| int_lit(x).is_some()),
        _ => false,
    }
}

fn in_set(x: Expr, set: Expr, span: Span) -> Expr {
    match set.kind {
        ExprKind::Prim { args, .. } => {
            let [lo, hi] = take2_vec(args);
            template("{ let __x$ = __a0\n let __lo$ = __a1\n let __hi$ = __a2\n __lo$ <= __x$ and __x$ < __hi$ }", vec![x, lo, hi], span)
        }
        ExprKind::Array(xs) => {
            let tests: Vec<String> = xs.iter().map(|v| format!("__x$ == {}", int_lit(v).unwrap())).collect();
            template(&format!("{{ let __x$ = __a0\n {} }}", tests.join(" or ")), vec![x], span)
        }
        _ => unreachable!(),
    }
}


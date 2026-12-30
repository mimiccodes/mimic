//! Integer expressions as sums of terms, `k × atom + c`, to tell when two
//! of them are the same number (range.rs: `a - b` is 0 when they are).
//!
//! A bilateral filter weighs each of a pixel's 3×3 neighbours `q[j]` by how
//! close it is to the pixel `p` itself, and divides by the sum of the
//! weights. The middle neighbour is the pixel: `q[4]` is
//! `at(img, x + 4 % 3 - 1, y + 4 div 3 - 1)`, which reads
//! `img[clamp(y, 0, h - 1) * w + clamp(x, 0, w - 1)]` with `(x, y)` =
//! `(i % w, i div w)`, and `p` is `img[i]`. Seen as sums: each `clamp`
//! changes nothing (its value's range lies inside its bounds),
//! `(i div w) × w + i % w` is `i` again, so both read `img` at `i`, the same
//! list at the same place, and `q[4] - p` is 0: the middle weight is known,
//! so the sum of the weights is never 0 and the division needs no test for
//! it.
//!
//! An atom is a number this does not take apart: a variable's value, a
//! read of a list at a place (itself a sum), `a div c` or `a % c` of a sum
//! and a positive constant. The arithmetic is that of i64: sums and
//! multiples by constants wrap alike on both sides, so a difference found
//! constant is the difference when running; ranges (for `⌈`, `⌊`, `clamp`)
//! are only used where they are known not to overflow.

use super::*;
use mimic_syntax::ast::Type;
use std::collections::BTreeMap;

type Range = (i64, i64);

/// `Σ k × atom + c`, the atoms by their keys.
#[derive(Clone, Default)]
pub(crate) struct Lin {
    terms: BTreeMap<String, i64>,
    c: i64,
}

/// What a key stands for: its range when known, and for `a div c` and
/// `a % c` the sum `a` (its key) and `c`.
#[derive(Clone)]
struct Atom {
    range: Option<Range>,
    split: Option<(Lin, String, i64, bool)>,
}

/// What a name is bound to while expressions are followed: an expression
/// (of the environment up to the given length, in the given module), a
/// number known, an atom;
/// a barrier hides what is before it (a function's body sees only its
/// parameters).
#[derive(Clone)]
enum Bind<'e> {
    Expr(&'e Expr, usize, usize),
    Const(i64),
    Atom(String, Option<Range>),
    Barrier,
}

/// How many expressions one question may look at.
const BUDGET: u32 = 4000;

/// How deep calls and names are followed.
const DEPTH: u32 = 12;

struct St {
    atoms: HashMap<String, Atom>,
    steps: u32,
}

impl Lin {
    fn konst(c: i64) -> Lin {
        Lin { terms: BTreeMap::new(), c }
    }
    fn atom(key: String) -> Lin {
        let mut terms = BTreeMap::new();
        terms.insert(key, 1);
        Lin { terms, c: 0 }
    }
    fn as_const(&self) -> Option<i64> {
        self.terms.is_empty().then_some(self.c)
    }
    fn add_scaled(&mut self, o: &Lin, k: i64) {
        for (a, v) in &o.terms {
            let e = self.terms.entry(a.clone()).or_insert(0);
            *e = e.wrapping_add(v.wrapping_mul(k));
            if *e == 0 {
                self.terms.remove(a);
            }
        }
        self.c = self.c.wrapping_add(o.c.wrapping_mul(k));
    }
    fn scaled(&self, k: i64) -> Lin {
        let mut r = Lin::default();
        r.add_scaled(self, k);
        r
    }
    fn key(&self) -> String {
        let mut s = String::new();
        for (a, k) in &self.terms {
            s.push_str(&format!("{k}*[{a}]+"));
        }
        s.push_str(&self.c.to_string());
        s
    }
}

impl St {
    /// `k × c × (a div c) + k × (a % c)` folded back into `k × a` (floored
    /// division by a positive `c`), until none is left.
    fn normal(&self, mut l: Lin) -> Lin {
        loop {
            let mut hit = None;
            for (key, k) in &l.terms {
                let Some(Atom { split: Some((a, ak, c, false), ..), .. }) = self.atoms.get(key) else { continue };
                let dkey = format!("div({ak})/{c}");
                if let Some(kd) = l.terms.get(&dkey)
                    && k.checked_mul(*c) == Some(*kd)
                {
                    hit = Some((key.clone(), dkey, a.clone(), *k));
                    break;
                }
            }
            let Some((mk, dk, a, k)) = hit else { return l };
            l.terms.remove(&mk);
            l.terms.remove(&dk);
            l.add_scaled(&a, k);
        }
    }

    /// The range of a sum, when every atom's is known and nothing overflows.
    fn range(&self, l: &Lin) -> Option<Range> {
        let (mut lo, mut hi) = (l.c, l.c);
        for (a, k) in &l.terms {
            let (al, ah) = self.atoms.get(a)?.range?;
            let (x, y) = (al.checked_mul(*k)?, ah.checked_mul(*k)?);
            lo = lo.checked_add(x.min(y))?;
            hi = hi.checked_add(x.max(y))?;
        }
        Some((lo, hi))
    }

    fn intern(&mut self, key: String, a: Atom) -> Lin {
        self.atoms.entry(key.clone()).or_insert(a);
        Lin::atom(key)
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// `a - b` as a constant, when the two are sums that differ by one:
    /// both followed through names, calls of the program's functions of one
    /// expression, elements of maps at places known (range.rs `range_in`,
    /// its environment `env` of ranges).
    pub(crate) fn same_diff(&self, a: &Expr, b: &Expr, env: &[(String, Option<Range>)]) -> Option<i64> {
        // (only where a read or a call could make the two the same: a sum
        // of variables alone is told by its ranges already)
        let reads = |e: &Expr| {
            let mut r = false;
            e.walk(&mut |x| r |= matches!(x.kind, ExprKind::Index { .. } | ExprKind::Call { .. }));
            r
        };
        if !reads(a) && !reads(b) {
            return None;
        }
        let mut binds: Vec<(String, Bind)> = Vec::new();
        for (i, (n, r)) in env.iter().enumerate() {
            if n.contains('\u{0}') {
                continue;
            }
            binds.push((
                n.clone(),
                match r {
                    Some((lo, hi)) if lo == hi => Bind::Const(*lo),
                    _ => Bind::Atom(format!("env:{i}:{n}"), *r),
                },
            ));
        }
        let mut st = St { atoms: HashMap::new(), steps: 0 };
        let m = self.cur_mod;
        let la = self.lin(a, &binds, m, DEPTH, &mut st)?;
        let lb = self.lin(b, &binds, m, DEPTH, &mut st)?;
        let mut d = st.normal(la);
        d.add_scaled(&st.normal(lb), -1);
        st.normal(d).as_const()
    }

    fn lin<'e>(&'e self, e: &'e Expr, env: &[(String, Bind<'e>)], m: usize, depth: u32, st: &mut St) -> Option<Lin> {
        st.steps += 1;
        if st.steps > BUDGET || depth == 0 {
            return None;
        }
        match &e.kind {
            ExprKind::Int(v) => Some(Lin::konst(*v)),
            ExprKind::Path(p) if p.len() == 1 => match self.bound(&p[0], env) {
                Some((Bind::Const(k), _)) => Some(Lin::konst(k)),
                Some((Bind::Atom(key, r), _)) => Some(st.intern(key, Atom { range: r, split: None })),
                Some((Bind::Expr(x, at, xm), _)) => self.lin(x, &env[..at], xm, depth - 1, st),
                Some((Bind::Barrier, _)) => None,
                None => {
                    // a variable of the function being compiled (not `mut`):
                    // the expression it was bound to, while every name in
                    // that still means what it meant; else itself
                    let l = self.lookup(&p[0]).filter(|l| !l.mutable && l.ty == Ty::I64)?;
                    let (slot, r) = (l.slot, l.range);
                    if let Some(x) = self.let_expr(slot) {
                        return self.lin(x, &[], self.cur_mod, depth - 1, st);
                    }
                    Some(st.intern(format!("v:{slot:?}"), Atom { range: r.or_else(|| self.index_ranges.get(&slot).copied()), split: None }))
                }
            },
            ExprKind::Unary { op: UnOp::Neg, expr } => Some(self.lin(expr, env, m, depth, st)?.scaled(-1)),
            ExprKind::Block(b) if b.stmts.is_empty() => self.lin(b.tail.as_deref()?, env, m, depth, st),
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.lin(lhs, env, m, depth, st)?;
                let b = self.lin(rhs, env, m, depth, st)?;
                match op {
                    BinOp::Add | BinOp::Sub => {
                        let mut r = a;
                        r.add_scaled(&b, if *op == BinOp::Add { 1 } else { -1 });
                        Some(r)
                    }
                    BinOp::Mul => match (a.as_const(), b.as_const()) {
                        (Some(k), _) => Some(b.scaled(k)),
                        (_, Some(k)) => Some(a.scaled(k)),
                        _ => None,
                    },
                    BinOp::IntDiv | BinOp::Mod => {
                        let c = b.as_const().filter(|c| *c > 0)?;
                        let a = st.normal(a);
                        if let Some(x) = a.as_const() {
                            return Some(Lin::konst(if *op == BinOp::IntDiv { x.div_euclid(c) } else { x.rem_euclid(c) }));
                        }
                        let ak = a.key();
                        let div = *op == BinOp::IntDiv;
                        let range = if div { st.range(&a).map(|(lo, hi)| (lo.div_euclid(c), hi.div_euclid(c))) } else { Some((0, c - 1)) };
                        let key = if div { format!("div({ak})/{c}") } else { format!("mod({ak})%{c}") };
                        Some(st.intern(key, Atom { range, split: Some((a, ak, c, div)) }))
                    }
                    // the larger (smaller) of two whose ranges do not
                    // overlap but at an end: that one (`clamp`'s bounds)
                    BinOp::Max | BinOp::Min => {
                        let (ra, rb) = (st.range(&st.normal(a.clone()))?, st.range(&st.normal(b.clone()))?);
                        let max = *op == BinOp::Max;
                        if (max && ra.0 >= rb.1) || (!max && ra.1 <= rb.0) {
                            Some(a)
                        } else if (max && rb.0 >= ra.1) || (!max && rb.1 <= ra.0) {
                            Some(b)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            }
            // a function of the program's own whose body is `let`s and a
            // value: that value, its parameters bound to the arguments
            ExprKind::Call { callee, args } => {
                let ExprKind::Path(path) = &callee.kind else { return None };
                // (a function value bound to a name: not followed)
                if path.len() == 1 && self.bound(&path[0], env).is_some_and(|(b, _)| !matches!(b, Bind::Barrier)) {
                    return None;
                }
                let Some(mimic_check::Resolved::Fn(f)) = self.p.lookup(m, path) else { return None };
                let FnKind::User(d) = &self.p.fns[f].kind else { return None };
                // (numbers of i64 in and out, so nothing wraps as a narrower
                // type would; lists for the lists it reads)
                let int = |t: &Option<Type>| match t {
                    None => true,
                    Some(Type::Named(n, _)) => n == "i64",
                    _ => false,
                };
                let param = |t: &Option<Type>| int(t) || matches!(t, Some(Type::Array(..)));
                if d.params.len() != args.len() || !d.type_params.is_empty() || !int(&d.ret) || !d.params.iter().all(|p| param(&p.ty)) {
                    return None;
                }
                let fm = self.p.fns[f].module;
                let mut inner: Vec<(String, Bind)> = env.to_vec();
                let at = inner.len();
                inner.push((String::new(), Bind::Barrier));
                for (p, a) in d.params.iter().zip(args) {
                    inner.push((p.name.clone(), Bind::Expr(a, at, m)));
                }
                for s in &d.body.stmts {
                    let Stmt::Let { name, mutable: false, ty, value, .. } = s else { return None };
                    if !int(ty) {
                        return None;
                    }
                    let n = inner.len();
                    inner.push((name.clone(), Bind::Expr(value, n, fm)));
                }
                self.lin(d.body.tail.as_deref()?, &inner, fm, depth - 1, st)
            }
            // an element: of a map over `⍳ n` at a place known, the map's
            // function there; else a read of the list at a sum
            ExprKind::Index { base, index } => {
                let idx = self.lin(index, env, m, depth, st)?;
                let idx = st.normal(idx);
                let (id, def, bytes) = self.list_id(base, env, depth)?;
                if let (Some(k), Some(ExprKind::Prim { prim: Prim::Each, args })) = (idx.as_const(), def.map(|d| &d.kind))
                    && let [src, f] = &args[..]
                    && let ExprKind::Prim { prim: Prim::Iota, args: n } = &src.kind
                    && let [n] = &n[..]
                    && let ExprKind::Lambda { params, body } = &f.kind
                    && let [j] = &params[..]
                    && let Some(n) = self.lin(n, &[], self.cur_mod, depth - 1, st).and_then(|l| l.as_const())
                    && (0..n).contains(&k)
                {
                    return self.lin(body, &[(j.clone(), Bind::Const(k))], self.cur_mod, depth - 1, st);
                }
                let key = format!("at({id})[{}]", idx.key());
                Some(st.intern(key, Atom { range: bytes.then_some((0, 255)), split: None }))
            }
            _ => None,
        }
    }

    /// The binding of `name` in `env`, and where it is (none past a
    /// barrier: a body names nothing of its caller's).
    fn bound<'e>(&self, name: &str, env: &[(String, Bind<'e>)]) -> Option<(Bind<'e>, usize)> {
        for (i, (n, b)) in env.iter().enumerate().rev() {
            if matches!(b, Bind::Barrier) {
                return Some((Bind::Barrier, i));
            }
            if n == name {
                return Some((b.clone(), i));
            }
        }
        None
    }

    /// Who a list read is of: a key naming it (the same key, the same
    /// list), the expression it was made by when known (a map whose
    /// elements may be worked out), and whether its elements are bytes.
    /// Only lists that cannot change: variables not `mut`, and maps about
    /// to be computed where they are used.
    fn list_id<'e>(&'e self, base: &'e Expr, env: &[(String, Bind<'e>)], depth: u32) -> Option<(String, Option<&'e Expr>, bool)> {
        let ExprKind::Path(p) = &base.kind else { return None };
        if p.len() != 1 || depth == 0 {
            return None;
        }
        match self.bound(&p[0], env) {
            Some((Bind::Expr(x, at, _), _)) => self.list_id(x, &env[..at], depth - 1),
            Some(_) => None,
            None => {
                // (a map about to be computed where it is used first, as
                // the code generator reads a name)
                if let Some(x) = self.lazy_expr(&p[0]) {
                    return Some((format!("z:{:p}", x as *const Expr), Some(x), false));
                }
                let l = self.lookup(&p[0]).filter(|l| !l.mutable)?;
                let bytes = matches!(l.ty, Ty::Arr(El::U8, _));
                Some((format!("v:{:?}", l.slot), self.let_expr(l.slot), bytes))
            }
        }
    }

    /// The expression a variable (not `mut`) was bound to, while every name
    /// it reads still means what it did then (one bound again since hides
    /// it: none).
    pub(crate) fn let_expr(&self, slot: PointerValue<'ctx>) -> Option<&Expr> {
        let (x, names) = self.let_exprs.get(&slot)?;
        // SAFETY: an expression of a block being compiled (keep_let_expr),
        // forgotten when the block ends; the block's AST outlives that
        names.iter().all(|(n, s)| self.lookup(n).map(|l| l.slot) == *s).then(|| unsafe { &**x })
    }

    /// Keep what `slot` (a variable not `mut`, a number or a list, of the
    /// block being compiled) was bound to, for `same_diff` and the ranges
    /// of lists: small expressions only.
    pub(crate) fn keep_let_expr(&mut self, slot: PointerValue<'ctx>, value: &Expr) {
        let mut n = 0;
        let mut names: Vec<(String, Option<PointerValue<'ctx>>)> = Vec::new();
        value.walk(&mut |x| {
            n += 1;
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
                && !names.iter().any(|(m, _)| *m == p[0])
            {
                names.push((p[0].clone(), None));
            }
        });
        if n > 96 {
            return;
        }
        for (nm, s) in names.iter_mut() {
            *s = self.lookup(nm).map(|l| l.slot);
        }
        self.let_exprs.insert(slot, (value as *const Expr, names));
    }
}

//! Views of bytes kept across calls.
//!
//! A slice of bytes (`b[lo ‥ hi]` of a `[u8]`, a `bytes` segment of a bit
//! pattern) bound to a name is read where it is, never made: the list it
//! comes from, an offset and a length ([`crate::lower`]). A function whose
//! `[u8]` parameter is only read gets a second version taking such a view
//! (the list, the offset and the length, in registers), so a view handed on
//! through any depth of calls that only read it stays a view.
//!
//! "Only read" is counted here, on the checked syntax: how many times the
//! bytes a name holds would have to be made a list of their own after its
//! `let` (or in its function). Free: `≢ s`, `s[i]`, a slice of it (`s[a ‥
//! b]`, a view again, or made of those bytes alone), a name for it (`let t
//! = s`, which a bit pattern and a `for` write), and handing it to a
//! parameter that takes a view. Any other read makes the bytes once there
//! (a fold, `crc32(s)`, a call of a function that does not take a view): at
//! most once, and never in a loop, else the name is not a view. Stored in a
//! record, a list or a tuple, or written to: not a view (the caller makes
//! the list once, as before).

use mimic_check::types::{El, Key, Spec, Ty as C, id};
use mimic_check::{FnKind, Program};
use mimic_syntax::ast::{Block, Expr, ExprKind, Pattern, Stmt};
use mimic_syntax::glyphs::Prim;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Whether `e` is the name `name`.
fn is(e: &Expr, name: &str) -> bool {
    matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name)
}

/// Which elements of a list a slice keeps.
#[derive(Clone, Copy)]
pub enum Cut<'a> {
    /// `x[lo ‥ hi]`
    Range(&'a Expr, &'a Expr),
    /// `x ↑ n`: the first `n` (the last `-n` when negative), at most all
    Take(&'a Expr),
    /// `x ↓ n`: all but the first `n` (the last `-n` when negative)
    Drop(&'a Expr),
}

impl<'a> Cut<'a> {
    /// The numbers it is computed from, in order.
    pub fn exprs(&self) -> Vec<&'a Expr> {
        match *self {
            Cut::Range(lo, hi) => vec![lo, hi],
            Cut::Take(n) | Cut::Drop(n) => vec![n],
        }
    }
}

/// `__bytes_slice(x, lo, hi)` (`x[lo ‥ hi]` of bytes, as the checker writes
/// it), `x[lo ‥ hi]` of a list of other numbers (see [`list_slice`]), or
/// `x ↑ n` / `x ↓ n` (`MIMIC_LIST_VIEWS=0`: not these): `x` and what it
/// keeps.
pub fn slice_parts(e: &Expr) -> Option<(&Expr, Cut<'_>)> {
    if let ExprKind::Prim { prim: p @ (Prim::Take | Prim::Drop), args } = &e.kind
        && let [x, n] = args.as_slice()
        && crate::list_views_on()
    {
        return Some((x, if *p == Prim::Take { Cut::Take(n) } else { Cut::Drop(n) }));
    }
    let ExprKind::Call { callee, args } = &e.kind else { return list_slice(e).map(|(x, lo, hi)| (x, Cut::Range(lo, hi))) };
    if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "__bytes_slice") || args.len() != 3 {
        return None;
    }
    Some((&args[0], Cut::Range(&args[1], &args[2])))
}

/// `x[lo ‥ hi]` of a list other than bytes, as the checker writes it: `{
/// let __sN = x; let __loN = lo; let __hiN = hi; ⍳ (__hiN - __loN + …) ¨
/// (__jN => __sN[__loN + __jN]) }`, each `let` left out where its value is
/// a name or a number written in its place. `x`, `lo` and `hi`, in the
/// order they are computed. (`MIMIC_LIST_VIEWS=0`: none.)
fn list_slice(e: &Expr) -> Option<(&Expr, &Expr, &Expr)> {
    use mimic_syntax::ast::BinOp;
    if !crate::list_views_on() {
        return None;
    }
    let (stmts, tail): (&[Stmt], &Expr) = match &e.kind {
        ExprKind::Block(b) => (&b.stmts, b.tail.as_deref()?),
        _ => (&[], e),
    };
    let ExprKind::Prim { prim: Prim::Each, args } = &tail.kind else { return None };
    let [count, f] = args.as_slice() else { return None };
    let ExprKind::Prim { prim: Prim::Iota, args: n } = &count.kind else { return None };
    let ExprKind::Lambda { params, body } = &f.kind else { return None };
    let [j] = params.as_slice() else { return None };
    let k = j.strip_prefix("__j")?;
    let ExprKind::Index { base, index } = &body.kind else { return None };
    let ExprKind::Binary { op: BinOp::Add, lhs: lo, rhs: jj } = &index.kind else { return None };
    if !is(jj, j) {
        return None;
    }
    let [n] = n.as_slice() else { return None };
    let ExprKind::Binary { op: BinOp::Add, lhs: d, .. } = &n.kind else { return None };
    let ExprKind::Binary { op: BinOp::Sub, lhs: hi, .. } = &d.kind else { return None };
    // (each a name the block binds, or written in its place)
    let names = [format!("__s{k}"), format!("__lo{k}"), format!("__hi{k}")];
    for s in stmts {
        let Stmt::Let { name, mutable: false, ty: None, .. } = s else { return None };
        if !names.contains(name) {
            return None;
        }
    }
    fn of<'a>(x: &'a Expr, stmts: &'a [Stmt], name: &str) -> &'a Expr {
        if is(x, name) {
            for s in stmts {
                if let Stmt::Let { name: n, value, .. } = s
                    && n == name
                {
                    return value;
                }
            }
        }
        x
    }
    let base = of(base, stmts, &names[0]);
    // (`x` itself: a name of the program, not one the block binds)
    if matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0].starts_with("__")) {
        return None;
    }
    Some((base, of(lo, stmts, &names[1]), of(hi, stmts, &names[2])))
}

fn binds(p: &Pattern, name: &str) -> bool {
    match p {
        Pattern::Bind(n, _) => n == name,
        Pattern::As(q, n, _) => n == name || binds(q, name),
        Pattern::Variant { args, .. } | Pattern::Tuple(args, _) | Pattern::Or(args, _) => args.iter().any(|q| binds(q, name)),
        Pattern::Record { fields, .. } => fields.iter().any(|(_, q)| binds(q, name)),
        Pattern::Array { elems, rest, .. } => elems.iter().any(|q| binds(q, name)) || matches!(rest, Some(Some(n)) if n == name),
        // (a route's captures are texts)
        Pattern::Wild(_) | Pattern::Lit(_) | Pattern::Range { .. } | Pattern::Route(..) => false,
    }
}

/// The uses of one name holding a view: `ok(call, j)` says whether the
/// call's argument `j` is a parameter taking a view.
struct Uses<'a> {
    name: &'a str,
    ok: &'a mut dyn FnMut(&Expr, usize) -> bool,
}

fn add(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    Some(a? + b?)
}

impl Uses<'_> {
    /// A read of the bytes whole, made a list there: once, not in a loop.
    fn made(&self, lp: bool) -> Option<u32> {
        (!lp).then_some(1)
    }

    /// The uses in what a slice keeps.
    fn cut(&mut self, c: Cut<'_>, lp: bool) -> Option<u32> {
        c.exprs().into_iter().try_fold(0, |n, x| Some(n + self.expr(x, lp)?))
    }

    fn expr(&mut self, e: &Expr, lp: bool) -> Option<u32> {
        let name = self.name;
        match &e.kind {
            ExprKind::Path(_) if is(e, name) => self.made(lp),
            ExprKind::Path(_) | ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::OpRef(_) | ExprKind::TypeArg(_) => Some(0),
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && is(&args[0], name) => Some(0),
            ExprKind::Index { base, index } if is(base, name) && !matches!(index.kind, ExprKind::Prim { prim: Prim::Range, .. }) => self.expr(index, lp),
            _ if let Some((x, c)) = slice_parts(e)
                && is(x, name) =>
            {
                self.cut(c, lp)
            }
            ExprKind::Call { callee, args } => {
                let mut n = self.expr(callee, lp);
                for (j, a) in args.iter().enumerate() {
                    let c = if is(a, name) && (self.ok)(e, j) {
                        Some(0)
                    } else if let Some((x, c)) = slice_parts(a)
                        && is(x, name)
                    {
                        self.cut(c, lp)
                    } else {
                        self.expr(a, lp)
                    };
                    n = add(n, c);
                }
                n
            }
            // (read by a function made where it stands: not here)
            ExprKind::Lambda { body, .. } => {
                let mut seen = false;
                body.walk(&mut |x| seen |= is(x, name));
                (!seen).then_some(0)
            }
            // stored: the caller makes the list, as before
            ExprKind::Array(xs) | ExprKind::Tuple(xs) if xs.iter().any(|x| is(x, name)) => None,
            ExprKind::Record { fields, .. } if fields.iter().any(|(_, x, _)| is(x, name)) => None,
            ExprKind::With { fields, .. } if fields.iter().any(|(_, x, _)| is(x, name)) => None,
            ExprKind::Array(xs) | ExprKind::Tuple(xs) | ExprKind::Prim { args: xs, .. } => xs.iter().try_fold(0, |n, x| Some(n + self.expr(x, lp)?)),
            ExprKind::Index { base, index } => add(self.expr(base, lp), self.expr(index, lp)),
            ExprKind::Unary { expr, .. } | ExprKind::Field { base: expr, .. } | ExprKind::Named { value: expr, .. } => self.expr(expr, lp),
            ExprKind::Binary { lhs, rhs, .. } => add(self.expr(lhs, lp), self.expr(rhs, lp)),
            ExprKind::Record { fields, .. } => fields.iter().try_fold(0, |n, (_, x, _)| Some(n + self.expr(x, lp)?)),
            ExprKind::With { base, fields } => fields.iter().try_fold(self.expr(base, lp)?, |n, (_, x, _)| Some(n + self.expr(x, lp)?)),
            ExprKind::Match { scrut, arms } => {
                let mut n = self.expr(scrut, lp)?;
                for a in arms {
                    if binds(&a.pat, name) {
                        continue;
                    }
                    if let Some(g) = &a.guard {
                        n += self.expr(g, lp)?;
                    }
                    n += self.expr(&a.body, lp)?;
                }
                Some(n)
            }
            ExprKind::Interp(parts) => parts.iter().try_fold(0, |n, p| match p {
                mimic_syntax::ast::InterpPart::Expr(x) => Some(n + self.expr(x, lp)?),
                _ => Some(n),
            }),
            ExprKind::If { cond, then, els } => {
                let mut n = add(self.expr(cond, lp), self.block(then, lp))?;
                if let Some(x) = els {
                    n += self.expr(x, lp)?;
                }
                Some(n)
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b, lp),
            // (lifted to a function of its own before checking)
            ExprKind::Arms { .. } => None,
            ExprKind::Map(kvs) => kvs.iter().try_fold(0, |n, (k, v)| Some(n + self.expr(k, lp)? + self.expr(v, lp)?)),
        }
    }

    fn block(&mut self, b: &Block, lp: bool) -> Option<u32> {
        self.stmts(&b.stmts, b.tail.as_deref(), lp)
    }

    fn stmts(&mut self, stmts: &[Stmt], tail: Option<&Expr>, lp: bool) -> Option<u32> {
        let name = self.name;
        let mut n = 0u32;
        for (i, s) in stmts.iter().enumerate() {
            match s {
                // a name for it, or for a slice of it
                Stmt::Let { name: t, mutable: false, ty: None, value, .. } if is(value, name) || slice_parts(value).is_some_and(|(x, ..)| is(x, name)) => {
                    if let Some((_, c)) = slice_parts(value) {
                        n += self.cut(c, lp)?;
                    } else {
                        // (a name for all of it: its own uses count as this
                        // one's; more than one copy, one at the `let`)
                        let inner = uses(t, &stmts[i + 1..], tail, lp, self.ok);
                        n += match inner {
                            Some(k) if k <= 1 => k,
                            _ => self.made(lp)?,
                        };
                    }
                    if t == name {
                        return Some(n);
                    }
                }
                Stmt::Let { name: t, value, .. } => {
                    n += self.expr(value, lp)?;
                    if t == name {
                        return Some(n);
                    }
                }
                Stmt::LetTuple { names, value, .. } => {
                    n += self.expr(value, lp)?;
                    if names.iter().any(|t| t == name) {
                        return Some(n);
                    }
                }
                Stmt::LetElse { name: t, value, els, .. } => {
                    n += add(self.expr(value, lp), self.block(els, lp))?;
                    if t == name {
                        return Some(n);
                    }
                }
                Stmt::Assign { name: t, index, value, .. } => {
                    if t == name {
                        return None;
                    }
                    if let Some(x) = index {
                        n += self.expr(x, lp)?;
                    }
                    n += self.expr(value, lp)?;
                }
                Stmt::Return(e, _) => {
                    if let Some(e) = e {
                        n += self.expr(e, lp)?;
                    }
                }
                Stmt::Expr(e) => n += self.expr(e, lp)?,
                Stmt::While { cond, body, .. } => n += add(self.expr(cond, true), self.block(body, true))?,
                Stmt::Break(_) => {}
            }
        }
        if let Some(t) = tail {
            n += self.expr(t, lp)?;
        }
        Some(n)
    }
}

/// How many times the bytes `name` holds are made a list of their own by
/// the statements and tail after its `let` (see the module documentation),
/// or `None` where it cannot be a view. `lp`: inside a loop already.
pub fn uses(name: &str, stmts: &[Stmt], tail: Option<&Expr>, lp: bool, ok: &mut dyn FnMut(&Expr, usize) -> bool) -> Option<u32> {
    Uses { name, ok }.stmts(stmts, tail, lp)
}

/// Whether a type is a list of bytes.
pub fn bytes(t: C) -> bool {
    t == C::Arr(El::U8, 0)
}

/// Whether a list of this type can be read through a view: bytes, or a
/// flat list of numbers or truth values (`MIMIC_LIST_VIEWS=0`: bytes only).
pub fn viewable(t: C) -> bool {
    bytes(t) || (crate::list_views_on() && matches!(t, C::Arr(El::I64 | El::F64 | El::Bool | El::I32 | El::Int(_), 0)))
}

/// Which `[u8]` parameters of each specialisation take a view: those whose
/// bytes the function makes a list of at most once (see [`uses`]), where
/// handing one on counts as free only to a parameter taking a view too. The
/// greatest such set (a function calling itself with a slice of its bytes
/// takes a view), found by dropping what fails until nothing does.
pub fn param_views(p: &Program, specs: &HashMap<Key, Rc<Spec>>) -> HashMap<Key, Vec<bool>> {
    let mut set: HashSet<(Key, usize)> = HashSet::new();
    for (k, s) in specs {
        let FnKind::User(d) = &p.fns[k.0].kind else { continue };
        if d.is_const || d.params.len() != s.params.len() {
            continue;
        }
        for (i, t) in s.params.iter().enumerate() {
            if viewable(*t) {
                set.insert((k.clone(), i));
            }
        }
    }
    loop {
        let mut drop = Vec::new();
        for (k, i) in &set {
            let FnKind::User(d) = &p.fns[k.0].kind else { continue };
            let s = &specs[k];
            let mut ok = |call: &Expr, j: usize| s.calls.get(&id(call)).is_some_and(|c| set.contains(&(c.clone(), j))) && !s.converts.contains(&(id(call), j));
            let n = uses(&d.params[*i].name, &d.body.stmts, d.body.tail.as_deref(), false, &mut ok);
            if n.is_none_or(|n| n > 1) {
                drop.push((k.clone(), *i));
            }
        }
        if drop.is_empty() {
            break;
        }
        for x in drop {
            set.remove(&x);
        }
    }
    let mut out: HashMap<Key, Vec<bool>> = HashMap::new();
    for (k, i) in set {
        let n = specs[&k].params.len();
        out.entry(k).or_insert_with(|| vec![false; n])[i] = true;
    }
    out
}

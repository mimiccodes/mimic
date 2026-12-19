//! Parameters a function only borrows: a list of numbers it reads (its
//! elements, its length, a map or a reduction over it, handed on to a
//! function that only borrows it in turn) and never keeps, gives back or
//! changes, whatever the function gives (a number, a list, a record).
//!
//! A list a caller makes only to lend it to such a parameter is gone from
//! the callee's view when the call returns, so it may live on the caller's
//! stack (escape analysis, `mimic_ir::escape`; the old path's
//! `lend_on_stack`). Purity is not asked: what the function does besides
//! cannot reach the list but through the reads above.

use super::*;
use mimic_syntax::ast::{Expr, ExprKind};
use mimic_syntax::glyphs::Prim;

impl<'ctx> Cg<'ctx, '_> {
    /// Whether parameter `j` of specialisation `k` is only borrowed (see
    /// the module's comment). A recursion back to it takes it to hold
    /// while it is worked out; when it does not, every answer given
    /// meanwhile is withdrawn.
    pub(crate) fn borrows(&mut self, k: &Key, j: usize) -> bool {
        if let Some(&ok) = self.borrow_oks.get(&(k.clone(), j)) {
            return ok;
        }
        let before: HashSet<(Key, usize)> = self.borrow_oks.keys().cloned().collect();
        self.borrow_oks.insert((k.clone(), j), true);
        let ok = match self.borrow_uses(k, j) {
            Some(others) => others.iter().all(|(k2, i)| self.borrows(k2, *i)),
            None => false,
        };
        if !ok {
            for (key, v) in self.borrow_oks.iter_mut() {
                if !before.contains(key) {
                    *v = false;
                }
            }
        }
        self.borrow_oks.insert((k.clone(), j), ok);
        ok
    }

    /// When parameter `j` of `k` is only read, the parameters it is handed
    /// on to (which must only borrow it as well); None when it is used any
    /// other way. Lambdas may read it only as the function of a map or a
    /// reduction, which lives as long as that (not a map building a
    /// screen's rows: that keeps its function for the next frame).
    fn borrow_uses(&self, k: &Key, j: usize) -> Option<Vec<(Key, usize)>> {
        let FnKind::User(decl) = &self.p.fns[k.0].kind else { return None };
        let spec = self.specs.get(k)?;
        let t = *spec.params.get(j)?;
        if decl.is_const || decl.export_c || !matches!(t, Ty::Arr(El::I64 | El::F64 | El::Bool, _)) || fixed(t).is_some() || self.plan.entered.contains(&k.0) || self.plan.wide.contains(&k.0) {
            return None;
        }
        let name = decl.params[j].name.as_str();
        // (another binding of the name would hide it)
        let mut bound = Vec::new();
        decl.body.bound_names(&mut bound);
        if bound.iter().any(|b| b == name) {
            return None;
        }
        let module = self.p.fns[k.0].module;
        let is_name = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let num = |x: &Expr| matches!(spec.exprs.get(&id(x)), Some(Ty::I64 | Ty::F64 | Ty::Bool));
        // the lambdas run only within a map or reduction over numbers
        let mut inner: HashSet<usize> = HashSet::new();
        decl.body.walk(&mut |x| {
            if let ExprKind::Prim { prim: Prim::Each | Prim::Gather | Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum, args } = &x.kind
                && spec.exprs.get(&id(x)).is_some_and(|t| !self.screen_rows(*t))
            {
                for a in args.iter().skip(1) {
                    if matches!(a.kind, ExprKind::Lambda { .. }) {
                        inner.insert(id(a));
                    }
                }
            }
        });
        let (mut total, mut fine, mut bad) = (0usize, 0usize, false);
        let mut others = Vec::new();
        decl.body.walk(&mut |x| match &x.kind {
            ExprKind::Path(_) if is_name(x) => total += 1,
            ExprKind::Lambda { .. } | ExprKind::Arms { .. } if !inner.contains(&id(x)) => {
                let mut inside = false;
                x.walk(&mut |y| inside |= is_name(y));
                bad |= inside;
            }
            ExprKind::Index { base, index } if is_name(base) && num(index) && num(x) => fine += 1,
            ExprKind::Prim { prim: Prim::Len | Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum, args } if args.len() == 1 && is_name(&args[0]) && num(x) => fine += 1,
            // (a map over it: a new list of what its function gives)
            ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 && is_name(&args[0]) && !is_name(&args[1]) && spec.exprs.get(&id(x)).is_some_and(|t| matches!(t, Ty::Arr(El::I64 | El::F64 | El::Bool, _)) && !self.screen_rows(*t)) => fine += 1,
            ExprKind::Call { callee, args } if args.iter().any(is_name) => {
                let at: Vec<usize> = (0..args.len()).filter(|i| is_name(&args[*i])).collect();
                let g = match &callee.kind {
                    ExprKind::Path(cp) => match self.p.lookup(module, cp) {
                        Some(Resolved::Fn(g)) => Some(g),
                        _ => None,
                    },
                    _ => None,
                };
                if let (Some(g), [i]) = (g, at.as_slice())
                    && matches!(self.p.fns[g].kind, FnKind::User(_))
                    && self.purity.future_call(self.p, module, Some(k.0), x).is_none()
                    && let Some(k2) = spec.calls.get(&id(x))
                    && k2.0 == g
                    && !spec.converts.contains(&(id(x), *i))
                {
                    fine += 1;
                    if !(k2 == k && *i == j) {
                        others.push((k2.clone(), *i));
                    }
                }
            }
            _ => {}
        });
        (!bad && total == fine).then_some(others)
    }

    /// Whether the call at `site` (in a body of types `spec`) may lend its
    /// argument `i`, a list of numbers, from a stack block: the callee only
    /// borrows it, runs here (not forked, not on the net) and neither takes
    /// it over nor is handed a converted copy.
    pub(crate) fn lends_at(&mut self, spec: &Rc<Spec>, site: usize, i: usize) -> bool {
        let Some(k) = spec.calls.get(&site).cloned() else { return false };
        if !matches!(self.p.fns[k.0].kind, FnKind::User(_)) || self.fj.kinds.contains_key(&site) || spec.converts.contains(&(site, i)) {
            return false;
        }
        if self.plan.entered.contains(&k.0) || self.plan.wide.contains(&k.0) {
            return false;
        }
        if self.consumed(&k).get(i).copied().unwrap_or(true) {
            return false;
        }
        self.borrows(&k, i)
    }
}

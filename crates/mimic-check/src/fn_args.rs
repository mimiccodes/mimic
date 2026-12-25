//! A function given a function it only calls or maps with, called from
//! another module (or the standard library's, `sort_by(xs, x => -x)`),
//! copied for that argument: desugar's `specialise_fn_args` does this
//! within one module, before names are resolved across modules; here the
//! module tree is known, so a call `vec::apply(xs, g)` finds `apply` in
//! module `vec`. The copy (`apply·spec·x1`) goes where the function is,
//! so its body means what it meant; a lambda becomes a hidden function
//! where it is written (`apply·fn·x1·f`), so its body does too, and the
//! copy calls it by a path from its own module. A function named at the
//! call is called directly when it is in the copy's module, and through a
//! hidden function where the call is written otherwise (it may be private
//! there). Names with `·` cannot be written in a program, and such paths
//! skip the privacy check (`resolve_depth`).

use crate::{FnId, FnKind, ModId, Program, Resolved};
use mimic_syntax::ast::*;
use mimic_syntax::desugar::{fn_arg_copy, fn_params_called, inline_fn_lets, lambda_captures, lift_arg_lambda};
use std::collections::HashMap;

/// A function to register once the bodies are rewritten.
struct Pending {
    module: ModId,
    file: usize,
    decl: FnDecl,
}

/// Whether a type means the same in every module: built from the
/// language's own types only (a record or union name may name another
/// type, or none, where a lambda is lifted).
fn plain_type(t: &Type) -> bool {
    match t {
        Type::Named(n, _) => matches!(n.as_str(), "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize" | "usize" | "f32" | "f64" | "bool" | "str"),
        Type::App(..) | Type::Ptr(..) => false,
        Type::Array(x, _) | Type::Sized(x, _, _) | Type::Shaped(x, _, _) => plain_type(x),
        Type::Map(a, b, _) => plain_type(a) && plain_type(b),
        Type::Tuple(ts, _) => ts.iter().all(plain_type),
        Type::Fn(ps, r, _) => ps.iter().all(plain_type) && r.as_deref().is_none_or(plain_type),
    }
}

impl Program {
    /// See the module's documentation. At most 64 copies, four rounds (a
    /// copy's lambdas may call another such function).
    pub fn specialise_across_modules(&mut self) {
        let mut counter = 0usize;
        let mut made = 0usize;
        // (function, parameter, function given) → (copy's module, copy's name)
        let mut shared: HashMap<(FnId, usize, FnId), String> = HashMap::new();
        for round in 0..4 {
            let cands: HashMap<FnId, (Vec<usize>, usize)> = (0..self.fns.len())
                .filter_map(|g| match &self.fns[g].kind {
                    FnKind::User(d) => {
                        let pos = fn_params_called(d);
                        (!pos.is_empty()).then_some((g, (pos, d.params.len())))
                    }
                    FnKind::Extern { .. } => None,
                })
                .collect();
            if cands.is_empty() || made >= 64 {
                return;
            }
            let n = self.fns.len();
            if round == 0 {
                for fid in 0..n {
                    self.inline_lets(fid, &cands);
                }
            }
            let mut pending: Vec<Pending> = Vec::new();
            for fid in 0..n {
                let FnKind::User(d) = &mut self.fns[fid].kind else { continue };
                let body = std::mem::take(&mut d.body);
                let mut f = FnDecl { body, ..d.clone() };
                self.rewrite_calls(fid, &mut f, &cands, &mut pending, &mut shared, &mut counter, &mut made);
                if let FnKind::User(d) = &mut self.fns[fid].kind {
                    d.body = f.body;
                }
            }
            if pending.is_empty() {
                return;
            }
            let mut diags = Vec::new();
            for p in pending {
                let span = p.decl.span;
                let name = p.decl.name.clone();
                self.register_fn(p.module, &name, false, FnKind::User(p.decl), p.file, span, &mut diags);
            }
            debug_assert!(diags.is_empty());
        }
    }

    /// desugar's `inline_fn_lets` with names resolved: `let g = x => x * k`
    /// passed once to such a function of another module.
    fn inline_lets(&mut self, fid: FnId, cands: &HashMap<FnId, (Vec<usize>, usize)>) {
        let module = self.fns[fid].module;
        let FnKind::User(d) = &mut self.fns[fid].kind else { return };
        let body = std::mem::take(&mut d.body);
        let mut f = FnDecl { body, ..d.clone() };
        let cand = |cp: &[String], n: usize| match self.lookup(module, cp) {
            Some(Resolved::Fn(g)) => cands.get(&g).filter(|(_, np)| *np == n).map(|(pos, _)| pos.clone()),
            _ => None,
        };
        let is_fn = |p: &[String]| matches!(self.lookup(module, p), Some(Resolved::Fn(h)) if matches!(self.fns[h].kind, FnKind::User(_)));
        inline_fn_lets(&mut f, &cand, &is_fn);
        if let FnKind::User(d) = &mut self.fns[fid].kind {
            d.body = f.body;
        }
    }

    /// The path naming `name` in module `to`, as seen from `from`: up with
    /// `super` to the nearest module both are in, then down; from another
    /// package, from that package's root (`None` when a name on the way
    /// would be taken for it).
    fn hidden_path(&self, from: ModId, to: ModId, name: &str) -> Option<Vec<String>> {
        let up = |m: ModId| {
            let mut v = vec![m];
            while let Some(p) = self.mods[*v.last().unwrap()].parent {
                v.push(p);
            }
            v
        };
        let (fa, ta) = (up(from), up(to));
        let mut segs: Vec<String> = Vec::new();
        let below = match fa.iter().position(|m| ta.contains(m)) {
            Some(k) => {
                segs.extend(std::iter::repeat_n("super".to_string(), k));
                ta.iter().position(|m| *m == fa[k]).unwrap()
            }
            None => {
                let root = *ta.last().unwrap();
                let rname = self.mods[root].name.clone();
                if self.roots.get(&rname) != Some(&root) || rname == "self" || rname == "super" {
                    return None;
                }
                if fa.iter().any(|&c| self.local(c, &rname).is_some() || self.mods[c].uses.contains_key(&rname)) {
                    return None;
                }
                segs.push(rname);
                ta.len() - 1
            }
        };
        segs.extend(ta[..below].iter().rev().map(|&m| self.mods[m].name.clone()));
        segs.push(name.to_string());
        Some(segs)
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_calls(
        &self,
        fid: FnId,
        f: &mut FnDecl,
        cands: &HashMap<FnId, (Vec<usize>, usize)>,
        pending: &mut Vec<Pending>,
        shared: &mut HashMap<(FnId, usize, FnId), String>,
        counter: &mut usize,
        made: &mut usize,
    ) {
        let (module, file) = (self.fns[fid].module, self.fns[fid].file);
        let mut locals: Vec<String> = f.params.iter().map(|q| q.name.clone()).collect();
        f.body.bound_names(&mut locals);
        let caller_tp = f.type_params.clone();
        f.body.walk_mut(&mut |e| {
            if *made >= 64 {
                return;
            }
            let ExprKind::Call { callee, args } = &mut e.kind else { return };
            let ExprKind::Path(cp) = &callee.kind else { return };
            if (cp.len() == 1 && locals.contains(&cp[0])) || args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. })) {
                return;
            }
            let Some(Resolved::Fn(gid)) = self.lookup(module, cp) else { return };
            // (a call of the function itself: its body is out being rewritten)
            if gid == fid {
                return;
            }
            let Some((pos, np)) = cands.get(&gid) else { return };
            let FnKind::User(g) = &self.fns[gid].kind else { return };
            if args.len() != *np {
                return;
            }
            let gmod = self.fns[gid].module;
            let mut g_locals: Vec<String> = g.params.iter().map(|q| q.name.clone()).collect();
            g.body.bound_names(&mut g_locals);
            for &i in pos {
                let span = args[i].span;
                let path = |p: Vec<String>| Expr { kind: ExprKind::Path(p), span };
                // what is passed: a lambda, or a function (in the copy's
                // module: called by name; elsewhere: through a lambda here)
                let named = match &args[i].kind {
                    ExprKind::Path(hp) if !(hp.len() == 1 && locals.contains(&hp[0])) => match self.lookup(module, hp) {
                        Some(Resolved::Fn(h)) if matches!(self.fns[h].kind, FnKind::User(_)) => Some((h, hp.clone())),
                        _ => continue,
                    },
                    ExprKind::Lambda { .. } => None,
                    _ => continue,
                };
                let direct = named.as_ref().filter(|(h, _)| self.fns[*h].module == gmod && !g_locals.contains(&self.fns[*h].name)).map(|(h, _)| *h);
                let (params, body): (Vec<String>, Expr) = match (&args[i].kind, &named) {
                    (ExprKind::Lambda { params, body }, _) => (params.clone(), (**body).clone()),
                    (_, Some((h, hp))) => {
                        let ps: Vec<String> = (0..self.fns[*h].arity()).map(|k| format!("fnarg·x{k}")).collect();
                        let call = ExprKind::Call { callee: Box::new(path(hp.clone())), args: ps.iter().map(|p| path(vec![p.clone()])).collect() };
                        (ps, Expr { kind: call, span })
                    }
                    _ => continue,
                };
                let caps = match direct {
                    Some(_) => vec![],
                    None => match lambda_captures(&params, &body, span, &locals) {
                        Some(c) => c,
                        None => continue,
                    },
                };
                let key = named.as_ref().map(|(h, _)| (gid, i, *h));
                let copy_name = match key.and_then(|k| shared.get(&k)) {
                    Some(n) => n.clone(),
                    None => {
                        *counter += 1;
                        let copy_name = format!("{}·spec·x{counter}", g.name);
                        let lifted = format!("{}·fn·x{counter}·{}", g.name, g.params[i].name);
                        let called = match direct {
                            Some(h) => vec![self.fns[h].name.clone()],
                            None => match self.hidden_path(gmod, module, &lifted) {
                                Some(p) if !g_locals.contains(&p[0]) => p,
                                _ => continue,
                            },
                        };
                        if self.hidden_path(module, gmod, &copy_name).is_none() {
                            continue;
                        }
                        if direct.is_none() {
                            let decl = lift_arg_lambda(g, i, &lifted, &params, &body, &caps, caller_tp.clone(), span, plain_type);
                            pending.push(Pending { module, file, decl });
                        }
                        let cap_params: Vec<String> = (0..caps.len()).map(|k| format!("fncap·x{counter}·{k}")).collect();
                        let copy = fn_arg_copy(g, i, &copy_name, called, &cap_params, &format!("fnarg·x{counter}"), span);
                        pending.push(Pending { module: gmod, file: self.fns[gid].file, decl: copy });
                        *made += 1;
                        if let Some(k) = key {
                            shared.insert(k, copy_name.clone());
                        }
                        copy_name
                    }
                };
                callee.kind = ExprKind::Path(self.hidden_path(module, gmod, &copy_name).unwrap());
                args.remove(i);
                args.extend(caps.iter().map(|c| path(vec![c.clone()])));
                return;
            }
        });
    }
}

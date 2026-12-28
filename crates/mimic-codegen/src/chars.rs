//! Chars views: `f(chars(s), …)` with `f` only reading the list.
//!
//! A scan over a text written as a recursion over its characters
//! (`check(chars(s), 0, [], 0)`, reading `cs[i]` and `≢ cs`) made the list of
//! one-letter strings first, a pointer per character, and released every one
//! of them after. When the parameter is only indexed by a number, measured,
//! or handed on as it is to a function that reads it only so in turn (itself,
//! `skip(cs, i, is_digit)`), the function is compiled a second time with the text itself
//! in that parameter: `≢ cs` is the text's length and `cs[i]` the shared
//! one-letter string of its byte `i`. That holds for a text of ASCII alone
//! (a character a byte), which the call checks first; any other text makes
//! the list and calls the ordinary version.

use super::*;
use mimic_syntax::ast::{Expr, ExprKind};
use mimic_syntax::glyphs::Prim;

/// How a call goes to a version over a chars view.
#[derive(Clone, Copy)]
pub(crate) enum CharsAlt<'ctx> {
    /// the call's text at argument `.0`: the view version when `.1` (all
    /// ASCII) holds, else the ordinary one with the list
    Branch(usize, IntValue<'ctx>),
    /// a view version handing its view on as argument `.0`
    View(usize),
}

impl<'ctx> Cg<'ctx, '_> {
    /// Whether parameter `j` of `k` is only read as characters: indexed by a
    /// number, measured, or handed on as it is to a parameter of a function
    /// (itself too) that is only read so in turn (outside lambdas).
    pub(crate) fn chars_ok(&mut self, k: &Key, j: usize) -> bool {
        if let Some(&ok) = self.chars_oks.get(&(k.clone(), j)) {
            return ok;
        }
        // (taken to hold while it is worked out: a recursion comes back to
        // it; when it does not hold, every answer given meanwhile is
        // withdrawn)
        let before: HashSet<(Key, usize)> = self.chars_oks.keys().cloned().collect();
        self.chars_oks.insert((k.clone(), j), true);
        let ok = match self.chars_uses(k, j) {
            Some(others) => others.iter().all(|(k2, i)| self.chars_ok(k2, *i)),
            None => false,
        };
        if !ok {
            for (key, v) in self.chars_oks.iter_mut() {
                if !before.contains(key) {
                    *v = false;
                }
            }
        }
        self.chars_oks.insert((k.clone(), j), ok);
        ok
    }

    /// When parameter `j` of `k` is only read as characters, the parameters
    /// it is handed on to (which must be so as well); None when it is used
    /// any other way. (A call it goes to is an ordinary one: not of a
    /// recursion run on the net or split over the cores, nor a task.)
    fn chars_uses(&self, k: &Key, j: usize) -> Option<Vec<(Key, usize)>> {
        let FnKind::User(decl) = &self.p.fns[k.0].kind else { return None };
        let spec = self.specs.get(k)?;
        if decl.is_const || spec.params.get(j) != Some(&Ty::Arr(El::Str, 0)) || !self.heap_ok_target() {
            return None;
        }
        let name = decl.params[j].name.as_str();
        let module = self.p.fns[k.0].module;
        let is_name = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let (mut total, mut fine, mut bad) = (0usize, 0usize, false);
        let mut others = Vec::new();
        decl.body.walk(&mut |x| match &x.kind {
            ExprKind::Path(_) if is_name(x) => total += 1,
            ExprKind::Lambda { .. } | ExprKind::Arms { .. } => {
                // (a closure keeps a copy of what it captures: a list there)
                let mut inside = false;
                x.walk(&mut |y| inside |= is_name(y));
                bad |= inside;
            }
            ExprKind::Index { base, index } if is_name(base) && spec.exprs.get(&id(&**index)) == Some(&Ty::I64) => fine += 1,
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && is_name(&args[0]) => fine += 1,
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
                    && !self.plan.entered.contains(&g)
                    && !self.plan.wide.contains(&g)
                    && self.purity.future_call(self.p, module, Some(k.0), x).is_none()
                    && let Some(k2) = spec.calls.get(&id(x))
                    && k2.0 == g
                {
                    fine += 1;
                    if !(k2 == k && *i == j) {
                        others.push((k2.clone(), *i));
                    }
                }
            }
            _ => {}
        });
        (!bad && total > 0 && total == fine).then_some(others)
    }

    /// A call `f(…, chars(s), …)` that can go to `f`'s version over a view:
    /// the argument's position. (Not one forked, nor one counting its depth:
    /// the view version is an ordinary call.)
    pub(crate) fn chars_site(&mut self, e: &Expr, fid: FnId, args: &[Expr]) -> Option<usize> {
        (0..args.len()).find(|&j| self.prelude_call(&args[j], "chars").is_some_and(|s| self.ty_of(s) == Ty::Arr(El::Char, 0)) && self.chars_call_ok(id(e), fid, j))
    }

    /// Whether call `site` of `fid` can take a view as argument `j`.
    pub(crate) fn chars_call_ok(&mut self, site: usize, fid: FnId, j: usize) -> bool {
        if !matches!(self.p.fns[fid].kind, FnKind::User(_)) || !self.heap_ok() {
            return false;
        }
        if self.fj.kinds.contains_key(&site) || !matches!(self.kind_for(fid), Kind::Plain | Kind::Seq) {
            return false;
        }
        let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&site)).cloned() else { return false };
        k.0 == fid && !self.cur_spec.as_ref().is_some_and(|sp| sp.converts.contains(&(site, j))) && self.chars_ok(&k, j)
    }

    /// An IR value `chars(s)` (`i`, embedded) whose one use is as an
    /// argument of a call in the same region that can take a view there
    /// (dropped after, nothing else): that argument's position.
    pub(crate) fn ir_chars_use(&mut self, body: &mimic_ir::Region, r: &mimic_ir::Region, i: &mimic_ir::Inst) -> Option<usize> {
        use mimic_ir::{Inst, Op, Region, Val};
        let Op::Embed { ctx: ectx, .. } = &i.op else { return None };
        let v = i.dst;
        fn collect<'a>(r: &'a Region, v: Val, uses: &mut Vec<&'a Inst>, res: &mut bool) {
            *res |= r.result == Some(v);
            for x in &r.insts {
                if x.op.operands().contains(&v) {
                    uses.push(x);
                }
                for sub in x.op.regions() {
                    collect(sub, v, uses, res);
                }
            }
        }
        let (mut uses, mut res) = (Vec::new(), false);
        collect(body, v, &mut uses, &mut res);
        collect(r, v, &mut Vec::new(), &mut res);
        if res {
            return None;
        }
        let mut call = None;
        for u in uses {
            match &u.op {
                Op::Drop(_) => {}
                Op::Call { site, callee, args, ctx, .. }
                    if call.is_none() && ctx == ectx && args.iter().filter(|a| **a == v).count() == 1 && r.insts.iter().any(|x| matches!(&x.op, Op::Call { site: s, .. } if s == site)) =>
                {
                    call = Some((*site, *callee, args.iter().position(|a| *a == v)?));
                }
                _ => return None,
            }
        }
        let (site, callee, j) = call?;
        self.chars_call_ok(site, callee, j).then_some(j)
    }

    /// In a view version, or where a chars variable is its text: the
    /// argument a call hands the view on as (to a version over it).
    pub(crate) fn chars_passed(&mut self, site: usize, fid: FnId, args: &[Expr]) -> Option<usize> {
        if self.chars_mode.is_some() {
            return args.iter().position(|a| self.chars_view(a));
        }
        let j = args.iter().position(|a| self.chars_view(a))?;
        self.chars_call_ok(site, fid, j).then_some(j)
    }

    /// The argument `chars(s)` of such a call: `s` (held, all ASCII) or its
    /// list (made, any other text), either one owned; and which it is.
    pub(crate) fn chars_arg(&mut self, a: &Expr) -> R<(V<'ctx>, IntValue<'ctx>)> {
        let s = self.prelude_call(a, "chars").ok_or("internal compiler error: not chars(s)")?;
        let t = self.expr(s)?;
        let t = self.boxed(t)?;
        let tp = self.basic(t).into_pointer_value();
        let ascii = self.call_rt("mim_text_ascii", &[tp.into()])?.ok_or("internal compiler error: ascii")?.into_int_value();
        let ascii = self.b.build_int_compare(IntPredicate::NE, ascii, self.ctx.i64_type().const_zero(), "ascii").s()?;
        let f = self.cur_fn.unwrap();
        let view = self.ctx.append_basic_block(f, "chars_view");
        let list = self.ctx.append_basic_block(f, "chars_list");
        let done = self.ctx.append_basic_block(f, "chars_arg");
        self.b.build_conditional_branch(ascii, view, list).s()?;
        self.b.position_at_end(view);
        self.call_rt("mim_retain", &[tp.into()])?;
        let view_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(list);
        let l = self.call_rt("mim_std_chars", &[tp.into()])?.ok_or("internal compiler error: chars")?;
        let list_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "chars_arg").s()?;
        phi.add_incoming(&[(&tp, view_end), (&l, list_end)]);
        self.drop_tmp(t)?;
        Ok((V::P(phi.as_basic_value().into_pointer_value(), true), ascii))
    }

    /// The version of `k` over a view in parameter `j`, declared on first use.
    pub(crate) fn request_chars(&mut self, k: &Key, kind: Kind, j: usize, parts: bool) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.chars_fns.get(&(k.clone(), kind, j, parts)) {
            return Ok(*f);
        }
        if kind.has_depth() || kind == Kind::NetWrap {
            return Err("internal compiler error: a chars view call of the wrong kind".into());
        }
        let s = self.spec(k)?;
        let ty = if parts {
            let es = self.parts_tys(s.ret).ok_or("internal compiler error: not a tuple of parts")?;
            let ps: Vec<BasicMetadataTypeEnum> = s.params.iter().map(|t| self.repr(*t).into()).collect();
            self.parts_struct(&es).fn_type(&ps, false)
        } else {
            self.fn_type(&s.params, s.ret)
        };
        let name = format!("{}${}.chars{j}{}", self.p.fns[k.0].symbol, ty_suffix(&k.1), if parts { ".parts" } else { "" });
        let f = self.module.add_function(&name, ty, Some(Linkage::Internal));
        self.chars_fns.insert((k.clone(), kind, j, parts), f);
        self.chars_queue.push((k.clone(), kind, j, parts));
        Ok(f)
    }

    /// Whether `e` names the view of the version being compiled.
    pub(crate) fn chars_view(&self, e: &Expr) -> bool {
        let ExprKind::Path(p) = &e.kind else { return false };
        if p.len() != 1 {
            return false;
        }
        if self.chars_slot.is_some() {
            return self.lookup(&p[0]).map(|l| l.slot) == self.chars_slot;
        }
        matches!(&self.dual, Some((n, Dual::View)) if *n == p[0]) && self.lookup(&p[0]).is_some()
    }

    /// The view's text (lent).
    fn chars_text(&mut self) -> R<PointerValue<'ctx>> {
        let slot = match (self.chars_slot, &self.dual) {
            (Some(s), _) => s,
            (None, Some((n, Dual::View))) => self.lookup(n).ok_or("internal compiler error: no chars variable")?.slot,
            _ => return Err("internal compiler error: no chars view".into()),
        };
        Ok(self.b.build_load(self.ptr, slot, "view").s()?.into_pointer_value())
    }

    /// `≢ cs` of the view: its text's length.
    pub(crate) fn chars_len(&mut self) -> R<IntValue<'ctx>> {
        let t = self.chars_text()?;
        let n = self.b.build_load(self.ctx.i64_type(), self.b.build_struct_gep(self.val_ty(), t, 3, "").s()?, "len").s()?;
        self.tbaa(n, "header")?;
        Ok(n.into_int_value())
    }

    /// The byte of `cs[i]` of the view (checked against its length, the
    /// list's error past it), as an i64.
    pub(crate) fn chars_byte(&mut self, index: &Expr) -> R<IntValue<'ctx>> {
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let i = self.expr(index)?;
        let i = self.to_i64(i)?;
        let t = self.chars_text()?;
        let n = self.chars_len()?;
        let ok = self.b.build_int_compare(IntPredicate::ULT, i, n, "").s()?;
        let f = self.cur_fn.unwrap();
        let fast = self.ctx.append_basic_block(f, "chars_at");
        let bad = self.ctx.append_basic_block(f, "chars_bad");
        self.b.build_conditional_branch(ok, fast, bad).s()?;
        self.b.position_at_end(bad);
        self.call_rt("mim_text_index_fail", &[t.into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), t, &[i32t.const_int(1, false)], "data").s()? };
        let bp = unsafe { self.b.build_in_bounds_gep(i8t, data, &[i], "").s()? };
        let c = self.b.build_load(i8t, bp, "ch").s()?.into_int_value();
        self.b.build_int_z_extend(c, i64t, "").s()
    }

    /// `cs[i]` of the view: the shared one-letter string of its byte (lent:
    /// it lives as long as the program).
    pub(crate) fn chars_at(&mut self, index: &Expr) -> R<V<'ctx>> {
        let c = self.chars_byte(index)?;
        let (tab, at) = self.letters();
        let x = unsafe { self.b.build_in_bounds_gep(at, tab, &[self.ctx.i64_type().const_zero(), c], "letter").s()? };
        Ok(V::P(x, false))
    }
}

/// What a chars variable (`let cs = chars(s)`, see `dual_lets`) holds
/// where code reading it is compiled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Dual {
    /// not known: the expression reading it is made twice (dual_expr)
    Unknown,
    /// its text, all ASCII: read as a view
    View,
    /// the list of one-letter texts, as before
    List,
}

impl<'ctx> Cg<'ctx, '_> {
    /// The `let cs = chars(s)` of the function being compiled (its body's
    /// own statements) to keep as the text itself where the text is ASCII:
    /// the name bound nowhere else in the function, and every read of it
    /// one a view answers (`cs[i]` by a number, `≢ cs`, handed to a function
    /// reading it as a view, in lambdas too), with at most one other (made
    /// a list there, as `chars` made it before) outside lambdas and loops.
    /// The ids of their values.
    pub(crate) fn dual_lets(&mut self, k: &Key) -> HashSet<usize> {
        let mut out = HashSet::new();
        let FnKind::User(decl) = &self.p.fns[k.0].kind else { return out };
        if !self.heap_ok_target() {
            return out;
        }
        let body = &decl.body;
        let mut bound = Vec::new();
        body.bound_names(&mut bound);
        bound.extend(decl.params.iter().map(|p| p.name.clone()));
        // (reads outside lambdas and loops: made once)
        let mut once: HashSet<usize> = HashSet::new();
        let top = |x: &Expr, once: &mut HashSet<usize>| {
            let mut inner = HashSet::new();
            x.walk(&mut |y| match &y.kind {
                ExprKind::Lambda { body, .. } => body.walk(&mut |z| {
                    inner.insert(id(z));
                }),
                ExprKind::Arms { body, .. } => body.walk(&mut |z| {
                    inner.insert(id(z));
                }),
                _ => {}
            });
            x.walk(&mut |y| {
                if !inner.contains(&id(y)) {
                    once.insert(id(y));
                }
            });
        };
        for s in &body.stmts {
            match s {
                Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) | Stmt::LetElse { value, .. } => top(value, &mut once),
                Stmt::Return(Some(value), _) => top(value, &mut once),
                _ => {}
            }
        }
        if let Some(t) = &body.tail {
            top(t, &mut once);
        }
        for s in &body.stmts {
            let Stmt::Let { name, mutable: false, ty: None, value, .. } = s else { continue };
            if bound.iter().filter(|n| *n == name).count() != 1 {
                continue;
            }
            let Some(a) = self.prelude_call(value, "chars") else { continue };
            if self.ty_of(a) != Ty::Arr(El::Char, 0) || self.ty_of(value) != Ty::Arr(El::Str, 0) {
                continue;
            }
            let Some((fine, rest)) = self.dual_reads(name, &|f: &mut dyn FnMut(&Expr)| body.walk(f)) else { continue };
            if fine == 0 || rest.len() > 1 || rest.iter().any(|i| !once.contains(i)) {
                continue;
            }
            out.insert(id(value));
        }
        out
    }

    /// The reads of chars variable `name` in what `visit` walks: how many a
    /// view answers (`cs[i]`, `≢ cs`, handed to a function reading it as a
    /// view, `cs ¨ (c => …)` with a light body, `cs ↑ k`, `cs ↓ k`), and the
    /// ids of the others (where the list is made).
    pub(crate) fn dual_reads(&mut self, name: &str, visit: &dyn Fn(&mut dyn FnMut(&Expr))) -> Option<(usize, Vec<usize>)> {
        let is_name = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let mut fine = 0usize;
        let mut handled: HashSet<usize> = HashSet::new();
        let mut calls = Vec::new();
        let mut all = Vec::new();
        visit(&mut |x: &Expr| {
            if is_name(x) {
                all.push(id(x));
            }
            match &x.kind {
                ExprKind::Index { base, index } if is_name(base) && self.ty_of(index) == Ty::I64 => {
                    fine += 1;
                    handled.insert(id(&**base));
                }
                ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && is_name(&args[0]) => {
                    fine += 1;
                    handled.insert(id(&args[0]));
                }
                ExprKind::Prim { prim: Prim::Each, args } if args.len() == 2 && is_name(&args[0]) && self.chars_each_ok(&args[1]) => {
                    fine += 1;
                    handled.insert(id(&args[0]));
                }
                ExprKind::Prim { prim: Prim::Take | Prim::Drop, args } if args.len() == 2 => {
                    for (a, b) in [(&args[0], &args[1]), (&args[1], &args[0])] {
                        if is_name(a) && !is_name(b) && self.ty_of(b) == Ty::I64 {
                            fine += 1;
                            handled.insert(id(a));
                        }
                    }
                }
                ExprKind::Call { callee, args } if args.iter().filter(|a| is_name(a)).count() == 1 => {
                    let j = args.iter().position(is_name).unwrap_or(0);
                    if let ExprKind::Path(cp) = &callee.kind
                        && let Some(Resolved::Fn(g)) = self.p.lookup(self.cur_mod, cp)
                    {
                        calls.push((id(x), g, j, id(&args[j])));
                    }
                }
                _ => {}
            }
        });
        for (site, g, j, arg) in calls {
            if self.chars_call_ok(site, g, j) {
                fine += 1;
                handled.insert(arg);
            }
        }
        Some((fine, all.into_iter().filter(|i| !handled.contains(i)).collect()))
    }

    /// `cs ¨ f` over a chars variable worked on its bytes: a lambda of one
    /// parameter whose body is light (no list work, no heavy call: a heavy
    /// one keeps the parallel map over the list).
    pub(crate) fn chars_each_ok(&self, f: &Expr) -> bool {
        let ExprKind::Lambda { params, body } = &f.kind else { return false };
        params.len() == 1 && !mimic_ir::heavy_body(self.p, self.cur_mod, body) && matches!(self.ty_of(body), Ty::I64 | Ty::F64 | Ty::Arr(El::Char, 0))
    }

    /// A chars variable that is its text, mapped or taken from (`cs ¨ (c
    /// => …)`, `cs ↑ k`, `cs ↓ k`): over its bytes, no list of its letters
    /// made. The map calls its function on the letter of each byte (the
    /// table of #371) and writes the numbers or texts it gives into the
    /// new list; a take or drop makes the list of the letters it keeps
    /// only. None: not such an expression (the list made, as before).
    pub(crate) fn chars_view_prim(&mut self, e: &Expr, ty: Ty) -> R<Option<V<'ctx>>> {
        let ExprKind::Prim { prim, args } = &e.kind else { return Ok(None) };
        if args.len() != 2 {
            return Ok(None);
        }
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        match prim {
            Prim::Each if self.chars_view(&args[0]) && self.chars_each_ok(&args[1]) => {
                let ExprKind::Lambda { params, body } = &args[1].kind else { return Ok(None) };
                let (dt, el) = match self.ty_of(body) {
                    Ty::I64 => (0, Ty::Arr(El::I64, 0)),
                    Ty::F64 => (1, Ty::Arr(El::F64, 0)),
                    _ => (4, Ty::Arr(El::Str, 0)),
                };
                if ty != el && ty != Ty::Dyn {
                    return Ok(None);
                }
                let caps = self.captures(params, body);
                let (f, pts, rt) = self.lambda_fn_with(&args[1], &caps)?;
                if pts.first() != Some(&Ty::Arr(El::Char, 0)) {
                    return Ok(None);
                }
                let mut capv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
                for (name, _) in &caps {
                    let l = self.lookup(name).ok_or("internal compiler error: captured variable")?;
                    let (slot, lt) = (l.slot, l.ty);
                    capv.push(self.b.build_load(self.repr(lt), slot, name).s()?.into());
                }
                let t = self.chars_text()?;
                let n = self.chars_len()?;
                let out = self.alloc_vec(dt, n)?;
                let op = self.basic(out).into_pointer_value();
                let odata = unsafe { self.b.build_in_bounds_gep(self.val_ty(), op, &[i32t.const_int(1, false)], "out").s()? };
                let tdata = unsafe { self.b.build_in_bounds_gep(self.val_ty(), t, &[i32t.const_int(1, false)], "bytes").s()? };
                let (tab, at) = self.letters();
                let fun = self.cur_fn.ok_or("internal compiler error: no function")?;
                let pre = self.b.get_insert_block().unwrap();
                let (head, step, done) = (self.ctx.append_basic_block(fun, "chars_each"), self.ctx.append_basic_block(fun, "chars_each_step"), self.ctx.append_basic_block(fun, "chars_each_done"));
                self.b.build_unconditional_branch(head).s()?;
                self.b.position_at_end(head);
                let ip = self.b.build_phi(i64t, "i").s()?;
                let i = ip.as_basic_value().into_int_value();
                let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
                self.b.build_conditional_branch(more, step, done).s()?;
                self.b.position_at_end(step);
                let bp = unsafe { self.b.build_in_bounds_gep(i8t, tdata, &[i], "").s()? };
                let c = self.b.build_load(i8t, bp, "ch").s()?.into_int_value();
                let c = self.b.build_int_z_extend(c, i64t, "").s()?;
                let letter = unsafe { self.b.build_in_bounds_gep(at, tab, &[i64t.const_zero(), c], "letter").s()? };
                let mut fargs: Vec<BasicMetadataValueEnum<'ctx>> = vec![letter.into()];
                fargs.extend(capv.iter().copied());
                let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: the function gave nothing")?;
                let r = self.val_of(r, rt, true);
                let (slot_ty, x): (inkwell::types::BasicTypeEnum<'ctx>, BasicValueEnum<'ctx>) = match dt {
                    0 => (i64t.into(), self.to_i64(r)?.into()),
                    1 => (self.ctx.f64_type().into(), self.to_f64(r)?.into()),
                    _ => {
                        let r = self.as_ty(r, Ty::Arr(El::Char, 0), "element")?;
                        let r = self.own(r)?;
                        (self.ptr.into(), self.basic(r))
                    }
                };
                let sp = unsafe { self.b.build_in_bounds_gep(slot_ty, odata, &[i], "").s()? };
                self.b.build_store(sp, x).s()?;
                let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
                let latch = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(head).s()?;
                ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
                self.b.position_at_end(done);
                Ok(Some(out))
            }
            Prim::Take | Prim::Drop => {
                let (v, k) = if self.chars_view(&args[0]) && self.ty_of(&args[1]) == Ty::I64 {
                    (&args[0], &args[1])
                } else if self.chars_view(&args[1]) && self.ty_of(&args[0]) == Ty::I64 {
                    (&args[1], &args[0])
                } else {
                    return Ok(None);
                };
                if ty != Ty::Arr(El::Str, 0) && ty != Ty::Dyn {
                    return Ok(None);
                }
                let _ = v;
                let kv = self.expr(k)?;
                let k = self.to_i64(kv)?;
                let t = self.chars_text()?;
                let n = self.chars_len()?;
                // (as the runtime's take and drop: |k| at most the length,
                // from the start for k ≥ 0, from the end for k < 0)
                let neg = self.b.build_int_compare(IntPredicate::SLT, k, i64t.const_zero(), "").s()?;
                let mag = self.b.build_select(neg, self.b.build_int_neg(k, "").s()?, k, "").s()?.into_int_value();
                let over = self.b.build_int_compare(IntPredicate::UGT, mag, n, "").s()?;
                let m = self.b.build_select(over, n, mag, "").s()?.into_int_value();
                let rest = self.b.build_int_sub(n, m, "").s()?;
                let zero = i64t.const_zero();
                let (from, count) = if *prim == Prim::Take {
                    (self.b.build_select(neg, rest, zero, "").s()?.into_int_value(), m)
                } else {
                    (self.b.build_select(neg, zero, m, "").s()?.into_int_value(), rest)
                };
                let f = self.module.get_function("mim_chars_range").unwrap_or_else(|| self.module.add_function("mim_chars_range", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false), Some(Linkage::External)));
                let r = self.b.build_call(f, &[t.into(), from.into(), count.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                Ok(Some(V::P(r, true)))
            }
            _ => Ok(None),
        }
    }

    /// In a function the IR compiles: the values `chars(s)` gives (an
    /// embedded expression of its body) to keep as the text itself where it
    /// is ASCII, as `dual_lets` does on the old path. Every use is one a
    /// view answers: its length, an argument of a function reading it as a
    /// view, or a variable of an embedded expression whose reads of it are
    /// so (at most one other read, outside lambdas and loops, makes the
    /// list there); released after its last use. Any other use (a branch's
    /// value, a loop's state, a record's field, …) keeps the list.
    pub(crate) fn ir_dual_vals(&mut self, f: &mimic_ir::Function) -> HashSet<u32> {
        use mimic_ir::{Inst, Op, Region};
        let mut out = HashSet::new();
        if !self.heap_ok_target() || self.chars_mode.is_some() {
            return out;
        }
        // every instruction, whether it is inside a loop, and the regions'
        // results
        fn all<'a>(r: &'a Region, in_loop: bool, xs: &mut Vec<(&'a Inst, bool)>, results: &mut HashSet<u32>) {
            if let Some(v) = r.result {
                results.insert(v.0);
            }
            for i in &r.insts {
                xs.push((i, in_loop));
                let lp = in_loop || matches!(i.op, Op::Loop { .. });
                for sub in i.op.regions() {
                    all(sub, lp, xs, results);
                }
            }
        }
        let (mut xs, mut results) = (Vec::new(), HashSet::new());
        all(&f.body, false, &mut xs, &mut results);
        for (i, _) in &xs {
            let Op::Embed { expr, ctx: 0, .. } = &i.op else { continue };
            let e: &Expr = unsafe { &**expr };
            let Some(a) = self.prelude_call(e, "chars") else { continue };
            if self.ty_of(a) != Ty::Arr(El::Char, 0) || self.ty_of(e) != Ty::Arr(El::Str, 0) {
                continue;
            }
            let v = i.dst;
            if results.contains(&v.0) {
                continue;
            }
            let (mut ok, mut fine, mut others) = (true, 0usize, 0usize);
            for (x, in_loop) in &xs {
                if !x.op.operands().contains(&v) {
                    continue;
                }
                match &x.op {
                    Op::Drop(_) => {}
                    Op::Len(_) => fine += 1,
                    Op::Call { site, callee, args, takes, ctx: 0, .. } if args.iter().filter(|a| **a == v).count() == 1 => {
                        let j = args.iter().position(|a| *a == v).unwrap_or(0);
                        if !takes.get(j).copied().unwrap_or(false) && self.chars_call_ok(*site, *callee, j) {
                            fine += 1;
                        } else {
                            ok = false;
                        }
                    }
                    Op::Embed { expr, uses, ctx: 0, .. } => match self.ir_dual_expr(v, *expr, uses, *in_loop) {
                        Some((f1, o)) => {
                            fine += f1;
                            others += o;
                        }
                        None => ok = false,
                    },
                    // (a map or reduction the fused engine computes of
                    // syntax reading it: made for the text and for the list)
                    Op::Reduce(_, t, _) | Op::Map(t) => {
                        if tree_direct(t, v) {
                            ok = false;
                            continue;
                        }
                        let mut asts = Vec::new();
                        tree_asts(t, &mut asts);
                        for (expr, uses, ctx) in asts {
                            if !uses.iter().any(|(_, u, _)| *u == v) {
                                continue;
                            }
                            match (ctx, self.ir_dual_expr(v, expr, uses, *in_loop)) {
                                (0, Some((f1, o))) => {
                                    fine += f1;
                                    others += o;
                                }
                                _ => ok = false,
                            }
                        }
                    }
                    _ => ok = false,
                }
            }
            if ok && fine > 0 && others <= 1 {
                out.insert(v.0);
            }
        }
        out
    }

    /// An expression the IR leaves to the old path reading chars value `v`
    /// (under one name, bound nowhere inside it): its reads a view answers,
    /// and its others (allowed outside lambdas and loops only). None: it
    /// cannot read it so.
    fn ir_dual_expr(&mut self, v: mimic_ir::Val, expr: *const Expr, uses: &[(String, mimic_ir::Val, mimic_ir::Ty)], in_loop: bool) -> Option<(usize, usize)> {
        let names: Vec<&String> = uses.iter().filter(|(_, u, _)| *u == v).map(|(n, _, _)| n).collect();
        let [name] = names.as_slice() else { return None };
        // SAFETY: the syntax tree outlives the compile
        let x: &Expr = unsafe { &*expr };
        if bound_in(x).iter().any(|b| b == *name) {
            return None;
        }
        let (fine, rest) = self.dual_reads(name, &|g: &mut dyn FnMut(&Expr)| x.walk(g))?;
        if !rest.is_empty() {
            let mut inner = HashSet::new();
            x.walk(&mut |y| {
                if let ExprKind::Lambda { body, .. } = &y.kind {
                    body.walk(&mut |z| {
                        inner.insert(id(z));
                    });
                }
            });
            if in_loop || rest.iter().any(|r| inner.contains(r)) {
                return None;
            }
        }
        Some((fine, rest.len()))
    }

    /// Whether `name` is the chars variable being compiled.
    pub(crate) fn is_dual(&self, name: &str) -> bool {
        matches!(&self.dual, Some((n, _)) if n == name)
    }

    /// Whether compiling `e` reads the chars variable whose text or list is
    /// not known yet (itself, or a `let` computed where it is read).
    pub(crate) fn dual_mentions(&self, e: &Expr) -> bool {
        let Some((name, Dual::Unknown)) = &self.dual else { return false };
        let mut names: Vec<&str> = vec![name.as_str()];
        // (lazy and sunk lets reading it, read in turn)
        loop {
            let before = names.len();
            for (n, v) in self.lazies.iter().chain(self.sunk.iter()) {
                if names.contains(&n.as_str()) {
                    continue;
                }
                let v = unsafe { &**v };
                let mut hit = false;
                v.walk(&mut |x| hit |= matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && names.contains(&p[0].as_str())));
                if hit {
                    names.push(n.as_str());
                }
            }
            if names.len() == before {
                break;
            }
        }
        let mut hit = false;
        e.walk(&mut |x| hit |= matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && names.contains(&p[0].as_str())));
        hit
    }

    /// Whether `p` (text or list) is a text.
    pub(crate) fn is_text_ptr(&mut self, p: PointerValue<'ctx>) -> R<IntValue<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let kp = self.b.build_struct_gep(hdr, p, 1, "").s()?;
        let kind = self.b.build_load(i64t, kp, "kind").s()?.into_int_value();
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want = if little { (1u64 << 32) | 3 } else { (3u64 << 32) | 1 };
        self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "is_text").s()
    }

    /// `e`, reading the chars variable, made twice: once with it the text
    /// (where the text is ASCII), once the list; the value of the one run.
    pub(crate) fn dual_expr(&mut self, e: &Expr) -> R<V<'ctx>> {
        let Some((name, _)) = self.dual.clone() else { return Err("internal compiler error: no chars variable".into()) };
        let ty = self.ty_of(e);
        let rt = if ty == Ty::Never { Ty::Dyn } else { ty };
        let slot = self.lookup(&name).ok_or("internal compiler error: no chars variable")?.slot;
        let p = self.b.build_load(self.ptr, slot, "chars_var").s()?.into_pointer_value();
        let text = self.is_text_ptr(p)?;
        let f = self.cur_fn.ok_or("internal compiler error: no function")?;
        let (vb, lb, merge) = (self.ctx.append_basic_block(f, "chars_text"), self.ctx.append_basic_block(f, "chars_list"), self.ctx.append_basic_block(f, "chars_done"));
        self.b.build_conditional_branch(text, vb, lb).s()?;
        let mut incoming = Vec::new();
        for (bb, mode) in [(vb, Dual::View), (lb, Dual::List)] {
            self.b.position_at_end(bb);
            self.dual = Some((name.clone(), mode));
            let v = self.expr(e);
            self.dual = Some((name.clone(), Dual::Unknown));
            let v = v?;
            if !self.terminated() {
                let v = self.as_ty(v, rt, "value")?;
                let v = self.own(v)?;
                incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
                self.b.build_unconditional_branch(merge).s()?;
            }
        }
        self.b.position_at_end(merge);
        if incoming.is_empty() {
            self.b.build_unreachable().s()?;
            self.dead_block();
            return Ok(self.null());
        }
        let phi = self.b.build_phi(self.repr(rt), "chars_v").s()?;
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        Ok(self.val_of(phi.as_basic_value(), rt, true))
    }

    /// The chars variable read as a list where no view answers: the text
    /// made a list of one-letter texts there (owned), the list itself as
    /// any variable is read; None when it reads as any variable.
    pub(crate) fn dual_path(&mut self, name: &str) -> R<Option<V<'ctx>>> {
        let mode = match &self.dual {
            Some((n, m)) if n == name => *m,
            _ => return Ok(None),
        };
        let Some(slot) = self.lookup(name).map(|l| l.slot) else { return Ok(None) };
        let p = self.b.build_load(self.ptr, slot, name).s()?.into_pointer_value();
        match mode {
            Dual::List => Ok(None),
            Dual::View => {
                let l = self.call_rt("mim_std_chars", &[p.into()])?.ok_or("internal compiler error: chars")?;
                Ok(Some(V::P(l.into_pointer_value(), true)))
            }
            Dual::Unknown => {
                let text = self.is_text_ptr(p)?;
                let f = self.cur_fn.ok_or("internal compiler error: no function")?;
                let (vb, lb, done) = (self.ctx.append_basic_block(f, "chars_make"), self.ctx.append_basic_block(f, "chars_held"), self.ctx.append_basic_block(f, "chars_read"));
                self.b.build_conditional_branch(text, vb, lb).s()?;
                self.b.position_at_end(vb);
                let l = self.call_rt("mim_std_chars", &[p.into()])?.ok_or("internal compiler error: chars")?.into_pointer_value();
                let vend = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(lb);
                self.call_rt("mim_retain", &[p.into()])?;
                let lend = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let phi = self.b.build_phi(self.ptr, "chars_read").s()?;
                phi.add_incoming(&[(&l, vend), (&p, lend)]);
                Ok(Some(V::P(phi.as_basic_value().into_pointer_value(), true)))
            }
        }
    }

    /// `let cs = chars(s)` kept as the text where it is ASCII (dual_lets):
    /// bound, its reads compiled as dual_expr says.
    pub(crate) fn dual_bind(&mut self, name: &str, value: &Expr) -> R<()> {
        let (v, _) = self.chars_arg(value)?;
        let t = Ty::Arr(El::Str, 0);
        let slot = self.entry_alloca(t, name)?;
        self.b.build_store(slot, self.basic(v)).s()?;
        self.scopes.last_mut().unwrap().push(Local { name: name.to_string(), slot, ty: t, owned: true, mutable: false, moves: false, range: None });
        self.dual = Some((name.to_string(), Dual::Unknown));
        Ok(())
    }
}

/// The names an expression binds anywhere inside it (lambda parameters,
/// `let`s of its blocks, patterns).
fn bound_in(e: &Expr) -> Vec<String> {
    let mut out = Vec::new();
    e.walk(&mut |x| match &x.kind {
        ExprKind::Lambda { params, .. } => out.extend(params.iter().cloned()),
        ExprKind::Block(b) | ExprKind::Unsafe(b) => b.bound_names(&mut out),
        ExprKind::If { then, .. } => then.bound_names(&mut out),
        ExprKind::Match { arms, .. } => {
            for a in arms {
                a.pat.bound_names(&mut out);
            }
        }
        ExprKind::Arms { params, body } => {
            out.extend(params.iter().map(|(n, _)| n.clone()));
            body.bound_names(&mut out);
        }
        _ => {}
    });
    out
}

/// Whether a tree reads `v` other than through syntax it leaves to the old
/// path (a leaf, a number of it).
fn tree_direct(t: &mimic_ir::Tree, v: mimic_ir::Val) -> bool {
    use mimic_ir::Tree;
    match t {
        Tree::Leaf(x, _) | Tree::Scalar(x) | Tree::Iota(x) => *x == v,
        Tree::Int(_) | Tree::Float(_) | Tree::Ast { .. } => false,
        Tree::Bin(_, a, b) => tree_direct(a, v) || tree_direct(b, v),
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_direct(a, v),
    }
}

/// The syntax a tree leaves to the old path: each one's expression, its
/// variables and the body it is in.
pub(crate) fn tree_asts<'a>(t: &'a mimic_ir::Tree, out: &mut Vec<(*const Expr, &'a [(String, mimic_ir::Val, mimic_ir::Ty)], u32)>) {
    use mimic_ir::Tree;
    match t {
        Tree::Ast { expr, uses, ctx, .. } => out.push((*expr, uses.as_slice(), *ctx)),
        Tree::Bin(_, a, b) => {
            tree_asts(a, out);
            tree_asts(b, out);
        }
        Tree::Un(_, a) | Tree::Narrow(_, a) => tree_asts(a, out),
        _ => {}
    }
}

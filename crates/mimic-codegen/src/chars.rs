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

    /// In a view version: the argument a call hands the view on as.
    pub(crate) fn chars_passed(&self, args: &[Expr]) -> Option<usize> {
        self.chars_mode.as_ref()?;
        args.iter().position(|a| self.chars_view(a))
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
        p.len() == 1 && self.chars_slot.is_some() && self.lookup(&p[0]).map(|l| l.slot) == self.chars_slot
    }

    /// The view's text (lent).
    fn chars_text(&mut self) -> R<PointerValue<'ctx>> {
        let slot = self.chars_slot.ok_or("internal compiler error: no chars view")?;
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
        let tab = self.chars_tab.ok_or("internal compiler error: no letter table")?;
        let ep = unsafe { self.b.build_in_bounds_gep(self.ptr, tab, &[c], "").s()? };
        let x = self.b.build_load(self.ptr, ep, "letter").s()?;
        Ok(V::P(x.into_pointer_value(), false))
    }
}

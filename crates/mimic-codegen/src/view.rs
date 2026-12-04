//! Text views: functions that only look into their text.
//!
//! `before(s, sep)`, written `let at = find(s, sep) else { return s }` and
//! `slice(s, 0, at)`, made an option for the `find` and a new text for the
//! slice, and checked every argument's type on the way. Chains of them
//! (`before(after(u, "@"), ":")`) made a text at every step that the next
//! step only looked into.
//!
//! A function whose text parameters and result are only looked into (found
//! in, sliced, measured, compared, read as a number), with numbers and truth
//! values besides, is compiled a second time over views: each text is a
//! pointer to its bytes and a length, and its result is a view into one of
//! its arguments (or a constant). That version allocates nothing, counts no
//! references and checks no types. Its caller makes a text of the result
//! only where one is needed: a view handed straight to another such function
//! (`num(after(s, ":"))`) never becomes one, and a result that is a whole
//! argument (`return s`) is that argument again, not a copy.

use super::*;
use mimic_syntax::ast::{BinOp, Block, Expr, ExprKind, Stmt, UnOp};
use mimic_syntax::glyphs::Prim;

/// A value of a view function: a text (its bytes and length), a number or a
/// truth value.
#[derive(Clone, Copy)]
pub(crate) enum W<'ctx> {
    T(PointerValue<'ctx>, IntValue<'ctx>),
    I(IntValue<'ctx>),
    B(IntValue<'ctx>),
}

pub(crate) fn is_text(t: Ty) -> bool {
    t == Ty::Arr(El::Char, 0)
}

fn simple(t: Ty) -> bool {
    is_text(t) || matches!(t, Ty::I64 | Ty::Bool)
}

/// What a call in a view function is.
#[derive(Clone, Copy, PartialEq)]
enum Callee {
    Find,
    FindIndex,
    Slice,
    ParseInt,
    StartsWith,
    User,
}

impl<'ctx> Cg<'ctx, '_> {
    fn view_callee(&self, m: ModId, callee: &Expr) -> Option<Callee> {
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(g)) = self.p.lookup(m, path) else { return None };
        let f = &self.p.fns[g];
        if self.p.mods[f.module].name == "prelude" {
            return match f.name.as_str() {
                "find" => Some(Callee::Find),
                "find_index" => Some(Callee::FindIndex),
                "slice" => Some(Callee::Slice),
                "parse_int" => Some(Callee::ParseInt),
                "starts_with" => Some(Callee::StartsWith),
                _ => None,
            };
        }
        matches!(f.kind, FnKind::User(_)).then_some(Callee::User)
    }

    /// Whether specialisation `k` has a version over views (see the module
    /// documentation): its parameters and result texts, numbers or truth
    /// values, at least one a text, and its body only the steps below.
    pub(crate) fn view_ok(&mut self, k: &Key) -> bool {
        if let Some(ok) = self.view_oks.get(k) {
            return *ok;
        }
        // (a function that calls itself has none: no recursion here)
        self.view_oks.insert(k.clone(), false);
        let ok = self.view_check(k);
        self.view_oks.insert(k.clone(), ok);
        ok
    }

    fn view_check(&mut self, k: &Key) -> bool {
        let p = self.p;
        let FnKind::User(decl) = &p.fns[k.0].kind else { return false };
        let Some(sp) = self.specs.get(k).cloned() else { return false };
        if !sp.params.iter().all(|t| simple(*t)) || !sp.params.iter().any(|t| is_text(*t)) || !simple(sp.ret) || sp.params.len() != decl.params.len() {
            return false;
        }
        // the body gives its value at its end, or returns it
        if decl.body.tail.is_none() && !matches!(decl.body.stmts.last(), Some(Stmt::Return(Some(_), _))) {
            return false;
        }
        let m = p.fns[k.0].module;
        let mut env: Vec<String> = decl.params.iter().map(|prm| prm.name.clone()).collect();
        self.view_block_ok(m, &sp, &decl.body, &mut env)
    }

    fn view_block_ok(&mut self, m: ModId, sp: &Spec, b: &Block, env: &mut Vec<String>) -> bool {
        let n = env.len();
        let mut ok = true;
        for s in &b.stmts {
            ok = ok
                && match s {
                    Stmt::Let { name, mutable: false, value, .. } => {
                        let r = self.view_expr_ok(m, sp, value, env);
                        env.push(name.clone());
                        r
                    }
                    // `let at = find(s, part) else { … }`, `let n = parse_int(s) else { … }`
                    Stmt::LetElse { name, value, els, .. } => {
                        let r = match &value.kind {
                            ExprKind::Call { callee, args } => match self.view_callee(m, callee) {
                                Some(Callee::Find) => args.len() == 2 && args.iter().all(|a| self.view_text_ok(m, sp, a, env)),
                                Some(Callee::ParseInt) => {
                                    (args.len() == 1 || (args.len() == 2 && matches!(args[1].kind, ExprKind::Int(10)))) && self.view_text_ok(m, sp, &args[0], env)
                                }
                                _ => false,
                            },
                            _ => false,
                        } && self.view_block_ok(m, sp, els, env);
                        env.push(name.clone());
                        r
                    }
                    Stmt::Return(Some(e), _) => self.view_expr_ok(m, sp, e, env),
                    // `if c { return x }`
                    Stmt::Expr(Expr { kind: ExprKind::If { cond, then, els: None }, .. }) => {
                        self.ty_in(sp, cond) == Ty::Bool && self.view_expr_ok(m, sp, cond, env) && self.view_block_ok(m, sp, then, env)
                    }
                    _ => false,
                };
        }
        ok = ok && b.tail.as_ref().is_none_or(|t| self.view_expr_ok(m, sp, t, env));
        env.truncate(n);
        ok
    }

    fn ty_in(&self, sp: &Spec, e: &Expr) -> Ty {
        sp.exprs.get(&id(e)).copied().unwrap_or(Ty::Dyn)
    }

    fn view_text_ok(&mut self, m: ModId, sp: &Spec, e: &Expr, env: &mut Vec<String>) -> bool {
        is_text(self.ty_in(sp, e)) && self.view_expr_ok(m, sp, e, env)
    }

    fn view_int_ok(&mut self, m: ModId, sp: &Spec, e: &Expr, env: &mut Vec<String>) -> bool {
        self.ty_in(sp, e) == Ty::I64 && self.view_expr_ok(m, sp, e, env)
    }

    fn view_expr_ok(&mut self, m: ModId, sp: &Spec, e: &Expr, env: &mut Vec<String>) -> bool {
        let t = self.ty_in(sp, e);
        if !simple(t) {
            return false;
        }
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Str(_) => true,
            ExprKind::Path(p) => p.len() == 1 && env.contains(&p[0]),
            ExprKind::Prim { prim: Prim::Len, args } => args.len() == 1 && self.view_text_ok(m, sp, &args[0], env),
            ExprKind::Binary { op, lhs, rhs } => {
                let (a, b) = (self.ty_in(sp, lhs), self.ty_in(sp, rhs));
                let types = match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => a == Ty::I64 && b == Ty::I64,
                    BinOp::Eq | BinOp::Ne => a == b,
                    BinOp::And | BinOp::Or => a == Ty::Bool && b == Ty::Bool,
                    _ => false,
                };
                types && self.view_expr_ok(m, sp, lhs, env) && self.view_expr_ok(m, sp, rhs, env)
            }
            ExprKind::Unary { op: UnOp::Neg, expr } => self.view_int_ok(m, sp, expr, env),
            ExprKind::Unary { op: UnOp::Not, expr } => self.ty_in(sp, expr) == Ty::Bool && self.view_expr_ok(m, sp, expr, env),
            ExprKind::Call { callee, args } => match self.view_callee(m, callee) {
                Some(Callee::Slice) => {
                    args.len() == 3 && self.view_text_ok(m, sp, &args[0], env) && self.view_int_ok(m, sp, &args[1], env) && self.view_int_ok(m, sp, &args[2], env)
                }
                Some(Callee::FindIndex | Callee::StartsWith) => args.len() == 2 && args.iter().all(|a| self.view_text_ok(m, sp, a, env)),
                Some(Callee::User) => {
                    let Some(k) = sp.calls.get(&id(e)).cloned() else { return false };
                    args.len() == k.1.len()
                        && args.iter().zip(&k.1).all(|(a, t)| self.ty_in(sp, a) == *t && !matches!(a.kind, ExprKind::Named { .. }))
                        && args.iter().all(|a| self.view_expr_ok(m, sp, a, env))
                        && self.view_ok(&k)
                }
                _ => false,
            },
            ExprKind::If { cond, then, els: Some(els) } => {
                self.ty_in(sp, cond) == Ty::Bool && self.view_expr_ok(m, sp, cond, env) && self.view_block_ok(m, sp, then, env) && self.view_expr_ok(m, sp, els, env)
            }
            ExprKind::Block(b) => self.view_block_ok(m, sp, b, env),
            _ => false,
        }
    }

    // ---- the version over views -----------------------------------------

    fn view_ret_ty(&self, t: Ty) -> BasicTypeEnum<'ctx> {
        if is_text(t) {
            self.ctx.struct_type(&[self.ptr.into(), self.ctx.i64_type().into()], false).into()
        } else if t == Ty::Bool {
            self.ctx.bool_type().into()
        } else {
            self.ctx.i64_type().into()
        }
    }

    /// The version over views of `k` (view_ok), declared on first use.
    fn view_fn(&mut self, k: &Key) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.view_fns.get(k) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let i64t = self.ctx.i64_type();
        let mut ps: Vec<BasicMetadataTypeEnum> = Vec::new();
        for t in &s.params {
            if is_text(*t) {
                ps.push(self.ptr.into());
                ps.push(i64t.into());
            } else if *t == Ty::Bool {
                ps.push(self.ctx.bool_type().into());
            } else {
                ps.push(i64t.into());
            }
        }
        let name = format!("{}${}.view", self.p.fns[k.0].symbol, ty_suffix(&k.1));
        let f = self.module.add_function(&name, self.view_ret_ty(s.ret).fn_type(&ps, false), Some(Linkage::Internal));
        self.view_fns.insert(k.clone(), f);
        self.view_queue.push(k.clone());
        Ok(f)
    }

    fn view_rt(&self, name: &str) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let p: BasicMetadataTypeEnum = self.ptr.into();
        let i64t = self.ctx.i64_type();
        let i: BasicMetadataTypeEnum = i64t.into();
        let ty = match name {
            "mim_view_find" => i64t.fn_type(&[p, i, p, i], false),
            "mim_view_slice" => i64t.fn_type(&[p, i, i, i, p], false),
            "mim_view_parse_int" => self.ctx.i32_type().fn_type(&[p, i, p], false),
            "memcmp" => self.ctx.i32_type().fn_type(&[p, p, i], false),
            _ => unreachable!("view runtime function {name}"),
        };
        self.module.add_function(name, ty, Some(Linkage::External))
    }

    fn view_alloca(&self) -> R<PointerValue<'ctx>> {
        let f = self.cur_fn.unwrap();
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(i) => tmp.position_before(&i),
            None => tmp.position_at_end(entry),
        }
        tmp.build_alloca(self.ctx.i64_type(), "").s()
    }

    /// Define the version over views of `k` (called by `drain`).
    pub(crate) fn define_view(&mut self, k: &Key) -> R<()> {
        let fv = self.view_fns[k];
        let spec = self.spec(k)?;
        let p = self.p;
        let FnKind::User(decl) = &p.fns[k.0].kind else { return Ok(()) };
        let path = self.p.fn_path(k.0).join("::");
        self.cur_fn = Some(fv);
        self.cur_mod = self.p.fns[k.0].module;
        self.cur_fid = Some(k.0);
        self.cur_spec = Some(spec.clone());
        let entry = self.ctx.append_basic_block(fv, "entry");
        self.b.position_at_end(entry);
        self.dbg_enter(fv, &path, Some(self.cur_mod), decl.span.line, false);
        let mut env = Vec::new();
        let mut at = 0;
        for (prm, t) in decl.params.iter().zip(&spec.params) {
            let w = if is_text(*t) {
                let (a, n) = (fv.get_nth_param(at).unwrap(), fv.get_nth_param(at + 1).unwrap());
                at += 2;
                W::T(a.into_pointer_value(), n.into_int_value())
            } else {
                at += 1;
                let x = fv.get_nth_param(at - 1).unwrap().into_int_value();
                if *t == Ty::Bool { W::B(x) } else { W::I(x) }
            };
            env.push((prm.name.clone(), w));
        }
        match self.w_block(&decl.body, &mut env)? {
            Some(w) => self.w_ret(w)?,
            None => {
                if self.b.get_insert_block().is_some_and(|bb| bb.get_terminator().is_none()) {
                    self.b.build_unreachable().s()?;
                }
            }
        }
        self.dbg_leave();
        Ok(())
    }

    fn w_ret(&self, w: W<'ctx>) -> R<()> {
        match w {
            W::T(a, n) => {
                let st = self.ctx.struct_type(&[self.ptr.into(), self.ctx.i64_type().into()], false);
                let mut v = st.get_undef();
                v = self.b.build_insert_value(v, a, 0, "").s()?.into_struct_value();
                v = self.b.build_insert_value(v, n, 1, "").s()?.into_struct_value();
                self.b.build_return(Some(&v)).s()?;
            }
            W::I(x) | W::B(x) => {
                self.b.build_return(Some(&x)).s()?;
            }
        }
        Ok(())
    }

    /// A block's value; None when every way through it has returned.
    fn w_block(&mut self, b: &Block, env: &mut Vec<(String, W<'ctx>)>) -> R<Option<W<'ctx>>> {
        let n = env.len();
        let r = self.w_block_in(b, env);
        env.truncate(n);
        r
    }

    fn w_block_in(&mut self, b: &Block, env: &mut Vec<(String, W<'ctx>)>) -> R<Option<W<'ctx>>> {
        let f = self.cur_fn.unwrap();
        let i64t = self.ctx.i64_type();
        for s in &b.stmts {
            self.dbg_at(stmt_span(s));
            match s {
                Stmt::Let { name, value, .. } => {
                    let Some(w) = self.w_expr(value, env)? else { return Ok(None) };
                    env.push((name.clone(), w));
                }
                Stmt::LetElse { name, value, els, .. } => {
                    let ExprKind::Call { callee, args } = &value.kind else { return Err("internal compiler error: a view `let … else`".into()) };
                    let Some(W::T(a, an)) = self.w_expr(&args[0], env)? else { return Ok(None) };
                    // the index found, or the slot the number is read into
                    // (written only on success: read after the branch)
                    let (fail, got) = if self.view_callee(self.cur_mod, callee) == Some(Callee::Find) {
                        let Some(W::T(b_, bn)) = self.w_expr(&args[1], env)? else { return Ok(None) };
                        let i = self.b.build_call(self.view_rt("mim_view_find"), &[a.into(), an.into(), b_.into(), bn.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
                        (self.b.build_int_compare(IntPredicate::SLT, i, i64t.const_zero(), "").s()?, Ok(i))
                    } else {
                        let slot = self.view_alloca()?;
                        let ok = self.b.build_call(self.view_rt("mim_view_parse_int"), &[a.into(), an.into(), slot.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
                        (self.b.build_int_compare(IntPredicate::EQ, ok, ok.get_type().const_zero(), "").s()?, Err(slot))
                    };
                    let bad = self.ctx.append_basic_block(f, "none");
                    let good = self.ctx.append_basic_block(f, "some");
                    self.b.build_conditional_branch(fail, bad, good).s()?;
                    self.b.position_at_end(bad);
                    if self.w_block(els, env)?.is_some() {
                        self.b.build_unreachable().s()?;
                    }
                    self.b.position_at_end(good);
                    let x = match got {
                        Ok(i) => i,
                        Err(slot) => self.b.build_load(i64t, slot, "").s()?.into_int_value(),
                    };
                    env.push((name.clone(), W::I(x)));
                }
                Stmt::Return(Some(e), _) => {
                    let Some(w) = self.w_expr(e, env)? else { return Ok(None) };
                    self.w_ret(w)?;
                    return Ok(None);
                }
                Stmt::Expr(Expr { kind: ExprKind::If { cond, then, els: None }, .. }) => {
                    let Some(W::B(c)) = self.w_expr(cond, env)? else { return Ok(None) };
                    let tb = self.ctx.append_basic_block(f, "then");
                    let mb = self.ctx.append_basic_block(f, "endif");
                    self.b.build_conditional_branch(c, tb, mb).s()?;
                    self.b.position_at_end(tb);
                    if self.w_block(then, env)?.is_some() {
                        self.b.build_unconditional_branch(mb).s()?;
                    }
                    self.b.position_at_end(mb);
                }
                _ => return Err("internal compiler error: a statement in a view function".into()),
            }
        }
        match &b.tail {
            Some(t) => self.w_expr(t, env),
            // (a block without a value: `if c { return x }`'s)
            None => Ok(Some(W::I(i64t.const_zero()))),
        }
    }

    fn w_expr(&mut self, e: &Expr, env: &mut Vec<(String, W<'ctx>)>) -> R<Option<W<'ctx>>> {
        let i64t = self.ctx.i64_type();
        macro_rules! w {
            ($x:expr) => {
                match self.w_expr($x, env)? {
                    Some(v) => v,
                    None => return Ok(None),
                }
            };
        }
        let text = |w: W<'ctx>| match w {
            W::T(a, n) => Ok((a, n)),
            _ => Err::<_, String>("internal compiler error: a view where text was expected".into()),
        };
        let int = |w: W<'ctx>| match w {
            W::I(x) | W::B(x) => Ok(x),
            _ => Err::<_, String>("internal compiler error: a view where a number was expected".into()),
        };
        Ok(Some(match &e.kind {
            ExprKind::Int(n) => W::I(i64t.const_int(*n as u64, true)),
            ExprKind::Bool(b) => W::B(self.ctx.bool_type().const_int(u64::from(*b), false)),
            ExprKind::Str(s) => W::T(self.global_cstr(s), i64t.const_int(s.len() as u64, false)),
            ExprKind::Path(p) => env.iter().rev().find(|(n, _)| *n == p[0]).map(|(_, w)| *w).ok_or("internal compiler error: a view variable")?,
            ExprKind::Prim { prim: Prim::Len, args } => W::I(text(w!(&args[0]))?.1),
            ExprKind::Binary { op, lhs, rhs } => {
                let (x, y) = (w!(lhs), w!(rhs));
                if let (W::T(a, an), W::T(b_, bn)) = (x, y) {
                    let same = self.w_text_eq(a, an, b_, bn)?;
                    return Ok(Some(W::B(if *op == BinOp::Eq { same } else { self.b.build_not(same, "").s()? })));
                }
                let (x, y) = (int(x)?, int(y)?);
                let cmp = |p: IntPredicate| -> R<W<'ctx>> { Ok(W::B(self.b.build_int_compare(p, x, y, "").s()?)) };
                match op {
                    BinOp::Add => W::I(self.b.build_int_add(x, y, "").s()?),
                    BinOp::Sub => W::I(self.b.build_int_sub(x, y, "").s()?),
                    BinOp::Mul => W::I(self.b.build_int_mul(x, y, "").s()?),
                    BinOp::Lt => cmp(IntPredicate::SLT)?,
                    BinOp::Le => cmp(IntPredicate::SLE)?,
                    BinOp::Gt => cmp(IntPredicate::SGT)?,
                    BinOp::Ge => cmp(IntPredicate::SGE)?,
                    BinOp::Eq => cmp(IntPredicate::EQ)?,
                    BinOp::Ne => cmp(IntPredicate::NE)?,
                    BinOp::And => W::B(self.b.build_and(x, y, "").s()?),
                    BinOp::Or => W::B(self.b.build_or(x, y, "").s()?),
                    _ => return Err("internal compiler error: an operator in a view function".into()),
                }
            }
            ExprKind::Unary { op: UnOp::Neg, expr } => {
                let x = int(w!(expr))?;
                W::I(self.b.build_int_neg(x, "").s()?)
            }
            ExprKind::Unary { op: UnOp::Not, expr } => {
                let x = int(w!(expr))?;
                W::B(self.b.build_not(x, "").s()?)
            }
            ExprKind::Call { callee, args } => match self.view_callee(self.cur_mod, callee) {
                Some(Callee::Slice) => {
                    let (a, n) = text(w!(&args[0]))?;
                    let (i, j) = (int(w!(&args[1]))?, int(w!(&args[2]))?);
                    let slot = self.view_alloca()?;
                    let len = self.b.build_call(self.view_rt("mim_view_slice"), &[a.into(), n.into(), i.into(), j.into(), slot.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
                    let from = self.b.build_load(i64t, slot, "").s()?.into_int_value();
                    let at = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), a, &[from], "").s()? };
                    W::T(at, len)
                }
                Some(Callee::FindIndex) => {
                    let (a, an) = text(w!(&args[0]))?;
                    let (b_, bn) = text(w!(&args[1]))?;
                    W::I(self.b.build_call(self.view_rt("mim_view_find"), &[a.into(), an.into(), b_.into(), bn.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value())
                }
                Some(Callee::StartsWith) => {
                    let (a, an) = text(w!(&args[0]))?;
                    let (b_, bn) = text(w!(&args[1]))?;
                    let long = self.b.build_int_compare(IntPredicate::SGE, an, bn, "").s()?;
                    let k = self.b.build_select(long, bn, an, "").s()?.into_int_value();
                    let c = self.b.build_call(self.view_rt("memcmp"), &[a.into(), b_.into(), k.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
                    let z = self.b.build_int_compare(IntPredicate::EQ, c, c.get_type().const_zero(), "").s()?;
                    W::B(self.b.build_and(long, z, "").s()?)
                }
                Some(Callee::User) => {
                    let k = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()).ok_or("internal compiler error: a view call")?;
                    let mut ws = Vec::new();
                    for a in args {
                        ws.push(w!(a));
                    }
                    self.w_call(&k, &ws)?
                }
                _ => return Err("internal compiler error: a call in a view function".into()),
            },
            ExprKind::If { cond, then, els: Some(els) } => {
                let f = self.cur_fn.unwrap();
                let W::B(c) = w!(cond) else { return Err("internal compiler error: a view condition".into()) };
                let (tb, eb, mb) = (self.ctx.append_basic_block(f, "then"), self.ctx.append_basic_block(f, "else"), self.ctx.append_basic_block(f, "endif"));
                self.b.build_conditional_branch(c, tb, eb).s()?;
                let mut ins = Vec::new();
                self.b.position_at_end(tb);
                if let Some(w) = self.w_block(then, env)? {
                    ins.push((w, self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(mb).s()?;
                }
                self.b.position_at_end(eb);
                if let Some(w) = self.w_expr(els, env)? {
                    ins.push((w, self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(mb).s()?;
                }
                self.b.position_at_end(mb);
                if ins.is_empty() {
                    self.b.build_unreachable().s()?;
                    return Ok(None);
                }
                self.w_phi(&ins)?
            }
            ExprKind::Block(b) => match self.w_block(b, env)? {
                Some(w) => w,
                None => return Ok(None),
            },
            _ => return Err("internal compiler error: an expression in a view function".into()),
        }))
    }

    /// Two texts the same: the same length and bytes (compared over the
    /// shorter length, so neither is read past its end).
    fn w_text_eq(&self, a: PointerValue<'ctx>, an: IntValue<'ctx>, b: PointerValue<'ctx>, bn: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let same_len = self.b.build_int_compare(IntPredicate::EQ, an, bn, "").s()?;
        let short = self.b.build_int_compare(IntPredicate::SLT, an, bn, "").s()?;
        let k = self.b.build_select(short, an, bn, "").s()?.into_int_value();
        let c = self.b.build_call(self.view_rt("memcmp"), &[a.into(), b.into(), k.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
        let z = self.b.build_int_compare(IntPredicate::EQ, c, c.get_type().const_zero(), "").s()?;
        self.b.build_and(same_len, z, "").s()
    }

    fn w_phi(&self, ins: &[(W<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)]) -> R<W<'ctx>> {
        Ok(match ins[0].0 {
            W::T(..) => {
                let pa = self.b.build_phi(self.ptr, "").s()?;
                let pn = self.b.build_phi(self.ctx.i64_type(), "").s()?;
                for (w, bb) in ins {
                    let W::T(a, n) = w else { return Err("internal compiler error: view branches differ".into()) };
                    pa.add_incoming(&[(a, *bb)]);
                    pn.add_incoming(&[(n, *bb)]);
                }
                W::T(pa.as_basic_value().into_pointer_value(), pn.as_basic_value().into_int_value())
            }
            W::I(x) | W::B(x) => {
                let ph = self.b.build_phi(x.get_type(), "").s()?;
                for (w, bb) in ins {
                    let (W::I(v) | W::B(v)) = w else { return Err("internal compiler error: view branches differ".into()) };
                    ph.add_incoming(&[(v, *bb)]);
                }
                let v = ph.as_basic_value().into_int_value();
                if matches!(ins[0].0, W::B(_)) { W::B(v) } else { W::I(v) }
            }
        })
    }

    /// Call the version over views of `k` with `ws`.
    fn w_call(&mut self, k: &Key, ws: &[W<'ctx>]) -> R<W<'ctx>> {
        let f = self.view_fn(k)?;
        let mut argv: Vec<BasicMetadataValueEnum> = Vec::new();
        for w in ws {
            match w {
                W::T(a, n) => {
                    argv.push((*a).into());
                    argv.push((*n).into());
                }
                W::I(x) | W::B(x) => argv.push((*x).into()),
            }
        }
        let r = self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap();
        let ret = self.spec(k)?.ret;
        Ok(if is_text(ret) {
            let s = r.into_struct_value();
            W::T(self.b.build_extract_value(s, 0, "").s()?.into_pointer_value(), self.b.build_extract_value(s, 1, "").s()?.into_int_value())
        } else if ret == Ty::Bool {
            W::B(r.into_int_value())
        } else {
            W::I(r.into_int_value())
        })
    }

    // ---- calls from ordinary code ---------------------------------------

    /// `e`, an argument of a call made over views: a view of the text it
    /// is (a constant's bytes; another such call's result; else the text
    /// made, kept in `temps` until the result is made), or its number.
    /// `whole` collects the texts given whole (see `view_call`).
    fn view_arg(&mut self, e: &Expr, t: Ty, temps: &mut Vec<V<'ctx>>, whole: &mut Vec<PointerValue<'ctx>>) -> R<W<'ctx>> {
        let i64t = self.ctx.i64_type();
        if is_text(t) {
            if let ExprKind::Str(s) = &e.kind {
                return Ok(W::T(self.global_cstr(s), i64t.const_int(s.len() as u64, false)));
            }
            if let ExprKind::Call { callee, args } = &e.kind
                && let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned())
                && self.view_callee(self.cur_mod, callee) == Some(Callee::User)
                && args.len() == k.1.len()
                && self.view_ok(&k)
            {
                let mut ws = Vec::new();
                for (a, at) in args.iter().zip(k.1.clone()) {
                    ws.push(self.view_arg(a, at, temps, &mut Vec::new())?);
                }
                return self.w_call(&k, &ws);
            }
            let v = self.expr(e)?;
            let v = self.as_ty(v, t, "argument")?;
            let v = self.boxed(v)?;
            temps.push(v);
            let p = self.basic(v).into_pointer_value();
            let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
            let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
            whole.push(p);
            return Ok(W::T(data, n));
        }
        let v = self.expr(e)?;
        let w = if t == Ty::Bool { W::B(self.truth(v)?) } else { W::I(self.to_i64(v)?) };
        self.drop_tmp(v)?;
        Ok(w)
    }

    /// A call of `k` (view_ok) from ordinary code, its arguments `args`: the
    /// version over views, its result made a text (or the argument it is
    /// whole, shared rather than copied).
    pub(crate) fn view_call(&mut self, k: &Key, args: &[Expr]) -> R<V<'ctx>> {
        let mut temps = Vec::new();
        let mut whole = Vec::new();
        let mut ws = Vec::new();
        for (a, t) in args.iter().zip(k.1.clone()) {
            ws.push(self.view_arg(a, t, &mut temps, &mut whole)?);
        }
        let r = self.w_call(k, &ws)?;
        let out = match r {
            W::I(x) => V::I(x),
            W::B(x) => V::B(x),
            W::T(a, n) => {
                let f = self.cur_fn.unwrap();
                let done = self.ctx.append_basic_block(f, "view_done");
                let mut ins = Vec::new();
                for p in whole {
                    let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
                    let len = self.b.build_load(self.ctx.i64_type(), self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
                    let same = self.b.build_and(self.b.build_int_compare(IntPredicate::EQ, a, data, "").s()?, self.b.build_int_compare(IntPredicate::EQ, n, len, "").s()?, "").s()?;
                    let yes = self.ctx.append_basic_block(f, "view_whole");
                    let no = self.ctx.append_basic_block(f, "view_part");
                    self.b.build_conditional_branch(same, yes, no).s()?;
                    self.b.position_at_end(yes);
                    self.call_rt("mim_retain", &[p.into()])?;
                    ins.push((p, yes));
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(no);
                }
                let made = self.call_rt("mim_str", &[a.into(), n.into()])?.unwrap().into_pointer_value();
                ins.push((made, self.b.get_insert_block().unwrap()));
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let ph = self.b.build_phi(self.ptr, "").s()?;
                for (p, bb) in &ins {
                    ph.add_incoming(&[(p, *bb)]);
                }
                V::P(ph.as_basic_value().into_pointer_value(), true)
            }
        };
        for t in temps {
            self.drop_tmp(t)?;
        }
        Ok(out)
    }
}

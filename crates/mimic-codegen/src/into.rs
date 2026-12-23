//! A list a function makes and gives back, made in a block its caller
//! provides (`.into` versions).
//!
//! `sha256`'s `schedule` makes 64 words, its caller reads them and lets
//! them go: one list on the heap a block, made, grown, freed. When escape
//! analysis finds that a function's result is a list of numbers it makes
//! and nothing else of it keeps (`mimic_ir::Function::ret_block`), and a
//! caller keeps what the call gives in its own function (that caller's
//! escape analysis, the call's result a candidate like a map), the caller
//! makes a stack block of the callee's size and calls a version of the
//! callee taking that block as a last parameter: the callee makes its
//! result there, as it would in a stack block of its own, or on the heap
//! when it does not fit (a length known only when running). The caller
//! treats what it gets as any list: the block's count is immortal, so its
//! moves, drops and retains cost nothing.

use super::*;

impl<'ctx> Cg<'ctx, '_> {
    /// The elements of the block a caller may provide for what the call at
    /// `site` (in a body of types `spec`) gives: the callee's
    /// `ret_block`, its IR lowered to ask it (once a specialisation), when
    /// it is called as an ordinary function here and gives a list of
    /// numbers as it is.
    pub(crate) fn ret_block_at(&mut self, spec: &Rc<Spec>, site: usize) -> Option<u64> {
        let k = spec.calls.get(&site)?.clone();
        if !ir::wanted().0 || !matches!(self.p.fns[k.0].kind, FnKind::User(_)) || self.fj.kinds.contains_key(&site) || self.plan.entered.contains(&k.0) || self.plan.wide.contains(&k.0) {
            return None;
        }
        if self.kind_for(k.0) != Kind::Plain {
            return None;
        }
        if let Some(r) = self.ret_blocks.get(&k) {
            return *r;
        }
        // (a call back into a function being asked: not known yet, none)
        self.ret_blocks.insert(k.clone(), None);
        let sk = self.spec(&k).ok()?;
        if !matches!(sk.ret, Ty::Arr(El::I64 | El::F64, 0)) || fixed(sk.ret).is_some() {
            return None;
        }
        let takes = self.consumed(&k);
        mimic_ir::Hints::enter(self, Some((k.0, sk.clone())));
        let f = mimic_ir::lower::function(self.p, k.0, sk, &takes, self);
        mimic_ir::Hints::enter(self, None);
        let r = f.and_then(|f| f.ret_block.map(|b| b.1));
        self.ret_blocks.insert(k, r);
        r
    }

    /// The version of `k` making the list it gives in a block it is handed
    /// as a last parameter, declared on first use.
    pub(crate) fn request_into(&mut self, k: &Key) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.into_fns.get(k) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let base = self.fn_type(&s.params, s.ret);
        let mut ps: Vec<BasicMetadataTypeEnum> = base.get_param_types();
        ps.push(self.ptr.into());
        let ty = base.get_return_type().ok_or("internal compiler error: an `.into` version giving nothing")?.fn_type(&ps, false);
        let name = format!("{}${}.into", self.p.fns[k.0].symbol, ty_suffix(&k.1));
        let f = self.module.add_function(&name, ty, Some(Linkage::Internal));
        self.into_fns.insert(k.clone(), f);
        self.into_queue.push(k.clone());
        Ok(f)
    }

    /// Whether the text `k` gives may be appended to a join's text by a
    /// `.join` version of it: a function of the program's own (not a
    /// constant), giving a text, whose body leaves only at its end (no
    /// `return`, `let … else` or loop: its last expression is its text)
    /// and ends in pieces to append (`w + " "`, an interpolation, an `if`
    /// of them). `join(⍳ n ¨ (i => piece(words, i)), "")` made a text for
    /// each piece, appended it and let it go: 131,072 small texts for
    /// `huffman`'s input, two thirds of its time.
    pub(crate) fn join_fn_ok(&mut self, k: &Key) -> bool {
        let FnKind::User(d) = &self.p.fns[k.0].kind else { return false };
        if d.is_const || self.kind_for(k.0) != Kind::Plain {
            return false;
        }
        if !self.spec(k).is_ok_and(|s| s.ret == Ty::Arr(El::Char, 0)) {
            return false;
        }
        fn leaves(b: &Block) -> bool {
            let mut bad = false;
            let mut inner = |x: &Expr| match &x.kind {
                ExprKind::If { then, .. } => bad |= leaves(then),
                ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Arms { body: b, .. } => bad |= leaves(b),
                _ => {}
            };
            for s in &b.stmts {
                match s {
                    Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::Expr(value) => value.walk(&mut inner),
                    Stmt::Assign { index, value, .. } => {
                        if let Some(i) = index {
                            i.walk(&mut inner);
                        }
                        value.walk(&mut inner);
                    }
                    Stmt::Return(..) | Stmt::LetElse { .. } | Stmt::While { .. } | Stmt::Break(_) => return true,
                }
            }
            if let Some(t) = &b.tail {
                t.walk(&mut inner);
            }
            bad
        }
        // (the pieces by their form: an end that is one value whole gains
        // nothing from it)
        fn pieces(e: &Expr) -> bool {
            match &e.kind {
                ExprKind::Binary { op: BinOp::Add, .. } | ExprKind::Interp(_) => true,
                ExprKind::If { then, els: Some(els), .. } => then.tail.as_deref().is_some_and(pieces) || pieces(els),
                ExprKind::Block(b) => b.tail.as_deref().is_some_and(pieces),
                _ => false,
            }
        }
        !leaves(&d.body) && d.body.tail.as_deref().is_some_and(pieces)
    }

    /// The `.join` version of `k` (join_fn_ok), declared on first use: its
    /// parameters, then the text appended to (handed over), the separator
    /// and whether the separator is left out; it gives that text back.
    pub(crate) fn request_join(&mut self, k: &Key) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.join_fns.get(k) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let base = self.fn_type(&s.params, s.ret);
        let mut ps: Vec<BasicMetadataTypeEnum> = base.get_param_types();
        ps.extend::<[BasicMetadataTypeEnum; 3]>([self.ptr.into(), self.ptr.into(), self.ctx.i32_type().into()]);
        let name = format!("{}${}.join", self.p.fns[k.0].symbol, ty_suffix(&k.1));
        let f = self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::Internal));
        self.join_fns.insert(k.clone(), f);
        self.join_queue.push(k.clone());
        Ok(f)
    }

    /// The end of a `.join` version's body: its pieces appended to `acc`
    /// (the separator first unless `first`), as a join's own body's are;
    /// anything else made whole and appended.
    pub(crate) fn join_tail(&mut self, e: &Expr, acc: PointerValue<'ctx>, sep: PointerValue<'ctx>, first: IntValue<'ctx>) -> R<V<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let decl = |cg: &Self, name: &str, ft: inkwell::types::FunctionType<'ctx>| cg.module.get_function(name).unwrap_or_else(|| cg.module.add_function(name, ft, Some(Linkage::External)));
        let add = decl(self, "mim_text_join_add", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), self.ptr.into(), i32t.into()], false));
        let add_char = decl(self, "mim_text_join_char", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into(), i32t.into()], false));
        let add_int = decl(self, "mim_text_join_i64", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into(), i32t.into()], false));
        if let Some(pieces) = self.letter_body("", e) {
            let r = self.join_pieces(&pieces, acc, first, V::P(sep, false), add, add_char, add_int)?;
            return Ok(V::P(r, true));
        }
        let v = self.expr(e)?;
        let v = self.boxed(v)?;
        let r = self.b.build_call(add, &[acc.into(), self.basic(v).into(), sep.into(), first.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        self.drop_tmp(v)?;
        Ok(V::P(r, true))
    }
}

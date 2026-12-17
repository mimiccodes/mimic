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
}

//! Versions of functions taking views of bytes (`mimic_ir::views`).
//!
//! A function whose `[u8]` parameter is only read is compiled a second
//! time for callers holding a view: the parameter is the list the view
//! reads (lent), and after the parameters come each view's offset and
//! length. Its body is lowered with the parameter a view
//! (`mimic_ir::lower::function_views`); where the IR does not cover it,
//! the version makes each view a list and calls the ordinary version.
//! A call the version cannot serve (a function run on the net, a version
//! that never opens a fork-join region, a converted argument) makes its
//! views lists and calls the ordinary function.

use super::*;

impl<'ctx> Cg<'ctx, '_> {
    /// Which parameters of `k` take a view in its version over views
    /// (empty: none).
    pub(crate) fn byte_views_of(&mut self, k: &Key) -> Vec<bool> {
        if !mimic_ir::byte_views_on() {
            return Vec::new();
        }
        let all = match &self.byte_views {
            Some(m) => m.clone(),
            None => {
                let m = Rc::new(mimic_ir::views::param_views(self.p, &self.specs));
                self.byte_views = Some(m.clone());
                m
            }
        };
        all.get(k).cloned().unwrap_or_default()
    }

    /// The version of `k` over views (`mask`: the parameters taking one),
    /// declared on first use.
    pub(crate) fn request_bview(&mut self, k: &Key, mask: &[bool]) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.bview_fns.get(&(k.clone(), mask.to_vec())) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let base = self.fn_type(&s.params, s.ret);
        let mut ps: Vec<BasicMetadataTypeEnum> = base.get_param_types();
        let i64t = self.ctx.i64_type();
        for _ in mask.iter().filter(|m| **m) {
            ps.extend::<[BasicMetadataTypeEnum; 2]>([i64t.into(), i64t.into()]);
        }
        let ty = match base.get_return_type() {
            Some(t) => t.fn_type(&ps, false),
            None => self.ctx.void_type().fn_type(&ps, false),
        };
        let bits: String = mask.iter().map(|m| if *m { '1' } else { '0' }).collect();
        let name = format!("{}${}.view{bits}", self.p.fns[k.0].symbol, ty_suffix(&k.1));
        let f = self.module.add_function(&name, ty, Some(Linkage::Internal));
        self.bview_fns.insert((k.clone(), mask.to_vec()), f);
        self.bview_queue.push((k.clone(), mask.to_vec()));
        Ok(f)
    }

    /// The elements a view reads made a list of their own (owned), of the
    /// list's type `t` (bytes, or another kind of number).
    pub(crate) fn bview_made(&mut self, base: V<'ctx>, off: V<'ctx>, len: V<'ctx>, t: Ty) -> R<V<'ctx>> {
        let b = self.boxed(base)?;
        let (o, n) = (self.to_i64(off)?, self.to_i64(len)?);
        let f = if mimic_ir::views::bytes(t) { "mim_bytes_part" } else { "mim_list_part" };
        let r = self.call_rt_ptr(f, &[self.basic(b).into(), o.into(), n.into()])?;
        self.drop_tmp(b)?;
        Ok(r)
    }

    /// An IR call handing views (`views`: which parameters; the views'
    /// offsets and lengths after the arguments), `moves` as the IR's.
    pub(crate) fn bview_call(&mut self, site: usize, callee: FnId, a: Vec<V<'ctx>>, moves: &[bool], views: &[bool]) -> R<V<'ctx>> {
        let n = views.len();
        if a.len() < n {
            return Err("internal compiler error: a call over views without its views".into());
        }
        let k = self.cur_spec.as_ref().and_then(|s| s.calls.get(&site).cloned());
        let serve = k.as_ref().is_some_and(|k| {
            k.1.len() == n
                && matches!(self.p.fns[callee].kind, FnKind::User(_))
                && !self.fj.kinds.contains_key(&site)
                && self.kind_for(callee) == Kind::Plain
                && !(0..n).any(|j| self.cur_spec.as_ref().is_some_and(|s| s.converts.contains(&(site, j))))
        });
        // the views' parts, in order
        let mut parts = Vec::new();
        let mut q = n;
        for v in views {
            if *v {
                parts.push((a[q], a[q + 1]));
                q += 2;
            } else {
                parts.push((V::I(self.ctx.i64_type().const_zero()), V::I(self.ctx.i64_type().const_zero())));
            }
        }
        // (a value handed over at its last use moves; any other is lent)
        let lent = |x: V<'ctx>, m: bool| match x {
            V::P(p, true) if !m => V::P(p, false),
            x => x,
        };
        let tys: Vec<Ty> = (0..n).map(|j| k.as_ref().and_then(|k| k.1.get(j).copied()).unwrap_or(Ty::Arr(El::U8, 0))).collect();
        if !serve {
            // each view made a list, lent to the ordinary function
            let mut args = Vec::new();
            let mut made = Vec::new();
            for j in 0..n {
                if views[j] {
                    let c = self.bview_made(a[j], parts[j].0, parts[j].1, tys[j])?;
                    made.push(c);
                    args.push(match c {
                        V::P(p, _) => V::P(p, false),
                        x => x,
                    });
                } else {
                    args.push(lent(a[j], moves.get(j).copied().unwrap_or(false)));
                }
            }
            let r = self.call_user(site, callee, args)?;
            for c in made {
                self.drop_tmp(c)?;
            }
            return Ok(r);
        }
        let k = k.ok_or("internal compiler error: a call over views without its types")?;
        let spec = self.spec(&k)?;
        let consumed = self.consumed(&k);
        let fv = self.request_bview(&k, views)?;
        let path_s = self.p.fn_path(callee).join("::");
        let mut argv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        for j in 0..n {
            let x = lent(a[j], moves.get(j).copied().unwrap_or(false));
            let c = self.as_ty(x, spec.params[j], &format!("argument {} of `{path_s}`", j + 1))?;
            let c = if consumed.get(j).copied().unwrap_or(false) && !views[j] { self.hand_over(c)? } else { c };
            argv.push(self.basic(c).into());
        }
        for (j, (o, l)) in parts.iter().enumerate() {
            if views[j] {
                argv.push(self.to_i64(*o)?.into());
                argv.push(self.to_i64(*l)?.into());
            }
        }
        let r = self.b.build_call(fv, &argv, "").s()?.try_as_basic_value().basic();
        Ok(match r {
            Some(r) => self.val_of(r, spec.ret, true),
            None => self.null(),
        })
    }

    /// The body of a version over views the IR does not cover: each view
    /// made a list, the ordinary version called with them, its result
    /// given back. `fv`'s parameters as [`Cg::request_bview`] declares.
    pub(crate) fn bview_wrapper(&mut self, fv: FunctionValue<'ctx>, k: &Key, mask: &[bool]) -> R<()> {
        let s = self.spec(k)?;
        let n = s.params.len();
        let plain = self.request(k, Kind::Plain)?;
        let consumed = self.consumed(k);
        let mut argv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        let mut made = Vec::new();
        let mut q = n as u32;
        for (j, &pt) in s.params.iter().enumerate() {
            let p = fv.get_nth_param(j as u32).ok_or("internal compiler error: a parameter missing")?;
            if mask.get(j).copied().unwrap_or(false) {
                let (o, l) = (fv.get_nth_param(q).unwrap().into_int_value(), fv.get_nth_param(q + 1).unwrap().into_int_value());
                q += 2;
                let c = self.bview_made(V::P(p.into_pointer_value(), false), V::I(o), V::I(l), pt)?;
                if consumed.get(j).copied().unwrap_or(false) {
                    // (taken over by the ordinary version)
                    argv.push(self.basic(c).into());
                } else {
                    argv.push(self.basic(c).into());
                    made.push(c);
                }
            } else {
                argv.push(p.into());
            }
        }
        let r = self.b.build_call(plain, &argv, "").s()?.try_as_basic_value().basic();
        for c in made {
            self.drop_tmp(c)?;
        }
        match r {
            Some(r) => self.b.build_return(Some(&r)).s()?,
            None => self.b.build_return(None).s()?,
        };
        Ok(())
    }
}

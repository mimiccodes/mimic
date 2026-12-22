//! Loops whose state only gathers (mimic_ir::assoc): split over the cores
//! as the fused reductions are, with nothing written in the program.
//!
//! The loop's steps are cut into chunks of the runtime's grain, whose
//! edges never depend on the number of threads. A kernel runs one chunk:
//! the loop's own step, compiled again in a function of its own, from the
//! operators' identities (the first chunk from the loop's start, so a loop
//! of one chunk computes exactly what it did before), and keeps the
//! chunk's numbers. The chunks' numbers are then combined in order. Whole
//! numbers wrap, so any grouping gives the same answer; floats are
//! regrouped only at the chunks' edges, as the fused `+/` is, and not at
//! all under `--strict-math`.
//!
//! A loop of one chunk or less runs as before, in place; so does a loop of
//! whole numbers on one thread. A step calling into recursion or running a
//! loop of its own (much work each) is cut finer: into about 256 chunks.

use crate::ir::checker_ty;
use crate::{Cg, OrStr, R, V};
use inkwell::module::Linkage;
use inkwell::types::BasicTypeEnum;
use inkwell::values::{BasicValueEnum, IntValue, PointerValue};
use inkwell::IntPredicate;
use mimic_ir::{Function, Op, Region};
use mimic_syntax::ast::BinOp;

/// The chunks a step of much work is cut into (about).
const HEAVY_CHUNKS: u64 = 256;

impl<'ctx> Cg<'ctx, '_> {
    /// The loop instruction `i` as a reduction this code generator can run
    /// over the cores: what mimic_ir::assoc finds, its step reading
    /// nothing held in registers by the loops around it.
    pub(crate) fn assoc_here(&mut self, f: &Function, i: &mimic_ir::Inst, vals: &[Option<V<'ctx>>]) -> Option<mimic_ir::assoc::Assoc> {
        if self.in_assoc || !self.in_place_ok() || !self.fj_target() || std::env::var("MIMIC_ASSOC").as_deref() == Ok("0") {
            return None;
        }
        let floats = self.contract;
        let a = mimic_ir::assoc::of(i, &mut |g| <Self as mimic_ir::Hints>::pure_fn(self, g), floats)?;
        let Op::Loop { init, var, count: Some(count), index, step, .. } = &i.op else { return None };
        let bound: Vec<mimic_ir::Val> = std::iter::once(*var).chain(*index).collect();
        let mut free = mimic_ir::assoc::free_vals(step, &bound);
        free.extend([*count, *init]);
        let ok = free.iter().all(|v| {
            vals.get(v.0 as usize).copied().flatten().is_some()
                && !self.reg_lists.contains_key(&v.0)
                && !self.reg_recs.contains_key(&v.0)
                && !self.regs_vals.contains(&v.0)
                && !self.ir_rows.contains_key(&v.0)
                && !self.ir_dual.contains(&v.0)
                && !self.ir_chars.contains_key(&v.0)
        });
        let _ = f;
        ok.then_some(a)
    }

    /// Whether the step does much work each time: it calls into recursion
    /// or array work, or runs a loop of its own.
    fn assoc_heavy(&mut self, f: &Function, r: &Region) -> bool {
        for i in &r.insts {
            match &i.op {
                Op::Loop { .. } => return true,
                Op::Call { site, ctx, .. } => {
                    let spec = if *ctx == 0 { self.cur_spec.clone() } else { f.inlined.get(*ctx as usize - 1).map(|x| x.1.clone()) };
                    if let Some(k) = spec.and_then(|s| s.calls.get(site).cloned())
                        && self.reaches_heavy(vec![k])
                    {
                        return true;
                    }
                }
                _ => {}
            }
            for g in i.op.regions() {
                if self.assoc_heavy(f, g) {
                    return true;
                }
            }
        }
        false
    }

    /// The loop `i`, a reduction (`a`): in place when short (or of whole
    /// numbers on one thread), else over the cores.
    pub(crate) fn ir_assoc(&mut self, f: &Function, i: &mimic_ir::Inst, a: mimic_ir::assoc::Assoc, vals: &mut Vec<Option<V<'ctx>>>) -> R<V<'ctx>> {
        let ty = checker_ty(i.ty);
        let Op::Loop { count: Some(count), step, .. } = &i.op else { return Err("internal compiler error: not a counted loop".into()) };
        let i64t = self.ctx.i64_type();
        let n = self.to_i64(vals[count.0 as usize].ok_or("internal compiler error: a loop's count")?)?;
        let heavy = self.assoc_heavy(f, step);
        let grain = self.grain()?;
        let grain = if heavy {
            let g = self.b.build_int_signed_div(n, i64t.const_int(HEAVY_CHUNKS, false), "").s()?;
            let small = self.b.build_int_compare(IntPredicate::SLT, g, grain, "").s()?;
            let g = self.b.build_select(small, g, grain, "").s()?.into_int_value();
            let one = i64t.const_int(1, false);
            let lt1 = self.b.build_int_compare(IntPredicate::SLT, g, one, "").s()?;
            self.b.build_select(lt1, one, g, "heavy_grain").s()?.into_int_value()
        } else {
            grain
        };
        // in place: one chunk (a count below zero stops the program there)
        let mut here = self.b.build_int_compare(IntPredicate::SLE, n, grain, "").s()?;
        if a.parts.iter().all(|p| !p.1) {
            let th = self.threads()?;
            let one = self.b.build_int_compare(IntPredicate::SLE, th, i64t.const_int(1, false), "").s()?;
            here = self.b.build_or(here, one, "").s()?;
        }
        let fun = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
        let (seq, par, join) = (self.ctx.append_basic_block(fun, "assoc_here"), self.ctx.append_basic_block(fun, "assoc_cores"), self.ctx.append_basic_block(fun, "assoc_done"));
        self.b.build_conditional_branch(here, seq, par).s()?;
        self.b.position_at_end(seq);
        let v1 = self.ir_loop_inst(f, i, ty, vals)?;
        let seq_end = self.b.get_insert_block().unwrap();
        self.b.position_at_end(par);
        let v2 = match self.assoc_cores(f, i, &a, n, grain, vals)? {
            Some(v) => v,
            // (the step could not be made a kernel: in place here too)
            None => self.ir_loop_inst(f, i, ty, vals)?,
        };
        let par_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(seq_end);
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(join);
        let (b1, b2) = (self.basic(v1), self.basic(v2));
        let phi = self.b.build_phi(b1.get_type(), "assoc").s()?;
        phi.add_incoming(&[(&b1, seq_end), (&b2, par_end)]);
        let r = phi.as_basic_value();
        Ok(match v1 {
            V::I(_) => V::I(r.into_int_value()),
            V::F(_) => V::F(r.into_float_value()),
            V::R(_, t) => V::R(r.into_struct_value(), t),
            _ => return Err("internal compiler error: a gathering loop's state".into()),
        })
    }

    /// The loop over the cores: each chunk's numbers into a buffer by a
    /// kernel, then combined in order. None: the step could not be made a
    /// kernel (nothing emitted that matters; the caller runs it in place).
    fn assoc_cores(&mut self, f: &Function, i: &mimic_ir::Inst, a: &mimic_ir::assoc::Assoc, n: IntValue<'ctx>, grain: IntValue<'ctx>, vals: &mut [Option<V<'ctx>>]) -> R<Option<V<'ctx>>> {
        let Op::Loop { init, var, count: Some(count), index, step, .. } = &i.op else { return Err("internal compiler error: not a counted loop".into()) };
        let i64t = self.ctx.i64_type();
        let ty = checker_ty(i.ty);
        // what the step reads from before the loop, its count and start
        let bound: Vec<mimic_ir::Val> = std::iter::once(*var).chain(*index).collect();
        let mut free = mimic_ir::assoc::free_vals(step, &bound);
        for v in [*count, *init] {
            if !free.contains(&v) {
                free.push(v);
            }
        }
        let caps: Vec<V<'ctx>> = free.iter().map(|v| vals[v.0 as usize].ok_or("internal compiler error: a value the loop reads")).collect::<Result<_, _>>()?;
        // (lent: the kernel only reads them)
        let caps: Vec<V<'ctx>> = caps.into_iter().map(|v| if let V::P(p, _) = v { V::P(p, false) } else { v }).collect();
        let mut fields: Vec<BasicTypeEnum<'ctx>> = caps.iter().map(|v| self.basic(*v).get_type()).collect();
        fields.push(self.ptr.into());
        fields.push(i64t.into());
        let st = self.ctx.struct_type(&fields, false);
        let parts = a.parts.len() as u64;
        // the kernel
        self.lambdas += 1;
        let ft = self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false);
        let k = self.module.add_function(&format!("{}$gather", self.kernel_name()), ft, Some(Linkage::Internal));
        let made = self.assoc_kernel(f, i, a, k, st, &free, &caps);
        if let Err(e) = made {
            if std::env::var("MIMIC_ASSOC").as_deref() == Ok("why") {
                eprintln!("mimic: a gathering loop at line {} stays on one core: {e}", i.span.line);
            }
            unsafe { k.delete() };
            return Ok(None);
        }
        self.kernels.push(k.get_name().to_string_lossy().into_owned());
        self.note(i.span, "parallel", "the loop only gathers (`+= ⌈ ⌊ × & | ^` with values that do not read what it changes): long, it runs over the cores in chunks, combined in order, as `+/` does".into());
        // its context: the values, the chunks' numbers and the grain
        let ctxp = self.entry_alloca_ty(st.into(), "gather_ctx")?;
        for (j, v) in caps.iter().enumerate() {
            let p = self.b.build_struct_gep(st, ctxp, j as u32, "").s()?;
            self.b.build_store(p, self.basic(*v)).s()?;
        }
        let g1 = self.b.build_int_sub(grain, i64t.const_int(1, false), "").s()?;
        let nc = self.b.build_int_add(n, g1, "").s()?;
        let nc = self.b.build_int_signed_div(nc, grain, "chunks").s()?;
        let slots = self.b.build_int_mul(nc, i64t.const_int(parts, false), "").s()?;
        let bytes = self.b.build_int_mul(slots, i64t.const_int(8, false), "").s()?;
        let bytes = self.b.build_int_add(bytes, i64t.const_int(8, false), "").s()?;
        let (buf, heap) = self.partials_buf(slots, bytes)?;
        let p = self.b.build_struct_gep(st, ctxp, caps.len() as u32, "").s()?;
        self.b.build_store(p, buf).s()?;
        let p = self.b.build_struct_gep(st, ctxp, caps.len() as u32 + 1, "").s()?;
        self.b.build_store(p, grain).s()?;
        self.call_rt("mim_par_for_grain", &[n.into(), grain.into(), self.fn_addr(k).into(), ctxp.into()])?;
        // the chunks' numbers combined in order: the first chunk's (from
        // the loop's start) with each next one's
        let fun = self.cur_fn.unwrap();
        let tys: Vec<BasicTypeEnum<'ctx>> = a.parts.iter().map(|p| if p.1 { self.ctx.f64_type().into() } else { i64t.into() }).collect();
        let at = |cg: &Self, c: IntValue<'ctx>, j: u64| -> R<PointerValue<'ctx>> {
            let s = cg.b.build_int_mul(c, i64t.const_int(parts, false), "").s()?;
            let s = cg.b.build_int_add(s, i64t.const_int(j, false), "").s()?;
            Ok(unsafe { cg.b.build_in_bounds_gep(i64t, buf, &[s], "").s()? })
        };
        let mut first = Vec::new();
        for (j, t) in tys.iter().enumerate() {
            let p = at(self, i64t.const_zero(), j as u64)?;
            first.push(self.b.build_load(*t, p, "").s()?);
        }
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(fun, "gather_comb");
        let done = self.ctx.append_basic_block(fun, "gather_comb_done");
        let one = i64t.const_int(1, false);
        let more = self.b.build_int_compare(IntPredicate::SGT, nc, one, "").s()?;
        self.b.build_conditional_branch(more, body, done).s()?;
        self.b.position_at_end(body);
        let cphi = self.b.build_phi(i64t, "c").s()?;
        let aphis = tys.iter().map(|t| self.b.build_phi(*t, "acc").s()).collect::<Result<Vec<_>, _>>()?;
        let c = cphi.as_basic_value().into_int_value();
        let mut next = Vec::new();
        for (j, (t, ph)) in tys.iter().zip(&aphis).enumerate() {
            let p = at(self, c, j as u64)?;
            let x = self.b.build_load(*t, p, "").s()?;
            next.push(self.gather_op(a.parts[j].0, ph.as_basic_value(), x)?);
        }
        let c1 = self.b.build_int_add(c, one, "").s()?;
        let again = self.b.build_int_compare(IntPredicate::SLT, c1, nc, "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(again, body, done).s()?;
        cphi.add_incoming(&[(&one, pre), (&c1, latch)]);
        for ((ph, x0), x1) in aphis.iter().zip(&first).zip(&next) {
            ph.add_incoming(&[(x0, pre), (x1, latch)]);
        }
        self.b.position_at_end(done);
        let mut out = Vec::new();
        for ((t, x0), x1) in tys.iter().zip(&first).zip(&next) {
            let ph = self.b.build_phi(*t, "gathered").s()?;
            ph.add_incoming(&[(x0, pre), (x1, latch)]);
            out.push(ph.as_basic_value());
        }
        self.free_partials(buf, heap)?;
        Ok(Some(match i.ty {
            mimic_ir::Ty::I64 => V::I(out[0].into_int_value()),
            mimic_ir::Ty::F64 => V::F(out[0].into_float_value()),
            _ => {
                let Some(V::R(s0, _)) = vals[init.0 as usize] else { return Err("internal compiler error: a gathering loop's start".into()) };
                let mut s = s0.get_type().get_undef();
                for (j, x) in out.iter().enumerate() {
                    s = self.b.build_insert_value(s, *x, j as u32, "").s()?.into_struct_value();
                }
                V::R(s, ty)
            }
        }))
    }

    /// `acc ⊕ x` for a gathering loop's operator.
    fn gather_op(&self, op: BinOp, acc: BasicValueEnum<'ctx>, x: BasicValueEnum<'ctx>) -> R<BasicValueEnum<'ctx>> {
        let b = &self.b;
        if acc.is_float_value() {
            let (a, x) = (acc.into_float_value(), x.into_float_value());
            return Ok(match op {
                BinOp::Mul => self.contracted(b.build_float_mul(a, x, "").s()?).into(),
                _ => self.contracted(b.build_float_add(a, x, "").s()?).into(),
            });
        }
        let (a, x) = (acc.into_int_value(), x.into_int_value());
        Ok(match op {
            BinOp::Mul => b.build_int_mul(a, x, "").s()?.into(),
            BinOp::Max | BinOp::Min => {
                let c = b.build_int_compare(if op == BinOp::Max { IntPredicate::SGT } else { IntPredicate::SLT }, x, a, "").s()?;
                b.build_select(c, x, a, "").s()?
            }
            BinOp::BitAnd => b.build_and(a, x, "").s()?.into(),
            BinOp::BitOr => b.build_or(a, x, "").s()?.into(),
            BinOp::BitXor => b.build_xor(a, x, "").s()?.into(),
            _ => b.build_int_add(a, x, "").s()?.into(),
        })
    }

    /// The identity of a gathering loop's operator.
    fn gather_identity(&self, op: BinOp, float: bool) -> BasicValueEnum<'ctx> {
        let (i64t, f64t) = (self.ctx.i64_type(), self.ctx.f64_type());
        match (op, float) {
            // (-0.0: x + -0.0 is x for every x, -0.0 too)
            (BinOp::Mul, true) => f64t.const_float(1.0).into(),
            (_, true) => f64t.const_float(-0.0).into(),
            (BinOp::Mul, false) => i64t.const_int(1, false).into(),
            (BinOp::Max, _) => i64t.const_int(i64::MIN as u64, true).into(),
            (BinOp::Min, _) => i64t.const_int(i64::MAX as u64, true).into(),
            (BinOp::BitAnd, _) => i64t.const_all_ones().into(),
            _ => i64t.const_zero().into(),
        }
    }

    /// The kernel `k(ctx, lo, hi)` running steps `lo` to `hi` (one chunk)
    /// of the loop `i`, from the identities (or, for the first chunk, the
    /// loop's start), and storing the chunk's numbers.
    #[allow(clippy::too_many_arguments)]
    fn assoc_kernel(&mut self, f: &Function, i: &mimic_ir::Inst, a: &mimic_ir::assoc::Assoc, k: inkwell::values::FunctionValue<'ctx>, st: inkwell::types::StructType<'ctx>, free: &[mimic_ir::Val], caps: &[V<'ctx>]) -> R<()> {
        let Op::Loop { init, var, count: Some(count), index, step, .. } = &i.op else { return Err("internal compiler error: not a counted loop".into()) };
        let ty = checker_ty(i.ty);
        // what the loops around know of their values, made afresh: none of
        // it holds inside the kernel (its blocks, its registers)
        let saved = (
            std::mem::take(&mut self.reg_lists),
            std::mem::take(&mut self.reg_recs),
            std::mem::take(&mut self.regs_vals),
            std::mem::take(&mut self.ir_rows),
            std::mem::take(&mut self.ir_loops),
            self.ir_ranges.clone(),
            self.ir_ranges0.clone(),
            self.ir_tuples.clone(),
        );
        let saved_index = self.ir_index.take();
        let saved_mode = std::mem::replace(&mut self.fj.mode, crate::forkjoin::Mode::Seq);
        self.in_assoc = true;
        // (the state's ranges come from its start; a chunk starts elsewhere)
        for m in [&mut self.ir_ranges, &mut self.ir_ranges0] {
            m.remove(&var.0);
        }
        self.ir_tuples.remove(&var.0);
        if let Some(index) = index
            && let Some(&(_, hi)) = self.ir_ranges0.get(&count.0)
            && hi < i64::MAX
        {
            self.ir_ranges.insert(index.0, (0, hi.max(1) - 1));
            self.ir_ranges0.insert(index.0, (0, hi.max(1) - 1));
        }
        let r = self.in_new_fn(k, |cg| {
            let i64t = cg.ctx.i64_type();
            let ctxp = k.get_nth_param(0).unwrap().into_pointer_value();
            let lo = k.get_nth_param(1).unwrap().into_int_value();
            let hi = k.get_nth_param(2).unwrap().into_int_value();
            let mut kv: Vec<Option<V<'ctx>>> = vec![None; f.values as usize];
            let assume = inkwell::intrinsics::Intrinsic::find("llvm.assume").and_then(|x| x.get_declaration(&cg.module, &[])).ok_or("internal compiler error: llvm.assume")?;
            for (j, (v, c)) in free.iter().zip(caps).enumerate() {
                // (a number known when compiling: itself, so LLVM sees it)
                if let V::I(x) = c
                    && x.is_const()
                {
                    kv[v.0 as usize] = Some(*c);
                    continue;
                }
                let p = cg.b.build_struct_gep(st, ctxp, j as u32, "").s()?;
                let x = cg.b.build_load(st.get_field_type_at_index(j as u32).unwrap(), p, "").s()?;
                kv[v.0 as usize] = Some(match *c {
                    V::I(_) => V::I(x.into_int_value()),
                    V::F(_) => V::F(x.into_float_value()),
                    V::B(_) => V::B(x.into_int_value()),
                    V::F32(_) => V::F32(x.into_float_value()),
                    V::I32(_) => V::I32(x.into_int_value()),
                    V::A(_, el) => V::A(x.into_array_value(), el),
                    V::R(_, t) => V::R(x.into_struct_value(), t),
                    V::P(..) => V::P(x.into_pointer_value(), false),
                });
                // (a number not negative, as the IR knows: LLVM told, so a
                // floored `%` of an index needs no sign correction)
                if let V::I(_) = c
                    && cg.ir_ranges.get(&v.0).is_some_and(|r| r.0 >= 0)
                {
                    let ok = cg.b.build_int_compare(IntPredicate::SGE, x.into_int_value(), i64t.const_zero(), "").s()?;
                    cg.b.build_call(assume, &[ok.into()], "").s()?;
                }
            }
            // the chunk lies inside the loop's steps
            let n = cg.to_i64(kv[count.0 as usize].ok_or("internal compiler error: a loop's count")?)?;
            for c in [cg.b.build_int_compare(IntPredicate::SGE, lo, i64t.const_zero(), "").s()?, cg.b.build_int_compare(IntPredicate::SLE, lo, hi, "").s()?, cg.b.build_int_compare(IntPredicate::SLE, hi, n, "").s()?] {
                cg.b.build_call(assume, &[c.into()], "").s()?;
            }
            let nf = free.len() as u32;
            let p = cg.b.build_struct_gep(st, ctxp, nf, "").s()?;
            let buf = cg.b.build_load(cg.ptr, p, "parts").s()?.into_pointer_value();
            let p = cg.b.build_struct_gep(st, ctxp, nf + 1, "").s()?;
            let grain = cg.b.build_load(i64t, p, "grain").s()?.into_int_value();
            // where the chunk starts: the loop's start, or the identities
            let first = cg.b.build_int_compare(IntPredicate::EQ, lo, i64t.const_zero(), "").s()?;
            let start = kv[init.0 as usize].ok_or("internal compiler error: a loop's start")?;
            let starts: Vec<BasicValueEnum<'ctx>> = match start {
                V::I(x) => vec![x.into()],
                V::F(x) => vec![x.into()],
                V::R(s, _) => (0..a.parts.len()).map(|j| cg.b.build_extract_value(s, j as u32, "").s()).collect::<Result<_, _>>()?,
                _ => return Err("a gathering loop's state of another kind".into()),
            };
            let mut x0 = Vec::new();
            for (j, (op, float)) in a.parts.iter().enumerate() {
                let id = cg.gather_identity(*op, *float);
                x0.push(cg.b.build_select(first, starts[j], id, "").s()?);
            }
            cg.loop_open(*var, *index, Some(*count), None, step)?;
            let fun = cg.cur_fn.unwrap();
            let pre = cg.b.get_insert_block().unwrap();
            let head = cg.ctx.append_basic_block(fun, "gather_loop");
            let body = cg.ctx.append_basic_block(fun, "gather_step");
            let out = cg.ctx.append_basic_block(fun, "gather_end");
            cg.b.build_unconditional_branch(head).s()?;
            cg.b.position_at_end(head);
            let ip = cg.b.build_phi(i64t, "i").s()?;
            let phis = x0.iter().map(|x| cg.b.build_phi(x.get_type(), "part").s()).collect::<Result<Vec<_>, _>>()?;
            let iv = ip.as_basic_value().into_int_value();
            let stop = cg.b.build_int_compare(IntPredicate::SGE, iv, hi, "").s()?;
            cg.b.build_conditional_branch(stop, out, body).s()?;
            cg.b.position_at_end(body);
            let state = match i.ty {
                mimic_ir::Ty::I64 => V::I(phis[0].as_basic_value().into_int_value()),
                mimic_ir::Ty::F64 => V::F(phis[0].as_basic_value().into_float_value()),
                _ => {
                    let V::R(s0, _) = start else { return Err("a gathering loop's state of another kind".into()) };
                    let mut s = s0.get_type().get_undef();
                    for (j, ph) in phis.iter().enumerate() {
                        s = cg.b.build_insert_value(s, ph.as_basic_value(), j as u32, "").s()?.into_struct_value();
                    }
                    V::R(s, ty)
                }
            };
            kv[var.0 as usize] = Some(state);
            if let Some(index) = index {
                kv[index.0 as usize] = Some(V::I(iv));
            }
            let next = cg.ir_region(f, step, &mut kv)?;
            let nexts: Vec<BasicValueEnum<'ctx>> = match next {
                V::I(x) => vec![x.into()],
                V::F(x) => vec![x.into()],
                V::R(s, _) => (0..a.parts.len()).map(|j| cg.b.build_extract_value(s, j as u32, "").s()).collect::<Result<_, _>>()?,
                _ => return Err("a gathering loop's step gives another kind".into()),
            };
            let i1 = cg.b.build_int_add(iv, i64t.const_int(1, false), "").s()?;
            let latch = cg.b.get_insert_block().unwrap();
            cg.b.build_unconditional_branch(head).s()?;
            ip.add_incoming(&[(&lo, pre), (&i1, latch)]);
            for ((ph, x), y) in phis.iter().zip(&x0).zip(&nexts) {
                ph.add_incoming(&[(x, pre), (y, latch)]);
            }
            cg.b.position_at_end(out);
            let chunk = cg.b.build_int_signed_div(lo, grain, "chunk").s()?;
            let base = cg.b.build_int_mul(chunk, i64t.const_int(a.parts.len() as u64, false), "").s()?;
            for (j, ph) in phis.iter().enumerate() {
                let s = cg.b.build_int_add(base, i64t.const_int(j as u64, false), "").s()?;
                let p = unsafe { cg.b.build_in_bounds_gep(i64t, buf, &[s], "").s()? };
                cg.b.build_store(p, ph.as_basic_value()).s()?;
            }
            cg.b.build_return(None).s()?;
            cg.loop_close();
            Ok(())
        });
        self.in_assoc = false;
        self.fj.mode = saved_mode;
        self.ir_index = saved_index;
        (self.reg_lists, self.reg_recs, self.regs_vals, self.ir_rows, self.ir_loops, self.ir_ranges, self.ir_ranges0, self.ir_tuples) = saved;
        r
    }
}


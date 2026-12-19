//! A list used as a stack, in place: `push(stack, x)` and `stack ↓ ¯1`
//! (or `stack ↑ (≢ stack - 1)`) of a list held once, written out here.
//!
//! Both went to the runtime (`mim_take_push`, `mim_shrink_own`) at every
//! step: brackets' stack of one-letter strings spent a quarter of its time
//! in the two calls. When the list is held once, is a plain list of
//! references (or of 8-byte numbers, for the pop) and its block has room
//! (for the pop: stays in its pool), the step is a store and a new length;
//! anything else goes to the runtime as before. (Pointers of 8 bytes only:
//! the pool sizes and the room below count 8-byte references.)

use super::*;

impl<'ctx> Cg<'ctx, '_> {
    /// The kind word (dtype, rank 1) of a list of `dtype`, as read at +8.
    pub(crate) fn list_kind(&self, dtype: u64) -> u64 {
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        if little { (1u64 << 32) | dtype } else { (dtype << 32) | 1 }
    }

    /// The list's count is 1: it is this code's alone.
    pub(crate) fn held_once(&self, p: PointerValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let rc = self.b.build_load(i64t, p, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc)
            .unwrap()
            .set_atomic_ordering(inkwell::AtomicOrdering::Acquire)
            .map_err(|e| e.to_string())?;
        self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "once").s()
    }

    /// The kind word (dtype, rank) at +8.
    pub(crate) fn list_header_kind(&self, p: PointerValue<'ctx>) -> R<IntValue<'ctx>> {
        Ok(self.header(p, 1, self.ctx.i64_type().into(), "kind")?.into_int_value())
    }

    fn header(&self, p: PointerValue<'ctx>, field: u32, ty: BasicTypeEnum<'ctx>, name: &str) -> R<BasicValueEnum<'ctx>> {
        let v = self.b.build_load(ty, self.b.build_struct_gep(self.val_ty(), p, field, "").s()?, name).s()?;
        self.tbaa(v, "header")?;
        Ok(v)
    }

    /// `push(xs, x)`, xs owned (a list of references), x a reference (owned
    /// when `x_owned`): in place when xs is held once and its block has
    /// room, else `mim_take_push`. Gives xs, owned.
    pub(crate) fn push_handle_inline(&mut self, xs: PointerValue<'ctx>, x: PointerValue<'ctx>, x_owned: bool) -> R<V<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = self.cur_fn.ok_or("internal compiler error: a push outside a function")?;
        let (check, fast, slow, done) = (
            self.ctx.append_basic_block(f, "push_check"),
            self.ctx.append_basic_block(f, "push_fast"),
            self.ctx.append_basic_block(f, "push_slow"),
            self.ctx.append_basic_block(f, "pushed"),
        );
        let once = self.held_once(xs)?;
        self.b.build_conditional_branch(once, check, slow).s()?;
        self.b.position_at_end(check);
        let kind = self.header(xs, 1, i64t.into(), "kind")?.into_int_value();
        let len = self.header(xs, 3, i64t.into(), "len")?.into_int_value();
        let desc = self.header(xs, 4, self.ptr.into(), "desc")?.into_pointer_value();
        let n1 = self.b.build_int_add(len, i64t.const_int(1, false), "").s()?;
        let is_list = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(4), false), "").s()?;
        // room: a pooled block (no room recorded) whose pool holds one more
        // (16, 64 and 256 bytes: 2, 8 and 32 references), or a block grown
        // earlier with its room recorded
        let pooled = {
            let le32 = self.b.build_int_compare(IntPredicate::ULE, n1, i64t.const_int(32, false), "").s()?;
            let ne3 = self.b.build_int_compare(IntPredicate::NE, n1, i64t.const_int(3, false), "").s()?;
            let ne9 = self.b.build_int_compare(IntPredicate::NE, n1, i64t.const_int(9, false), "").s()?;
            let a = self.b.build_and(le32, ne3, "").s()?;
            self.b.build_and(a, ne9, "").s()?
        };
        let room = self.b.build_ptr_to_int(desc, i64t, "room").s()?;
        let no_room = self.b.build_int_compare(IntPredicate::EQ, room, i64t.const_zero(), "").s()?;
        let need = self.b.build_int_mul(n1, i64t.const_int(8, false), "").s()?;
        let grown = self.b.build_int_compare(IntPredicate::UGE, room, need, "").s()?;
        let fits = self.b.build_select(no_room, pooled, grown, "fits").s()?.into_int_value();
        let go = self.b.build_and(is_list, fits, "").s()?;
        self.b.build_conditional_branch(go, fast, slow).s()?;
        // in place: the reference stored, the length one more
        self.b.position_at_end(fast);
        if !x_owned {
            // (an immortal value, a shared one-letter string: no count kept)
            let xrc = self.b.build_load(i64t, x, "xrc").s()?;
            inkwell::values::BasicValue::as_instruction_value(&xrc)
                .unwrap()
                .set_atomic_ordering(inkwell::AtomicOrdering::Monotonic)
                .map_err(|e| e.to_string())?;
            let mortal = self.b.build_int_compare(IntPredicate::SLT, xrc.into_int_value(), i64t.const_int(1u64 << 62, false), "").s()?;
            let (ret, stored) = (self.ctx.append_basic_block(f, "push_retain"), self.ctx.append_basic_block(f, "push_store"));
            self.b.build_conditional_branch(mortal, ret, stored).s()?;
            self.b.position_at_end(ret);
            self.call_rt("mim_retain", &[x.into()])?;
            self.b.build_unconditional_branch(stored).s()?;
            self.b.position_at_end(stored);
        }
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), xs, &[i32t.const_int(1, false)], "data").s()? };
        let slot = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[len], "").s()? };
        let st = self.b.build_store(slot, x).s()?;
        self.tbaa(st, "handle")?;
        let lp = self.b.build_struct_gep(self.val_ty(), xs, 3, "").s()?;
        let st = self.b.build_store(lp, n1).s()?;
        self.tbaa(st, "header")?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        // the runtime's (it holds its own reference to x)
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_take_push", &[xs.into(), x.into()])?;
        if x_owned {
            self.release(x)?;
        }
        let rp = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "pushed").s()?;
        phi.add_incoming(&[(&xs, fast_end), (&rp, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// `push(xs, x)`, xs an owned list of f64 and x a float: in place when
    /// xs is held once, is such a list and its block has room (as for
    /// references above: the pool sizes count 8-byte elements), else
    /// `mim_push_f64_own`. Gives xs, owned. (A generator pushing ten
    /// million floats called the runtime for each.)
    pub(crate) fn push_f64_inline(&mut self, xs: PointerValue<'ctx>, x: FloatValue<'ctx>) -> R<V<'ctx>> {
        let (i64t, i32t, f64t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.f64_type());
        let f = self.cur_fn.ok_or("internal compiler error: a push outside a function")?;
        let (check, fast, slow, done) = (
            self.ctx.append_basic_block(f, "pushf_check"),
            self.ctx.append_basic_block(f, "pushf_fast"),
            self.ctx.append_basic_block(f, "pushf_slow"),
            self.ctx.append_basic_block(f, "pushf_done"),
        );
        let once = self.held_once(xs)?;
        self.b.build_conditional_branch(once, check, slow).s()?;
        self.b.position_at_end(check);
        let kind = self.header(xs, 1, i64t.into(), "kind")?.into_int_value();
        let len = self.header(xs, 3, i64t.into(), "len")?.into_int_value();
        let desc = self.header(xs, 4, self.ptr.into(), "desc")?.into_pointer_value();
        let n1 = self.b.build_int_add(len, i64t.const_int(1, false), "").s()?;
        let is_list = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(1), false), "").s()?;
        let pooled = {
            let le32 = self.b.build_int_compare(IntPredicate::ULE, n1, i64t.const_int(32, false), "").s()?;
            let ne3 = self.b.build_int_compare(IntPredicate::NE, n1, i64t.const_int(3, false), "").s()?;
            let ne9 = self.b.build_int_compare(IntPredicate::NE, n1, i64t.const_int(9, false), "").s()?;
            let a = self.b.build_and(le32, ne3, "").s()?;
            self.b.build_and(a, ne9, "").s()?
        };
        let room = self.b.build_ptr_to_int(desc, i64t, "room").s()?;
        let no_room = self.b.build_int_compare(IntPredicate::EQ, room, i64t.const_zero(), "").s()?;
        let need = self.b.build_int_mul(n1, i64t.const_int(8, false), "").s()?;
        let grown = self.b.build_int_compare(IntPredicate::UGE, room, need, "").s()?;
        let fits = self.b.build_select(no_room, pooled, grown, "fits").s()?.into_int_value();
        let go = self.b.build_and(is_list, fits, "").s()?;
        self.b.build_conditional_branch(go, fast, slow).s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), xs, &[i32t.const_int(1, false)], "data").s()? };
        let slot = unsafe { self.b.build_in_bounds_gep(f64t, data, &[len], "").s()? };
        let st = self.b.build_store(slot, x).s()?;
        self.tbaa(st, "elem")?;
        let lp = self.b.build_struct_gep(self.val_ty(), xs, 3, "").s()?;
        let st = self.b.build_store(lp, n1).s()?;
        self.tbaa(st, "header")?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let pf = self.module.get_function("mim_push_f64_own").unwrap_or_else(|| {
            self.module.add_function("mim_push_f64_own", self.ptr.fn_type(&[self.ptr.into(), f64t.into()], false), Some(Linkage::External))
        });
        let r = self.b.build_call(pf, &[xs.into(), x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "pushed").s()?;
        phi.add_incoming(&[(&xs, fast_end), (&r, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// `acc + char_of(c)`, acc an owned text: the character stored in
    /// place when acc is held once, has room for one more byte (its
    /// recorded room, or its pool block's: 16, 64 or 256 payload bytes, the
    /// NUL counted, as the runtime's text_room reads it) and c is ASCII;
    /// else `mim_text_add_char_own` (a longer character, a text still
    /// shared, a full block). Gives the text, owned. (A word built letter
    /// by letter called the runtime for every letter, and a text of
    /// megabytes, its room recorded, for every letter too.)
    pub(crate) fn text_add_char_inline(&mut self, a: PointerValue<'ctx>, c: IntValue<'ctx>) -> R<V<'ctx>> {
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let f = self.cur_fn.ok_or("internal compiler error: a text append outside a function")?;
        let (check, fast, slow, done) = (
            self.ctx.append_basic_block(f, "addc_check"),
            self.ctx.append_basic_block(f, "addc_fast"),
            self.ctx.append_basic_block(f, "addc_slow"),
            self.ctx.append_basic_block(f, "addc_done"),
        );
        let once = self.held_once(a)?;
        self.b.build_conditional_branch(once, check, slow).s()?;
        self.b.position_at_end(check);
        let kind = self.header(a, 1, i64t.into(), "kind")?.into_int_value();
        let len = self.header(a, 3, i64t.into(), "len")?.into_int_value();
        let desc = self.header(a, 4, self.ptr.into(), "desc")?.into_pointer_value();
        let is_text = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(3), false), "").s()?;
        let ascii = self.b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(0x80, false), "").s()?;
        // the room: recorded, else the pool block's for len + 1 bytes
        let used = self.b.build_int_add(len, i64t.const_int(1, false), "used").s()?;
        let mut pool = i64t.const_zero();
        for cap in [256u64, 64, 16] {
            let le = self.b.build_int_compare(IntPredicate::ULE, used, i64t.const_int(cap, false), "").s()?;
            pool = self.b.build_select(le, i64t.const_int(cap, false), pool, "").s()?.into_int_value();
        }
        let pooled = self.b.build_is_null(desc, "").s()?;
        let recorded = self.b.build_ptr_to_int(desc, i64t, "").s()?;
        let room = self.b.build_select(pooled, pool, recorded, "room").s()?.into_int_value();
        // the payload (with its NUL) after: len + 2 bytes
        let need = self.b.build_int_add(len, i64t.const_int(2, false), "").s()?;
        let fits = self.b.build_int_compare(IntPredicate::ULE, need, room, "").s()?;
        let go = self.b.build_and(is_text, self.b.build_and(ascii, fits, "").s()?, "").s()?;
        self.b.build_conditional_branch(go, fast, slow).s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), a, &[i32t.const_int(1, false)], "data").s()? };
        let at = unsafe { self.b.build_in_bounds_gep(i8t, data, &[len], "").s()? };
        let byte = self.b.build_int_truncate(c, i8t, "").s()?;
        self.b.build_store(at, byte).s()?;
        let n1 = self.b.build_int_add(len, i64t.const_int(1, false), "").s()?;
        let end = unsafe { self.b.build_in_bounds_gep(i8t, data, &[n1], "").s()? };
        self.b.build_store(end, i8t.const_zero()).s()?;
        let lp = self.b.build_struct_gep(self.val_ty(), a, 3, "").s()?;
        let st = self.b.build_store(lp, n1).s()?;
        self.tbaa(st, "header")?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_text_add_char_own", &[a.into(), c.into()])?;
        let rp = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "added").s()?;
        phi.add_incoming(&[(&a, fast_end), (&rp, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// `xs ↓ k` (`drop`) or `xs ↑ k`, xs owned, where that leaves off its
    /// last element (k = ¯1; k = ≢ xs - 1): in place when xs is held once,
    /// a list of references or of 8-byte numbers, and stays in its pool;
    /// else `mim_shrink_own`. Gives the list, owned.
    pub(crate) fn pop_inline(&mut self, xs: PointerValue<'ctx>, k: IntValue<'ctx>, drop: bool) -> R<V<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = self.cur_fn.ok_or("internal compiler error: a pop outside a function")?;
        let (check, fast, rel, cut, slow, done) = (
            self.ctx.append_basic_block(f, "pop_check"),
            self.ctx.append_basic_block(f, "pop_fast"),
            self.ctx.append_basic_block(f, "pop_release"),
            self.ctx.append_basic_block(f, "pop_cut"),
            self.ctx.append_basic_block(f, "pop_slow"),
            self.ctx.append_basic_block(f, "popped"),
        );
        let once = self.held_once(xs)?;
        self.b.build_conditional_branch(once, check, slow).s()?;
        self.b.position_at_end(check);
        let kind = self.header(xs, 1, i64t.into(), "kind")?.into_int_value();
        let len = self.header(xs, 3, i64t.into(), "len")?.into_int_value();
        let last = self.b.build_int_sub(len, i64t.const_int(1, false), "last").s()?;
        let one_off = if drop {
            self.b.build_int_compare(IntPredicate::EQ, k, i64t.const_all_ones(), "").s()?
        } else {
            self.b.build_int_compare(IntPredicate::EQ, k, last, "").s()?
        };
        let handles = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(4), false), "").s()?;
        let ints = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(0), false), "").s()?;
        let floats = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.list_kind(1), false), "").s()?;
        let eight = self.b.build_or(self.b.build_or(handles, ints, "").s()?, floats, "").s()?;
        // (not empty; and in the same pool, or past the pools still: not 33
        // elements becoming 32, the runtime's own condition)
        let nonempty = self.b.build_int_compare(IntPredicate::SGE, last, i64t.const_zero(), "").s()?;
        let not33 = self.b.build_int_compare(IntPredicate::NE, len, i64t.const_int(33, false), "").s()?;
        // (a list of references into a smaller pool, 3 elements becoming 2
        // or 9 becoming 8, once: the runtime records its pool's room, so the
        // block goes back to that pool when freed, not to the smaller one)
        let desc = self.header(xs, 4, self.ptr.into(), "room")?.into_pointer_value();
        let known = self.b.build_is_not_null(desc, "").s()?;
        let edge = self.b.build_or(
            self.b.build_int_compare(IntPredicate::EQ, len, i64t.const_int(3, false), "").s()?,
            self.b.build_int_compare(IntPredicate::EQ, len, i64t.const_int(9, false), "").s()?,
            "",
        ).s()?;
        let edge = self.b.build_and(self.b.build_and(edge, handles, "").s()?, self.b.build_not(known, "").s()?, "").s()?;
        let not33 = self.b.build_and(not33, self.b.build_not(edge, "").s()?, "").s()?;
        let go = self.b.build_and(self.b.build_and(one_off, eight, "").s()?, self.b.build_and(nonempty, not33, "").s()?, "").s()?;
        self.b.build_conditional_branch(go, fast, slow).s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), xs, &[i32t.const_int(1, false)], "data").s()? };
        self.b.build_conditional_branch(handles, rel, cut).s()?;
        // the last reference let go
        self.b.position_at_end(rel);
        let slot = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[last], "").s()? };
        let e = self.b.build_load(self.ptr, slot, "popped_elem").s()?;
        self.tbaa(e, "handle")?;
        self.release(e.into_pointer_value())?;
        self.b.build_unconditional_branch(cut).s()?;
        self.b.position_at_end(cut);
        let lp = self.b.build_struct_gep(self.val_ty(), xs, 3, "").s()?;
        let st = self.b.build_store(lp, last).s()?;
        self.tbaa(st, "header")?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_shrink_own", &[xs.into(), k.into(), self.i32c(drop as i32)])?;
        let rp = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "popped").s()?;
        phi.add_incoming(&[(&xs, fast_end), (&rp, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }
}

//! Rows read in a loop, read once before it.
//!
//! `grid[r - 1][c]` in a loop over `c` reads the same row of `grid` each
//! time, then that row's kind and length to check them, but only after
//! `r - 1` was found to be inside `grid`: LLVM may not read a row before the
//! loop that the loop might never read (it could lie past the list's end),
//! so the row and its header were read again for every element (`life`:
//! eight neighbours, each its row, kind and length).
//!
//! After LLVM's passes, a load of a list's row in a loop that writes no row
//! and no header and calls nothing but what stops the program, from a list
//! and an index the loop does not change, is read once before it (with the
//! list's length, read there): from the row when the index is
//! inside the list, else from a static empty header that is never used
//! (the loop reads the row only when the index is inside). The row's kind
//! and length, and the list's own kind, are read there too, and LLVM's
//! passes run again over what is left.

use super::*;
use inkwell::llvm_sys::core as llc;
use inkwell::values::{AsValueRef, BasicValue, FunctionValue, InstructionOpcode, InstructionValue};
use std::collections::{HashMap, HashSet};

type Key = usize;

fn key<T: AsValueRef>(v: &T) -> Key {
    v.as_value_ref() as usize
}

fn op<'c>(i: InstructionValue<'c>, k: u32) -> Option<BasicValueEnum<'c>> {
    i.get_operand(k).and_then(|o| o.value())
}

fn cint(v: BasicValueEnum<'_>) -> Option<u64> {
    if v.is_int_value() { v.into_int_value().get_zero_extended_constant() } else { None }
}

impl<'ctx> Cg<'ctx, '_> {
    /// The pointer `v` is and the constant byte offset from it, when `v` is
    /// a GEP with constant indices of a shape the compiler makes
    fn byte_off(&self, v: BasicValueEnum<'ctx>) -> Option<(BasicValueEnum<'ctx>, u64)> {
        let g = v.as_instruction_value()?;
        if g.get_opcode() != InstructionOpcode::GetElementPtr {
            return None;
        }
        // SAFETY: a GEP instruction of this module
        let src = unsafe { inkwell::llvm_sys::core::LLVMGetGEPSourceElementType(g.as_value_ref()) };
        let ty = |t: &dyn inkwell::types::AsTypeRef| t.as_type_ref() == src;
        let base = op(g, 0)?;
        let n = g.get_num_operands();
        if ty(&self.ctx.i8_type()) && n == 2 {
            Some((base, cint(op(g, 1)?)?))
        } else if ty(&self.val_ty()) && n == 3 && cint(op(g, 1)?) == Some(0) {
            let off = [0, 8, 12, 16, 24].get(cint(op(g, 2)?)? as usize)?;
            Some((base, *off))
        } else if (ty(&self.ctx.i64_type()) || ty(&self.ptr) || ty(&self.ctx.i8_type().array_type(8))) && n == 2 {
            Some((base, cint(op(g, 1)?)? * 8))
        } else {
            None
        }
    }

    /// (list, index) when `v` is the address of a list's slot `index`
    fn slot_of(&self, v: BasicValueEnum<'ctx>) -> Option<(BasicValueEnum<'ctx>, BasicValueEnum<'ctx>)> {
        let g = v.as_instruction_value()?;
        if g.get_opcode() != InstructionOpcode::GetElementPtr || g.get_num_operands() != 2 {
            return None;
        }
        // SAFETY: a GEP instruction of this module
        let src = unsafe { inkwell::llvm_sys::core::LLVMGetGEPSourceElementType(g.as_value_ref()) };
        let eight = [
            inkwell::types::AsTypeRef::as_type_ref(&self.ctx.i64_type()),
            inkwell::types::AsTypeRef::as_type_ref(&self.ptr),
            inkwell::types::AsTypeRef::as_type_ref(&self.ctx.i8_type().array_type(8)),
        ];
        if !eight.contains(&src) {
            return None;
        }
        let (list, off) = self.byte_off(op(g, 0)?)?;
        let idx = op(g, 1)?;
        (off == 32 && idx.is_int_value() && idx.into_int_value().get_type().get_bit_width() == 64).then_some((list, idx))
    }

    /// The static empty header and the slot that points to it
    fn empty_slot(&self) -> (PointerValue<'ctx>, PointerValue<'ctx>) {
        let i64t = self.ctx.i64_type();
        let hdr = self.module.get_global("mim.empty_hdr").unwrap_or_else(|| {
            let g = self.module.add_global(i64t.array_type(4), None, "mim.empty_hdr");
            g.set_initializer(&i64t.array_type(4).const_zero());
            g.set_constant(true);
            g.set_linkage(inkwell::module::Linkage::Private);
            g.set_alignment(8);
            g
        });
        let slot = self.module.get_global("mim.empty_slot").unwrap_or_else(|| {
            let g = self.module.add_global(self.ptr, None, "mim.empty_slot");
            g.set_initializer(&hdr.as_pointer_value());
            g.set_constant(true);
            g.set_linkage(inkwell::module::Linkage::Private);
            g.set_alignment(8);
            g
        });
        (hdr.as_pointer_value(), slot.as_pointer_value())
    }

    /// Rows read in loops read once before them, in every function; true
    /// when any was
    pub(crate) fn hoist_rows(&self) -> R<bool> {
        let mut changed = false;
        for f in self.module.get_functions() {
            if f.count_basic_blocks() > 1 {
                changed |= self.hoist_rows_in(f)?;
            }
        }
        Ok(changed)
    }

    fn hoist_rows_in(&self, f: FunctionValue<'ctx>) -> R<bool> {
        let blocks = f.get_basic_blocks();
        let n = blocks.len();
        let index: HashMap<usize, usize> = blocks.iter().enumerate().map(|(i, b)| (b.as_mut_ptr() as usize, i)).collect();
        let succ: Vec<Vec<usize>> = blocks
            .iter()
            .map(|b| {
                b.get_terminator()
                    .map(|t| (0..t.get_num_operands()).filter_map(|k| t.get_operand(k).and_then(|o| o.block())).filter_map(|s| index.get(&(s.as_mut_ptr() as usize)).copied()).collect())
                    .unwrap_or_default()
            })
            .collect();
        let mut pred = vec![Vec::new(); n];
        for (b, ss) in succ.iter().enumerate() {
            for &s in ss {
                pred[s].push(b);
            }
        }
        // dominators, as sets of blocks (iterated to a fixed point)
        let w = n.div_ceil(64);
        let mut dom = vec![vec![!0u64; w]; n];
        dom[0] = vec![0; w];
        dom[0][0] = 1;
        let mut again = true;
        while again {
            again = false;
            for b in 1..n {
                let mut new = if pred[b].is_empty() { vec![0; w] } else { vec![!0u64; w] };
                for &p in &pred[b] {
                    for (x, y) in new.iter_mut().zip(&dom[p]) {
                        *x &= *y;
                    }
                }
                new[b / 64] |= 1 << (b % 64);
                if new != dom[b] {
                    dom[b] = new;
                    again = true;
                }
            }
        }
        let dominates = |a: usize, b: usize| dom[b][a / 64] >> (a % 64) & 1 == 1;
        // natural loops: a header and the blocks reaching its back edges
        let mut loops: HashMap<usize, HashSet<usize>> = HashMap::new();
        for (t, ss) in succ.iter().enumerate() {
            for &h in ss {
                if dominates(h, t) {
                    let body = loops.entry(h).or_insert_with(|| HashSet::from([h]));
                    let mut work = vec![t];
                    while let Some(b) = work.pop() {
                        if body.insert(b) {
                            work.extend(pred[b].iter().copied());
                        }
                    }
                }
            }
        }
        if loops.is_empty() {
            return Ok(false);
        }
        let tbaa = self.ctx.get_kind_id("tbaa");
        let (handle, header) = (self.tbaa_tag("handle"), self.tbaa_tag("header"));
        let block_of = |i: InstructionValue<'ctx>| i.get_parent().and_then(|b| index.get(&(b.as_mut_ptr() as usize)).copied());
        let insts = |b: usize| {
            let mut out = Vec::new();
            let mut at = blocks[b].get_first_instruction();
            while let Some(i) = at {
                at = i.get_next_instruction();
                out.push(i);
            }
            out
        };
        // the lengths read: list → (block, the load)
        let mut lens: HashMap<Key, Vec<(usize, InstructionValue<'ctx>)>> = HashMap::new();
        for b in 0..n {
            for i in insts(b) {
                if i.get_opcode() == InstructionOpcode::Load
                    && i.get_type().is_int_type()
                    && let Some((list, 16)) = op(i, 0).and_then(|p| self.byte_off(p))
                {
                    lens.entry(key(&list)).or_default().push((b, i));
                }
            }
        }
        let noreturn = inkwell::attributes::Attribute::get_named_enum_kind_id("noreturn");
        let mut order: Vec<(usize, HashSet<usize>)> = loops.into_iter().collect();
        order.sort_by_key(|(_, body)| body.len());
        let mut changed = false;
        let mut done: HashSet<Key> = HashSet::new();
        for (h, body) in order {
            // the one block entering the loop, ending in a plain branch
            let outside: Vec<usize> = pred[h].iter().copied().filter(|p| !body.contains(p)).collect();
            let [pre] = outside[..] else { continue };
            let Some(term) = blocks[pre].get_terminator() else { continue };
            if term.get_opcode() != InstructionOpcode::UncondBr {
                continue;
            }
            // nothing in the loop writes a row or a header, or calls what may
            let mut safe = true;
            let mut rows = Vec::new();
            let mut heads = Vec::new();
            for &b in &body {
                for i in insts(b) {
                    match i.get_opcode() {
                        InstructionOpcode::Store => {
                            let md = i.get_metadata(tbaa);
                            if md.is_none() || md == Some(handle) || md == Some(header) {
                                safe = false;
                            }
                        }
                        InstructionOpcode::Call => {
                            let callee = inkwell::values::CallSiteValue::try_from(i).ok().and_then(|c| c.get_called_fn_value());
                            let ok = callee.is_some_and(|g| {
                                let name = g.get_name().to_string_lossy();
                                (name.starts_with("llvm.") && !name.starts_with("llvm.mem")) || g.get_enum_attribute(inkwell::attributes::AttributeLoc::Function, noreturn).is_some()
                            });
                            if !ok {
                                safe = false;
                            }
                        }
                        InstructionOpcode::Invoke | InstructionOpcode::AtomicRMW | InstructionOpcode::AtomicCmpXchg | InstructionOpcode::Fence | InstructionOpcode::CallBr => safe = false,
                        InstructionOpcode::Load if i.get_metadata(tbaa) == Some(handle) && i.get_type().is_pointer_type() => rows.push(i),
                        InstructionOpcode::Load if i.get_type().is_int_type() => heads.push(i),
                        _ => {}
                    }
                }
                if !safe {
                    break;
                }
            }
            if !safe {
                continue;
            }
            let outside_loop = |v: BasicValueEnum<'ctx>| v.as_instruction_value().and_then(block_of).is_none_or(|b| !body.contains(&b));
            for row in rows {
                if done.contains(&key(&row)) {
                    continue;
                }
                let Some(addr) = op(row, 0) else { continue };
                let Some((list, idx)) = self.slot_of(addr) else { continue };
                if !outside_loop(addr) || !outside_loop(list) || !outside_loop(idx) {
                    continue;
                }
                // a list whose length the function reads (a value the
                // program holds: the loop runs while it does), that length
                // read where the loop is entered; a null pointer (a value
                // never made, on a way that stops) read as the empty header
                if !lens.get(&key(&list)).is_some_and(|ls| ls.iter().any(|(_, l)| !done.contains(&key(l)))) {
                    continue;
                }
                let b = self.ctx.create_builder();
                b.position_before(&term);
                let (hdr, slot) = self.empty_slot();
                let lnull = b.build_is_null(list.into_pointer_value(), "").s()?;
                let ls = b.build_select(lnull, hdr, list.into_pointer_value(), "").s()?.into_pointer_value();
                let lp = unsafe { b.build_in_bounds_gep(self.ctx.i8_type(), ls, &[self.ctx.i64_type().const_int(16, false)], "").s()? };
                let lenv = b.build_load(self.ctx.i64_type(), lp, "list_len").s()?;
                self.tbaa(lenv, "header")?;
                let inb = b.build_int_compare(IntPredicate::ULT, idx.into_int_value(), lenv.into_int_value(), "").s()?;
                let at = b.build_select(inb, addr.into_pointer_value(), slot, "row_at").s()?.into_pointer_value();
                let r = b.build_load(self.ptr, at, "row").s()?;
                self.tbaa(r, "handle")?;
                let r = r.into_pointer_value();
                let null = b.build_is_null(r, "").s()?;
                let rs = b.build_select(null, hdr, r, "").s()?.into_pointer_value();
                // the row's kind and length, and the list's own, read in the
                // loop (the list's header is read here already, above)
                for &hl in &heads {
                    if done.contains(&key(&hl)) {
                        continue;
                    }
                    if let Some((base, off @ (8 | 16))) = op(hl, 0).and_then(|p| self.byte_off(p))
                        && (key(&base) == key(&row) || key(&base) == key(&list))
                    {
                        let from = if key(&base) == key(&row) { rs } else { ls };
                        let p = unsafe { b.build_in_bounds_gep(self.ctx.i8_type(), from, &[self.ctx.i64_type().const_int(off, false)], "").s()? };
                        let v = b.build_load(self.ctx.i64_type(), p, "row_head").s()?;
                        self.tbaa(v, "header")?;
                        // SAFETY: both values of this module, of type i64
                        unsafe { llc::LLVMReplaceAllUsesWith(hl.as_value_ref(), v.as_value_ref()) };
                        hl.erase_from_basic_block();
                        done.insert(key(&hl));
                    }
                }
                // SAFETY: both values of this module, of pointer type
                unsafe { llc::LLVMReplaceAllUsesWith(row.as_value_ref(), r.as_value_ref()) };
                row.erase_from_basic_block();
                done.insert(key(&row));
                changed = true;
            }
        }
        Ok(changed)
    }
}

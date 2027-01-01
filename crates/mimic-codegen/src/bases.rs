//! A list's elements read in a loop from a list made before it: the
//! address of its first element (`list + 32`, past the header) given to
//! the code generator as a value of its own, not as the list plus 32.
//!
//! Seen as the list plus 32, LLVM's loop strength reduction on x86 folded
//! the 32 into the loop's counter: `regex`'s state loop counted from 32,
//! read `xs[s]` as `list - 224 + 8 × (s + 32)` and computed `s` again for
//! its bit test and its end (`leaq -32(…)`, `leaq 1(…)` at each step), 7
//! instructions a state on its common path where 5 do (+6% on Linux, +12%
//! on Windows once the typed reads' kind tests no longer split the loop).
//! Passed through an empty piece of assembly (which reads and writes no
//! memory) after LLVM's passes, the address is a register the counter
//! indexes from 0, as C's `xs[s]` is (on one core, Apple M3 Pro: `regex`
//! −5% instructions, `matmul` −4%, `histeq` −3.2%, `sudoku` −2%, the rest
//! of 30 programs within ±0.8%). Only the addresses read with a
//! running index in a loop that the address itself is outside of. The
//! list's elements at a constant index read in that loop (`xs[0]`) are then
//! taken from the address too, so the list itself is not live through the
//! loop next to it for them;
//! `MIMIC_LLVM_FACTS` without `bases` (or `=0`) leaves them as they are.

use super::*;
use inkwell::values::{AsValueRef, InstructionOpcode, InstructionValue};
use std::collections::HashMap;

/// The offset of a value's elements from its start: the header (mim_val).
const DATA: u64 = 32;

fn operand_value(i: InstructionValue<'_>, k: u32) -> inkwell::llvm_sys::prelude::LLVMValueRef {
    // SAFETY: an instruction of this module, k below its operand count
    unsafe { inkwell::llvm_sys::core::LLVMGetOperand(i.as_value_ref(), k) }
}

fn insts(b: BasicBlock<'_>) -> Vec<InstructionValue<'_>> {
    let mut out = vec![];
    let mut i = b.get_first_instruction();
    while let Some(x) = i {
        out.push(x);
        i = x.get_next_instruction();
    }
    out
}

impl<'ctx> Cg<'ctx, '_> {
    /// See the module's comment. After LLVM's passes, before the code
    /// generator's (whose loop strength reduction this is for).
    pub(crate) fn opaque_list_bases(&self) -> R<()> {
        use inkwell::llvm_sys::core as llc;
        let triple = self.module.get_triple().as_str().to_string_lossy().into_owned();
        if !(triple.starts_with("x86_64") || triple.starts_with("aarch64") || triple.starts_with("arm64")) || !facts_on("bases") {
            return Ok(());
        }
        let ptr_fn = self.ptr.fn_type(&[self.ptr.into()], false);
        let i8t = self.ctx.i8_type();
        for f in self.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            let blocks = f.get_basic_blocks();
            let at: HashMap<usize, usize> = blocks.iter().enumerate().map(|(j, b)| (b.as_mut_ptr() as usize, j)).collect();
            let succ: Vec<Vec<usize>> = blocks
                .iter()
                .map(|b| {
                    b.get_terminator()
                        .map(|t| {
                            // SAFETY: a terminator of this module
                            let n = unsafe { llc::LLVMGetNumSuccessors(t.as_value_ref()) };
                            (0..n).map(|k| at[&(unsafe { llc::LLVMGetSuccessor(t.as_value_ref(), k) } as usize)]).collect()
                        })
                        .unwrap_or_default()
                })
                .collect();
            // whether block `u` is in a loop that does not pass through
            // block `d` (u reached again from itself, never entering d)
            let mut cache: HashMap<(usize, usize), bool> = HashMap::new();
            let mut loops_without = |u: usize, d: usize| -> bool {
                *cache.entry((u, d)).or_insert_with(|| {
                    let mut seen = vec![false; blocks.len()];
                    let mut todo: Vec<usize> = succ[u].clone();
                    while let Some(x) = todo.pop() {
                        if x == u {
                            return true;
                        }
                        if x != d && !seen[x] {
                            seen[x] = true;
                            todo.extend(succ[x].iter().copied());
                        }
                    }
                    false
                })
            };
            // whether block `d` dominates block `u` (u not reached from the
            // entry without passing through d)
            let mut dom_cache: HashMap<(usize, usize), bool> = HashMap::new();
            let mut dominates = |d: usize, u: usize| -> bool {
                if d == u || d == 0 {
                    return true;
                }
                if u == 0 {
                    return false;
                }
                *dom_cache.entry((d, u)).or_insert_with(|| {
                    let mut seen = vec![false; blocks.len()];
                    seen[0] = true;
                    let mut todo = vec![0];
                    while let Some(x) = todo.pop() {
                        for &s in &succ[x] {
                            if s == u {
                                return false;
                            }
                            if s != d && !seen[s] {
                                seen[s] = true;
                                todo.push(s);
                            }
                        }
                    }
                    true
                })
            };
            #[allow(clippy::type_complexity)]
            let mut found: Vec<(InstructionValue<'ctx>, Vec<(InstructionValue<'ctx>, u32)>, Vec<(InstructionValue<'ctx>, u64)>)> = Vec::new();
            for (bi, bb) in blocks.iter().enumerate() {
                for i in insts(*bb) {
                    if i.get_opcode() != InstructionOpcode::GetElementPtr || i.get_num_operands() != 2 {
                        continue;
                    }
                    // SAFETY: a GEP of this module
                    let src = unsafe { llc::LLVMGetGEPSourceElementType(i.as_value_ref()) };
                    if src != inkwell::types::AsTypeRef::as_type_ref(&i8t) {
                        continue;
                    }
                    let off = i.get_operand(1).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_zero_extended_constant());
                    if off != Some(DATA) {
                        continue;
                    }
                    // its uses: element addresses at a running index, in a
                    // loop this block is not in
                    let mut uses = Vec::new();
                    let mut in_loop = false;
                    // SAFETY: walking the uses of an instruction of this module
                    unsafe {
                        let mut u = llc::LLVMGetFirstUse(i.as_value_ref());
                        while !u.is_null() {
                            let user = llc::LLVMGetUser(u);
                            u = llc::LLVMGetNextUse(u);
                            if llc::LLVMIsAInstruction(user).is_null() {
                                continue;
                            }
                            let ui = InstructionValue::new(user);
                            let k = (0..ui.get_num_operands()).find(|k| llc::LLVMGetOperand(user, *k) == i.as_value_ref());
                            let Some(k) = k else { continue };
                            uses.push((ui, k));
                            if ui.get_opcode() != InstructionOpcode::GetElementPtr || k != 0 {
                                continue;
                            }
                            let running = (1..ui.get_num_operands()).any(|j| llc::LLVMIsAConstant(llc::LLVMGetOperand(user, j)).is_null());
                            let Some(ub) = ui.get_parent() else { continue };
                            let ubi = at[&(ub.as_mut_ptr() as usize)];
                            if running && ubi != bi && loops_without(ubi, bi) {
                                in_loop = true;
                            }
                        }
                    }
                    // (only where the list itself is read in no loop the
                    // address is outside of: the address then takes the
                    // list's register. Where the list is still read there
                    // (a header, a call), both stay live, where x86 folds
                    // the 32 into each access for nothing: `segments`'
                    // kernel spilled more, +6–8%)
                    let list = operand_value(i, 0);
                    // (a list that is a constant, an immortal global the late
                    // constant propagation put in place of an argument: no
                    // register to free, and its uses are in other functions)
                    // SAFETY: a value of this module
                    if unsafe { !llc::LLVMIsAConstant(list).is_null() } {
                        continue;
                    }
                    // (the list's elements at a constant index, `list + c`,
                    // read in the loop where the address reaches them:
                    // taken from the address instead, `base + c - 32`.
                    // LLVM hoists their addresses out of the loop, so left
                    // on the list they kept it live through the loop next
                    // to its address: `lru`'s `s.next[head()]`, the list
                    // spilled and read back from the stack at each step)
                    let mut fixed: Vec<(InstructionValue<'ctx>, u64)> = Vec::new();
                    // SAFETY: walking the uses of a value of this module
                    unsafe {
                        let mut u = llc::LLVMGetFirstUse(list);
                        while !u.is_null() {
                            let user = llc::LLVMGetUser(u);
                            u = llc::LLVMGetNextUse(u);
                            if user == i.as_value_ref() || llc::LLVMIsAInstruction(user).is_null() {
                                continue;
                            }
                            let ui = InstructionValue::new(user);
                            if ui.get_opcode() != InstructionOpcode::GetElementPtr || ui.get_num_operands() != 2 || llc::LLVMGetOperand(user, 0) != list || llc::LLVMGetGEPSourceElementType(user) != inkwell::types::AsTypeRef::as_type_ref(&i8t) {
                                continue;
                            }
                            let Some(c) = ui.get_operand(1).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_sign_extended_constant()) else { continue };
                            // (elements only: taking the header (a length)
                            // from the address too moved registers in loops
                            // it did not free one in, `sha1` +3.8%, `tsp`
                            // +4.8% instructions)
                            if c <= DATA as i64 {
                                continue;
                            }
                            let Some(ub) = ui.get_parent() else { continue };
                            let ubi = at[&(ub.as_mut_ptr() as usize)];
                            // (one earlier in the list's block: the address
                            // is moved up to it)
                            if !(ubi == bi || dominates(bi, ubi)) {
                                continue;
                            }
                            // only one read (loaded) in a loop the address is
                            // outside of (one only written there would only
                            // move the address up and lengthen its life)
                            let mut looped = false;
                            let mut v = llc::LLVMGetFirstUse(user);
                            while !v.is_null() && !looped {
                                let w = llc::LLVMGetUser(v);
                                v = llc::LLVMGetNextUse(v);
                                if llc::LLVMIsALoadInst(w).is_null() {
                                    continue;
                                }
                                if let Some(wb) = InstructionValue::new(w).get_parent() {
                                    let wbi = at[&(wb.as_mut_ptr() as usize)];
                                    looped = wbi != bi && loops_without(wbi, bi);
                                }
                            }
                            if looped {
                                fixed.push((ui, c as u64 - DATA));
                            }
                        }
                    }
                    let mut list_in_loop = || -> bool {
                        // SAFETY: walking the uses of a value of this module
                        unsafe {
                            let mut u = llc::LLVMGetFirstUse(list);
                            while !u.is_null() {
                                let user = llc::LLVMGetUser(u);
                                u = llc::LLVMGetNextUse(u);
                                if user == i.as_value_ref() || llc::LLVMIsAInstruction(user).is_null() || fixed.iter().any(|(f, _)| f.as_value_ref() == user) {
                                    continue;
                                }
                                let Some(ub) = InstructionValue::new(user).get_parent() else { continue };
                                let ubi = at[&(ub.as_mut_ptr() as usize)];
                                if ubi != bi && loops_without(ubi, bi) {
                                    return true;
                                }
                            }
                        }
                        false
                    };
                    if in_loop && !list_in_loop() {
                        found.push((i, uses, fixed));
                    }
                }
            }
            let b = self.ctx.create_builder();
            for (i, uses, fixed) in found {
                // the address before the first of its list's elements in
                // its block (it reads only the list, made before them)
                let bb = i.get_parent();
                let mut x = bb.and_then(|bb| bb.get_first_instruction());
                while let Some(y) = x {
                    if y == i {
                        break;
                    }
                    if fixed.iter().any(|(f, _)| *f == y) {
                        i.remove_from_basic_block();
                        b.position_before(&y);
                        b.insert_instruction(&i, None);
                        break;
                    }
                    x = y.get_next_instruction();
                }
                let Some(next) = i.get_next_instruction() else { continue };
                b.position_before(&next);
                let asm = self.ctx.create_inline_asm(ptr_fn, String::new(), "=r,0".into(), false, false, None, false);
                // SAFETY: a pointer value of this module
                let p = unsafe { PointerValue::new(i.as_value_ref()) };
                let call = b.build_indirect_call(ptr_fn, asm, &[p.into()], "base").s()?;
                // it reads and writes no memory and frees none
                for (name, v) in [("memory", 0), ("nounwind", 0), ("willreturn", 0), ("nofree", 0), ("nosync", 0)] {
                    call.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(name), v));
                }
                let q = call.try_as_basic_value().basic().ok_or("internal compiler error: an address")?;
                for (ui, k) in uses {
                    // (a phi's operand stays: the address flows into it from
                    // its block, which may not follow this one)
                    if ui.get_opcode() == InstructionOpcode::Phi {
                        continue;
                    }
                    ui.set_operand(k, q);
                }
                for (ui, c) in fixed {
                    ui.set_operand(0, q);
                    ui.set_operand(1, self.ctx.i64_type().const_int(c, false));
                }
            }
        }
        Ok(())
    }
}

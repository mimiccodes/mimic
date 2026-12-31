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
//! running index in a loop that the address itself is outside of;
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
            let mut found: Vec<(InstructionValue<'ctx>, Vec<(InstructionValue<'ctx>, u32)>)> = Vec::new();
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
                    let mut list_in_loop = || -> bool {
                        // SAFETY: walking the uses of a value of this module
                        unsafe {
                            let mut u = llc::LLVMGetFirstUse(list);
                            while !u.is_null() {
                                let user = llc::LLVMGetUser(u);
                                u = llc::LLVMGetNextUse(u);
                                if user == i.as_value_ref() || llc::LLVMIsAInstruction(user).is_null() {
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
                        found.push((i, uses));
                    }
                }
            }
            let b = self.ctx.create_builder();
            for (i, uses) in found {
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
                // the list itself, where the address is known (a header
                // stored after the loop, a release, a failed read's
                // report): the address less 32. Else the list and its
                // address were both live through the loop, a register more
                // each, and x86 spilled in the loop (`radix`'s placing
                // reloaded its shift from the stack each step, `lru` +7%,
                // `pip` +10% instructions on one core).
                let Some(ib) = i.get_parent() else { continue };
                let d = at[&(ib.as_mut_ptr() as usize)];
                let dom = dominated(&succ, d);
                let list = operand_value(i, 0);
                // (the list, or an address at a fixed distance from it made
                // before `d`, as its header's length: (value, its distance
                // from the elements' address))
                let mut todo = vec![(list, -(DATA as i64))];
                // SAFETY: walking and changing the uses of values of this
                // module; each new address made where its use is, which the
                // address `q` reaches
                unsafe {
                    while let Some((v, off)) = todo.pop() {
                        let mut users = vec![];
                        let mut u = llc::LLVMGetFirstUse(v);
                        while !u.is_null() {
                            let user = llc::LLVMGetUser(u);
                            if user != i.as_value_ref() && !llc::LLVMIsAInstruction(user).is_null() && !users.contains(&user) {
                                users.push(user);
                            }
                            u = llc::LLVMGetNextUse(u);
                        }
                        for user in users {
                            let ui = InstructionValue::new(user);
                            let phi = ui.get_opcode() == InstructionOpcode::Phi;
                            for k in 0..ui.get_num_operands() {
                                if llc::LLVMGetOperand(user, k) != v {
                                    continue;
                                }
                                let site = if phi { llc::LLVMGetIncomingBlock(user, k) } else { llc::LLVMGetInstructionParent(user) };
                                let Some(&s) = at.get(&(site as usize)) else { continue };
                                if !dom[s] {
                                    // (an address at a fixed distance, made
                                    // before: its own uses)
                                    if !phi && k == 0 && ui.get_opcode() == InstructionOpcode::GetElementPtr && ui.get_num_operands() == 2 && llc::LLVMGetGEPSourceElementType(user) == inkwell::types::AsTypeRef::as_type_ref(&i8t) {
                                        if let Some(c) = ui.get_operand(1).and_then(|o| o.value()).filter(|x| x.is_int_value()).and_then(|x| x.into_int_value().get_sign_extended_constant()) {
                                            todo.push((user, off + c));
                                        }
                                    }
                                    continue;
                                }
                                if phi {
                                    let Some(t) = BasicBlock::new(site).and_then(|sb| sb.get_terminator()) else { continue };
                                    b.position_before(&t);
                                } else {
                                    b.position_before(&ui);
                                }
                                let back = self.ctx.i64_type().const_int(off as u64, true);
                                let at_list = b.build_gep(i8t, q.into_pointer_value(), &[back], "list").s()?;
                                llc::LLVMSetOperand(user, k, at_list.as_value_ref());
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The blocks `d` dominates, itself left out (every way from the entry,
/// block 0, to them passes through `d`), by the successors of each block.
fn dominated(succ: &[Vec<usize>], d: usize) -> Vec<bool> {
    let reach = |avoid: Option<usize>| {
        let mut seen = vec![false; succ.len()];
        if avoid == Some(0) {
            return seen;
        }
        seen[0] = true;
        let mut todo = vec![0];
        while let Some(x) = todo.pop() {
            for &y in &succ[x] {
                if Some(y) != avoid && !seen[y] {
                    seen[y] = true;
                    todo.push(y);
                }
            }
        }
        seen
    };
    let (all, without) = (reach(None), reach(Some(d)));
    (0..succ.len()).map(|x| x != d && all[x] && !without[x]).collect()
}

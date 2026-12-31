//! A kernel's loop tests the loop does not change, taken as one.
//!
//! `cell(grid, r + 1, c)` in `life`'s loop over `c` asks, for every
//! element, whether row `r + 1` is inside the grid and holds numbers: the
//! answer is the same each time. LLVM makes a copy of the loop for each
//! answer of such a test while the loop is small enough to copy; with
//! eight neighbours it stopped before the last, and the copy where every
//! row is there kept tests inside, so it was not vectorised (Zen 4 and 5,
//! where the loop is eight numbers wide).
//!
//! Here the tests a kernel's own loop makes on values from outside it, two
//! or more, are put together before the loop, `checks`: whether each goes
//! the way that does not stop the program (the first way, of two that do
//! not). The loop is copied once; the copy, run when `checks` holds, has
//! each test answered, and LLVM's passes, run after, take them out.

use super::*;
use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMBasicBlockRef, LLVMValueRef};
use inkwell::values::{AsValueRef, BasicValue, InstructionOpcode, InstructionValue};

fn id(b: BasicBlock<'_>) -> usize {
    b.as_mut_ptr() as usize
}

fn succs<'c>(t: InstructionValue<'c>) -> Vec<BasicBlock<'c>> {
    // SAFETY: a terminator of this module
    let n = unsafe { llc::LLVMGetNumSuccessors(t.as_value_ref()) };
    (0..n).filter_map(|k| unsafe { BasicBlock::new(llc::LLVMGetSuccessor(t.as_value_ref(), k)) }).collect()
}

/// Whether `b` goes on to stop the program: it, or the few blocks it
/// leads to alone, ends in `unreachable`.
fn cold(mut b: BasicBlock<'_>) -> bool {
    for _ in 0..4 {
        let Some(t) = b.get_terminator() else { return false };
        match t.get_opcode() {
            InstructionOpcode::Unreachable => return true,
            InstructionOpcode::UncondBr => match succs(t).first() {
                Some(&s) => b = s,
                None => return false,
            },
            _ => return false,
        }
    }
    false
}

/// The way a two-way branch expects to go, by its weights (`!prof`): an
/// index's fast path is expected (`llvm.expect`), and LLVM keeps the
/// weights when it turns a test around (`50000 < len`, `len` known over
/// 49,999, became `len == 50000` with its ways swapped: the first way was
/// then the exact check, and `bellman`'s copy never ran). None: no
/// weights, or even.
fn expected_way(t: InstructionValue<'_>) -> Option<usize> {
    // SAFETY: a branch of this module; its metadata read, not changed
    unsafe {
        let v = t.as_value_ref();
        let ctx = llc::LLVMGetTypeContext(llc::LLVMTypeOf(v));
        let kind = llc::LLVMGetMDKindIDInContext(ctx, c"prof".as_ptr(), 4);
        let md = llc::LLVMGetMetadata(v, kind);
        if md.is_null() {
            return None;
        }
        // each operand read by its index (`branch_weights`, an optional
        // `expected`, then the weights as integers); the names are not
        // integers and are left out
        let n = llc::LLVMGetMDNodeNumOperands(md);
        let mut w: Vec<u64> = Vec::with_capacity(n as usize);
        for i in 0..n {
            let o = llc::LLVMGetOperand(md, i);
            if !o.is_null() && !llc::LLVMIsAConstantInt(o).is_null() {
                w.push(llc::LLVMConstIntGetZExtValue(o));
            }
        }
        match w[..] {
            [a, b] if a > b => Some(0),
            [a, b] if b > a => Some(1),
            _ => None,
        }
    }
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
    /// `f`'s own loops (headers `body`, `row`, `col`) testing values from
    /// outside them `least` times or more: each copied once, the copy, with
    /// every such test answered, run when all of them hold. Whether any was.
    pub(crate) fn merge_checks(&self, f: FunctionValue<'ctx>, least: usize) -> R<bool> {
        let b = self.ctx.create_builder();
        let lo = f.get_nth_param(1);
        let starts_at_lo = |h: BasicBlock<'ctx>| {
            insts(h).into_iter().take_while(|i| i.get_opcode() == InstructionOpcode::Phi).any(|i| {
                // (`lo` itself, or frozen)
                let is_lo = |v: inkwell::values::BasicValueEnum<'ctx>| {
                    Some(v) == lo || v.as_instruction_value().is_some_and(|x| x.get_opcode() == InstructionOpcode::Freeze && x.get_operand(0).and_then(|o| o.value()) == lo)
                };
                inkwell::values::PhiValue::try_from(i).is_ok_and(|p| p.get_incomings().any(|(v, _)| is_lo(v)))
            })
        };
        let mut any = false;
        let mut done: HashSet<usize> = HashSet::new();
        // (one loop at a time, the blocks read again after each: a copy
        // changes the loops around it)
        loop {
            let blocks = f.get_basic_blocks();
            let at: HashMap<usize, usize> = blocks.iter().enumerate().map(|(i, b)| (id(*b), i)).collect();
            let mut preds: HashMap<usize, Vec<BasicBlock<'ctx>>> = HashMap::new();
            for b in &blocks {
                if let Some(t) = b.get_terminator() {
                    for s in succs(t) {
                        preds.entry(id(s)).or_default().push(*b);
                    }
                }
            }
            // (a loop's header and the block branching back to it)
            let mut next = None;
            'find: for (i, b) in blocks.iter().enumerate() {
                let Some(t) = b.get_terminator() else { continue };
                for h in succs(t) {
                    let n = h.get_name().to_bytes();
                    // (or a header LLVM merged into a block of the body, as
                    // `div_done7.i`: its phi starts at the kernel's `lo`)
                    let own = n.split(|&c| c == b'.').next().is_some_and(|n| matches!(n, b"body" | b"col" | b"row")) || starts_at_lo(h);
                    let phi = h.get_first_instruction().is_some_and(|i| i.get_opcode() == InstructionOpcode::Phi);
                    let side = n.ends_with(b"preloop") || n.ends_with(b"postloop") || n.windows(5).any(|w| w == b".fast");
                    if own && phi && !side && !done.contains(&id(h)) && at.get(&id(h)).is_some_and(|&j| j <= i) {
                        next = Some((h, *b));
                        break 'find;
                    }
                }
            }
            let Some((h, latch)) = next else { break };
            done.insert(id(h));
            let mut inside: HashSet<usize> = HashSet::from([id(h)]);
            let mut stack = vec![latch];
            while let Some(x) = stack.pop() {
                if inside.insert(id(x)) {
                    stack.extend(preds.get(&id(x)).into_iter().flatten().copied());
                }
            }
            let outside: Vec<_> = preds.get(&id(h)).into_iter().flatten().filter(|p| !inside.contains(&id(**p))).copied().collect();
            let [mut pre] = outside[..] else { continue };
            let Some(mut pre_t) = pre.get_terminator() else { continue };
            if !matches!(pre_t.get_opcode(), InstructionOpcode::UncondBr | InstructionOpcode::CondBr) || succs(pre_t).iter().all(|s| *s == h) && pre_t.get_opcode() == InstructionOpcode::CondBr {
                continue;
            }
            let body: Vec<BasicBlock<'ctx>> = blocks.iter().filter(|x| inside.contains(&id(**x))).copied().collect();
            // the tests: (branch, test, the way that goes on)
            let mut tests = vec![];
            for x in &body {
                let Some(t) = x.get_terminator() else { continue };
                if t.get_opcode() != InstructionOpcode::CondBr || t.get_num_operands() != 3 {
                    continue;
                }
                let Some(c) = t.get_operand(0).and_then(|o| o.value()) else { continue };
                let from_outside = match c.as_instruction_value() {
                    Some(ci) => ci.get_parent().is_some_and(|p| !inside.contains(&id(p))),
                    // SAFETY: a value of this module
                    None => unsafe { !llc::LLVMIsAArgument(c.as_value_ref()).is_null() },
                };
                let ss = succs(t);
                if !from_outside || ss.len() != 2 || ss[0] == ss[1] {
                    continue;
                }
                let way = match (cold(ss[0]), cold(ss[1])) {
                    (false, true) => 0,
                    (true, false) => 1,
                    // (both go on: the way the branch expects, else the
                    // first)
                    (false, false) => expected_way(t).unwrap_or(0),
                    (true, true) => continue,
                };
                tests.push((t, c.into_int_value(), way));
            }
            if tests.len() < least.max(1) {
                continue;
            }
            // (what the loop makes is used after it only by the phis of the
            // blocks it leaves to: else it is left as it is)
            let mut exits: Vec<BasicBlock<'ctx>> = vec![];
            for x in &body {
                for s in x.get_terminator().map(succs).unwrap_or_default() {
                    if !inside.contains(&id(s)) && !exits.contains(&s) {
                        exits.push(s);
                    }
                }
            }
            let exit_ids: HashSet<usize> = exits.iter().map(|e| id(*e)).collect();
            let mut closed = true;
            // (a use after the loop, in a block it leaves to, of what the
            // loop makes: given a phi there, which the copy adds to; a use
            // further on: the loop left as it is)
            let mut fixes: Vec<(LLVMValueRef, LLVMValueRef, u32, LLVMBasicBlockRef)> = vec![];
            for x in &body {
                for i in insts(*x) {
                    let v = i.as_value_ref();
                    // SAFETY: an instruction of this module, its users walked
                    unsafe {
                        let mut users = vec![];
                        let mut u = llc::LLVMGetFirstUse(v);
                        while !u.is_null() {
                            let user = llc::LLVMGetUser(u);
                            if !users.contains(&user) {
                                users.push(user);
                            }
                            u = llc::LLVMGetNextUse(u);
                        }
                        for user in users {
                            let phi = !llc::LLVMIsAPHINode(user).is_null();
                            for k in 0..llc::LLVMGetNumOperands(user) as u32 {
                                if llc::LLVMGetOperand(user, k) != v {
                                    continue;
                                }
                                let ub = if phi { llc::LLVMGetIncomingBlock(user, k) } else { llc::LLVMGetInstructionParent(user) };
                                if ub.is_null() || inside.contains(&(ub as usize)) {
                                    continue;
                                }
                                let from_loop = preds.get(&(ub as usize)).is_some_and(|ps| ps.iter().all(|p| inside.contains(&id(*p))));
                                if !exit_ids.contains(&(ub as usize)) || !from_loop {
                                    closed = false;
                                }
                                fixes.push((v, user, k, ub));
                            }
                        }
                    }
                }
            }
            if !closed {
                continue;
            }
            let mut lcssa: HashMap<(usize, usize), LLVMValueRef> = HashMap::new();
            for (v, user, k, ub) in fixes {
                // SAFETY: values and blocks of this function; the phi made
                // first in a block whose every way in is from the loop
                unsafe {
                    let p = *lcssa.entry((v as usize, ub as usize)).or_insert_with(|| {
                        let first = llc::LLVMGetFirstInstruction(ub);
                        llc::LLVMPositionBuilderBefore(b.as_mut_ptr(), first);
                        let p = llc::LLVMBuildPhi(b.as_mut_ptr(), llc::LLVMTypeOf(v), c"".as_ptr());
                        for pb in preds.get(&(ub as usize)).into_iter().flatten() {
                            let mut vv = v;
                            let mut bb = pb.as_mut_ptr();
                            llc::LLVMAddIncoming(p, &mut vv, &mut bb, 1);
                        }
                        p
                    });
                    llc::LLVMSetOperand(user, k, p);
                }
            }
            // (a block of its own before the loop, where the way in is one
            // of two)
            if pre_t.get_opcode() == InstructionOpcode::CondBr {
                let nb = self.ctx.insert_basic_block_after(pre, "guard");
                b.position_at_end(nb);
                let br = b.build_unconditional_branch(h).s()?;
                for k in 0..2 {
                    // SAFETY: a conditional branch of this function
                    unsafe {
                        if llc::LLVMGetSuccessor(pre_t.as_value_ref(), k) == h.as_mut_ptr() {
                            llc::LLVMSetSuccessor(pre_t.as_value_ref(), k, nb.as_mut_ptr());
                        }
                    }
                }
                for i in insts(h) {
                    if i.get_opcode() != InstructionOpcode::Phi {
                        break;
                    }
                    let old = i.as_value_ref();
                    // SAFETY: a phi of this function, made again with `nb`
                    // in place of `pre`
                    unsafe {
                        b.position_before(&i);
                        let p = llc::LLVMBuildPhi(b.as_mut_ptr(), llc::LLVMTypeOf(old), c"".as_ptr());
                        for k in 0..llc::LLVMCountIncoming(old) {
                            let mut v = llc::LLVMGetIncomingValue(old, k);
                            let ob = llc::LLVMGetIncomingBlock(old, k);
                            let mut nbk = if ob == pre.as_mut_ptr() { nb.as_mut_ptr() } else { ob };
                            llc::LLVMAddIncoming(p, &mut v, &mut nbk, 1);
                        }
                        llc::LLVMReplaceAllUsesWith(old, p);
                        llc::LLVMInstructionEraseFromParent(old);
                    }
                }
                pre = nb;
                pre_t = br;
            }

            // checks, before the loop
            b.position_before(&pre_t);
            let mut all: Option<IntValue<'ctx>> = None;
            for (_, c, way) in &tests {
                let goes = if *way == 0 { *c } else { b.build_not(*c, "").s()? };
                all = Some(match all {
                    Some(a) => b.build_and(a, goes, "").s()?,
                    None => goes,
                });
            }
            let name = std::ffi::CString::new("checks").s()?;
            // SAFETY: the builder is placed in this function, the value an i1 of it
            let all = unsafe { IntValue::new(llc::LLVMBuildFreeze(b.as_mut_ptr(), all.unwrap().as_value_ref(), name.as_ptr())) };

            // the copy: blocks, then instructions, then what they refer to
            let mut map: HashMap<usize, LLVMValueRef> = HashMap::new();
            let mut bmap: HashMap<usize, LLVMBasicBlockRef> = HashMap::new();
            let last = *body.last().unwrap();
            let mut after = last;
            for x in &body {
                let name = format!("{}.fast", x.get_name().to_string_lossy());
                let nb = self.ctx.insert_basic_block_after(after, &name);
                after = nb;
                bmap.insert(id(*x), nb.as_mut_ptr());
                // SAFETY: a block of this function
                map.insert(unsafe { llc::LLVMBasicBlockAsValue(x.as_mut_ptr()) } as usize, unsafe { llc::LLVMBasicBlockAsValue(nb.as_mut_ptr()) });
            }
            let mut phis = vec![];
            let mut copies = vec![];
            for x in &body {
                // SAFETY: the block just made for x
                let nb = unsafe { BasicBlock::new(bmap[&id(*x)]).unwrap() };
                b.position_at_end(nb);
                for i in insts(*x) {
                    let v = i.as_value_ref();
                    // SAFETY: an instruction of this function, copied into it
                    let c = unsafe {
                        if i.get_opcode() == InstructionOpcode::Phi {
                            let p = llc::LLVMBuildPhi(b.as_mut_ptr(), llc::LLVMTypeOf(v), c"".as_ptr());
                            phis.push((v, p));
                            p
                        } else {
                            let c = llc::LLVMInstructionClone(v);
                            llc::LLVMInsertIntoBuilder(b.as_mut_ptr(), c);
                            copies.push(c);
                            c
                        }
                    };
                    map.insert(v as usize, c);
                }
            }
            let remap = |v: LLVMValueRef| -> LLVMValueRef { map.get(&(v as usize)).copied().unwrap_or(v) };
            for &c in &copies {
                // SAFETY: an instruction just made, its operands values of this function
                unsafe {
                    for k in 0..llc::LLVMGetNumOperands(c) {
                        let o = llc::LLVMGetOperand(c, k as u32);
                        let n = remap(o);
                        if n != o {
                            llc::LLVMSetOperand(c, k as u32, n);
                        }
                    }
                }
            }
            for &(old, p) in &phis {
                // SAFETY: a phi of this function and its copy
                unsafe {
                    for k in 0..llc::LLVMCountIncoming(old) {
                        let mut v = remap(llc::LLVMGetIncomingValue(old, k));
                        let ob = llc::LLVMGetIncomingBlock(old, k);
                        let mut nb = bmap.get(&(ob as usize)).copied().unwrap_or(ob);
                        llc::LLVMAddIncoming(p, &mut v, &mut nb, 1);
                    }
                }
            }
            // the blocks left to: reached from the copy too
            for e in &exits {
                for i in insts(*e) {
                    if i.get_opcode() != InstructionOpcode::Phi {
                        break;
                    }
                    let p = i.as_value_ref();
                    // SAFETY: a phi of this function
                    unsafe {
                        for k in 0..llc::LLVMCountIncoming(p) {
                            let ob = llc::LLVMGetIncomingBlock(p, k);
                            if let Some(&nb) = bmap.get(&(ob as usize)) {
                                let mut v = remap(llc::LLVMGetIncomingValue(p, k));
                                let mut nb = nb;
                                llc::LLVMAddIncoming(p, &mut v, &mut nb, 1);
                            }
                        }
                    }
                }
            }
            // the copy's tests answered
            for (t, _, way) in &tests {
                let c = map[&(t.as_value_ref() as usize)];
                let k = self.ctx.bool_type().const_int(u64::from(*way == 0), false);
                // SAFETY: the copy of a conditional branch
                unsafe { llc::LLVMSetCondition(c, k.as_value_ref()) };
            }
            // and run when checks holds
            pre_t.erase_from_basic_block();
            b.position_at_end(pre);
            // SAFETY: the copy of the header
            let fast = unsafe { BasicBlock::new(bmap[&id(h)]).unwrap() };
            b.build_conditional_branch(all, fast, h).s()?;
            any = true;
        }
        Ok(any)
    }
}

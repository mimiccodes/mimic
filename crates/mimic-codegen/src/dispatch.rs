//! Threaded dispatch: an interpreter's loop, a `match` (or a chain of
//! `if`s, which LLVM makes a `switch`) on the operation it reads next, given
//! one dispatch for each of its arms.
//!
//! Optimised, such a loop is one `switch` that every arm comes back to,
//! through the block merging the arms' states and the loop's test: one
//! indirect branch (or one tree of compares) for every operation of the
//! program interpreted, which the processor predicts from that branch's own
//! history only, and whose place decides the loop's speed (`brainf` moved
//! −19% to +38% on x86 when code before it changed, with the same
//! instructions). Here the blocks from the merge to the `switch` (the
//! merge, the loop's test, the read of the next operation) are copied to
//! the end of each arm, as C interpreters do by hand with a computed `goto`:
//! each arm then reads and dispatches the next operation itself, its branch
//! predicted from what follows that operation, and each arm keeps its own
//! state in registers (the merge's phis are gone from the loop).
//!
//! Done on the optimised LLVM code, before machine code is made: copying
//! blocks is tail duplication, with the values the copied blocks define
//! that are used after them given phis where copies meet (SSA rebuilt as
//! Braun et al. do it). First, what the blocks compute that only some arms
//! use is moved into those arms (`vm`'s stack read whole for its `halt`).
//! Each copy of the `switch` then jumps through a table of the arms
//! (`indirectbr`), and each arm, with its copy a loop, asks to start a
//! 64-byte line (`llvm.loop.align`): the dispatch's code then lies the same
//! way in its lines whatever comes before it in the function, so its speed
//! no longer moves with unrelated code (aligning every loop instead cost
//! `fib` 20%, #543: the padding before a loop entered at every call runs
//! each time; an arm is only ever jumped to).
//!
//! Bounded: blocks of at most `CHAIN` instructions, at most `BUDGET`
//! instructions copied in a function. `MIMIC_DISPATCH=0`: not, as before,
//! to compare (`unaligned`: threaded, the arms not aligned; `show`: the
//! functions threaded named as they are compiled).

use inkwell::llvm_sys::LLVMOpcode;
use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMBasicBlockRef, LLVMBuilderRef, LLVMValueRef};
use std::collections::{HashMap, HashSet};

type B = LLVMBasicBlockRef;
type V = LLVMValueRef;

/// The most instructions (not counting phis) of the blocks copied to one arm.
const CHAIN: usize = 96;
/// The most instructions copied in one function.
const BUDGET: usize = 4000;
/// The fewest blocks a `switch` goes to to be taken for a dispatch.
const ARMS: usize = 4;

/// Whether each arm of a threaded dispatch starts a 64-byte line
/// (`MIMIC_DISPATCH=unaligned`: not, to compare).
fn aligned() -> bool {
    std::env::var("MIMIC_DISPATCH").as_deref() != Ok("unaligned")
}

/// A loop's identity asking its first block to start at a boundary of
/// `bytes` (`!{!self, !{!"llvm.loop.align", i32 bytes}}`).
pub(crate) unsafe fn loop_align(ctx: inkwell::llvm_sys::prelude::LLVMContextRef, bytes: u64) -> inkwell::llvm_sys::prelude::LLVMMetadataRef {
    unsafe {
        let name = llc::LLVMMDStringInContext2(ctx, c"llvm.loop.align".as_ptr(), 15);
        let n = llc::LLVMValueAsMetadata(llc::LLVMConstInt(llc::LLVMInt32TypeInContext(ctx), bytes, 0));
        let mut pair = [name, n];
        let align = llc::LLVMMDNodeInContext2(ctx, pair.as_mut_ptr(), 2);
        let tmp = inkwell::llvm_sys::debuginfo::LLVMTemporaryMDNode(ctx, std::ptr::null_mut(), 0);
        let mut ops = [tmp, align];
        let id = llc::LLVMMDNodeInContext2(ctx, ops.as_mut_ptr(), 2);
        inkwell::llvm_sys::debuginfo::LLVMMetadataReplaceAllUsesWith(tmp, id);
        id
    }
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_DISPATCH").as_deref() != Ok("0"))
}

pub(crate) unsafe fn blocks(f: V) -> Vec<B> {
    let mut out = Vec::new();
    let mut b = unsafe { llc::LLVMGetFirstBasicBlock(f) };
    while !b.is_null() {
        out.push(b);
        b = unsafe { llc::LLVMGetNextBasicBlock(b) };
    }
    out
}

pub(crate) unsafe fn insts(b: B) -> Vec<V> {
    let mut out = Vec::new();
    let mut i = unsafe { llc::LLVMGetFirstInstruction(b) };
    while !i.is_null() {
        out.push(i);
        i = unsafe { llc::LLVMGetNextInstruction(i) };
    }
    out
}

pub(crate) unsafe fn succs(b: B) -> Vec<B> {
    unsafe {
        let t = llc::LLVMGetBasicBlockTerminator(b);
        if t.is_null() {
            return Vec::new();
        }
        (0..llc::LLVMGetNumSuccessors(t)).map(|k| llc::LLVMGetSuccessor(t, k)).collect()
    }
}

unsafe fn op(i: V) -> LLVMOpcode {
    unsafe { llc::LLVMGetInstructionOpcode(i) }
}

pub(crate) unsafe fn is_phi(i: V) -> bool {
    unsafe { op(i) == LLVMOpcode::LLVMPHI }
}

/// Each block's predecessors, once for each edge.
pub(crate) unsafe fn preds(f: V) -> HashMap<B, Vec<B>> {
    let mut out: HashMap<B, Vec<B>> = HashMap::new();
    for b in unsafe { blocks(f) } {
        out.entry(b).or_default();
        for s in unsafe { succs(b) } {
            out.entry(s).or_default().push(b);
        }
    }
    out
}

fn distinct(v: &[B]) -> Vec<B> {
    let mut out: Vec<B> = Vec::new();
    for b in v {
        if !out.contains(b) {
            out.push(*b);
        }
    }
    out
}

/// Whether `to` is reached from `from` (by one edge or more).
unsafe fn reaches(from: B, to: B) -> bool {
    let mut seen = HashSet::new();
    let mut todo = unsafe { succs(from) };
    while let Some(b) = todo.pop() {
        if b == to {
            return true;
        }
        if seen.insert(b) {
            todo.extend(unsafe { succs(b) });
        }
    }
    false
}

/// Whether `v` comes from reading memory at an index known only when
/// running (`code[pc]`, or a field of what `code[pc]` holds: a union's
/// variant): the next operation of an interpreter. A `switch` on a length
/// or a count (copying 1 to 4 bytes) is left as it is: its arms are short
/// and one of them hot, which one compare predicts better than a table.
unsafe fn read_at(v: V, depth: u32) -> bool {
    use LLVMOpcode::*;
    unsafe {
        if depth == 0 || llc::LLVMIsAInstruction(v).is_null() {
            return false;
        }
        match op(v) {
            LLVMLoad => {
                let p = llc::LLVMGetOperand(v, 0);
                if llc::LLVMIsAInstruction(p).is_null() || op(p) != LLVMGetElementPtr {
                    return false;
                }
                (1..llc::LLVMGetNumOperands(p)).any(|k| llc::LLVMIsAConstant(llc::LLVMGetOperand(p, k as u32)).is_null()) || read_at(llc::LLVMGetOperand(p, 0), depth - 1)
            }
            LLVMTrunc | LLVMZExt | LLVMSExt | LLVMAnd | LLVMOr | LLVMXor | LLVMAdd | LLVMSub | LLVMLShr | LLVMAShr | LLVMShl | LLVMFreeze => (0..llc::LLVMGetNumOperands(v)).any(|k| read_at(llc::LLVMGetOperand(v, k as u32), depth - 1)),
            _ => false,
        }
    }
}

/// The chain ending in `d`: back from it through blocks of one predecessor
/// that ends in a branch.
unsafe fn chain_to(d: B, pr: &HashMap<B, Vec<B>>) -> Vec<B> {
    let mut chain = vec![d];
    let mut cur = d;
    loop {
        let ps = &pr[&cur];
        if ps.len() != 1 {
            break;
        }
        let p = ps[0];
        let t = unsafe { llc::LLVMGetBasicBlockTerminator(p) };
        if t.is_null() || !matches!(unsafe { op(t) }, LLVMOpcode::LLVMUncondBr | LLVMOpcode::LLVMCondBr) || chain.contains(&p) {
            break;
        }
        chain.insert(0, p);
        cur = p;
    }
    chain
}

/// Whether `i` may be moved later (and copied): it computes a value from
/// its operands only, or reads memory without ordering.
unsafe fn movable(i: V) -> bool {
    use LLVMOpcode::*;
    unsafe {
        match op(i) {
            LLVMAdd | LLVMSub | LLVMMul | LLVMShl | LLVMLShr | LLVMAShr | LLVMAnd | LLVMOr | LLVMXor | LLVMFAdd | LLVMFSub | LLVMFMul | LLVMFNeg | LLVMICmp | LLVMFCmp | LLVMSelect | LLVMGetElementPtr | LLVMTrunc | LLVMZExt | LLVMSExt | LLVMFPToSI | LLVMFPToUI | LLVMSIToFP | LLVMUIToFP | LLVMFPTrunc | LLVMFPExt | LLVMPtrToInt | LLVMIntToPtr | LLVMBitCast | LLVMExtractValue | LLVMInsertValue | LLVMExtractElement | LLVMInsertElement | LLVMShuffleVector | LLVMFreeze => true,
            LLVMLoad => llc::LLVMGetVolatile(i) == 0 && llc::LLVMGetOrdering(i) == inkwell::llvm_sys::LLVMAtomicOrdering::LLVMAtomicOrderingNotAtomic,
            _ => false,
        }
    }
}

/// Whether `i` may write memory (a store, a call other than of a few
/// intrinsics computing on numbers).
unsafe fn writes(i: V) -> bool {
    use LLVMOpcode::*;
    unsafe {
        match op(i) {
            LLVMStore | LLVMAtomicRMW | LLVMAtomicCmpXchg | LLVMFence | LLVMVAArg => true,
            LLVMCall | LLVMInvoke | LLVMCallBr => {
                let g = llc::LLVMGetCalledValue(i);
                if g.is_null() || llc::LLVMIsAFunction(g).is_null() {
                    return true;
                }
                let mut n = 0usize;
                let name = std::slice::from_raw_parts(llc::LLVMGetValueName2(g, &mut n) as *const u8, n);
                !["llvm.umin.", "llvm.umax.", "llvm.smin.", "llvm.smax.", "llvm.abs.", "llvm.ctpop.", "llvm.ctlz.", "llvm.cttz.", "llvm.fshl.", "llvm.fshr.", "llvm.assume", "llvm.expect."].iter().any(|p| name.starts_with(p.as_bytes()))
            }
            _ => false,
        }
    }
}

/// The values of the chain only the arms use moved into them (a copy in
/// each arm using one): copied to every arm with the rest of the chain,
/// they would be made on every pass and carried to the arms in registers
/// (`vm`'s whole stack of 16 numbers, which only its `halt` reads, was
/// read again at every operation).
unsafe fn sink(f: V, chain: &[B], d: B, pr: &HashMap<B, Vec<B>>) -> bool {
    unsafe {
        let idom = &idoms(f, pr);
        let mut changed = false;
        let arms: HashSet<B> = distinct(&succs(d)).into_iter().filter(|a| distinct(&pr[a]) == [d]).collect();
        let all: Vec<V> = chain.iter().flat_map(|&b| insts(b)).collect();
        // whether something after each instruction may write memory
        let mut later = vec![false; all.len()];
        let mut any = false;
        for k in (0..all.len()).rev() {
            later[k] = any;
            any |= writes(all[k]);
        }
        for k in (0..all.len()).rev() {
            let i = all[k];
            if !movable(i) || (op(i) == LLVMOpcode::LLVMLoad && later[k]) {
                continue;
            }
            let mut users = Vec::new();
            let mut u = llc::LLVMGetFirstUse(i);
            while !u.is_null() {
                users.push(llc::LLVMGetUser(u));
                u = llc::LLVMGetNextUse(u);
            }
            // each use (a phi's: at the end of the block it comes from) in
            // the blocks one arm dominates: the arm it goes to
            let mut uses: Vec<(V, u32, B)> = Vec::new();
            let mut ok = !users.is_empty();
            for &u in &users {
                for j in 0..llc::LLVMGetNumOperands(u) as u32 {
                    if llc::LLVMGetOperand(u, j) != i {
                        continue;
                    }
                    let at = if is_phi(u) { llc::LLVMGetIncomingBlock(u, j) } else { llc::LLVMGetInstructionParent(u) };
                    match arm_of(at, d, &arms, idom) {
                        Some(a) => uses.push((u, j, a)),
                        None => ok = false,
                    }
                }
            }
            if !ok || uses.is_empty() {
                continue;
            }
            let mut to: Vec<B> = uses.iter().map(|u| u.2).collect();
            to.sort();
            to.dedup();
            for t in to {
                let c = llc::LLVMInstructionClone(i);
                let at = insts(t).into_iter().find(|&j| !is_phi(j)).unwrap_or(std::ptr::null_mut());
                let b = llc::LLVMCreateBuilderInContext(llc::LLVMGetTypeContext(llc::LLVMTypeOf(i)));
                llc::LLVMPositionBuilderBefore(b, at);
                llc::LLVMInsertIntoBuilderWithName(b, c, c"".as_ptr());
                llc::LLVMDisposeBuilder(b);
                for &(u, j, _) in uses.iter().filter(|u| u.2 == t) {
                    llc::LLVMSetOperand(u, j, c);
                }
            }
            llc::LLVMInstructionEraseFromParent(i);
            changed = true;
        }
        changed
    }
}

/// The arm (a block `d` alone goes to) dominating `b`, if one does.
fn arm_of(b: B, d: B, arms: &HashSet<B>, idom: &HashMap<B, B>) -> Option<B> {
    let mut cur = b;
    for _ in 0..idom.len() + 1 {
        if arms.contains(&cur) {
            return Some(cur);
        }
        let up = *idom.get(&cur)?;
        if up == cur || cur == d {
            return None;
        }
        cur = up;
    }
    None
}

/// Each reachable block's immediate dominator (the entry its own), as
/// Cooper, Harvey and Kennedy compute it.
pub(crate) unsafe fn idoms(f: V, pr: &HashMap<B, Vec<B>>) -> HashMap<B, B> {
    unsafe {
        let Some(&entry) = blocks(f).first() else { return HashMap::new() };
        // reverse post-order
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut stack = vec![(entry, succs(entry), 0usize)];
        seen.insert(entry);
        while let Some((b, ss, k)) = stack.last_mut() {
            if *k == ss.len() {
                order.push(*b);
                stack.pop();
                continue;
            }
            let n = ss[*k];
            *k += 1;
            if seen.insert(n) {
                stack.push((n, succs(n), 0));
            }
        }
        order.reverse();
        let num: HashMap<B, usize> = order.iter().enumerate().map(|(k, &b)| (b, k)).collect();
        let mut idom: HashMap<B, B> = HashMap::new();
        idom.insert(entry, entry);
        let mut again = true;
        while again {
            again = false;
            for &b in order.iter().skip(1) {
                let mut new: Option<B> = None;
                for &p in &pr[&b] {
                    if !idom.contains_key(&p) {
                        continue;
                    }
                    new = Some(match new {
                        None => p,
                        Some(mut a) => {
                            let mut c = p;
                            while a != c {
                                while num[&a] > num[&c] {
                                    a = idom[&a];
                                }
                                while num[&c] > num[&a] {
                                    c = idom[&c];
                                }
                            }
                            a
                        }
                    });
                }
                if let Some(n) = new
                    && idom.get(&b) != Some(&n)
                {
                    idom.insert(b, n);
                    again = true;
                }
            }
        }
        idom
    }
}

/// One copy of the chain: its blocks in order, and what each value of the
/// original is in it.
struct Copy {
    blocks: Vec<B>,
    vals: HashMap<V, V>,
}

/// Give each `switch` of `f` that dispatches in a loop a copy of itself at
/// the end of each arm. Whether it changed anything.
/// (`align`: whether the target takes blocks aligned inside a function;
/// not Windows on Arm, whose unwind tables need each function's length
/// when assembling, which padding inside it is not.)
pub(crate) fn thread(f: V, align: bool) -> bool {
    // SAFETY: `f` is a defined function of a live module; every block and
    // instruction handled is of it
    unsafe { thread_in(f, align) }
}

unsafe fn thread_in(f: V, align: bool) -> bool {
    unsafe {
        let cands: Vec<B> = blocks(f)
            .into_iter()
            .filter(|&b| {
                let t = llc::LLVMGetBasicBlockTerminator(b);
                !t.is_null() && op(t) == LLVMOpcode::LLVMSwitch && distinct(&succs(b)).len() >= ARMS && reaches(b, b) && read_at(llc::LLVMGetOperand(t, 0), 6)
            })
            .collect();
        if cands.is_empty() {
            return false;
        }
        let ctx = llc::LLVMGetTypeContext(llc::LLVMTypeOf(f));
        let builder = llc::LLVMCreateBuilderInContext(ctx);
        let mut budget = BUDGET;
        let mut changed = false;
        // the dispatches: the switches and their copies
        let mut family: HashSet<B> = cands.iter().copied().collect();
        for &d in &cands {
            let pr = preds(f);
            changed |= sink(f, &chain_to(d, &pr), d, &pr);
        }
        let mut todo = cands.clone();
        // the dispatches given copies: each then an indirect branch
        let mut threaded: Vec<B> = Vec::new();
        while let Some(d) = todo.pop() {
            let pr = preds(f);
            // the chain: back from the dispatch through blocks of one
            // predecessor that ends in a branch
            let chain = chain_to(d, &pr);
            let head = chain[0];
            let hp = distinct(&pr[&head]);
            if hp.len() < 2 || !reaches(d, head) {
                continue;
            }
            // kept on the original: a way in from outside the loop, else the
            // first arm; never copied into a dispatch (an arm doing nothing)
            let keep = hp.iter().copied().find(|&q| !family.contains(&q) && !reaches(d, q)).or_else(|| hp.iter().copied().find(|q| !family.contains(q)));
            let Some(keep) = keep else { continue };
            let arms: Vec<B> = hp.iter().copied().filter(|&q| q != keep && !family.contains(&q)).collect();
            if arms.is_empty() {
                continue;
            }
            let all: Vec<V> = chain.iter().flat_map(|&b| insts(b)).collect();
            let size = all.iter().filter(|&&i| !is_phi(i)).count();
            if size > CHAIN || size * arms.len() > budget {
                continue;
            }
            let defined: HashSet<V> = all.iter().copied().collect();
            // nothing copied that must stay one (a stack slot, an
            // exception's way)
            let plain = all.iter().all(|&i| {
                !matches!(op(i), LLVMOpcode::LLVMAlloca | LLVMOpcode::LLVMInvoke | LLVMOpcode::LLVMCallBr | LLVMOpcode::LLVMLandingPad | LLVMOpcode::LLVMCatchSwitch | LLVMOpcode::LLVMCatchPad | LLVMOpcode::LLVMCleanupPad)
            });
            if !plain {
                continue;
            }
            budget -= size * arms.len();
            changed = true;
            if !threaded.contains(&d) {
                threaded.push(d);
            }
            let at: HashMap<B, usize> = chain.iter().enumerate().map(|(k, &b)| (b, k)).collect();
            let def_at: HashMap<V, usize> = chain.iter().enumerate().flat_map(|(k, &b)| insts(b).into_iter().map(move |i| (i, k))).collect();
            let loop_md = llc::LLVMGetMDKindIDInContext(ctx, c"llvm.loop".as_ptr(), 9);
            let mut copies: Vec<Copy> = Vec::new();
            for &q in &arms {
                let nbs: Vec<B> = chain.iter().map(|_| llc::LLVMAppendBasicBlockInContext(ctx, f, c"dispatch".as_ptr())).collect();
                let mut prev = q;
                for &nb in &nbs {
                    llc::LLVMMoveBasicBlockAfter(nb, prev);
                    prev = nb;
                }
                let bmap: HashMap<B, B> = chain.iter().copied().zip(nbs.iter().copied()).collect();
                let mut vals: HashMap<V, V> = HashMap::new();
                for (k, &b) in chain.iter().enumerate() {
                    llc::LLVMPositionBuilderAtEnd(builder, nbs[k]);
                    for i in insts(b) {
                        if is_phi(i) {
                            // one way in: the value it brings
                            let from = if k == 0 { q } else { chain[k - 1] };
                            let n = llc::LLVMCountIncoming(i);
                            let v = (0..n).find(|&j| llc::LLVMGetIncomingBlock(i, j) == from).map(|j| llc::LLVMGetIncomingValue(i, j));
                            let v = v.unwrap_or_else(|| llc::LLVMGetPoison(llc::LLVMTypeOf(i)));
                            if k == 0 && defined.contains(&v) {
                                // (a value of the chain, around the loop: as
                                // the arm ends, which the phis made below
                                // give), one way in for each edge of the
                                // arm to the head: an arm ending in a
                                // `switch` several of whose cases come
                                // straight back (an inner `match`) comes in
                                // once per case
                                let p = llc::LLVMBuildPhi(builder, llc::LLVMTypeOf(i), c"".as_ptr());
                                for _ in 0..succs(q).iter().filter(|&&s| s == head).count().max(1) {
                                    let (mut v, mut qb) = (v, q);
                                    llc::LLVMAddIncoming(p, &mut v, &mut qb, 1);
                                }
                                vals.insert(i, p);
                                continue;
                            }
                            let v = vals.get(&v).copied().unwrap_or(v);
                            vals.insert(i, v);
                            continue;
                        }
                        let c = llc::LLVMInstructionClone(i);
                        llc::LLVMInsertIntoBuilderWithName(builder, c, c"".as_ptr());
                        for j in 0..llc::LLVMGetNumOperands(c) {
                            let o = llc::LLVMGetOperand(c, j as u32);
                            if let Some(&m) = vals.get(&o) {
                                llc::LLVMSetOperand(c, j as u32, m);
                            }
                        }
                        if llc::LLVMIsATerminatorInst(c).is_null() {
                            vals.insert(i, c);
                            continue;
                        }
                        llc::LLVMSetMetadata(c, loop_md, std::ptr::null_mut());
                        for j in 0..llc::LLVMGetNumSuccessors(c) {
                            let s = llc::LLVMGetSuccessor(c, j);
                            if let Some(&m) = bmap.get(&s)
                                && at[&s] == k + 1
                            {
                                llc::LLVMSetSuccessor(c, j, m);
                            }
                        }
                    }
                }
                // the arm goes to its own copy
                let t = llc::LLVMGetBasicBlockTerminator(q);
                for j in 0..llc::LLVMGetNumSuccessors(t) {
                    if llc::LLVMGetSuccessor(t, j) == head {
                        llc::LLVMSetSuccessor(t, j, nbs[0]);
                    }
                }
                // the blocks the copy leaves to: a phi's way from it, the
                // value of the original's way (made right below if the chain
                // defines it)
                for (k, &nb) in nbs.iter().enumerate() {
                    for s in distinct(&succs(nb)) {
                        if nbs.contains(&s) {
                            continue;
                        }
                        for p in insts(s).into_iter().take_while(|&i| is_phi(i)) {
                            let n = llc::LLVMCountIncoming(p);
                            for j in 0..n {
                                if llc::LLVMGetIncomingBlock(p, j) == chain[k] {
                                    let mut v = llc::LLVMGetIncomingValue(p, j);
                                    let mut bb = nb;
                                    llc::LLVMAddIncoming(p, &mut v, &mut bb, 1);
                                }
                            }
                        }
                    }
                }
                copies.push(Copy { blocks: nbs.clone(), vals });
                let last = *nbs.last().unwrap();
                family.insert(last);
                threaded.push(last);
                todo.push(last);
            }
            // the head's phis without the arms now going to their copies
            // (all made before any old one is erased: an address freed is
            // soon an address again, and the maps below are by address)
            let mut renamed: HashMap<V, V> = HashMap::new();
            let olds: Vec<V> = insts(head).into_iter().filter(|&i| is_phi(i)).collect();
            for &p in &olds {
                llc::LLVMPositionBuilderBefore(builder, p);
                let np = llc::LLVMBuildPhi(builder, llc::LLVMTypeOf(p), c"".as_ptr());
                for j in 0..llc::LLVMCountIncoming(p) {
                    let mut bb = llc::LLVMGetIncomingBlock(p, j);
                    if arms.contains(&bb) {
                        continue;
                    }
                    let mut v = llc::LLVMGetIncomingValue(p, j);
                    llc::LLVMAddIncoming(np, &mut v, &mut bb, 1);
                }
                renamed.insert(p, np);
            }
            for &p in &olds {
                llc::LLVMReplaceAllUsesWith(p, renamed[&p]);
            }
            let fresh = |v: V| renamed.get(&v).copied().unwrap_or(v);
            for c in copies.iter_mut() {
                c.vals = c.vals.iter().map(|(&k, &v)| (fresh(k), fresh(v))).collect();
            }
            let def_at: HashMap<V, usize> = def_at.into_iter().map(|(k, v)| (fresh(k), v)).collect();
            for &p in &olds {
                llc::LLVMInstructionEraseFromParent(p);
            }
            // the values the chain defines, used past it: a phi where
            // copies meet
            let pr = preds(f);
            let mut place: HashMap<B, (usize, usize)> = HashMap::new();
            for (k, &b) in chain.iter().enumerate() {
                place.insert(b, (0, k));
            }
            for (c, copy) in copies.iter().enumerate() {
                for (k, &b) in copy.blocks.iter().enumerate() {
                    place.insert(b, (c + 1, k));
                }
            }
            let vs: Vec<V> = chain.iter().flat_map(|&b| insts(b)).filter(|&i| llc::LLVMGetTypeKind(llc::LLVMTypeOf(i)) != inkwell::llvm_sys::LLVMTypeKind::LLVMVoidTypeKind).collect();
            for v in vs {
                let Some(&k) = def_at.get(&v) else { continue };
                let mut ssa = Ssa { v, def: k, copies: &copies, place: &place, preds: &pr, live: HashMap::new(), made: Vec::new(), builder };
                // (users first: the phis made below use it too)
                let mut users = Vec::new();
                let mut u = llc::LLVMGetFirstUse(v);
                while !u.is_null() {
                    let user = llc::LLVMGetUser(u);
                    if !users.contains(&user) {
                        users.push(user);
                    }
                    u = llc::LLVMGetNextUse(u);
                }
                for user in users {
                    let ub = llc::LLVMGetInstructionParent(user);
                    if is_phi(user) {
                        for j in 0..llc::LLVMCountIncoming(user) {
                            if llc::LLVMGetIncomingValue(user, j) != v {
                                continue;
                            }
                            let from = llc::LLVMGetIncomingBlock(user, j);
                            let w = ssa.at_end(from);
                            llc::LLVMSetOperand(user, j, w);
                        }
                    } else if !place.contains_key(&ub) {
                        let w = ssa.live_in(ub);
                        for j in 0..llc::LLVMGetNumOperands(user) {
                            if llc::LLVMGetOperand(user, j as u32) == v {
                                llc::LLVMSetOperand(user, j as u32, w);
                            }
                        }
                    }
                }
                ssa.tidy();
            }
            todo.push(d);
        }
        if changed && std::env::var("MIMIC_DISPATCH").as_deref() == Ok("show") {
            let mut n = 0usize;
            eprintln!("threaded dispatch: {} ({} copies)", String::from_utf8_lossy(std::slice::from_raw_parts(llc::LLVMGetValueName2(f, &mut n) as *const u8, n)), threaded.len());
        }
        let mut tables: Tables = HashMap::new();
        for d in threaded {
            indirect(f, d, builder, &mut tables, align);
        }
        llc::LLVMDisposeBuilder(builder);
        changed
    }
}

/// Rebuilding SSA for one value the chain defines (Braun et al.).
struct Ssa<'a> {
    v: V,
    def: usize,
    copies: &'a [Copy],
    place: &'a HashMap<B, (usize, usize)>,
    preds: &'a HashMap<B, Vec<B>>,
    live: HashMap<B, V>,
    made: Vec<V>,
    builder: LLVMBuilderRef,
}

impl Ssa<'_> {
    /// The value at the end of block `b`.
    unsafe fn at_end(&mut self, b: B) -> V {
        if let Some(&(c, k)) = self.place.get(&b)
            && k >= self.def
        {
            return if c == 0 { self.v } else { self.copies[c - 1].vals.get(&self.v).copied().unwrap_or(self.v) };
        }
        unsafe { self.live_in(b) }
    }

    /// The value where block `b` starts.
    unsafe fn live_in(&mut self, b: B) -> V {
        if let Some(&w) = self.live.get(&b) {
            return w;
        }
        unsafe {
            let ps = self.preds.get(&b).cloned().unwrap_or_default();
            let ty = llc::LLVMTypeOf(self.v);
            if ps.is_empty() {
                let w = llc::LLVMGetPoison(ty);
                self.live.insert(b, w);
                return w;
            }
            if distinct(&ps).len() == 1 {
                let w = self.at_end(ps[0]);
                self.live.insert(b, w);
                return w;
            }
            let first = llc::LLVMGetFirstInstruction(b);
            llc::LLVMPositionBuilderBefore(self.builder, first);
            let phi = llc::LLVMBuildPhi(self.builder, ty, c"".as_ptr());
            self.live.insert(b, phi);
            self.made.push(phi);
            for p in ps {
                let mut w = self.at_end(p);
                let mut pb = p;
                llc::LLVMAddIncoming(phi, &mut w, &mut pb, 1);
            }
            phi
        }
    }

    /// The phis made that choose one value only, replaced by it.
    unsafe fn tidy(&mut self) {
        loop {
            let mut again = false;
            let mut keep = Vec::new();
            for &p in &self.made {
                let mut same: Option<V> = None;
                let mut trivial = true;
                unsafe {
                    for j in 0..llc::LLVMCountIncoming(p) {
                        let w = llc::LLVMGetIncomingValue(p, j);
                        if w == p || Some(w) == same {
                            continue;
                        }
                        if same.is_some() {
                            trivial = false;
                            break;
                        }
                        same = Some(w);
                    }
                    if trivial && let Some(w) = same {
                        llc::LLVMReplaceAllUsesWith(p, w);
                        llc::LLVMInstructionEraseFromParent(p);
                        again = true;
                    } else {
                        keep.push(p);
                    }
                }
            }
            self.made = keep;
            if !again {
                break;
            }
        }
    }
}

/// The dispatch tables made in a function, by their cases, default, first
/// value and size.
type Tables = HashMap<(Vec<(i64, B)>, B, i64, i64), V>;

/// The name of the metadata giving the range of the numbers an element
/// read reads (its list's, elems.rs): `!{i64 lo, i64 hi + 1}`. Not LLVM's
/// `!range`, which its passes act on (made so for every element read,
/// `segments` ran 35% slower); only `umax` reads this one.
const RANGE_MD: &std::ffi::CStr = c"mim.elems";

/// Marks `load` (an element read) as reading a number in `lo ..= hi`, for
/// a dispatch on it (`umax`). Nothing for a range not from 0 or wider than
/// a table would be.
pub(crate) fn mark_range(load: V, (lo, hi): (i64, i64)) {
    unsafe {
        if load.is_null() || llc::LLVMIsALoadInst(load).is_null() || lo < 0 || hi >= 1 << 16 {
            return;
        }
        let ctx = llc::LLVMGetTypeContext(llc::LLVMTypeOf(load));
        let i64t = llc::LLVMInt64TypeInContext(ctx);
        let mut ns = [llc::LLVMValueAsMetadata(llc::LLVMConstInt(i64t, lo as u64, 0)), llc::LLVMValueAsMetadata(llc::LLVMConstInt(i64t, hi as u64 + 1, 0))];
        let node = llc::LLVMMDNodeInContext2(ctx, ns.as_mut_ptr(), 2);
        let kind = llc::LLVMGetMDKindIDInContext(ctx, RANGE_MD.as_ptr(), RANGE_MD.count_bytes() as u32);
        llc::LLVMSetMetadata(load, kind, llc::LLVMMetadataAsValue(ctx, node));
    }
}

/// The largest value `v` (unsigned) can take, when known: a read marked
/// by `mark_range` (or with LLVM's `!range` from 0), a narrower number
/// widened, a number masked.
unsafe fn umax(v: V) -> Option<u64> {
    unsafe {
        if !llc::LLVMIsAZExtInst(v).is_null() {
            let w = llc::LLVMGetIntTypeWidth(llc::LLVMTypeOf(llc::LLVMGetOperand(v, 0)));
            return (w < 32).then(|| (1u64 << w) - 1);
        }
        if !llc::LLVMIsAInstruction(v).is_null() && op(v) == LLVMOpcode::LLVMAnd {
            for k in 0..2 {
                let c = llc::LLVMGetOperand(v, k);
                if !llc::LLVMIsAConstantInt(c).is_null() && llc::LLVMConstIntGetSExtValue(c) >= 0 {
                    return Some(llc::LLVMConstIntGetZExtValue(c));
                }
            }
            return None;
        }
        if llc::LLVMIsALoadInst(v).is_null() {
            return None;
        }
        let ctx = llc::LLVMGetTypeContext(llc::LLVMTypeOf(v));
        for name in [RANGE_MD, c"range"] {
            let kind = llc::LLVMGetMDKindIDInContext(ctx, name.as_ptr(), name.count_bytes() as u32);
            let md = llc::LLVMGetMetadata(v, kind);
            if md.is_null() || llc::LLVMGetMDNodeNumOperands(md) != 2 {
                continue;
            }
            let mut ops = [std::ptr::null_mut(); 2];
            llc::LLVMGetMDNodeOperands(md, ops.as_mut_ptr());
            if ops.iter().any(|o| o.is_null() || llc::LLVMIsAConstantInt(*o).is_null()) {
                continue;
            }
            let (a, b) = (llc::LLVMConstIntGetSExtValue(ops[0]), llc::LLVMConstIntGetSExtValue(ops[1]));
            if a >= 0 && b > a {
                return Some(b as u64 - 1);
            }
        }
        None
    }
}

/// The `switch` ending `d` made an indirect branch through a table of the
/// blocks it goes to (as a computed `goto`): a copy of a switch lowered as
/// a tree of compares would be compares again in each arm, and a loop of
/// one arm and its copy (`+` after `+`) a loop LLVM's strength reduction
/// rewrites, adding work on every way out of it; an indirect branch is one
/// jump, and the loops it closes are left as they are. Only for cases
/// spanning at most `SPAN` values.
unsafe fn indirect(f: V, d: B, builder: LLVMBuilderRef, tables: &mut Tables, align: bool) {
    const SPAN: i64 = 256;
    unsafe {
        let sw = llc::LLVMGetBasicBlockTerminator(d);
        if sw.is_null() || op(sw) != LLVMOpcode::LLVMSwitch {
            return;
        }
        let cond = llc::LLVMGetOperand(sw, 0);
        let ty = llc::LLVMTypeOf(cond);
        let bits = llc::LLVMGetIntTypeWidth(ty);
        let default = llc::LLVMGetSwitchDefaultDest(sw);
        let mut cases = Vec::new();
        for k in 1..llc::LLVMGetNumSuccessors(sw) {
            let c = llc::LLVMGetSwitchCaseValue(sw, k);
            if llc::LLVMIsAConstantInt(c).is_null() || bits > 64 {
                return;
            }
            // (a narrower number's cases as the unsigned values they are:
            // its index is widened without its sign)
            let v = if bits < 64 { llc::LLVMConstIntGetZExtValue(c) as i64 } else { llc::LLVMConstIntGetSExtValue(c) };
            cases.push((v, llc::LLVMGetSuccessor(sw, k)));
        }
        let (Some(lo), Some(hi)) = (cases.iter().map(|c| c.0).min(), cases.iter().map(|c| c.0).max()) else { return };
        let span = hi.saturating_sub(lo).saturating_add(1);
        if span > SPAN || (bits < 64 && span >= 1i64 << (bits - 1).min(62)) {
            return;
        }
        cases.sort_by_key(|c| c.0);
        // the table: from `base`, `size` entries. An operation known to be
        // at most `top` (0 … top: its list's numbers, a byte) indexes a
        // table of every value it can take, the others going to the
        // default: no test of the index left (`brainf`'s 4 instructions of
        // 17 at each operation). Else the cases from 0 when they start
        // near it, the index then the operation itself, and one entry more
        // for every value past them: an index past them, the default.
        let top = umax(cond).or((bits <= 10).then(|| (1u64 << bits) - 1)).filter(|&t| lo >= 0 && t < 4 * SPAN as u64);
        let (base, size, clamp) = match top {
            Some(t) => (0, t as i64 + 1, false),
            None if lo >= 0 && hi < SPAN => (0, hi + 2, true),
            None => (lo, span + 1, true),
        };
        let m = llc::LLVMGetGlobalParent(f);
        let ctx = llc::LLVMGetTypeContext(ty);
        let ptr = llc::LLVMPointerTypeInContext(ctx, 0);
        let aty = llc::LLVMArrayType2(ptr, size as u64);
        let table = *tables.entry((cases.clone(), default, base, size)).or_insert_with(|| {
            let mut elems: Vec<V> = (0..size).map(|_| llc::LLVMBlockAddress(f, default)).collect();
            for &(v, b) in &cases {
                if let Some(e) = elems.get_mut((v - base) as usize) {
                    *e = llc::LLVMBlockAddress(f, b);
                }
            }
            let init = llc::LLVMConstArray2(ptr, elems.as_mut_ptr(), elems.len() as u64);
            let g = llc::LLVMAddGlobal(m, aty, c"mim.dispatch".as_ptr());
            llc::LLVMSetInitializer(g, init);
            llc::LLVMSetGlobalConstant(g, 1);
            llc::LLVMSetLinkage(g, inkwell::llvm_sys::LLVMLinkage::LLVMPrivateLinkage);
            llc::LLVMSetUnnamedAddress(g, inkwell::llvm_sys::LLVMUnnamedAddr::LLVMGlobalUnnamedAddr);
            g
        });
        llc::LLVMPositionBuilderBefore(builder, sw);
        let i64t = llc::LLVMInt64TypeInContext(ctx);
        let idx = if base == 0 { cond } else { llc::LLVMBuildSub(builder, cond, llc::LLVMConstInt(ty, base as u64, 1), c"op".as_ptr()) };
        let at = if clamp {
            let last = llc::LLVMConstInt(ty, size as u64 - 1, 0);
            let inside = llc::LLVMBuildICmp(builder, inkwell::llvm_sys::LLVMIntPredicate::LLVMIntULT, idx, last, c"".as_ptr());
            llc::LLVMBuildSelect(builder, inside, idx, last, c"".as_ptr())
        } else {
            idx
        };
        let at = if bits < 64 { llc::LLVMBuildZExt(builder, at, i64t, c"".as_ptr()) } else { at };
        let mut ix = [llc::LLVMConstInt(i64t, 0, 0), at];
        let slot = llc::LLVMBuildInBoundsGEP2(builder, aty, table, ix.as_mut_ptr(), 2, c"".as_ptr());
        let addr = llc::LLVMBuildLoad2(builder, ptr, slot, c"to".as_ptr());
        let dests = distinct(&succs(d));
        let ib = llc::LLVMBuildIndirectBr(builder, addr, dests.len() as u32);
        for &b in &dests {
            llc::LLVMAddDestination(ib, b);
        }
        if align && aligned() {
            // (the loop it closes, an arm and its copy of the dispatch,
            // starts a 64-byte line)
            let kind = llc::LLVMGetMDKindIDInContext(ctx, c"llvm.loop".as_ptr(), 9);
            llc::LLVMSetMetadata(ib, kind, llc::LLVMMetadataAsValue(ctx, loop_align(ctx, 64)));
        }
        llc::LLVMInstructionEraseFromParent(sw);
        // a phi of a block the switch went to on several cases: one way in
        for &b in &dests {
            for p in insts(b).into_iter().take_while(|&i| is_phi(i)) {
                let n = llc::LLVMCountIncoming(p);
                if (0..n).filter(|&j| llc::LLVMGetIncomingBlock(p, j) == d).count() < 2 {
                    continue;
                }
                llc::LLVMPositionBuilderBefore(builder, p);
                let np = llc::LLVMBuildPhi(builder, llc::LLVMTypeOf(p), c"".as_ptr());
                let mut once = false;
                for j in 0..n {
                    let mut bb = llc::LLVMGetIncomingBlock(p, j);
                    if bb == d {
                        if once {
                            continue;
                        }
                        once = true;
                    }
                    let mut v = llc::LLVMGetIncomingValue(p, j);
                    llc::LLVMAddIncoming(np, &mut v, &mut bb, 1);
                }
                llc::LLVMReplaceAllUsesWith(p, np);
                llc::LLVMInstructionEraseFromParent(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use inkwell::context::Context;
    use inkwell::memory_buffer::MemoryBuffer;
    use inkwell::values::AsValueRef;

    /// An interpreter's loop one of whose arms (`inner`, an inner `match`)
    /// ends in a `switch` several of whose cases go straight back to the
    /// loop's first block: the copy of that block made for the arm takes it
    /// in once for each of those edges (one way in only was invalid LLVM
    /// code: a phi without an entry for each edge). `%pc1`, defined by the
    /// copied block and used after the loop, stays there (not sunk into the
    /// arms), so the copy's phi carries it around the loop.
    #[test]
    fn arm_with_several_edges_back() {
        let ir = r#"
define i64 @run(ptr %code) {
entry:
  br label %head
head:
  %pc = phi i64 [ 0, %entry ], [ %pc1, %a0 ], [ %pc1, %a1 ], [ %pc1, %a2 ], [ %pc1, %inner ], [ %pc1, %inner ], [ %pc1, %inner ]
  %acc = phi i64 [ 0, %entry ], [ %x0, %a0 ], [ %x1, %a1 ], [ %x2, %a2 ], [ %acc, %inner ], [ %acc, %inner ], [ %acc, %inner ]
  %p = getelementptr inbounds i64, ptr %code, i64 %pc
  %op = load i64, ptr %p, align 8
  %pc1 = add i64 %pc, 1
  switch i64 %op, label %done [
    i64 0, label %a0
    i64 1, label %a1
    i64 2, label %a2
    i64 3, label %inner
  ]
a0:
  %x0 = add i64 %acc, 1
  br label %head
a1:
  %x1 = mul i64 %acc, 3
  br label %head
a2:
  %x2 = xor i64 %acc, 5
  br label %head
inner:
  %q = and i64 %acc, 7
  switch i64 %q, label %done [
    i64 1, label %head
    i64 4, label %head
    i64 6, label %head
  ]
done:
  %r = phi i64 [ %pc1, %head ], [ %acc, %inner ]
  ret i64 %r
}
"#;
        let ctx = Context::create();
        let buf = MemoryBuffer::create_from_memory_range_copy(ir.as_bytes(), "dispatch");
        let m = ctx.create_module_from_ir(buf).unwrap();
        m.verify().unwrap();
        let f = m.get_function("run").unwrap();
        assert!(super::thread(f.as_value_ref(), true), "not threaded");
        if let Err(e) = m.verify() {
            panic!("invalid LLVM IR after threaded dispatch: {}\n{}", e.to_string(), m.print_to_string().to_string());
        }
    }
}

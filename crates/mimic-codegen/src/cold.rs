//! A light optimisation pipeline for cold functions (release builds).
//!
//! Most of a release build's time is LLVM's full pipeline (`default<O3>`),
//! and many of the functions it optimises run once: the program's set-up,
//! the runtime's start, exit and error paths, and what of the runtime only
//! they call (the runtime is in the module as bitcode, rtlink.rs). By the
//! module's own call graph, one of the program's functions is hot when
//!
//! - it contains a loop (a cycle of branches between its blocks);
//! - it is called from inside a loop, or recursively (a cycle of calls);
//! - it hands a function to the one it calls (a map's body to the runtime,
//!   which loops over it);
//! - its address is taken (a thread pool, a net's table, a C caller), or it
//!   can be called from outside the module;
//! - it is called, anywhere, from a function that runs many times.
//!
//! The runtime's functions (optimised already by the C compiler, as one
//! unit) are not hot for their own loops; but everything a hot function
//! calls, directly or not, the program's or the runtime's, is hot too: it
//! may inline into it, and a hot function's code is then the one the full
//! pipeline always made of it. `main` stays hot (what LLVM proves of the
//! whole program starts there).
//!
//! Every other function is cold: what only code that runs once and loops
//! nowhere reaches (start-up, exit and error paths, a one-line program's
//! printing). A cold function sits out the full pipeline (`optnone`, and
//! `noinline`, which `optnone` needs), then gets a light one of its own
//! (LIGHT) and full machine code.

use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMModuleRef, LLVMValueRef};
use std::collections::{HashMap, HashSet};

/// What a cold function gets in place of the full pipeline: its variables
/// in registers and its code tidied, no inlining, no loop passes.
pub(crate) const LIGHT: &str = "sroa,early-cse,simplifycfg,instcombine<no-verify-fixpoint>,simplifycfg";

/// The string attribute `hold` marks a function with: "1" when it added
/// `noinline` too, "0" when the function had it already.
const MARK: &str = "mimic-cold";

fn kind(name: &str) -> u32 {
    // SAFETY: a name looked up in LLVM's table of attribute kinds
    unsafe { llc::LLVMGetEnumAttributeKindForName(name.as_ptr() as *const _, name.len()) }
}

fn name_of(v: LLVMValueRef) -> String {
    let mut len = 0usize;
    // SAFETY: `v` is a live global value; the name is copied at once
    unsafe {
        let p = llc::LLVMGetValueName2(v, &mut len);
        if p.is_null() {
            return String::new();
        }
        String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).into_owned()
    }
}

/// Whether `f` has the attribute `k` on the function itself.
unsafe fn has(f: LLVMValueRef, k: u32) -> bool {
    unsafe { !llc::LLVMGetEnumAttributeAtIndex(f, inkwell::llvm_sys::LLVMAttributeFunctionIndex, k).is_null() }
}

/// The module's cold functions (see the module's comment). `runtime`: the
/// names of the functions the runtime's bitcode defined.
pub(crate) fn cold(m: LLVMModuleRef, runtime: &HashSet<String>) -> Vec<LLVMValueRef> {
    let (k_always, k_optnone) = (kind("alwaysinline"), kind("optnone"));
    // SAFETY: walking a live module that nothing changes meanwhile
    unsafe {
        let mut fns = Vec::new();
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) == 0 {
                fns.push(f);
            }
            f = llc::LLVMGetNextFunction(f);
        }
        let index: HashMap<LLVMValueRef, usize> = fns.iter().enumerate().map(|(i, &f)| (f, i)).collect();
        let n = fns.len();
        let rt: Vec<bool> = fns.iter().map(|&f| runtime.contains(&name_of(f))).collect();
        // calls between the program's own functions; calls from the
        // program's into the runtime's, with whether each is in a loop
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut into_rt: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut rt_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut rt_into: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut repeated = vec![false; n];
        let mut looped = vec![false; n];
        for (i, &f) in fns.iter().enumerate() {
            // its blocks, and the branches between them: a block is in a
            // loop when it is on a cycle of them (a component of more than
            // one block, or one branching to itself)
            let mut blocks = Vec::new();
            let mut b = llc::LLVMGetFirstBasicBlock(f);
            while !b.is_null() {
                blocks.push(b);
                b = llc::LLVMGetNextBasicBlock(b);
            }
            let at: HashMap<_, usize> = blocks.iter().enumerate().map(|(k, &b)| (b, k)).collect();
            let mut succ: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
            let mut in_loop = vec![false; blocks.len()];
            for (k, &b) in blocks.iter().enumerate() {
                let t = llc::LLVMGetBasicBlockTerminator(b);
                if t.is_null() {
                    continue;
                }
                for s in 0..llc::LLVMGetNumSuccessors(t) {
                    if let Some(&j) = at.get(&llc::LLVMGetSuccessor(t, s)) {
                        succ[k].push(j);
                        in_loop[k] |= j == k;
                    }
                }
            }
            for comp in components(&succ) {
                if comp.len() > 1 {
                    comp.iter().for_each(|&k| in_loop[k] = true);
                }
            }
            looped[i] = in_loop.contains(&true);
            for (k, &b) in blocks.iter().enumerate() {
                let mut ins = llc::LLVMGetFirstInstruction(b);
                while !ins.is_null() {
                    if (!llc::LLVMIsACallInst(ins).is_null() || !llc::LLVMIsAInvokeInst(ins).is_null())
                        && let Some(&j) = index.get(&llc::LLVMGetCalledValue(ins))
                    {
                        // a call handing over a function (a map's or a
                        // loop's body, run by the runtime): the caller
                        // loops through it, and the callee is the loop
                        let mut hands_fn = false;
                        for a in 0..llc::LLVMGetNumArgOperands(ins) {
                            hands_fn |= !llc::LLVMIsAFunction(llc::LLVMGetOperand(ins, a)).is_null();
                        }
                        if hands_fn && !rt[i] {
                            looped[i] = true;
                        }
                        let in_loop = in_loop[k] || hands_fn;
                        match (rt[i], rt[j]) {
                            (false, false) => {
                                edges[i].push(j);
                                if in_loop {
                                    repeated[j] = true;
                                }
                            }
                            (false, true) => into_rt[i].push(j),
                            // (a call back into the program from the
                            // runtime's code: how often, unknown)
                            (true, false) => {
                                repeated[j] = true;
                                rt_into[i].push(j);
                            }
                            (true, true) => rt_edges[i].push(j),
                        }
                    }
                    ins = llc::LLVMGetNextInstruction(ins);
                }
            }
            if rt[i] {
                continue;
            }
            // reachable otherwise than by a direct call: its address taken,
            // or callable from outside the module
            let linkage = llc::LLVMGetLinkage(f);
            let local = matches!(linkage, inkwell::llvm_sys::LLVMLinkage::LLVMInternalLinkage | inkwell::llvm_sys::LLVMLinkage::LLVMPrivateLinkage);
            if !local && name_of(f) != "main" {
                repeated[i] = true;
            }
            let mut u = llc::LLVMGetFirstUse(f);
            while !u.is_null() {
                let user = llc::LLVMGetUser(u);
                let direct = (!llc::LLVMIsACallInst(user).is_null() || !llc::LLVMIsAInvokeInst(user).is_null()) && llc::LLVMGetCalledValue(user) == f;
                if !direct {
                    repeated[i] = true;
                }
                u = llc::LLVMGetNextUse(u);
            }
        }
        for (i, e) in edges.iter_mut().enumerate() {
            e.sort_unstable();
            e.dedup();
            if e.contains(&i) {
                repeated[i] = true;
            }
        }
        // cycles of calls (Tarjan's strongly connected components)
        for comp in components(&edges) {
            if comp.len() > 1 {
                comp.iter().for_each(|&i| repeated[i] = true);
            }
        }
        // what a function that can run many times calls can too
        let mut work: Vec<usize> = (0..n).filter(|&i| repeated[i]).collect();
        while let Some(i) = work.pop() {
            for &j in &edges[i] {
                if !repeated[j] {
                    repeated[j] = true;
                    work.push(j);
                }
            }
        }
        // the program's hot functions
        let mut hot: Vec<bool> = (0..n).map(|i| !rt[i] && (repeated[i] || looped[i])).collect();
        // and everything a hot function calls, directly or not: it may
        // inline into it, and a hot function's code (its loops) is then the
        // one the full pipeline makes of it with every callee (held, a call
        // made once in `vm`'s `main` cost its dispatch loop 9% more
        // instructions on x86)
        let mut work: Vec<usize> = (0..n).filter(|&i| hot[i]).collect();
        while let Some(i) = work.pop() {
            let next: Vec<usize> = edges[i].iter().copied().chain(into_rt[i].iter().copied()).chain(rt_edges[i].iter().copied()).chain(rt_into[i].iter().copied()).collect();
            for j in next {
                if !hot[j] {
                    hot[j] = true;
                    work.push(j);
                }
            }
        }
        let mut out = Vec::new();
        for (i, &f) in fns.iter().enumerate() {
            // (`main` stays: what LLVM proves of the whole program, such as
            // a global only `main` uses made its own, starts from it)
            // (nor one that asks to stay as it is, `optnone`: the
            // runtime's crash report, mimic_own.c; `hold` would take it off)
            if has(f, k_always) || has(f, k_optnone) || name_of(f) == "main" {
                continue;
            }
            if !hot[i] {
                out.push(f);
            }
        }
        out
    }
}

/// The strongly connected components of a graph (Tarjan's algorithm, with
/// its own stack, not the program's: a long chain of calls does not
/// overflow it).
fn components(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = edges.len();
    let (mut idx, mut low, mut on) = (vec![usize::MAX; n], vec![0; n], vec![false; n]);
    let (mut stack, mut out, mut next) = (Vec::new(), Vec::new(), 0);
    for root in 0..n {
        if idx[root] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        idx[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on[root] = true;
        while let Some(&mut (v, ref mut e)) = call.last_mut() {
            if *e < edges[v].len() {
                let w = edges[v][*e];
                *e += 1;
                if idx[w] == usize::MAX {
                    idx[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on[w] = true;
                    call.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(idx[w]);
                }
            } else {
                call.pop();
                if let Some(&(u, _)) = call.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == idx[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = stack.pop() {
                        on[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(comp);
                }
            }
        }
    }
    out
}

/// Keep `fns` out of the full pipeline: `optnone` and `noinline`, and MARK.
pub(crate) fn hold(m: LLVMModuleRef, fns: &[LLVMValueRef]) {
    let (k_optnone, k_noinline) = (kind("optnone"), kind("noinline"));
    let at = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
    // SAFETY: adding attributes to live functions of the module
    unsafe {
        let ctx = llc::LLVMGetModuleContext(m);
        for &f in fns {
            let had_noinline = has(f, k_noinline);
            llc::LLVMAddAttributeAtIndex(f, at, llc::LLVMCreateEnumAttribute(ctx, k_optnone, 0));
            if !had_noinline {
                llc::LLVMAddAttributeAtIndex(f, at, llc::LLVMCreateEnumAttribute(ctx, k_noinline, 0));
            }
            let v = if had_noinline { "0" } else { "1" };
            llc::LLVMAddAttributeAtIndex(f, at, llc::LLVMCreateStringAttribute(ctx, MARK.as_ptr() as *const _, MARK.len() as u32, v.as_ptr() as *const _, 1));
        }
    }
}

/// Take off what `hold` added, from the functions still in the module (the
/// full pipeline may have removed some); returns them.
pub(crate) fn release(m: LLVMModuleRef) -> Vec<LLVMValueRef> {
    let (k_optnone, k_noinline) = (kind("optnone"), kind("noinline"));
    let at = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
    let mut out = Vec::new();
    // SAFETY: walking a live module, changing only its functions' attributes
    unsafe {
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            let a = llc::LLVMGetStringAttributeAtIndex(f, at, MARK.as_ptr() as *const _, MARK.len() as u32);
            if !a.is_null() {
                let mut len = 0u32;
                let v = llc::LLVMGetStringAttributeValue(a, &mut len);
                let added_noinline = len == 1 && *v == b'1' as _;
                llc::LLVMRemoveStringAttributeAtIndex(f, at, MARK.as_ptr() as *const _, MARK.len() as u32);
                llc::LLVMRemoveEnumAttributeAtIndex(f, at, k_optnone);
                if added_noinline {
                    llc::LLVMRemoveEnumAttributeAtIndex(f, at, k_noinline);
                }
                out.push(f);
            }
            f = llc::LLVMGetNextFunction(f);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::components;

    #[test]
    fn cycles_found() {
        // 0 → 1 → 2 → 1, 3 alone
        let mut comps = components(&[vec![1], vec![2], vec![1], vec![]]);
        comps.iter_mut().for_each(|c| c.sort());
        assert!(comps.contains(&vec![1, 2]));
        assert!(comps.contains(&vec![0]));
        assert!(comps.contains(&vec![3]));
    }
}

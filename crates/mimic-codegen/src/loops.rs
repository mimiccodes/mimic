//! Hot loops' code layout: a small innermost loop asked to start a 64-byte
//! line (`llvm.loop.align`), so that where the code before it ends cannot
//! split it across two lines.
//!
//! LLVM aligns a loop's first block to the target's preferred loop
//! alignment, 16 bytes on x86 and on Apple's cores, and only when it takes
//! the loop for hot (block placement's own test: run at least as often as
//! the function's entry, the way in through the block before it cold next
//! to the loop's back edge). A loop of 20 to 60 bytes aligned to 16 still
//! crosses a 64-byte line in some layouts and not in others, so its speed
//! moved with unrelated code before it (`regex`'s OR-reduction tail, about
//! 6% on an M3 with the same instructions, #425). Here each innermost loop
//! of at most `MOST` instructions in the optimised LLVM code gets the
//! metadata asking for 64 bytes; block placement keeps its test, so a loop
//! it takes for cold still gets no padding, and the padding of a hot one
//! runs once per entry to the loop, not per turn.
//!
//! The dispatch loops of an interpreter are aligned in dispatch.rs already;
//! this is the rest. `MIMIC_LOOP_ALIGN` (crates/mimic-cli/switches/)
//! chooses: `0` none, `BYTES` or `BYTES:MOST` another boundary or size,
//! `show` the loops aligned named as they are compiled.

use crate::dispatch::{blocks, idoms, insts, is_phi, loop_align, preds, succs};
use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMBasicBlockRef, LLVMValueRef};
use std::collections::{HashMap, HashSet};

type B = LLVMBasicBlockRef;
type V = LLVMValueRef;

/// The boundary a small loop starts at.
const BYTES: u64 = 64;
/// The most instructions (not counting phis) of a loop aligned: about what
/// 64 bytes of machine code hold (16 Arm instructions of 4 bytes).
const MOST: usize = 16;

/// What `MIMIC_LOOP_ALIGN` asks: (boundary, most instructions, show), or
/// `None` for no alignment.
pub(crate) fn policy() -> Option<(u64, usize, bool)> {
    static P: std::sync::OnceLock<Option<(u64, usize, bool)>> = std::sync::OnceLock::new();
    *P.get_or_init(|| {
        let v = std::env::var("MIMIC_LOOP_ALIGN").unwrap_or_default();
        match v.as_str() {
            "small" => Some((BYTES, MOST, false)),
            "show" => Some((BYTES, MOST, true)),
            s if s.starts_with("small:") => {
                let s = &s[6..];
                let (b, m) = s.split_once(':').unwrap_or((s, ""));
                let b = b.parse::<u64>().ok().filter(|b| b.is_power_of_two() && *b >= 16 && *b <= 4096)?;
                Some((b, m.parse().unwrap_or(MOST), false))
            }
            _ => None,
        }
    })
}

/// `MIMIC_LOOP_ALIGN=nofall:LOG2`: instead, every block no block falls
/// into starts a boundary of 2^LOG2 bytes (LLVM's own option: its padding
/// is never run).
pub(crate) fn llvm_arg() -> Option<std::ffi::CString> {
    let v = std::env::var("MIMIC_LOOP_ALIGN").unwrap_or_default();
    let n: u32 = match v.as_str() {
        "" => 6,
        s => s.strip_prefix("nofall:")?.parse().ok().filter(|n| (4..=6).contains(n))?,
    };
    std::ffi::CString::new(format!("-align-all-nofallthru-blocks={n}")).ok()
}

/// Each innermost loop of `f` with at most `most` instructions asked to
/// start a `bytes` boundary; how many.
pub(crate) fn align_small(f: V, bytes: u64, most: usize, show: bool) -> usize {
    // SAFETY: `f` is a defined function of a live module; every block and
    // instruction handled is of it
    unsafe { align_in(f, bytes, most, show) }
}

unsafe fn align_in(f: V, bytes: u64, most: usize, show: bool) -> usize {
    unsafe {
        let pr = preds(f);
        let idom = idoms(f, &pr);
        let dominates = |a: B, mut b: B| -> bool {
            loop {
                if a == b {
                    return true;
                }
                match idom.get(&b) {
                    Some(&d) if d != b => b = d,
                    _ => return false,
                }
            }
        };
        // each loop: its header, its latches, its blocks
        let mut loops: HashMap<B, (Vec<B>, HashSet<B>)> = HashMap::new();
        for b in blocks(f) {
            if !idom.contains_key(&b) {
                continue;
            }
            for s in succs(b) {
                if dominates(s, b) {
                    let (latches, body) = loops.entry(s).or_insert_with(|| (Vec::new(), HashSet::from([s])));
                    if !latches.contains(&b) {
                        latches.push(b);
                    }
                    let mut todo = vec![b];
                    while let Some(x) = todo.pop() {
                        if body.insert(x) {
                            todo.extend(pr[&x].iter().copied().filter(|p| idom.contains_key(p)));
                        }
                    }
                }
            }
        }
        let heads: HashSet<B> = loops.keys().copied().collect();
        let ctx = llc::LLVMGetTypeContext(llc::LLVMTypeOf(f));
        let kind = llc::LLVMGetMDKindIDInContext(ctx, c"llvm.loop".as_ptr(), 9);
        let mut done = 0;
        for (h, (latches, body)) in &loops {
            // innermost: no other loop's header inside it
            if body.iter().any(|b| b != h && heads.contains(b)) {
                continue;
            }
            let size: usize = body.iter().map(|&b| insts(b).into_iter().filter(|&i| !is_phi(i)).count()).sum();
            if size > most {
                continue;
            }
            // the loop's identity as it is (vectorised, unrolled, …), with
            // the alignment added; every latch the same identity
            let terms: Vec<V> = latches.iter().map(|&l| llc::LLVMGetBasicBlockTerminator(l)).collect();
            if terms.iter().any(|t| t.is_null()) {
                continue;
            }
            let old = llc::LLVMGetMetadata(terms[0], kind);
            let mut ops: Vec<inkwell::llvm_sys::prelude::LLVMMetadataRef> = Vec::new();
            if !old.is_null() {
                let n = llc::LLVMGetMDNodeNumOperands(old) as usize;
                let mut vs: Vec<V> = vec![std::ptr::null_mut(); n];
                llc::LLVMGetMDNodeOperands(old, vs.as_mut_ptr());
                let mut skip = false;
                for &v in vs.iter().skip(1) {
                    if v.is_null() {
                        continue;
                    }
                    if has_align(v) {
                        skip = true;
                    }
                    ops.push(llc::LLVMValueAsMetadata(v));
                }
                if skip {
                    continue;
                }
            }
            let id = with_ops(ctx, loop_align(ctx, bytes), &ops);
            let idv = llc::LLVMMetadataAsValue(ctx, id);
            for &t in &terms {
                llc::LLVMSetMetadata(t, kind, idv);
            }
            done += 1;
            if show {
                let mut len = 0usize;
                let p = llc::LLVMGetValueName2(f, &mut len);
                let name = if p.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).into_owned() };
                eprintln!("loop align: {name}: a loop of {size} instructions at {bytes} bytes");
            }
        }
        done
    }
}

/// Whether the loop property `v` is `!{!"llvm.loop.align", …}`.
unsafe fn has_align(v: V) -> bool {
    unsafe {
        if llc::LLVMIsAMDNode(v).is_null() || llc::LLVMGetMDNodeNumOperands(v) == 0 {
            return false;
        }
        let mut first = [std::ptr::null_mut()];
        let n = llc::LLVMGetMDNodeNumOperands(v) as usize;
        let mut all: Vec<V> = vec![std::ptr::null_mut(); n];
        llc::LLVMGetMDNodeOperands(v, all.as_mut_ptr());
        first[0] = all[0];
        if first[0].is_null() || llc::LLVMIsAMDString(first[0]).is_null() {
            return false;
        }
        let mut len = 0u32;
        let s = llc::LLVMGetMDString(first[0], &mut len);
        !s.is_null() && std::slice::from_raw_parts(s as *const u8, len as usize) == b"llvm.loop.align"
    }
}

/// A new loop identity: the operands of `id` (itself and its alignment),
/// with `more` after them.
unsafe fn with_ops(ctx: inkwell::llvm_sys::prelude::LLVMContextRef, id: inkwell::llvm_sys::prelude::LLVMMetadataRef, more: &[inkwell::llvm_sys::prelude::LLVMMetadataRef]) -> inkwell::llvm_sys::prelude::LLVMMetadataRef {
    unsafe {
        if more.is_empty() {
            return id;
        }
        // the alignment pair is id's second operand
        let idv = llc::LLVMMetadataAsValue(ctx, id);
        let mut vs: Vec<V> = vec![std::ptr::null_mut(); 2];
        llc::LLVMGetMDNodeOperands(idv, vs.as_mut_ptr());
        let align = llc::LLVMValueAsMetadata(vs[1]);
        let tmp = inkwell::llvm_sys::debuginfo::LLVMTemporaryMDNode(ctx, std::ptr::null_mut(), 0);
        let mut ops = vec![tmp];
        ops.extend_from_slice(more);
        ops.push(align);
        let new = llc::LLVMMDNodeInContext2(ctx, ops.as_mut_ptr(), ops.len());
        inkwell::llvm_sys::debuginfo::LLVMMetadataReplaceAllUsesWith(tmp, new);
        new
    }
}

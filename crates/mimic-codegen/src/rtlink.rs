//! The runtime inside the optimizer: the C runtime's LLVM bitcode linked
//! into the program's module before the optimisation passes, so the
//! runtime's small functions (allocation and other fast paths) inline into
//! the program's code that calls them, and only what the program reaches
//! is compiled at all.
//!
//! The bitcode is read lazily (a function's body only when the program
//! reaches it). Before linking, every runtime definition the program could
//! do without becomes `linkonce_odr`, which the linker takes only when
//! something refers to it; after linking, those taken are made internal, so
//! the optimizer sees every caller (inlines, drops arguments, removes what
//! nothing calls). Kept as they are: what the runtime's assembly names
//! (the coroutine switch calls `mim_co_entry`), what WebAssembly exports to
//! JavaScript, and weak definitions. What the code generator's declarations
//! of runtime functions promise about memory is not kept on their calls
//! (the rest is, `keep_call_promises`): some promise to
//! touch only memory the program cannot see (`mim_loop_open`: a count of the
//! runtime's), which stops being true once the runtime is in the module (the
//! loops' spare lists were lost, `levenshtein` +41% instructions). The
//! definitions' own attributes, inferred by LLVM, replace them, but for
//! what it declares pure (`mim_heap`, this thread's heap): those stay calls,
//! pure where they are made, fetched once and lifted out of loops as before
//! (inlined, `mim_heap`'s first-use registration made it a thread-local
//! lookup in every step of `utf8`'s loop). The
//! runtime's functions follow
//! the program's CPU and features (its target machine), not the ones the C
//! compiler wrote into them, so nothing stops a call into them inlining.

use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMModuleRef, LLVMValueRef};
use inkwell::llvm_sys::{LLVMLinkage, LLVMVisibility, LLVMDLLStorageClass};
use inkwell::module::Module;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::path::Path;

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

/// The globals (functions, then variables) of a module.
fn globals(m: LLVMModuleRef) -> Vec<LLVMValueRef> {
    let mut out = Vec::new();
    // SAFETY: walking a live module's lists, which are not changed meanwhile
    unsafe {
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            out.push(f);
            f = llc::LLVMGetNextFunction(f);
        }
        let mut g = llc::LLVMGetFirstGlobal(m);
        while !g.is_null() {
            out.push(g);
            g = llc::LLVMGetNextGlobal(g);
        }
    }
    out
}

/// Link the runtime's bitcode (`bc`) into `module`, keeping only what the
/// program reaches. The runtime takes the module's target triple and data
/// layout (the same target, as the C compiler names it). Returns the names
/// of the functions the runtime defines.
pub fn link(module: &Module, bc: &Path) -> Result<HashSet<String>, String> {
    let dest = module.as_mut_ptr();
    let path = CString::new(bc.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: plain LLVM C API calls on live objects; the runtime module is
    // handed to the linker, which frees it, and never used after
    unsafe {
        let ctx = llc::LLVMGetModuleContext(dest);
        let mut buf = std::ptr::null_mut();
        let mut msg = std::ptr::null_mut();
        if llc::LLVMCreateMemoryBufferWithContentsOfFile(path.as_ptr(), &mut buf, &mut msg) != 0 {
            let why = CStr::from_ptr(msg).to_string_lossy().into_owned();
            llc::LLVMDisposeMessage(msg);
            return Err(format!("cannot read the runtime's bitcode {}: {why}", bc.display()));
        }
        // (lazily: a body is read only when the linker takes its function;
        // the module owns the buffer from here on)
        let mut rt = std::ptr::null_mut();
        if inkwell::llvm_sys::bit_reader::LLVMGetBitcodeModuleInContext2(ctx, buf, &mut rt) != 0 {
            return Err(format!("the runtime's bitcode {} cannot be read (built by another LLVM?)", bc.display()));
        }
        // the program's target, so the two modules agree
        llc::LLVMSetTarget(rt, llc::LLVMGetTarget(dest));
        llc::LLVMSetDataLayout(rt, llc::LLVMGetDataLayoutStr(dest));
        let mut asm_len = 0usize;
        let asm_ptr = llc::LLVMGetModuleInlineAsm(rt, &mut asm_len);
        let asm = if asm_ptr.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(asm_ptr as *const u8, asm_len)).into_owned() };
        let named_in_asm = |n: &str| {
            asm.match_indices(n).any(|(k, _)| {
                let after = asm[k + n.len()..].chars().next();
                // (`_name` on Apple targets and 32-bit Windows)
                let start = if asm[..k].ends_with('_') { k - 1 } else { k };
                let before = asm[..start].chars().next_back();
                let ident = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
                !ident(before) && !ident(after)
            })
        };
        let fn_index = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
        let mut taken: HashSet<String> = HashSet::new();
        let mut from_rt: HashSet<String> = HashSet::new();
        let mut f = llc::LLVMGetFirstFunction(rt);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) == 0 {
                from_rt.insert(name_of(f));
            }
            for attr in ["target-cpu", "target-features", "tune-cpu"] {
                llc::LLVMRemoveStringAttributeAtIndex(f, fn_index, attr.as_ptr() as *const _, attr.len() as u32);
            }
            f = llc::LLVMGetNextFunction(f);
        }
        for g in globals(rt) {
            if llc::LLVMIsDeclaration(g) != 0 || llc::LLVMGetLinkage(g) != LLVMLinkage::LLVMExternalLinkage {
                continue;
            }
            let name = name_of(g);
            let export = "wasm-export-name";
            let wasm_export = !llc::LLVMIsAFunction(g).is_null() && !llc::LLVMGetStringAttributeAtIndex(g, fn_index, export.as_ptr() as *const _, export.len() as u32).is_null();
            if name.is_empty() || name.starts_with("llvm.") || wasm_export || named_in_asm(&name) {
                continue;
            }
            llc::LLVMSetLinkage(g, LLVMLinkage::LLVMLinkOnceODRLinkage);
            taken.insert(name);
        }
        keep_call_promises(dest, rt);
        helpers_call_out(dest, &taken);
        allocas_first(dest);
        let pure = pure_calls(dest, &taken);
        if inkwell::llvm_sys::linker::LLVMLinkModules2(dest, rt) != 0 {
            return Err("linking the runtime's bitcode into the program failed".into());
        }
        keep_pure(dest, &pure);
        // what the linker took: internal, seen whole by the optimizer
        internalize(dest, &taken);
        slots_out_of_line(dest, &from_rt);
        Ok(from_rt)
    }
}

/// What the linker took from the runtime (`taken`): internal.
fn internalize(m: LLVMModuleRef, taken: &HashSet<String>) {
    // SAFETY: changing the linkage of a live module's globals
    unsafe {
        for g in globals(m) {
            if llc::LLVMIsDeclaration(g) == 0 && llc::LLVMGetLinkage(g) == LLVMLinkage::LLVMLinkOnceODRLinkage && taken.contains(&name_of(g)) {
                llc::LLVMSetLinkage(g, LLVMLinkage::LLVMInternalLinkage);
                llc::LLVMSetVisibility(g, LLVMVisibility::LLVMDefaultVisibility);
                llc::LLVMSetDLLStorageClass(g, LLVMDLLStorageClass::LLVMDefaultStorageClass);
            }
        }
    }
}

/// A runtime function (`from_rt`, by name) with stack slots of its own (a
/// buffer for an error's message, a value whose address it hands on) kept
/// from inlining: inlined into a function that calls itself last, its
/// slots stop that call from becoming a jump, and the recursion runs out
/// of stack (`tail_loops` without the IR, on Linux's 8 MB stack). The
/// runtime's fast paths have none; their error paths are functions of
/// their own (`obj_check`), so the fast path still inlines.
fn slots_out_of_line(m: LLVMModuleRef, from_rt: &HashSet<String>) {
    // SAFETY: adding an attribute to a live module's functions
    unsafe {
        let ctx = llc::LLVMGetModuleContext(m);
        let noinline = llc::LLVMCreateEnumAttribute(ctx, llc::LLVMGetEnumAttributeKindForName(c"noinline".as_ptr(), 8), 0);
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) == 0 && from_rt.contains(&name_of(f)) && has_slots(f) {
                llc::LLVMAddAttributeAtIndex(f, inkwell::llvm_sys::LLVMAttributeFunctionIndex, noinline);
            }
            f = llc::LLVMGetNextFunction(f);
        }
    }
}

/// Whether a function's entry block makes a stack slot.
unsafe fn has_slots(f: LLVMValueRef) -> bool {
    // SAFETY: walking a live, defined function's entry block
    unsafe {
        let mut i = llc::LLVMGetFirstInstruction(llc::LLVMGetEntryBasicBlock(f));
        while !i.is_null() {
            if !llc::LLVMIsAAllocaInst(i).is_null() {
                return true;
            }
            i = llc::LLVMGetNextInstruction(i);
        }
        false
    }
}

/// Every fixed-size stack slot of the program's functions at the very start
/// of the function: the code generator writes some after a call (the
/// thread's heap fetched first), and when that call is inlined, its branch
/// splits the entry block, leaving the slots in a later block, where LLVM
/// takes them for slots of a size known only when running: the function
/// then keeps a register for the stack's base and probes the stack, and
/// its hot loop runs short of registers (`lru` +18% instructions).
unsafe fn allocas_first(m: LLVMModuleRef) {
    // SAFETY: moving instructions within live functions' entry blocks
    unsafe {
        let b = llc::LLVMCreateBuilderInContext(llc::LLVMGetModuleContext(m));
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) == 0 {
                let entry = llc::LLVMGetEntryBasicBlock(f);
                let mut slots = Vec::new();
                let mut i = llc::LLVMGetFirstInstruction(entry);
                let mut first_other: LLVMValueRef = std::ptr::null_mut();
                while !i.is_null() {
                    if !llc::LLVMIsAAllocaInst(i).is_null() {
                        if !first_other.is_null() && !llc::LLVMIsAConstant(llc::LLVMGetOperand(i, 0)).is_null() {
                            slots.push(i);
                        }
                    } else if first_other.is_null() {
                        first_other = i;
                    }
                    i = llc::LLVMGetNextInstruction(i);
                }
                for s in slots {
                    let name = CString::new(name_of(s)).unwrap_or_default();
                    llc::LLVMInstructionRemoveFromParent(s);
                    llc::LLVMPositionBuilderBefore(b, first_other);
                    llc::LLVMInsertIntoBuilderWithName(b, s, name.as_ptr());
                }
            }
            f = llc::LLVMGetNextFunction(f);
        }
        llc::LLVMDisposeBuilder(b);
    }
}

/// The runtime functions the program declares pure (`memory(none)`), with
/// the attributes on their declarations, before the linker replaces them.
unsafe fn pure_calls(m: LLVMModuleRef, taken: &HashSet<String>) -> Vec<(String, Vec<inkwell::llvm_sys::prelude::LLVMAttributeRef>)> {
    use inkwell::llvm_sys::LLVMAttributeFunctionIndex as FN;
    let mut out = Vec::new();
    // SAFETY: reading a live module's declarations
    unsafe {
        let memory = llc::LLVMGetEnumAttributeKindForName(c"memory".as_ptr(), 6);
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            let name = name_of(f);
            let a = llc::LLVMGetEnumAttributeAtIndex(f, FN, memory);
            if llc::LLVMIsDeclaration(f) != 0 && taken.contains(&name) && !a.is_null() && llc::LLVMGetEnumAttributeValue(a) == 0 {
                let mut attrs = Vec::new();
                for k in ["memory", "nounwind", "willreturn", "nofree", "nosync"] {
                    let a = llc::LLVMGetEnumAttributeAtIndex(f, FN, llc::LLVMGetEnumAttributeKindForName(k.as_ptr() as *const _, k.len()));
                    if !a.is_null() {
                        attrs.push(a);
                    }
                }
                out.push((name, attrs));
            }
            f = llc::LLVMGetNextFunction(f);
        }
    }
    out
}

/// After linking: each pure runtime function kept from inlining, and its
/// calls given what its declaration promised.
unsafe fn keep_pure(m: LLVMModuleRef, pure: &[(String, Vec<inkwell::llvm_sys::prelude::LLVMAttributeRef>)]) {
    use inkwell::llvm_sys::LLVMAttributeFunctionIndex as FN;
    // SAFETY: changing a live module's functions and their calls
    unsafe {
        let ctx = llc::LLVMGetModuleContext(m);
        let noinline = llc::LLVMCreateEnumAttribute(ctx, llc::LLVMGetEnumAttributeKindForName(c"noinline".as_ptr(), 8), 0);
        for (name, attrs) in pure {
            let Ok(cname) = CString::new(name.as_str()) else { continue };
            let f = llc::LLVMGetNamedFunction(m, cname.as_ptr());
            if f.is_null() {
                continue;
            }
            llc::LLVMAddAttributeAtIndex(f, FN, noinline);
            let mut u = llc::LLVMGetFirstUse(f);
            while !u.is_null() {
                let user = llc::LLVMGetUser(u);
                if !llc::LLVMIsACallInst(user).is_null() && llc::LLVMGetCalledValue(user) == f {
                    for &a in attrs {
                        llc::LLVMAddCallSiteAttribute(user, FN, a);
                    }
                }
                u = llc::LLVMGetNextUse(u);
            }
        }
    }
}

/// The attributes of the program's declarations of what the runtime
/// defines, copied onto each call of them: the linker replaces a
/// declaration by the definition, with the definition's attributes, and the
/// promises the code generator made about a call (a fresh result no other
/// pointer reaches, `mim_alloc_vec`'s; frees nothing) would be lost where
/// the call is not inlined (`tree` +13% instructions without them). Not
/// what it reads and writes (`memory`): see the module's comment. (On the
/// calls only: on the definition they would bind its body too.)
unsafe fn keep_call_promises(dest: LLVMModuleRef, rt: LLVMModuleRef) {
    use inkwell::llvm_sys::LLVMAttributeFunctionIndex as FN;
    // SAFETY: walking and changing live modules' functions and calls
    unsafe {
        let defined: HashSet<String> = globals(rt).into_iter().filter(|&g| !llc::LLVMIsAFunction(g).is_null() && llc::LLVMIsDeclaration(g) == 0).map(name_of).collect();
        let mut f = llc::LLVMGetFirstFunction(dest);
        while !f.is_null() {
            let next = llc::LLVMGetNextFunction(f);
            if llc::LLVMIsDeclaration(f) != 0 && defined.contains(&name_of(f)) {
                let params = llc::LLVMCountParams(f);
                let mut attrs = Vec::new();
                for idx in std::iter::once(FN).chain(0..=params) {
                    let n = llc::LLVMGetAttributeCountAtIndex(f, idx) as usize;
                    let mut list = vec![std::ptr::null_mut(); n];
                    if n > 0 {
                        llc::LLVMGetAttributesAtIndex(f, idx, list.as_mut_ptr());
                    }
                    for a in list {
                        // (never a call kept from inlining; `speculatable` is for
                        // functions only; `memory` not kept)
                        if llc::LLVMIsEnumAttribute(a) != 0 {
                            let kind = llc::LLVMGetEnumAttributeKind(a);
                            let skip = ["noinline", "alwaysinline", "optnone", "speculatable", "memory"].iter().any(|k| llc::LLVMGetEnumAttributeKindForName(k.as_ptr() as *const _, k.len()) == kind);
                            if skip {
                                continue;
                            }
                        }
                        attrs.push((idx, a));
                    }
                }
                if !attrs.is_empty() {
                    let mut u = llc::LLVMGetFirstUse(f);
                    while !u.is_null() {
                        let user = llc::LLVMGetUser(u);
                        if !llc::LLVMIsACallInst(user).is_null() && llc::LLVMGetCalledValue(user) == f {
                            for &(idx, a) in &attrs {
                                llc::LLVMAddCallSiteAttribute(user, idx, a);
                            }
                        }
                        u = llc::LLVMGetNextUse(u);
                    }
                }
            }
            f = next;
        }
    }
}

/// The code generator's own fast paths, each a small function inlined
/// where it is used, which hands what it does not do itself to the runtime.
const HELPERS: &[&str] = &["_mimic_alloc_vec", "_mimic_release", "_mimic_release_h", "_mimic_release_bytes", "_mimic_release_bytes_h", "_mimic_release_rows", "_mimic_release_rows_h", "_mimic_stack_vec", "_mimic_stack_vec_h"];

/// In those fast paths, the calls into the runtime stay calls: inlined, the
/// runtime's slow way made the helper too big to inline where it is used,
/// and the fast path a call (every node of `tree` allocated through one,
/// +13% instructions); a larger release everywhere had made x86 text loops
/// 5-10% slower before (code generator, `release_rows_fn`).
unsafe fn helpers_call_out(m: LLVMModuleRef, taken: &HashSet<String>) {
    // SAFETY: walking a live module's helper functions and marking calls
    unsafe {
        let ctx = llc::LLVMGetModuleContext(m);
        let noinline = llc::LLVMCreateEnumAttribute(ctx, llc::LLVMGetEnumAttributeKindForName(c"noinline".as_ptr(), 8), 0);
        for name in HELPERS {
            let Ok(cname) = CString::new(*name) else { continue };
            let f = llc::LLVMGetNamedFunction(m, cname.as_ptr());
            if f.is_null() || llc::LLVMIsDeclaration(f) != 0 {
                continue;
            }
            let mut bb = llc::LLVMGetFirstBasicBlock(f);
            while !bb.is_null() {
                let mut i = llc::LLVMGetFirstInstruction(bb);
                while !i.is_null() {
                    if !llc::LLVMIsACallInst(i).is_null() {
                        let callee = llc::LLVMGetCalledValue(i);
                        if !llc::LLVMIsAFunction(callee).is_null() && taken.contains(&name_of(callee)) {
                            llc::LLVMAddCallSiteAttribute(i, inkwell::llvm_sys::LLVMAttributeFunctionIndex, noinline);
                        }
                    }
                    i = llc::LLVMGetNextInstruction(i);
                }
                bb = llc::LLVMGetNextBasicBlock(bb);
            }
        }
    }
}

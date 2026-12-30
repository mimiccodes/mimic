//! The runtime inside the optimizer, for release builds: the runtime's
//! LLVM bitcode linked into the program's module before the optimisation
//! passes, so the runtime functions the program calls, and those they call,
//! are optimised with it (inlined, specialised for the arguments it
//! passes, made internal).
//!
//! Prepared once per runtime (compiler version, target, flags), by
//! [`prepare`]: the runtime's bitcode with its `static` functions and
//! variables made hidden external symbols (`__mimrt_…`), compiled into the
//! runtime's object file, and the same bitcode without its assembly and
//! constructors, to link into programs. A build ([`link`]) links that
//! bitcode lazily and keeps as bodies only some of the runtime functions
//! the program's own functions (not `main`, whose calls start and stop the
//! runtime) reach within three calls: those with loops first, the nearest
//! first, then small ones to inline, within a budget of instructions as
//! large as the program's own (2,000 at least). The rest become
//! declarations of the object file's, which the program links; the
//! runtime's variables are the object file's too, so both share one heap
//! and one set of counts. Optimising and compiling everything of the
//! runtime a program reaches cost a one-line program 3.6 times and `json`
//! 5.4 times the instructions to build; within the budget, 1.3 and 1.5
//! times.
//!
//! What the code generator's declarations of runtime functions promise
//! about memory is not kept on their calls (the rest is,
//! `keep_call_promises`): some promise to touch only memory the program
//! cannot see (`mim_loop_open`: a count of the runtime's), which stops
//! being true once the body is in the module (`levenshtein` +41%
//! instructions). What it declares pure (`mim_heap`) stays a call, pure as
//! declared (`utf8`). A runtime function with stack slots of its own is
//! not inlined (`tail_loops` without the IR ran out of stack). The
//! runtime's functions follow the program's CPU and features (its target
//! machine), not the ones the C compiler wrote into them.

use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMModuleRef, LLVMValueRef};
use inkwell::llvm_sys::{LLVMDLLStorageClass, LLVMLinkage, LLVMVisibility};
use inkwell::module::Module;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::path::Path;

/// The prepared runtime's format and choices: part of its files' names, so
/// one made by other rules is never read.
pub const PREPARED_VERSION: &str = "f1";

/// The fewest instructions of the runtime's a release build may optimise
/// with a program, however small the program.
const BUDGET_MIN: usize = 2000;

/// How many calls deep from the program's own functions a runtime body may be.
const REACH: usize = 3;

/// A function this small is kept for inlining though it has no loop.
const SMALL: usize = 60;

fn name_of(v: LLVMValueRef) -> String {
    let mut len = 0usize;
    // SAFETY: `v` is a live value; the name is copied at once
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

/// A module read from a bitcode file into `ctx`; `lazy`: bodies read when
/// first needed.
unsafe fn read(ctx: inkwell::llvm_sys::prelude::LLVMContextRef, bc: &Path, lazy: bool) -> Result<LLVMModuleRef, String> {
    let path = CString::new(bc.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: plain LLVM C API calls; the module owns the buffer after
    unsafe {
        let mut buf = std::ptr::null_mut();
        let mut msg = std::ptr::null_mut();
        if llc::LLVMCreateMemoryBufferWithContentsOfFile(path.as_ptr(), &mut buf, &mut msg) != 0 {
            let why = CStr::from_ptr(msg).to_string_lossy().into_owned();
            llc::LLVMDisposeMessage(msg);
            return Err(format!("cannot read the runtime's bitcode {}: {why}", bc.display()));
        }
        let mut m = std::ptr::null_mut();
        let failed = if lazy {
            inkwell::llvm_sys::bit_reader::LLVMGetBitcodeModuleInContext2(ctx, buf, &mut m)
        } else {
            let r = inkwell::llvm_sys::bit_reader::LLVMParseBitcodeInContext2(ctx, buf, &mut m);
            llc::LLVMDisposeMemoryBuffer(buf);
            r
        };
        if failed != 0 {
            return Err(format!("the runtime's bitcode {} cannot be read (built by another LLVM?)", bc.display()));
        }
        Ok(m)
    }
}

/// From the runtime's bitcode as the C compiler wrote it (`raw`): the
/// runtime with its `static`s made hidden external symbols (`promoted`, to
/// compile into the runtime's object file) and the same without assembly,
/// constructors and kept lists (`linkable`, what [`link`] reads). Once per
/// runtime; the driver caches them.
pub fn prepare(raw: &Path, promoted: &Path, linkable: &Path) -> Result<(), String> {
    let fn_index = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
    // SAFETY: LLVM C API calls on a module of this function's own context
    unsafe {
        let ctx = llc::LLVMContextCreate();
        let m = read(ctx, raw, false)?;
        // `static`s: hidden external symbols, so a body in the program
        // reaches the object file's own (one heap, one count)
        for g in globals(m) {
            let local = matches!(llc::LLVMGetLinkage(g), LLVMLinkage::LLVMInternalLinkage | LLVMLinkage::LLVMPrivateLinkage);
            let is_fn = !llc::LLVMIsAFunction(g).is_null();
            if !local || llc::LLVMIsDeclaration(g) != 0 || (!is_fn && llc::LLVMIsGlobalConstant(g) != 0) {
                continue;
            }
            let name = name_of(g);
            if name.starts_with("llvm.") {
                continue;
            }
            let new = CString::new(format!("__mimrt_{}", if name.is_empty() { "anon" } else { &name })).map_err(|e| e.to_string())?;
            llc::LLVMSetValueName2(g, new.as_ptr(), new.as_bytes().len());
            llc::LLVMSetLinkage(g, LLVMLinkage::LLVMExternalLinkage);
            llc::LLVMSetVisibility(g, LLVMVisibility::LLVMHiddenVisibility);
        }
        let write = |m: LLVMModuleRef, to: &Path| -> Result<(), String> {
            let p = CString::new(to.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
            if inkwell::llvm_sys::bit_writer::LLVMWriteBitcodeToFile(m, p.as_ptr()) != 0 {
                return Err(format!("cannot write {}", to.display()));
            }
            Ok(())
        };
        write(m, promoted)?;
        // what is linked into programs: no assembly, constructors or kept
        // lists (the object file has them), the program's CPU
        llc::LLVMSetModuleInlineAsm2(m, c"".as_ptr(), 0);
        for name in [c"llvm.global_ctors", c"llvm.global_dtors", c"llvm.used", c"llvm.compiler.used"] {
            let g = llc::LLVMGetNamedGlobal(m, name.as_ptr());
            if !g.is_null() {
                llc::LLVMDeleteGlobal(g);
            }
        }
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            for attr in ["target-cpu", "target-features", "tune-cpu"] {
                llc::LLVMRemoveStringAttributeAtIndex(f, fn_index, attr.as_ptr() as *const _, attr.len() as u32);
            }
            f = llc::LLVMGetNextFunction(f);
        }
        let r = write(m, linkable);
        llc::LLVMDisposeModule(m);
        llc::LLVMContextDispose(ctx);
        r
    }
}

/// Whether a function has a loop: a branch back to a block before it.
unsafe fn has_loop(f: LLVMValueRef) -> bool {
    // SAFETY: walking a live, defined function
    unsafe {
        let mut order: std::collections::HashMap<inkwell::llvm_sys::prelude::LLVMBasicBlockRef, usize> = std::collections::HashMap::new();
        let mut bb = llc::LLVMGetFirstBasicBlock(f);
        while !bb.is_null() {
            let k = order.len();
            order.insert(bb, k);
            let t = llc::LLVMGetBasicBlockTerminator(bb);
            if !t.is_null() {
                for i in 0..llc::LLVMGetNumSuccessors(t) {
                    if order.contains_key(&llc::LLVMGetSuccessor(t, i)) {
                        return true;
                    }
                }
            }
            bb = llc::LLVMGetNextBasicBlock(bb);
        }
        false
    }
}

/// A function's instructions, all its blocks.
unsafe fn instructions(f: LLVMValueRef) -> usize {
    let mut n = 0;
    // SAFETY: walking a live, defined function
    unsafe {
        let mut bb = llc::LLVMGetFirstBasicBlock(f);
        while !bb.is_null() {
            let mut i = llc::LLVMGetFirstInstruction(bb);
            while !i.is_null() {
                n += 1;
                i = llc::LLVMGetNextInstruction(i);
            }
            bb = llc::LLVMGetNextBasicBlock(bb);
        }
    }
    n
}

/// `f` made a declaration: a new function of its type and attributes takes
/// its uses and name, and `f` goes.
unsafe fn declaration_of(f: LLVMValueRef) {
    use inkwell::llvm_sys::LLVMAttributeFunctionIndex as FN;
    // SAFETY: replacing a live function of a live module
    unsafe {
        let m = llc::LLVMGetGlobalParent(f);
        let name = CString::new(name_of(f)).unwrap_or_default();
        let ty = llc::LLVMGlobalGetValueType(f);
        let d = llc::LLVMAddFunction(m, c"".as_ptr(), ty);
        for idx in std::iter::once(FN).chain(0..=llc::LLVMCountParams(f)) {
            let n = llc::LLVMGetAttributeCountAtIndex(f, idx) as usize;
            let mut list = vec![std::ptr::null_mut(); n];
            if n > 0 {
                llc::LLVMGetAttributesAtIndex(f, idx, list.as_mut_ptr());
            }
            for a in list {
                llc::LLVMAddAttributeAtIndex(d, idx, a);
            }
        }
        llc::LLVMSetFunctionCallConv(d, llc::LLVMGetFunctionCallConv(f));
        llc::LLVMSetVisibility(d, llc::LLVMGetVisibility(f));
        llc::LLVMReplaceAllUsesWith(f, d);
        llc::LLVMDeleteFunction(f);
        llc::LLVMSetValueName2(d, name.as_ptr(), name.as_bytes().len());
    }
}

/// Link the prepared runtime (`bc`, from [`prepare`]) into `module`,
/// keeping as bodies what the program's functions reach by calls. The
/// runtime takes the module's target triple and data layout (the same
/// target, as the C compiler names it).
pub fn link(module: &Module, bc: &Path) -> Result<(), String> {
    let dest = module.as_mut_ptr();
    // SAFETY: plain LLVM C API calls on live objects; the runtime module is
    // handed to the linker, which frees it, and never used after
    unsafe {
        let rt = read(llc::LLVMGetModuleContext(dest), bc, true)?;
        llc::LLVMSetTarget(rt, llc::LLVMGetTarget(dest));
        llc::LLVMSetDataLayout(rt, llc::LLVMGetDataLayoutStr(dest));
        let fn_index = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
        let export = "wasm-export-name";
        // every external definition: linkonce_odr, which the linker takes
        // only when something refers to it
        let mut taken: HashSet<String> = HashSet::new();
        let mut vars: HashSet<String> = HashSet::new();
        for g in globals(rt) {
            if llc::LLVMIsDeclaration(g) != 0 || llc::LLVMGetLinkage(g) != LLVMLinkage::LLVMExternalLinkage {
                continue;
            }
            let name = name_of(g);
            let is_fn = !llc::LLVMIsAFunction(g).is_null();
            let wasm_export = is_fn && !llc::LLVMGetStringAttributeAtIndex(g, fn_index, export.as_ptr() as *const _, export.len() as u32).is_null();
            if name.is_empty() || name.starts_with("llvm.") || wasm_export {
                continue;
            }
            if !is_fn {
                vars.insert(name.clone());
            }
            llc::LLVMSetLinkage(g, LLVMLinkage::LLVMLinkOnceODRLinkage);
            taken.insert(name);
        }
        keep_call_promises(dest, &taken);
        helpers_call_out(dest, &taken);
        allocas_first(dest);
        let pure = pure_calls(dest, &taken);
        // the calls of the program's own functions (not `main`'s)
        let mut roots = Vec::new();
        let mut program_size = 0;
        let mut f = llc::LLVMGetFirstFunction(dest);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) == 0 && name_of(f) != "main" {
                roots.extend(callees(f).into_iter().filter(|n| taken.contains(n)));
                program_size += instructions(f);
            }
            f = llc::LLVMGetNextFunction(f);
        }
        if inkwell::llvm_sys::linker::LLVMLinkModules2(dest, rt) != 0 {
            return Err("linking the runtime's bitcode into the program failed".into());
        }
        keep_pure(dest, &pure);
        // the bodies those calls reach; the rest, and every variable, the
        // object file's
        // which bodies: the functions the program's calls reach (three
        // calls deep), those with loops first (where the time goes), the
        // nearest first, then small ones to inline; within a budget of
        // instructions in proportion to the program's own, as optimising
        // and compiling a runtime body costs as much as the program's
        let mut budget = program_size.max(BUDGET_MIN);
        let mut seen: HashSet<String> = HashSet::new();
        let mut found: Vec<(bool, usize, usize, String)> = Vec::new();
        let mut level: Vec<String> = roots;
        for depth in 0..REACH {
            let mut next = Vec::new();
            for n in level {
                if !seen.insert(n.clone()) {
                    continue;
                }
                let Ok(cn) = CString::new(n.as_str()) else { continue };
                let f = llc::LLVMGetNamedFunction(dest, cn.as_ptr());
                if f.is_null() || llc::LLVMIsDeclaration(f) != 0 {
                    continue;
                }
                let size = instructions(f);
                let looped = has_loop(f);
                if looped || size <= SMALL {
                    found.push((!looped, depth, size, n));
                }
                next.extend(callees(f).into_iter().filter(|n| taken.contains(n) && !seen.contains(n)));
            }
            level = next;
        }
        found.sort();
        let mut keep: HashSet<String> = HashSet::new();
        for (_, _, size, n) in found {
            if size <= budget {
                budget -= size;
                keep.insert(n);
            }
        }
        let mut f = llc::LLVMGetFirstFunction(dest);
        while !f.is_null() {
            let next = llc::LLVMGetNextFunction(f);
            if llc::LLVMIsDeclaration(f) == 0 && llc::LLVMGetLinkage(f) == LLVMLinkage::LLVMLinkOnceODRLinkage {
                let name = name_of(f);
                if taken.contains(&name) {
                    if keep.contains(&name) {
                        internal(f);
                        // (a name of its own: split into parts for machine
                        // code, a function another part calls is made
                        // external again, and must not meet the object
                        // file's of the same name)
                        let own = CString::new(format!("{name}.mimrt")).unwrap_or_default();
                        llc::LLVMSetValueName2(f, own.as_ptr(), own.as_bytes().len());
                        if has_slots(f) {
                            let noinline = llc::LLVMCreateEnumAttribute(llc::LLVMGetModuleContext(dest), llc::LLVMGetEnumAttributeKindForName(c"noinline".as_ptr(), 8), 0);
                            llc::LLVMAddAttributeAtIndex(f, fn_index, noinline);
                        }
                    } else {
                        declaration_of(f);
                    }
                }
            }
            f = next;
        }
        for g in globals(dest) {
            if llc::LLVMIsAGlobalVariable(g).is_null() || llc::LLVMIsDeclaration(g) != 0 || !vars.contains(&name_of(g)) {
                continue;
            }
            if llc::LLVMIsGlobalConstant(g) != 0 {
                internal(g);
            } else {
                llc::LLVMSetInitializer(g, std::ptr::null_mut());
                llc::LLVMSetLinkage(g, LLVMLinkage::LLVMExternalLinkage);
            }
        }
    }
    Ok(())
}

/// A global: internal, seen whole by the optimizer.
unsafe fn internal(g: LLVMValueRef) {
    // SAFETY: changing a live global's linkage
    unsafe {
        llc::LLVMSetLinkage(g, LLVMLinkage::LLVMInternalLinkage);
        llc::LLVMSetVisibility(g, LLVMVisibility::LLVMDefaultVisibility);
        llc::LLVMSetDLLStorageClass(g, LLVMDLLStorageClass::LLVMDefaultStorageClass);
    }
}

/// The names of the functions a function calls directly.
unsafe fn callees(f: LLVMValueRef) -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: walking a live, defined function
    unsafe {
        let mut bb = llc::LLVMGetFirstBasicBlock(f);
        while !bb.is_null() {
            let mut i = llc::LLVMGetFirstInstruction(bb);
            while !i.is_null() {
                if !llc::LLVMIsACallInst(i).is_null() || !llc::LLVMIsAInvokeInst(i).is_null() {
                    let c = llc::LLVMGetCalledValue(i);
                    if !c.is_null() && !llc::LLVMIsAFunction(c).is_null() {
                        out.push(name_of(c));
                    }
                }
                i = llc::LLVMGetNextInstruction(i);
            }
            bb = llc::LLVMGetNextBasicBlock(bb);
        }
    }
    out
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
unsafe fn keep_call_promises(dest: LLVMModuleRef, defined: &HashSet<String>) {
    use inkwell::llvm_sys::LLVMAttributeFunctionIndex as FN;
    // SAFETY: walking and changing live modules' functions and calls
    unsafe {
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

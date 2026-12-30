//! The runtime inside the optimizer: the runtime's small functions
//! (allocation, a text made from parts, the fast paths of a release) linked
//! into the program's module as LLVM bitcode before the optimisation
//! passes, so they inline into the program's code that calls them.
//!
//! Prepared once per runtime (compiler version, target, flags), by
//! [`prepare`]: the runtime's bitcode, its `static` functions and variables
//! made hidden external symbols (`__mimrt_…`), is compiled into the
//! runtime's object file, linked as before; and from it an import module
//! is cut: the small functions without stack slots of their own, as
//! `available_externally` (their bodies for inlining only, never emitted),
//! the rest declarations. A build ([`link`]) reads only that small module,
//! the linker takes from it what the program calls, and what is not
//! inlined stays a call into the object file: a build optimises and
//! compiles nothing of the runtime it does not inline (linking the whole
//! runtime cost a one-line program 4% and `json` 14% more instructions to
//! build).
//!
//! What the code generator's declarations of runtime functions promise
//! about memory is not kept on their calls (the rest is,
//! `keep_call_promises`): some promise to touch only memory the program
//! cannot see (`mim_loop_open`: a count of the runtime's), which stops
//! being true once the body is in the module (the loops' spare lists were
//! lost, `levenshtein` +41% instructions). What it declares pure
//! (`mim_heap`) stays a call, pure as declared, lifted out of loops
//! (inlined, its first-use registration made it a thread-local lookup in
//! every step of `utf8`'s loop). A function with stack slots of its own is
//! not imported: inlined into a function that calls itself last, its slots
//! stop that call from becoming a jump (`tail_loops` without the IR ran
//! out of Linux's stack). The imported functions follow the program's CPU
//! and features (its target machine), not the ones the C compiler wrote
//! into them, so nothing stops a call into them inlining.

use inkwell::llvm_sys::core as llc;
use inkwell::llvm_sys::prelude::{LLVMModuleRef, LLVMValueRef};
use inkwell::llvm_sys::{LLVMLinkage, LLVMVisibility};
use inkwell::module::Module;
use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::path::Path;

/// The most instructions an imported function has: about what LLVM's
/// inliner takes at -O3 (a cost of 225), so what is imported is what can
/// be inlined, and nothing more is read or optimised.
const IMPORT_MAX: usize = 30;

/// The import's format and choices: part of its file's name, so a cached
/// one made by other rules is never read.
pub const IMPORT_VERSION: &str = "i2-30";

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
/// whole runtime with its `static`s made hidden external symbols
/// (`promoted`, to compile into the runtime's object file) and the import
/// module (`import`). Once per runtime; the driver caches the three.
pub fn prepare(raw: &Path, promoted: &Path, import: &Path) -> Result<(), String> {
    let fn_index = inkwell::llvm_sys::LLVMAttributeFunctionIndex;
    // SAFETY: LLVM C API calls on a module of this function's own context
    unsafe {
        let ctx = llc::LLVMContextCreate();
        let m = read(ctx, raw, false)?;
        // `static`s: hidden external symbols, so an inlined body reaches
        // the object file's own (one heap, one count), not a copy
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
        let p = CString::new(promoted.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        if inkwell::llvm_sys::bit_writer::LLVMWriteBitcodeToFile(m, p.as_ptr()) != 0 {
            return Err(format!("cannot write {}", promoted.display()));
        }
        // the import module: no assembly, constructors or kept lists (the
        // object file has them), small functions as bodies to inline, the
        // rest declarations
        llc::LLVMSetModuleInlineAsm2(m, c"".as_ptr(), 0);
        for name in [c"llvm.global_ctors", c"llvm.global_dtors", c"llvm.used", c"llvm.compiler.used"] {
            let g = llc::LLVMGetNamedGlobal(m, name.as_ptr());
            if !g.is_null() {
                llc::LLVMDeleteGlobal(g);
            }
        }
        let export = "wasm-export-name";
        let mut f = llc::LLVMGetFirstFunction(m);
        while !f.is_null() {
            let next = llc::LLVMGetNextFunction(f);
            if llc::LLVMIsDeclaration(f) == 0 {
                let small = instructions(f) <= IMPORT_MAX;
                let wasm_export = !llc::LLVMGetStringAttributeAtIndex(f, fn_index, export.as_ptr() as *const _, export.len() as u32).is_null();
                let external = llc::LLVMGetLinkage(f) == LLVMLinkage::LLVMExternalLinkage;
                if small && external && !wasm_export && !has_slots(f) && name_of(f) != "main" {
                    for attr in ["target-cpu", "target-features", "tune-cpu"] {
                        llc::LLVMRemoveStringAttributeAtIndex(f, fn_index, attr.as_ptr() as *const _, attr.len() as u32);
                    }
                    llc::LLVMSetLinkage(f, LLVMLinkage::LLVMAvailableExternallyLinkage);
                } else {
                    declaration_of(f);
                }
            }
            f = next;
        }
        for g in globals(m) {
            if llc::LLVMIsAGlobalVariable(g).is_null() || llc::LLVMIsDeclaration(g) != 0 {
                continue;
            }
            match llc::LLVMGetLinkage(g) {
                // (a variable: the object file's; a constant: its value, to fold)
                LLVMLinkage::LLVMExternalLinkage if llc::LLVMIsGlobalConstant(g) == 0 => llc::LLVMSetInitializer(g, std::ptr::null_mut()),
                LLVMLinkage::LLVMExternalLinkage => llc::LLVMSetLinkage(g, LLVMLinkage::LLVMAvailableExternallyLinkage),
                _ => {}
            }
        }
        prune(m);
        // one small module for each function the program can call: it and
        // the imported functions it calls, so a build reads only the ones
        // it calls (the whole import module, read at every build, cost a
        // one-line program 5% more instructions to build)
        let roots: Vec<String> = globals(m).into_iter().filter(|&g| !llc::LLVMIsAFunction(g).is_null() && llc::LLVMGetLinkage(g) == LLVMLinkage::LLVMAvailableExternallyLinkage).map(name_of).filter(|n| n.starts_with("mim_")).collect();
        let mut pack: Vec<(String, Vec<u8>)> = Vec::new();
        for root in roots {
            let c = llc::LLVMCloneModule(m);
            let keep = closure(c, &root);
            let mut f = llc::LLVMGetFirstFunction(c);
            while !f.is_null() {
                let next = llc::LLVMGetNextFunction(f);
                if llc::LLVMGetLinkage(f) == LLVMLinkage::LLVMAvailableExternallyLinkage && !keep.contains(&name_of(f)) {
                    declaration_of(f);
                }
                f = next;
            }
            prune(c);
            let buf = inkwell::llvm_sys::bit_writer::LLVMWriteBitcodeToMemoryBuffer(c);
            let bytes = std::slice::from_raw_parts(llc::LLVMGetBufferStart(buf) as *const u8, llc::LLVMGetBufferSize(buf)).to_vec();
            llc::LLVMDisposeMemoryBuffer(buf);
            llc::LLVMDisposeModule(c);
            pack.push((root, bytes));
        }
        llc::LLVMDisposeModule(m);
        llc::LLVMContextDispose(ctx);
        // the pack: a count, then name, offset and length of each, then the modules
        let mut head = Vec::new();
        head.extend_from_slice(PACK_MAGIC);
        head.extend_from_slice(&(pack.len() as u32).to_le_bytes());
        let index_len: usize = pack.iter().map(|(n, _)| 4 + n.len() + 16).sum();
        let mut off = (head.len() + index_len) as u64;
        for (n, b) in &pack {
            head.extend_from_slice(&(n.len() as u32).to_le_bytes());
            head.extend_from_slice(n.as_bytes());
            head.extend_from_slice(&off.to_le_bytes());
            head.extend_from_slice(&(b.len() as u64).to_le_bytes());
            off += b.len() as u64;
        }
        for (_, b) in &pack {
            head.extend_from_slice(b);
        }
        std::fs::write(import, head).map_err(|e| format!("cannot write {}: {e}", import.display()))?;
    }
    Ok(())
}

const PACK_MAGIC: &[u8] = b"MIMRTIX1";

/// What nothing in a module uses, gone (declarations, local symbols, and
/// imported functions not named `mim_`, which the program never calls).
unsafe fn prune(m: LLVMModuleRef) {
    // SAFETY: deleting unused globals of a live module
    unsafe {
        loop {
            let mut gone = false;
            for g in globals(m) {
                let linkage = llc::LLVMGetLinkage(g);
                let local = matches!(linkage, LLVMLinkage::LLVMInternalLinkage | LLVMLinkage::LLVMPrivateLinkage);
                let inner = linkage == LLVMLinkage::LLVMAvailableExternallyLinkage && !name_of(g).starts_with("mim_");
                if llc::LLVMGetFirstUse(g).is_null() && (llc::LLVMIsDeclaration(g) != 0 || local || inner) {
                    if llc::LLVMIsAFunction(g).is_null() {
                        llc::LLVMDeleteGlobal(g);
                    } else {
                        llc::LLVMDeleteFunction(g);
                    }
                    gone = true;
                }
            }
            if !gone {
                break;
            }
        }
    }
}

/// The imported functions `root` calls, itself included, all the way down.
unsafe fn closure(m: LLVMModuleRef, root: &str) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut todo = vec![root.to_string()];
    // SAFETY: walking a live module's functions
    unsafe {
        while let Some(n) = todo.pop() {
            if !seen.insert(n.clone()) {
                continue;
            }
            let Ok(cn) = CString::new(n) else { continue };
            let f = llc::LLVMGetNamedFunction(m, cn.as_ptr());
            if f.is_null() || llc::LLVMIsDeclaration(f) != 0 {
                continue;
            }
            let mut bb = llc::LLVMGetFirstBasicBlock(f);
            while !bb.is_null() {
                let mut i = llc::LLVMGetFirstInstruction(bb);
                while !i.is_null() {
                    for k in 0..llc::LLVMGetNumOperands(i).max(0) as u32 {
                        let o = llc::LLVMGetOperand(i, k);
                        if !o.is_null() && !llc::LLVMIsAFunction(o).is_null() && llc::LLVMGetLinkage(o) == LLVMLinkage::LLVMAvailableExternallyLinkage {
                            todo.push(name_of(o));
                        }
                    }
                    i = llc::LLVMGetNextInstruction(i);
                }
                bb = llc::LLVMGetNextBasicBlock(bb);
            }
        }
    }
    seen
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

/// Link the runtime's import module (`bc`, from [`prepare`]) into
/// `module`: the linker takes the bodies the program calls, for inlining.
/// The runtime takes the module's target triple and data layout (the same
/// target, as the C compiler names it).
pub fn link(module: &Module, bc: &Path) -> Result<(), String> {
    let pack = std::fs::read(bc).map_err(|e| format!("cannot read the runtime's import {}: {e}", bc.display()))?;
    let bad = || format!("the runtime's import {} is damaged", bc.display());
    if !pack.starts_with(PACK_MAGIC) {
        return Err(bad());
    }
    let u32_at = |o: usize| pack.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let u64_at = |o: usize| pack.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as usize);
    let mut index: std::collections::HashMap<&str, (usize, usize)> = std::collections::HashMap::new();
    let mut at = PACK_MAGIC.len();
    let count = u32_at(at).ok_or_else(bad)?;
    at += 4;
    for _ in 0..count {
        let n = u32_at(at).ok_or_else(bad)?;
        let name = pack.get(at + 4..at + 4 + n).and_then(|b| std::str::from_utf8(b).ok()).ok_or_else(bad)?;
        let (off, len) = (u64_at(at + 4 + n).ok_or_else(bad)?, u64_at(at + 12 + n).ok_or_else(bad)?);
        if off + len > pack.len() {
            return Err(bad());
        }
        index.insert(name, (off, len));
        at += 20 + n;
    }
    let dest = module.as_mut_ptr();
    // SAFETY: plain LLVM C API calls on live objects; each runtime module is
    // handed to the linker, which frees it, and never used after
    unsafe {
        // the runtime functions the program declares that can be imported
        let mut wanted = Vec::new();
        let mut f = llc::LLVMGetFirstFunction(dest);
        while !f.is_null() {
            if llc::LLVMIsDeclaration(f) != 0 && let Some(&(off, len)) = index.get(name_of(f).as_str()) {
                wanted.push((name_of(f), off, len));
            }
            f = llc::LLVMGetNextFunction(f);
        }
        if wanted.is_empty() {
            return Ok(());
        }
        let taken: HashSet<String> = wanted.iter().map(|w| w.0.clone()).collect();
        keep_call_promises(dest, &taken);
        helpers_call_out(dest, &taken);
        allocas_first(dest);
        let pure = pure_calls(dest, &taken);
        let ctx = llc::LLVMGetModuleContext(dest);
        for (_, off, len) in wanted {
            let buf = llc::LLVMCreateMemoryBufferWithMemoryRangeCopy(pack[off..].as_ptr() as *const _, len, c"mimrt".as_ptr());
            let mut rt = std::ptr::null_mut();
            if inkwell::llvm_sys::bit_reader::LLVMGetBitcodeModuleInContext2(ctx, buf, &mut rt) != 0 {
                return Err(bad());
            }
            llc::LLVMSetTarget(rt, llc::LLVMGetTarget(dest));
            llc::LLVMSetDataLayout(rt, llc::LLVMGetDataLayoutStr(dest));
            if inkwell::llvm_sys::linker::LLVMLinkModules2(dest, rt) != 0 {
                return Err("linking the runtime's bitcode into the program failed".into());
            }
        }
        keep_pure(dest, &pure);
    }
    Ok(())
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

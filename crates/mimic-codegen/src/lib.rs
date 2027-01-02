//! LLVM code generation (via inkwell), driven by static types.
//!
//! Every function is compiled once per *specialisation*: the argument types
//! it is called with (see `mimic_check::types`). Within a specialisation,
//! `i64`, `f64` and `bool` values live unboxed in registers (`i64`, `double`,
//! `i1`); everything else — arrays, strings, values whose type is only known
//! at run time (`Dyn`) — is a `mim_val*` handle into the runtime array layer.
//!
//! Ownership of handles follows one rule: runtime calls and Mimic functions
//! **borrow** their arguments and return an **owned** (+1) value. `let`
//! bindings own their value and release it at scope exit; reads of immutable
//! bindings are borrowed; reads of `mut` bindings are retained.
//!
//! Each specialisation comes in up to three kinds:
//! * `Plain`   — ordinary typed native code;
//! * `NetWrap` — the entry of a net-compiled function: runs it as an
//!   interaction net (parallel by default);
//! * `Native`  — depth-counted native body used by the runtime's native
//!   fallback and by native-to-native recursion.
//!
//! Boxed-ABI thunks (`ptr f(ptr…)`) connect typed code to the runtime:
//! `¨` callbacks, the net's native table, and library exports.

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::intrinsics::Intrinsic;
use inkwell::module::{Linkage, Module};
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple};
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, PointerType};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FloatValue, FunctionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate, OptimizationLevel};
use inkwell::basic_block::BasicBlock;
use mimic_check::types::{self, El, Key, Spec, Ty, id};
use mimic_check::{FnId, FnKind, ModId, Program, Resolved, TypeId};
use mimic_syntax::ast::*;
use mimic_syntax::glyphs::Prim;
use std::collections::{HashMap, HashSet};
use std::fmt::Display;
use std::path::Path;
use std::rc::Rc;

mod assoc;
mod rtlink;
mod cold;
mod forkjoin;
mod ir;
mod owned;
mod fuse;
mod range;
mod elems;
mod gpu;
mod gpufn;
mod dbg;
mod simd;
mod narrow;
mod view;
mod stack;
mod chars;
mod borrow;
mod into;
mod bview;
mod same;
mod regs;
mod hoist;
mod guard;
mod tape;
mod bases;
mod memo;
mod dispatch;
mod loops;
pub mod tonet;

pub struct Settings {
    /// LLVM target triple; `None` = host.
    pub triple: Option<String>,
    /// A build for this machine: its CPU and features are the defaults (also
    /// with a triple, as on Windows, where the host triple is MinGW's).
    pub native: bool,
    pub opt_level: u8,
    /// Emit the runtime leak check at exit (debug builds).
    pub leak_check: bool,
    /// The memory check (debug builds, with a runtime built for it): every
    /// release goes to the runtime, which marks what it frees, so no value
    /// is freed by compiled code out of its sight.
    pub memcheck: bool,
    /// Emit a C `main` that calls `<root>::main::main`.
    pub emit_main: bool,
    /// Keep `pub` functions externally visible (library builds).
    pub export_pub: bool,
    /// Compile pure functions to interaction nets (parallel by default).
    pub use_net: bool,
    /// CPU model; `None` = the host CPU for native builds, `generic` otherwise.
    pub cpu: Option<String>,
    /// LLVM feature string (`+d,+m,-sse4.2`); `None` = the CPU's defaults.
    pub features: Option<String>,
    /// Target ABI name (`lp64d`, `ilp32f`, `elfv2`…), as Clang chooses it.
    pub abi: Option<String>,
    /// No fused multiply-add: `a * b + c` rounds twice, the same on every
    /// CPU (`--strict-math`). Off by default: like C compilers, Mimic fuses
    /// them within an expression (faster; can differ in the last bits).
    pub strict_math: bool,
    /// `--fast-math`: float `+ - × ÷` and reductions may be regrouped (so
    /// vectorised), divisions use reciprocals, math functions approximate,
    /// zero's sign is ignored. Never "no NaN / no infinity": LLVM could then
    /// drop bounds checks on indices computed from floats.
    pub fast_math: bool,
    /// Debug information (DWARF): debug builds (dbg.rs).
    pub debug_info: bool,
    /// Frame pointers in every function, so a sampling profiler can walk
    /// the stack (`mimic profile`).
    pub frame_pointers: bool,
    /// Count how often each line of the program's own code runs
    /// (`mimic test --coverage`): a counter per line, a map of them next to
    /// the object file (`.covmap`), and the runtime writes the counts.
    pub coverage: bool,
    /// Machine code for a large module in parts at once, one object per
    /// part (the toolchain's split_codegen); `None`: one object.
    pub split: Option<SplitFn>,
    /// Machine code cached per function in a directory (the toolchain's
    /// cached_codegen): an unoptimised build (`mimic run`, debug builds)
    /// compiles only the functions whose code changed since a build made
    /// the others' objects. `None`: every function compiled.
    pub object_cache: Option<(CachedFn, std::path::PathBuf)>,
    /// Settings of the target machine the C API cannot set (as
    /// `LLVMTargetMachineRef`; the toolchain's use_init_array).
    pub tune: Option<unsafe fn(*mut std::ffi::c_void)>,
    /// A test build: a `main` that lists and runs the program's tests
    /// (`test "…" { }`; see mim_test_main) instead of `main::main`.
    pub tests: bool,
    /// The runtime's LLVM bitcode, linked into the program's module before
    /// the optimisation passes (rtlink.rs); `None`: the runtime is linked
    /// as an object file afterwards.
    pub runtime_bc: Option<std::path::PathBuf>,
    /// `--size`: the program optimised for size (every function `minsize`,
    /// the runtime's with it, and the O2 pipeline: LLVM's `Oz`; functions
    /// not aligned to 64 bytes) instead of speed.
    pub size: bool,
    /// Profile-guided optimisation (`mimic build --profile`): the module
    /// instrumented to count what runs, or optimised with those counts.
    pub pgo: Option<Pgo>,
}

/// Run the optimisation pipeline (as `LLVMModuleRef`, `LLVMTargetMachineRef`,
/// the pipeline) instrumenting the module (`None`) or with the counts of an
/// indexed profile (`Some`); how many of its functions no longer match.
pub type PgoFn = unsafe fn(*mut std::ffi::c_void, *mut std::ffi::c_void, &str, Option<&std::path::Path>) -> Result<usize, String>;

/// Profile-guided optimisation of a release build (Settings::pgo).
pub struct Pgo {
    /// The counts (an indexed .profdata); `None`: instrument the program
    /// to write them.
    pub profile: Option<std::path::PathBuf>,
    /// The toolchain's pipeline with profiles (run_passes_pgo).
    pub run: PgoFn,
    /// Set by the build: functions whose counts no longer match the code
    /// (the profile made before they changed; their counts are ignored).
    pub stale: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

type R<T> = Result<T, String>;

trait OrStr<T> {
    fn s(self) -> R<T>;
}
impl<T, E: Display> OrStr<T> for Result<T, E> {
    fn s(self) -> R<T> {
        self.map_err(|e| e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Plain,
    NetWrap,
    Native,
    /// Plain, never opening a fork-join region (see forkjoin.rs).
    Seq,
    /// Native, never opening a fork-join region.
    NativeSeq,
    /// Inside a fork-join region: independent calls run in parallel while
    /// the hidden fork depth is below `mim_fj_cut`.
    Fork,
}

impl Kind {
    /// Has the hidden trailing `i32` depth argument.
    fn has_depth(self) -> bool {
        matches!(self, Kind::Native | Kind::NativeSeq | Kind::Fork)
    }
}

/// Write machine code for an optimised module (as `LLVMModuleRef`, with an
/// `LLVMTargetMachineRef`) in parts, one object per path; how many it wrote.
pub type SplitFn = unsafe fn(*mut std::ffi::c_void, *mut std::ffi::c_void, &[std::path::PathBuf]) -> Result<usize, String>;

/// Machine code per function, cached (as `LLVMModuleRef`,
/// `LLVMTargetMachineRef`, the cache's directory, the build's own for when
/// the cache cannot be written, what else the objects depend on): the
/// objects to link and the names of the parts compiled, or `None` when the
/// module must be compiled the usual way.
pub type CachedFn = unsafe fn(*mut std::ffi::c_void, *mut std::ffi::c_void, &Path, &Path, &str) -> Result<Option<(Vec<std::path::PathBuf>, Vec<String>)>, String>;

/// The options given to LLVM's command line, once per process (they change
/// the machine code, so a cached object's key holds them).
const LLVM_ARGS: [&std::ffi::CStr; 4] = [c"mimic", c"-x86-cmov-converter=false", c"-disable-cgp-select2branch", c"-aarch64-enable-global-isel-at-O=-1"];

/// Compile the checked program to a native object file (and optionally
/// textual LLVM IR and the generated interaction nets). Returns the file
/// written: the object, or — for backends that only emit assembly, such as
/// NVPTX — the assembly next to it (`.ptx` / `.s`).
/// Returns the files written: the object (or assembly), then any further
/// parts of it (see Settings::split).
/// A decision about where a piece of code runs, as code generation made it
/// (for `mimic why` and the labels editors show).
#[derive(Clone, Debug)]
pub struct Decision {
    /// The function it is in.
    pub fid: Option<mimic_check::FnId>,
    /// The file (index into `Program::files`) and the code it is about.
    pub file: usize,
    pub span: mimic_syntax::Span,
    /// `parallel`, `gpu`, `task`, `ordered`, `fused`, `simd`, `net`, `waits`
    pub kind: &'static str,
    /// Why, and what would change it.
    pub why: String,
}

thread_local! {
    /// Decisions being recorded (see `plan`); `None` in ordinary builds.
    static DECISIONS: std::cell::RefCell<Option<Vec<Decision>>> = const { std::cell::RefCell::new(None) };
}

/// The interaction nets of a program's pure functions (`mimic net show`):
/// the book as the runtime gets it, the book before compile-time
/// reduction, and each compiled function with its definition's name and
/// whether native code enters it through the net.
pub fn nets(p: &Program) -> (mimic_net::Book, mimic_net::Book, Vec<(mimic_check::FnId, String, bool)>) {
    let purity = mimic_check::Purity::analyze(p);
    let mut np = tonet::plan_unreduced(p, &purity);
    let before = np.book.clone();
    np.book.pre_reduce();
    let mut fns: Vec<_> = np.def_index.keys().map(|&f| (f, tonet::def_name(p, f), np.entered.contains(&f))).collect();
    fns.sort();
    (np.book, before, fns)
}

/// The function symbols of a built program (Mach-O, ELF or COFF), with
/// their addresses, sorted: `mimic profile` names sampled addresses by them.
/// (A local symbol made global when the module was written in parts
/// carries the suffix the split gave it, `.mim`, or `.mim.<16 hex digits>`
/// for a variable of the cache of machine code, see shim.cpp: left out, so
/// it is named as written.)
pub fn symbols(path: &Path) -> R<Vec<(u64, String)>> {
    fn unsplit(n: String) -> String {
        if let Some(base) = n.strip_suffix(".mim") {
            return base.to_string();
        }
        match n.len().checked_sub(21) {
            Some(at) if n.is_char_boundary(at) && n[at..].starts_with(".mim.") && n[at + 5..].bytes().all(|c| c.is_ascii_hexdigit()) => n[..at].to_string(),
            _ => n,
        }
    }
    let buf = inkwell::memory_buffer::MemoryBuffer::create_from_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let bin = buf.create_binary_file(None).map_err(|e| format!("cannot read the symbols of {}: {e}", path.display()))?;
    let mut out = Vec::new();
    if let Some(mut syms) = bin.get_symbols() {
        while let Some(sym) = syms.next_symbol() {
            let Some(name) = sym.get_name() else { continue };
            let addr = sym.get_address();
            if addr != 0 {
                out.push((addr, unsplit(name.to_string_lossy().into_owned())));
            }
        }
    }
    out.sort();
    out.dedup_by_key(|(a, _)| *a);
    Ok(out)
}

/// Every decision about where code runs, made by compiling `p` as a build
/// with `settings` would, but stopping before LLVM optimises or writes
/// anything.
pub fn plan(p: &Program, settings: &Settings) -> R<Vec<Decision>> {
    DECISIONS.with(|d| *d.borrow_mut() = Some(Vec::new()));
    let r = compile_inner(p, settings, Path::new(""), None, None, true);
    let log = DECISIONS.with(|d| d.borrow_mut().take()).unwrap_or_default();
    r.map(|_| log)
}

/// Turns the record fields stored as bytes off when a compile ends, however
/// it ends.
struct ByteFieldsOff<'a>(&'a Program);

impl Drop for ByteFieldsOff<'_> {
    fn drop(&mut self) {
        types::set_byte_fields(self.0, &HashSet::new());
    }
}

/// The target machine a native build's code is made for: LLVM's default
/// triple, this machine's CPU and its features (`+avx2,-avx512f,…`; empty
/// on some systems, where the CPU's name says them).
pub fn host_target() -> (String, String, String) {
    (TargetMachine::get_default_triple().as_str().to_string_lossy().into_owned(), TargetMachine::get_host_cpu_name().to_string(), TargetMachine::get_host_cpu_features().to_string())
}

pub fn compile(p: &Program, settings: &Settings, obj: &Path, ir: Option<&Path>, net_out: Option<&Path>) -> R<Vec<std::path::PathBuf>> {
    compile_inner(p, settings, obj, ir, net_out, false)
}

fn compile_inner(p: &Program, settings: &Settings, obj: &Path, ir: Option<&Path>, net_out: Option<&Path>, plan_only: bool) -> R<Vec<std::path::PathBuf>> {
    let mut clock = Clock::new();
    // once per process: LLVM's command line (its target registry, filled
    // below, is not safe to fill from several threads at once)
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // (arm64: unoptimised code, debug builds and `mimic run`, made by
        // the fast instruction selector, as on x86, not GlobalISel, LLVM's
        // default there: 7% fewer instructions to build the 10,000-line
        // program, 11% of its machine code. Optimised code never uses
        // GlobalISel on arm64, so release builds are the same)
        // x86: keep `cmov` for a select on the loop's critical path, as
        // the data decides it (`⌊` of a dynamic-programming cell): LLVM's
        // converter turned levenshtein's into branches the data mispredicts
        // (+35–60% on x86; arm64 keeps `csel` anyway). Nor a select into
        // a branch before it, for an arm thought costly to compute: a
        // fact turning `(s - 1) ⌈ 0` into a saturating subtract made
        // traffic's select on a hash a branch mispredicted one time in
        // four (+30% on Zen 5)
        let mut args: Vec<*const std::ffi::c_char> = LLVM_ARGS.map(|a| a.as_ptr()).to_vec();
        // (loops.rs: blocks only jumped to start a 64-byte line; not on
        // Windows on Arm, whose unwind tables need each function's length
        // when assembling, which padding inside it is not)
        let t = settings.triple.clone().unwrap_or_else(|| TargetMachine::get_default_triple().as_str().to_string_lossy().into_owned());
        // (nor `--size` builds, which want no padding)
        let extra = loops::llvm_arg().filter(|_| !settings.size && !(t.contains("windows") && !t.starts_with("x86_64")));
        if let Some(e) = &extra {
            args.push(e.as_ptr());
        }
        unsafe { inkwell::llvm_sys::support::LLVMParseCommandLineOptions(args.len() as i32, args.as_ptr(), std::ptr::null()) };
    });
    let triple = match &settings.triple {
        Some(t) => TargetTriple::create(t),
        None => TargetMachine::get_default_triple(),
    };
    init_target(&triple.as_str().to_string_lossy());
    let target = Target::from_triple(&triple).s()?;
    let (mut cpu, mut features) = if settings.native {
        (TargetMachine::get_host_cpu_name().to_string(), TargetMachine::get_host_cpu_features().to_string())
    } else {
        (String::new(), String::new()) // LLVM's default CPU for the triple
    };
    if let Some(c) = &settings.cpu {
        cpu = c.clone();
        if settings.features.is_none() && settings.native {
            features.clear(); // an explicit CPU replaces the host's feature list
        }
    }
    if let Some(f) = &settings.features {
        features = f.clone();
    }
    if std::env::var_os("MIMIC_DEBUG_CPU").is_some() {
        eprintln!("mimic: code for {} cpu={} features={}", triple.as_str().to_string_lossy(), if cpu.is_empty() { "(default)" } else { &cpu }, features);
    }
    let level = match settings.opt_level {
        0 => OptimizationLevel::None,
        1 => OptimizationLevel::Less,
        2 => OptimizationLevel::Default,
        _ => OptimizationLevel::Aggressive,
    };
    let mut opts = inkwell::targets::TargetMachineOptions::new()
        .set_cpu(&cpu)
        .set_features(&features)
        .set_level(level)
        // embedded Xtensa has no position-independent code model
        .set_reloc_mode(if triple.as_str().to_string_lossy().starts_with("xtensa") { RelocMode::Static } else { RelocMode::PIC })
        .set_code_model(CodeModel::Default);
    if let Some(abi) = &settings.abi {
        opts = opts.set_abi(abi);
    }
    let tm = target
        .create_target_machine_from_options(&triple, opts)
        .ok_or_else(|| format!("LLVM cannot create a target machine for `{}`", triple.as_str().to_string_lossy()))?;
    if let Some(tune) = settings.tune {
        // SAFETY: a live target machine, used by nothing else yet
        unsafe { tune(tm.as_mut_ptr() as *mut std::ffi::c_void) };
    }

    let ctx = Context::create();
    let module = ctx.create_module(&p.root_package);
    module.set_triple(&triple);
    module.set_data_layout(&tm.get_target_data().get_data_layout());

    clock.mark("llvm set up");
    let purity = mimic_check::Purity::analyze(p);
    let plan = if settings.use_net { tonet::plan(p, &purity) } else { tonet::NetPlan::default() };
    if let Some(path) = net_out {
        std::fs::write(path, plan.book.to_string()).s()?;
    }

    // Specialisations to infer: the entry point, library exports, and a fully
    // dynamic version of every net-compiled function (the native table's fallback).
    let mut roots: Vec<Key> = Vec::new();
    if settings.emit_main
        && !settings.tests
        && let Some(e) = p.entry()
    {
        roots.push((e, vec![]));
    }
    let tests = if settings.tests { types::tests(p) } else { Vec::new() };
    for (f, _) in &tests {
        roots.push((*f, vec![]));
    }
    let exports: Vec<usize> = if settings.export_pub {
        p.fns
            .iter()
            .enumerate()
            .filter(|(_, f)| f.is_pub && !f.is_extern() && p.mods[f.module].package == p.root_package)
            .map(|(i, _)| i)
            .collect()
    } else {
        Vec::new()
    };
    for f in &exports {
        roots.push((*f, vec![Ty::Dyn; p.fns[*f].arity()]));
    }
    // `extern "C" fn`: exported to C in every kind of build
    let c_exports: Vec<usize> = p
        .fns
        .iter()
        .enumerate()
        .filter(|(_, f)| matches!(&f.kind, FnKind::User(d) if d.export_c) && p.mods[f.module].package == p.root_package)
        .map(|(i, _)| i)
        .collect();
    for f in &c_exports {
        roots.push((*f, vec![Ty::Dyn; p.fns[*f].arity()]));
    }
    // (a net definition's native fallback calls the versions typed code
    // made, `dispatch_thunk`: every parameter declared, the declared one,
    // its arguments converted; else the one whose kinds the arguments have.
    // A dynamic version only where dynamic code calls the function)
    for f in plan.def_index.keys() {
        if let Some(k) = declared_key(p, *f) {
            roots.push(k);
        }
    }
    let t_infer = std::time::Instant::now();
    let tinfo = types::infer(p, &roots);
    let t_infer = t_infer.elapsed();
    clock.mark("specialisations");
    if let Some(e) = tinfo.errors.first() {
        return Err(format!("type error: {}", e.diag.msg));
    }
    let mut specs: HashMap<Key, Rc<Spec>> = tinfo.specs.into_iter().map(|(k, s)| (k, Rc::new(s))).collect();
    let mut elems = if settings.opt_level >= 2 { elems::analyse(p, &specs) } else { elems::Elems::default() };
    // (`--verify-opt`: the numbers these facts prove bytes where they are
    // written, checked there; the first analysis's, which the second
    // inference's byte lists rest on)
    let mut vo_bytes: HashSet<usize> = if mimic_ir::verify_opt() { elems.proven.clone() } else { HashSet::new() };
    // (record fields stored as bytes, below: for this compile only)
    let _byte_fields = ByteFieldsOff(p);
    // lists of whole numbers proven to hold bytes only: typed `[u8]` for
    // this compile (stored as bytes, read as the same numbers), by a second
    // inference, run only when there are some (MIMIC_BYTE_LISTS=0: none)
    if settings.opt_level >= 2 && std::env::var("MIMIC_BYTE_LISTS").map_or(true, |v| v != "0") {
        let mut slots = elems.byte_slots(p, &specs);
        if std::env::var("MIMIC_ELEMS").is_ok() {
            eprintln!(
                "mimic: byte lists: {} lets, parameters {:?}, results {:?}, result parts {:?}, fields {:?}",
                slots.lets.len(),
                slots.params.iter().map(|(f, i)| format!("{}#{i}", p.fn_path(*f).join("::"))).collect::<Vec<_>>(),
                slots.rets.iter().map(|f| p.fn_path(*f).join("::")).collect::<Vec<_>>(),
                slots.ret_parts.iter().map(|(f, j)| format!("{}.{j}", p.fn_path(*f).join("::"))).collect::<Vec<_>>(),
                slots.fields.iter().map(|(t, k)| format!("{}.{k}", p.types[*t as usize].name)).collect::<Vec<_>>()
            );
        }
        // (six times at most: a function the bytes made less typed, a
        // list of bytes met by one of i64 in a `concat`, has its slots
        // dropped, and so does a parameter, result, field or result part
        // that converts)
        for _ in 0..6 {
            if slots.is_empty() {
                break;
            }
            // (lists written out that are all a slot is handed: made as
            // its bytes, for the slots still kept)
            slots.literals = elems::slot_literals(p, &specs, &slots);
            let t_again = std::time::Instant::now();
            let again = types::infer_with_bytes(p, &roots, slots.clone());
            if std::env::var("MIMIC_ELEMS").is_ok() {
                eprintln!("mimic: byte lists: inference {:.1} ms, again {:.1} ms", t_infer.as_secs_f64() * 1e3, t_again.elapsed().as_secs_f64() * 1e3);
            }
            if !again.errors.is_empty() {
                break;
            }
            // (by function: a specialisation's key changes with its
            // parameters' types)
            let dynamic = |s: &Spec| s.exprs.values().filter(|t| matches!(t, Ty::Dyn | Ty::Arr(El::Dyn, _))).count();
            let mut before: HashMap<mimic_check::FnId, usize> = HashMap::new();
            for (k, s) in &specs {
                *before.entry(k.0).or_default() += dynamic(s);
            }
            let mut after: HashMap<mimic_check::FnId, usize> = HashMap::new();
            for (k, s) in &again.specs {
                *after.entry(k.0).or_default() += dynamic(s);
            }
            let worse_fns: HashSet<mimic_check::FnId> = after.iter().filter(|(f, n)| **n > before.get(*f).copied().unwrap_or(0)).map(|(f, _)| *f).collect();
            let worse: Vec<&Key> = specs.keys().filter(|k| worse_fns.contains(&k.0)).collect();
            if worse_fns.is_empty() {
                // a parameter, result or `let` handed a list not made as
                // bytes converts it, at every call for the first two
                // (`[c]` returned, made of i64s), and a value made for a
                // slot can lose its quicker way (a `flatten` joined at its
                // size grown piece by piece instead): no slot
                let again: HashMap<Key, Rc<Spec>> = again.specs.into_iter().map(|(k, s)| (k, Rc::new(s))).collect();
                let mut converting = false;
                for (c, k, e) in elems::crossings(p, &again) {
                    let slotted = match c {
                        elems::Cross::Param(f, i) => slots.params.contains(&(f, i)),
                        elems::Cross::Ret(f) => slots.rets.contains(&f),
                        elems::Cross::Let(st) => slots.lets.contains(&st),
                        elems::Cross::RetPart(f, j) => slots.ret_parts.contains(&(f, j)),
                        elems::Cross::Field(t, j) => slots.fields.contains(&(t, j)),
                    };
                    let given = again.get(&k).and_then(|s| s.exprs.get(&e)).copied();
                    let bytes = match c {
                        // (the tuple returned: its part)
                        elems::Cross::RetPart(_, j) => match given {
                            Some(Ty::Tup(t)) => matches!(types::tuple_elems(t).get(j), Some(Ty::Arr(El::U8, _))),
                            // (the part of a tuple written out)
                            g => matches!(g, Some(Ty::Arr(El::U8, _))),
                        },
                        _ => matches!(given, Some(Ty::Arr(El::U8, _))),
                    };
                    // (a `concat` or `push` typed bytes handed where no
                    // bytes are wanted: not typed so, `ByteSlots::concats`)
                    if !slotted && bytes && slots.concats.remove(&e) {
                        converting = true;
                    }
                    if slotted && !bytes {
                        if std::env::var("MIMIC_ELEMS").is_ok() {
                            eprintln!("mimic: byte lists: {c:?} given {} in {}", given.map_or("?".into(), |t| types::show(p, t)), p.fn_path(k.0).join("::"));
                        }
                        converting = true;
                        match c {
                            elems::Cross::RetPart(f, j) => {
                                slots.ret_parts.remove(&(f, j));
                            }
                            elems::Cross::Field(t, j) => {
                                slots.fields.remove(&(t, j));
                            }
                            elems::Cross::Param(f, i) => {
                                slots.params.remove(&(f, i));
                            }
                            elems::Cross::Ret(f) => {
                                slots.rets.remove(&f);
                            }
                            elems::Cross::Let(st) => {
                                slots.lets.remove(&st);
                            }
                        }
                    }
                }
                // (and one read where numbers of eight bytes are stored)
                for (c, k, e) in elems::outflows(p, &again, &slots.fields) {
                    if !matches!(again.get(&k).and_then(|s| s.exprs.get(&e)), Some(Ty::Arr(El::U8, _))) {
                        continue;
                    }
                    let dropped = match c {
                        elems::Cross::Param(f, i) => slots.params.remove(&(f, i)),
                        elems::Cross::Ret(f) => slots.rets.remove(&f),
                        elems::Cross::Let(st) => slots.lets.remove(&st),
                        elems::Cross::RetPart(..) | elems::Cross::Field(..) => false,
                    };
                    converting |= dropped;
                }
                if converting {
                    continue;
                }
                specs = again;
                // (the fields stay bytes for the code made from these types)
                types::set_byte_fields(p, &slots.fields);
                elems = elems::analyse(p, &specs);
                break;
            }
            if std::env::var("MIMIC_ELEMS").is_ok() {
                eprintln!("mimic: byte lists: less typed: {:?}", worse_fns.iter().map(|f| p.fn_path(*f).join("::")).collect::<Vec<_>>());
            }
            for k in worse {
                if let Some(s) = specs.get(k) {
                    slots.lets.retain(|l| !s.lets.contains_key(l));
                }
                slots.params.retain(|(f, _)| *f != k.0);
                slots.rets.remove(&k.0);
                slots.ret_parts.retain(|(f, _)| *f != k.0);
                // (fields: any function may read them; all dropped)
                slots.fields.clear();
                // (and the functions it calls with a list of bytes)
                for c in specs.get(k).map(|s| s.calls.values().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                    slots.rets.remove(&c.0);
                    slots.params.retain(|(f, _)| *f != c.0);
                    slots.ret_parts.retain(|(f, _)| *f != c.0);
                }
            }
        }
    }

    if mimic_ir::verify_opt() {
        vo_bytes.extend(elems.proven.iter().copied());
    }
    clock.mark("analyses");
    let main_file = p.files.iter().find(|f| f.package == p.root_package).map(|f| f.path.clone()).unwrap_or_else(|| "main.mim".into());
    let dbg = settings.debug_info.then(|| dbg::Dbg::new(&module, &ctx, &main_file, settings.opt_level >= 2));
    let mut cg = Cg {
        dbg,
        ctx: &ctx,
        module,
        b: ctx.create_builder(),
        p,
        ptr: ctx.ptr_type(AddressSpace::default()),
        size: match tm.get_target_data().get_pointer_byte_size(None) {
            2 => ctx.i16_type(),
            4 => ctx.i32_type(),
            _ => ctx.i64_type(),
        },
        specs,
        fns: HashMap::new(),
        thunks: HashMap::new(),
        own_thunks: HashMap::new(),
        queue: Vec::new(),
        purity,
        fn_descs: HashMap::new(),
        plan,
        net_ensure: None,
        cur_fn: None,
        cur_mod: 0,
        cur_fid: None,
        stack_out: None,
        cycles: None,
        ir_inlined: Vec::new(),
        hint_saved: Vec::new(),
        cur_spec: None,
        cur_ret: Ty::Unit,
        ret_what: String::new(),
        ret_floats: false,
        scopes: Vec::new(),
        native_frame: false,
        cur_depth: None,
        lambdas: 0,
        descs: Default::default(),
        lazies: Vec::new(),
        sunk: Vec::new(),
        futures: Vec::new(),
        schemas: HashMap::new(),
        opt_level: settings.opt_level,
        memcheck: settings.memcheck,
        profiling: settings.frame_pointers,
        cov: settings.coverage.then(HashMap::new),
        cov_order: Vec::new(),
        contract: !settings.strict_math,
        fast: settings.fast_math,
        exit_fid: None,
        building_literal: false,
        body_exit: None,
        tail_calls: HashMap::new(),
        tail_fns: std::collections::HashSet::new(),
        kernels: Vec::new(),
        ir_exit_top: Vec::new(),
        reg_lists: std::collections::HashMap::new(),
        reg_bytes: std::collections::HashSet::new(),
        in_assoc: false,
        ir_index: None,
        ir_ranges: std::collections::HashMap::new(),
        ir_ranges0: std::collections::HashMap::new(),
        ir_len_ge: Vec::new(),
        ir_nonneg: Vec::new(),
        ir_small: Vec::new(),
        ir_kinded: Vec::new(),
        ir_loops: Default::default(),
        ir_tuples: std::collections::HashMap::new(),
        below: Vec::new(),
        ge: Vec::new(),
        kinded: Vec::new(),
        pending_below: None,
        pending_iota: None,
        pending_stack: None,
        hdr_pre: HashMap::new(),
        hdr_use: None,
        iv32: false,
        rt_skip: false,
        narrow_bytes: false,
        bytes_known: false,
        vo_bytes,
        vo_at: std::cell::Cell::new(mimic_syntax::Span::default()),
        vo_fn: String::new(),
        fail_sites: Default::default(),
        pending_split: None,
        split: None,
        split_ij: None,
        elems,
        elem_slots: HashMap::new(),
        ir_elems: HashMap::new(),
        ir_tuple_elems: HashMap::new(),
        reg_u8: false,
        recs_out: None,
        recs_made: false,
        recs_store: None,
        record_into: None,
        recs_into_fn: None,
        recs_into: None,
        recs_slots: HashMap::new(),
        ir_seeds: HashMap::new(),
        ir_unmade: HashMap::new(),
        ir_recs: HashSet::new(),
        ast_elems: std::cell::RefCell::new(Vec::new()),
        const_slots: HashMap::new(),
        ir_consts: HashMap::new(),
        ir_rows: HashMap::new(),
        elem_hint: None,
        iota_param: None,
        rt_caps: Vec::new(),
        defs: std::collections::HashMap::new(),
        reg_recs: std::collections::HashMap::new(),
        rc_once: Vec::new(),
        lazy_deep: None,
        cur_kind: Kind::Plain,
        borrow_binds: false,
        match_tag: None,
        let_moves: false,
        tuple_moves: Vec::new(),
        after_args: Vec::new(),
        parts_fns: HashMap::new(),
        parts_queue: Vec::new(),
        view_oks: HashMap::new(),
        view_fns: HashMap::new(),
        view_queue: Vec::new(),
        view_let_ids: HashSet::new(),
        view_lens: HashMap::new(),
        view_pins: HashSet::new(),
        chars_oks: HashMap::new(),
        borrow_oks: HashMap::new(),
        chars_fns: HashMap::new(),
        chars_queue: Vec::new(),
        chars_mode: None,
        chars_slot: None,
        chars_tab: None,
        chars_alt: None,
        dual_lets: HashSet::new(),
        dual: None,
        regs_fns: HashMap::new(),
        regs_queue: Vec::new(),
        regs_mode: None,
        regs_in: None,
        regs_alt: None,
        into_alt: None,
        into_buf: None,
        into_fns: HashMap::new(),
        into_queue: Vec::new(),
        byte_views: None,
        bview_fns: HashMap::new(),
        bview_queue: Vec::new(),
        bview_mode: None,
        let_exprs: HashMap::new(),
        index_ranges: HashMap::new(),
        join_fns: HashMap::new(),
        join_queue: Vec::new(),
        join_mode: None,
        join_site: None,
        join_done: false,
        ret_blocks: HashMap::new(),
        regs_param: None,
        regs_vals: std::collections::HashSet::new(),
        cur_key: None,
        ir_chars: HashMap::new(),
        ir_dual: HashSet::new(),
        parts_mode: false,
        tail_ctx: false,
        want_parts_site: None,
        parts_result: None,
        loops: Vec::new(),
        loop_lists: Vec::new(),
        take_var: None,
        take_fields: Vec::new(),
        no_iota_join: false,
        reduce_outlined: false,
        took_var: false,
        map_cells: Vec::new(),
        move_at: Default::default(),
        spec_slow: None,
        reuse_obj: false,
        fj: Default::default(),
        fused_at: std::cell::Cell::new(None),
        elem_fns: Default::default(),
    };
    // every standard-library type descriptor, for the runtime (see desc())
    cg.desc(usize::MAX, None);
    for (t, td) in p.types.iter().enumerate() {
        if p.mods[td.module].package == "std" {
            if td.is_record() {
                cg.desc(t, None);
            } else {
                for v in 0..td.variants().len() {
                    cg.desc(t, Some(v));
                }
            }
        }
    }
    if !cg.plan.book.defs.is_empty() {
        let f = cg.module.add_function("_mimic_net_ensure", cg.ctx.void_type().fn_type(&[], false), Some(Linkage::Internal));
        cg.net_ensure = Some(f);
    }
    if settings.emit_main && !settings.tests && !settings.leak_check {
        cg.exit_fid = p.entry();
    }
    let entry_fn = match (settings.emit_main && !settings.tests, p.entry()) {
        (true, Some(e)) => Some(cg.request(&(e, vec![]), Kind::Plain)?),
        _ => None,
    };
    // every test as `ptr f()`, for the test main
    let mut test_fns = Vec::new();
    for (f, name) in &tests {
        test_fns.push((name.clone(), cg.thunk(&(*f, vec![]), Kind::Plain)?));
    }
    for f in &exports {
        cg.export(*f)?;
    }
    for f in &c_exports {
        cg.export_c(*f)?;
    }
    cg.drain()?;
    cg.emit_book()?;
    cg.drain()?;
    if let Some(f) = entry_fn {
        cg.emit_main(f, settings.leak_check)?;
    }
    if settings.tests {
        cg.emit_test_main(&test_fns, settings.leak_check)?;
    }
    if plan_only {
        // the net-compiled functions: reduced as interaction nets, in parallel
        for &f in cg.plan.def_index.keys() {
            let func = &p.fns[f];
            if p.mods[func.module].package == p.root_package {
                note_at(Some(f), func.file, func.span, "net", "also compiled to an interaction net: it is pure, so when it is called from other such code, independent calls inside it are reduced in parallel by the runtime".into());
            }
        }
        return Ok(Vec::new());
    }
    cg.emit_fn_places();
    // pure functions of small arguments remembered (memo.rs)
    // (not when counting lines run: a remembered call counts nothing)
    if settings.opt_level >= 2 && cg.dbg.is_none() && !settings.coverage {
        cg.memo_pure()?;
    }
    if let Some(d) = &cg.dbg {
        d.finalize();
    }
    if !cg.cov_order.is_empty() && !plan_only {
        cg.emit_coverage(obj)?;
    }
    if settings.frame_pointers {
        let fp = cg.ctx.create_string_attribute("frame-pointer", "all");
        for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, fp);
        }
    }
    cg.mark_arg_arrays();
    cg.inline_in_loops();
    cg.heap_once_in_loops()?;
    cg.tag_header_loads()?;
    clock.mark("lower to llvm ir");
    let runtime_fns = match &settings.runtime_bc {
        Some(bc) => {
            let names = rtlink::link(&cg.module, bc)?;
            clock.mark("runtime linked");
            names
        }
        None => HashSet::new(),
    };
    cg.module.verify().map_err(|e| format!("internal compiler error: invalid LLVM IR:\n{}", e.to_string()))?;
    if settings.opt_level > 0 {
        // functions that run once (cold.rs) kept out of the full pipeline,
        // a light one of their own after it
        // (not with `--size`: `optnone`, which holding needs, and `minsize`
        // go on no function together)
        if settings.opt_level >= 2 && !settings.size && std::env::var("MIMIC_COLD_LIGHT").map_or(true, |v| v != "0") {
            let cold = cold::cold(cg.module.as_mut_ptr(), &runtime_fns);
            cold::hold(cg.module.as_mut_ptr(), &cold);
        }
        // (`--size`: every function, the runtime's too, optimised for size:
        // `minsize` with the O2 pipeline, which is what LLVM's `Oz` now is)
        if settings.size {
            let min = inkwell::attributes::Attribute::get_named_enum_kind_id("minsize");
            let opt = inkwell::attributes::Attribute::get_named_enum_kind_id("optsize");
            for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(min, 0));
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(opt, 0));
            }
        }
        let pipeline = if settings.size { "default<O2>".to_string() } else { format!("default<O{}>", settings.opt_level.min(3)) };
        match &settings.pgo {
            // the same pipeline, instrumented or with the profile's counts
            // (the runtime's bitcode, linked in above, with them)
            Some(pgo) => {
                // SAFETY: the module and target machine are live LLVM
                // objects owned by this function for the whole call
                let stale = unsafe { (pgo.run)(cg.module.as_mut_ptr() as *mut std::ffi::c_void, tm.as_mut_ptr() as *mut std::ffi::c_void, &pipeline, pgo.profile.as_deref())? };
                pgo.stale.store(stale, std::sync::atomic::Ordering::Relaxed);
            }
            None => cg.module.run_passes(&pipeline, &tm, PassBuilderOptions::create()).s()?,
        }
        clock.mark("llvm passes");
        if cg.hoist_rows()? {
            cg.module.run_passes("function(instcombine<no-verify-fixpoint>,gvn,loop-mssa(licm),early-cse,simplifycfg,instcombine<no-verify-fixpoint>)", &tm, PassBuilderOptions::create()).s()?;
        }
        // a kernel's checks against the edges of what it reads (a grid's
        // neighbours, `xs[i + 1]`; the rows it reads hoisted first, above):
        // its loop split into a middle without them, which can be
        // vectorised, and the ends with them
        // (only in the kernels rewritten: the rest of the program, already
        // optimised, is left as it is)
        // (the loops inside the kernel's, such as a call's inlined, held
        // from `irce` while it runs: split, a short one runs slower)
        for k in cg.kernel_latches()? {
            let Some(f) = cg.module.get_function(&k) else { continue };
            cg.hold_inner_loops(f)?;
            cg.run_on(f, "irce", &tm)?;
            // (and the rest only where it split one: run again, the passes
            // undo some of what they did the first time; where it split none,
            // the blocks it added to every loop for its look taken out)
            if cg.release_loops(f) {
                // (its tests on what the loop does not change, IRCE's
                // answers to them simplified first: one copy of the loop
                // without them)
                cg.run_on(f, "instcombine<no-verify-fixpoint>", &tm)?;
                cg.merge_checks(f, 2)?;
                cg.run_on(f, KERNEL_SPLIT, &tm)?;
            } else {
                cg.run_on(f, "simplifycfg,instcombine<no-verify-fixpoint>", &tm)?;
                // (tests the loop does not change still in it: LLVM copies a
                // loop for them only while it is small, and `filters`' 5×5
                // window kept 25 index checks in its loop, its median one;
                // one copy without them, as above)
                if cg.merge_checks(f, 1)? {
                    cg.run_on(f, KERNEL_SPLIT, &tm)?;
                }
            }
        }
        // (a kernel's selects kept as selects on arm64: with its tests gone
        // (merged out of its loop, split off, or unswitched by LLVM), the
        // select optimisation of generic and Neoverse models made
        // `ising`'s Metropolis test, random, a branch, 2.7× slower; off
        // for the whole program, it cost `hull` 46%, whose branches it
        // predicts. Once only for the loops whose tests were merged out:
        // with typed reads checking no kind, LLVM unswitches `ising`'s
        // loop itself, nothing is left to merge, and it was 3× slower)
        if triple.as_str().to_string_lossy().starts_with("aarch64") || triple.as_str().to_string_lossy().starts_with("arm64") {
            for k in &cg.kernels {
                let Some(f) = cg.module.get_function(k) else { continue };
                let old = f.get_string_attribute(inkwell::attributes::AttributeLoc::Function, "target-features");
                let feats = match old.as_ref().map(|a| a.get_string_value().to_string_lossy().into_owned()) {
                    Some(o) if o.contains("-enable-select-opt") => continue,
                    Some(o) if !o.is_empty() => format!("{o},-enable-select-opt"),
                    _ => "-enable-select-opt".to_string(),
                };
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_string_attribute("target-features", &feats));
            }
        }
        // reads and writes of lists in registers at running indices
        // (tape.rs): their lists in a stack slot where they can be
        cg.lower_tapes(true, "function(instcombine<no-verify-fixpoint>,simplifycfg)", &tm)?;
        clock.mark("llvm late passes");
        for f in cold::release(cg.module.as_mut_ptr()) {
            // SAFETY: a live function of the module
            if let Some(f) = unsafe { FunctionValue::new(f) } {
                cg.run_on(f, cold::LIGHT, &tm)?;
            }
        }
        // an interpreter's `switch` on its next operation given a copy at
        // the end of each arm (dispatch.rs), last: no pass after it merges
        // the copies again
        // (x86 and Arm only: elsewhere an indirect branch is a `switch`
        // again (WebAssembly) or not known to pay)
        let t = triple.as_str().to_string_lossy();
        if dispatch::on() && (t.starts_with("x86_64") || t.starts_with("aarch64") || t.starts_with("arm64")) {
            let mut any = false;
            for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
                if dispatch::thread(inkwell::values::AsValueRef::as_value_ref(&f), !(t.contains("windows") && !t.starts_with("x86_64"))) {
                    any = true;
                    // (the values only the loop's exit reads, made in every
                    // copy, and the phis made where copies meet simplified;
                    // nothing that merges blocks)
                    cg.run_on(f, "instcombine<no-verify-fixpoint>,adce", &tm)?;
                }
            }
            if any {
                cg.module.verify().map_err(|e| format!("internal compiler error: invalid LLVM IR after threaded dispatch:\n{}", e.to_string()))?;
            }
        }
        // the first elements' addresses of lists read in loops, as values
        // of their own for the code generator (bases.rs), after the threaded
        // dispatch: it only adds an empty piece of assembly after an address
        cg.opaque_list_bases()?;
    } else {
        // (every other function is left as written: `optnone`, which these
        // passes skip, so the debugger finds its variables where they are)
        let optnone = inkwell::attributes::Attribute::get_named_enum_kind_id("optnone");
        let noinline = inkwell::attributes::Attribute::get_named_enum_kind_id("noinline");
        for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            let always = f.get_enum_attribute(inkwell::attributes::AttributeLoc::Function, inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline")).is_some();
            if !always && !cg.tail_fns.contains(f.get_name().to_string_lossy().as_ref()) {
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(optnone, 0));
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, cg.ctx.create_enum_attribute(noinline, 0));
            }
        }
        // debug builds: no optimisation, but a function that calls itself
        // last still runs as a loop, as in a release build, so a program
        // that works there does not overflow the stack here (variables
        // become registers first, which the debugger still follows, so a
        // release of a value moved before the call folds away)
        cg.module.run_passes("function(mem2reg,instsimplify,simplifycfg,jump-threading,simplifycfg,tailcallelim)", &tm, PassBuilderOptions::create()).s()?;
    }
    // (optimised builds: the light pipeline of the functions that run once,
    // cold.rs, and an interpreter's threaded dispatch, after the late passes)
    clock.mark(if settings.opt_level > 0 { "light passes" } else { "llvm late passes" });
    // constants passed to the runtime's generic entries (`mim_prim1`'s
    // primitive, a binop's operator) carried into them once more, now
    // that the cold functions calling them are optimised, and what no
    // call reaches then dropped: LLVM's own propagation runs early,
    // while calls since folded away still pass other values, so a
    // one-line `print(fib(38))` kept every kernel `mim_prim1` dispatches
    // to (fib's code 105 → 26 KB). Function specialisation off: no
    // function is copied, the hot code already optimised is as it was
    // (a phase of its own in `--timings`: it costs the passes some time and
    // saves the machine code more, `regex` +45 M and −149 M instructions)
    if settings.opt_level >= 2 && std::env::var("MIMIC_LATE_SCCP").map_or(true, |v| v != "0") {
        // (what nothing calls dropped first: less for the propagation to walk)
        cg.module.run_passes("globaldce,ipsccp<no-func-spec>,globaldce", &tm, PassBuilderOptions::create()).s()?;
        clock.mark("unreached code dropped");
    }
    // every function of the program at a 64-byte boundary too, as the
    // runtime's (driver.rs): where the runtime's code falls no longer moves
    // a program's own hot functions within a cache line (fib's recursion,
    // which calls nothing of the runtime on one core, moved 12% with it)
    let tstr = triple.as_str().to_string_lossy().to_string();
    // (`--size`: no padding between functions, the runtime's included,
    // compiled at 64 bytes: the target's own alignment only)
    if settings.size {
        for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            f.as_global_value().set_alignment(0);
        }
    } else if !(tstr.starts_with("wasm") || tstr.starts_with("nvptx") || tstr.starts_with("amdgcn") || tstr.starts_with("spirv") || tstr.starts_with("bpf")) {
        // (not a failure's stub: fail_stub)
        for f in cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0 && !f.get_name().to_bytes().starts_with(b"_mimic_at")) {
            f.as_global_value().set_alignment(64);
        }
    }
    if let Some(ir) = ir {
        cg.module.print_to_file(ir).s()?;
    }
    // backends that only write assembly
    if tstr.starts_with("nvptx") || tstr.starts_with("xcore") {
        let asm = obj.with_extension(if tstr.starts_with("nvptx") { "ptx" } else { "s" });
        tm.write_to_file(&cg.module, FileType::Assembly, &asm).s()?;
        return Ok(vec![asm]);
    }
    // machine code for the module's parts at once, on several threads (as
    // many parts as its size calls for, at most MAX_PARTS, the same on
    // every machine: the objects do not depend on the threads). Not for a
    // module of fewer than 64 functions: split, its variables are no longer
    // the module's own, so LLVM no longer merges them into one block, and
    // the runtime's thread pool, its variables laid out apart, ran
    // `prefix_sum` 1.5 times slower on three cores (the same instructions)
    // (MIMIC_SPLIT_MIN: another number, to compare a program's code made
    // whole and in parts)
    // (a failure's stub aside, fail_stub: a few instructions that never run)
    let defined = cg.module.get_functions().filter(|f| f.count_basic_blocks() > 0 && !f.get_name().to_bytes().starts_with(b"_mimic_at")).count();
    // (not an instrumented one: the table of its functions' names, kept
    // only by `llvm.used`, lost that mark in the part it went to, and the
    // linker dropped it: a profile of nameless counts)
    let instrumented = settings.pgo.as_ref().is_some_and(|p| p.profile.is_none());
    // (the list of objects a build linked, when they came from the cache:
    // a build reused needs them all, as the one file below)
    let listed = obj.with_extension("objs");
    if let Some((cached, dir)) = &settings.object_cache
        && settings.opt_level == 0
        && !instrumented
        && !settings.coverage
        && !plan_only
    {
        let salt = format!("{}|{}", env!("CARGO_PKG_VERSION"), LLVM_ARGS.map(|a| a.to_string_lossy()).join(" "));
        // SAFETY: the module and target machine are live LLVM objects owned
        // by this function for the whole call; the module is not used after
        let own = obj.parent().unwrap_or(Path::new("."));
        if let Some((objs, mut compiled)) = unsafe { cached(cg.module.as_mut_ptr() as *mut std::ffi::c_void, tm.as_mut_ptr() as *mut std::ffi::c_void, dir, own, &salt)? } {
            clock.mark("machine code");
            if compiled.first().is_some_and(|c| c.starts_with('!')) {
                let why = compiled.remove(0);
                eprintln!("warning: the cache of machine code cannot be written ({}): this build's objects are kept in {}", &why[1..], own.display());
            }
            let shown = if (1..=3).contains(&compiled.len()) { format!(" ({})", compiled.iter().map(|c| part_name(c)).collect::<Vec<_>>().join(", ")) } else { String::new() };
            mimic_syntax::timings::note("machine code", format!("{} compiled{shown}, {} reused", compiled.len(), objs.len() - compiled.len()));
            let _ = std::fs::remove_file(obj);
            let list: String = objs.iter().map(|o| format!("{}\n", o.display())).collect();
            std::fs::write(&listed, list).s()?;
            return Ok(objs);
        }
    }
    let _ = std::fs::remove_file(&listed);
    if let Some(split) = settings.split
        && defined >= std::env::var("MIMIC_SPLIT_MIN").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(64)
        && !instrumented
    {
        let stem = obj.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let paths: Vec<std::path::PathBuf> = (0..MAX_PARTS).map(|k| if k == 0 { obj.to_path_buf() } else { obj.with_file_name(format!("{stem}.part{k}.o")) }).collect();
        // SAFETY: the module and target machine are live LLVM objects owned
        // by this function for the whole call
        let n = unsafe { split(cg.module.as_mut_ptr() as *mut std::ffi::c_void, tm.as_mut_ptr() as *mut std::ffi::c_void, &paths)? };
        clock.mark("machine code");
        return Ok(paths[..n.max(1)].to_vec());
    }
    let written = tm.write_to_file(&cg.module, FileType::Object, obj);
    clock.mark("machine code");
    match written {
        Ok(()) => Ok(vec![obj.to_path_buf()]),
        Err(_) => {
            let ext = if triple.as_str().to_string_lossy().starts_with("nvptx") { "ptx" } else { "s" };
            let asm = obj.with_extension(ext);
            tm.write_to_file(&cg.module, FileType::Assembly, &asm).s()?;
            Ok(vec![asm])
        }
    }
}

/// A part of machine code as `--timings` names it: its first function by
/// its Mimic name (`_mimic_app__main__scale$.mim` → `main::scale`), and
/// how many more it holds.
fn part_name(part: &str) -> String {
    let (first, more) = match part.split_once(" and ") {
        Some((f, m)) => (f, format!(" and {m}")),
        None => (part, String::new()),
    };
    let first = first.split(".mim").next().unwrap_or(first);
    let name = match first.strip_prefix("_mimic_") {
        Some(rest) => {
            let base = rest.split('$').next().unwrap_or(rest);
            let segs: Vec<&str> = base.split("__").collect();
            if segs.len() > 1 { segs[1..].join("::") } else { base.to_string() }
        }
        None => first.to_string(),
    };
    format!("{name}{more}")
}

/// The most parts a module's machine code is split into (Settings::split).
const MAX_PARTS: usize = 8;

/// `MIMIC_DEBUG_PHASES=1`, `--timings`: how long each step of code generation takes
/// (the driver's phases, in more detail).
struct Clock {
    on: bool,
    last: std::time::Instant,
}

impl Clock {
    fn new() -> Self {
        Clock { on: std::env::var_os("MIMIC_DEBUG_PHASES").is_some() || mimic_syntax::timings::on(), last: std::time::Instant::now() }
    }

    fn mark(&mut self, what: &'static str) {
        if self.on {
            let now = std::time::Instant::now();
            let ms = (now - self.last).as_secs_f64() * 1e3;
            if std::env::var_os("MIMIC_DEBUG_PHASES").is_some() {
                eprintln!("mimic:   {what:<16} {ms:>8.2} ms");
            }
            mimic_syntax::timings::record(what, 1, ms);
            self.last = now;
        }
    }
}

/// LLVM's target for `triple` registered, once per process: only that one
/// (all of them took 1.4 ms of every build where one takes 0.2), or all
/// for an architecture not named here.
fn init_target(triple: &str) {
    static DONE: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let arch = triple.split('-').next().unwrap_or("");
    let family = match arch {
        a if a.starts_with("aarch64") || a.starts_with("arm64") => "aarch64",
        a if a.starts_with("x86_64") || (a.starts_with('i') && a.ends_with("86")) => "x86",
        a if a.starts_with("arm") || a.starts_with("thumb") => "arm",
        a if a.starts_with("riscv") => "riscv",
        a if a.starts_with("wasm") => "wasm",
        _ => "all",
    };
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if done.contains(&family) || done.contains(&"all") {
        return;
    }
    let c = InitializationConfig::default();
    match family {
        "aarch64" => Target::initialize_aarch64(&c),
        "x86" => Target::initialize_x86(&c),
        "arm" => Target::initialize_arm(&c),
        "riscv" => Target::initialize_riscv(&c),
        "wasm" => Target::initialize_webassembly(&c),
        _ => Target::initialize_all(&c),
    }
    done.push(family);
}

/// Record a decision, when `plan` is listening.
/// Whether `p` is a text literal laid out by `lit_text` (immortal).
/// `⍉ m` (the runtime's transpose, of a matrix whose shape is known only
/// when the program runs): `m`, which a matrix product reads transposed.
fn transposed(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Prim { prim: Prim::Transpose, args } if args.len() == 1 => Some(&args[0]),
        _ => None,
    }
}

fn lit_text_ptr(p: PointerValue) -> bool {
    use inkwell::llvm_sys::core::{LLVMGetOperand, LLVMGetValueName2, LLVMIsAGetElementPtrInst, LLVMIsAGlobalVariable, LLVMIsGlobalConstant};
    let mut v = inkwell::values::AsValueRef::as_value_ref(&p);
    unsafe {
        // (a letter: a place in the table of letters)
        if !LLVMIsAGetElementPtrInst(v).is_null() {
            v = LLVMGetOperand(v, 0);
            if LLVMIsAGlobalVariable(v).is_null() { return false; }
            let mut n = 0usize;
            return std::slice::from_raw_parts(LLVMGetValueName2(v, &mut n) as *const u8, n) == b"mim.letters";
        }
        if LLVMIsAGlobalVariable(v).is_null() || LLVMIsGlobalConstant(v) == 0 { return false; }
        let mut n = 0usize;
        let name = std::slice::from_raw_parts(LLVMGetValueName2(v, &mut n) as *const u8, n);
        name.starts_with(b"text") || name.starts_with(b"mim.unit.") || name == b"mim.letters"
    }
}

fn note_at(fid: Option<mimic_check::FnId>, file: usize, span: mimic_syntax::Span, kind: &'static str, why: String) {
    DECISIONS.with(|d| {
        if let Some(v) = d.borrow_mut().as_mut() {
            v.push(Decision { fid, file, span, kind, why });
        }
    });
}

/// A compiled value: an unboxed scalar, or a handle with an ownership flag.
#[derive(Clone, Copy)]
enum V<'ctx> {
    P(PointerValue<'ctx>, bool),
    I(IntValue<'ctx>),
    F(FloatValue<'ctx>),
    B(IntValue<'ctx>),
    /// an f32 (LLVM `float`): a 32-bit float in registers; arithmetic
    /// widens it, computes and narrows again (which is exactly f32
    /// arithmetic, see `narrow_to`)
    F32(FloatValue<'ctx>),
    /// a sized whole number (i8, i16, i32, u8, u16, u32, u64): an LLVM
    /// integer of its width; arithmetic widens it (as its sign says),
    /// computes on 64 bits and wraps the result to the width again, which
    /// is exactly the type's wrapping arithmetic (u64's division, order and
    /// shift right are unsigned: see `narrow_binary`)
    N(IntValue<'ctx>, types::Ik),
    /// A complex number: its two parts in registers (`{ double, double }`,
    /// the real part first); `true` for a c64, whose parts are rounded to
    /// f32 after every operation (as f32 arithmetic is)
    C(inkwell::values::StructValue<'ctx>, bool),
    /// A list of numbers (or truth values) of a length known statically: the
    /// elements themselves, in registers (`[n x double]`, …); see Ty::Arr.
    A(inkwell::values::ArrayValue<'ctx>, El),
    /// A flat record (see Cg::flat): its fields themselves, in registers.
    R(inkwell::values::StructValue<'ctx>, Ty),
}

/// How iota_map_join works out a body in its loop (see letter_body).
#[derive(Clone)]
enum LetterBody<'e> {
    /// `char_of(code)`: the code
    Code(&'e Expr),
    /// a text: a literal, a read of a list, a call giving one
    Text(&'e Expr),
    /// the literal text of an interpolation
    Lit(&'e str),
    /// a whole number of an interpolation: its digits
    Num(&'e Expr),
    /// any other value of an interpolation, as `{x}` shows it
    Fmt(&'e Expr),
    /// `if cond { … } else { … }`: the pieces of the branch taken
    If(&'e Expr, Vec<LetterBody<'e>>, Vec<LetterBody<'e>>),
}

#[derive(Clone)]
struct Local<'ctx> {
    name: String,
    slot: PointerValue<'ctx>,
    ty: Ty,
    owned: bool,
    mutable: bool,
    /// used once: that use takes the value (see owned.rs)
    moves: bool,
    /// a number's smallest and largest value, when known (see range.rs)
    range: Option<range::Range>,
}

/// An implicit future: `let name = f(…)` running on its own thread.
#[derive(Clone)]
struct Pending<'ctx> {
    name: String,
    /// where the runtime's future handle is kept until it is awaited
    hslot: PointerValue<'ctx>,
    ty: Ty,
}

fn stmt_span(s: &Stmt) -> mimic_syntax::Span {
    match s {
        Stmt::Let { span, .. } | Stmt::Assign { span, .. } | Stmt::LetTuple { span, .. } | Stmt::LetElse { span, .. } | Stmt::Return(_, span) | Stmt::While { span, .. } | Stmt::Break(span) => *span,
        Stmt::Expr(e) => e.span,
    }
}

/// Every single-segment path (variable use) in an expression.
fn expr_names(e: &Expr, out: &mut Vec<String>) {
    e.walk(&mut |x| {
        if let ExprKind::Path(p) = &x.kind
            && p.len() == 1
        {
            out.push(p[0].clone());
        }
    });
}

/// A list a loop changes element by element (see Cg::loop_lists).
#[derive(Clone, Copy)]
struct LoopList<'ctx> {
    slot: PointerValue<'ctx>,
    /// a plain list of the elements' kind, held once
    fast: IntValue<'ctx>,
    len: IntValue<'ctx>,
    el: El,
}

/// The names a loop (its test and body) uses only as `name[i]`,
/// `name[i] = v` and `≢ name`: never whole (passed, kept, reassigned,
/// captured by a lambda, bound again), so nothing in the loop can make the
/// list shared or change its length.
fn element_only_names(cond: &Expr, body: &Block) -> Vec<String> {
    use std::collections::HashMap;
    let mut cands: Vec<String> = Vec::new();
    let mut ok: HashMap<String, usize> = HashMap::new();
    let mut all: HashMap<String, usize> = HashMap::new();
    let mut bad: Vec<String> = Vec::new();
    fn stmts(ss: &[Stmt], cands: &mut Vec<String>, bad: &mut Vec<String>, exprs: &mut Vec<*const Expr>) {
        for s in ss {
            match s {
                Stmt::Assign { name, index: Some(i), value, .. } => {
                    cands.push(name.clone());
                    exprs.push(i);
                    exprs.push(value);
                }
                Stmt::Assign { name, index: None, value, .. } => {
                    bad.push(name.clone());
                    exprs.push(value);
                }
                Stmt::Let { name, value, .. } | Stmt::LetElse { name, value, .. } => {
                    bad.push(name.clone());
                    exprs.push(value);
                }
                Stmt::LetTuple { names, value, .. } => {
                    bad.extend(names.iter().cloned());
                    exprs.push(value);
                }
                Stmt::While { cond, body, .. } => {
                    exprs.push(cond);
                    stmts(&body.stmts, cands, bad, exprs);
                    if let Some(t) = &body.tail {
                        exprs.push(&**t);
                    }
                }
                Stmt::Expr(e) => exprs.push(e),
                Stmt::Return(Some(e), _) => exprs.push(e),
                Stmt::Return(None, _) | Stmt::Break(_) => {}
            }
        }
    }
    let mut exprs: Vec<*const Expr> = vec![cond];
    stmts(&body.stmts, &mut cands, &mut bad, &mut exprs);
    if let Some(t) = &body.tail {
        exprs.push(&**t);
    }
    for p in exprs {
        // SAFETY: every pointer is into `cond` or `body`, alive here
        let e: &Expr = unsafe { &*p };
        e.walk(&mut |x| match &x.kind {
            ExprKind::Path(p) if p.len() == 1 => *all.entry(p[0].clone()).or_default() += 1,
            ExprKind::Index { base, .. } => {
                if let ExprKind::Path(p) = &base.kind
                    && p.len() == 1
                {
                    *ok.entry(p[0].clone()).or_default() += 1;
                }
            }
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 => {
                if let ExprKind::Path(p) = &args[0].kind
                    && p.len() == 1
                {
                    *ok.entry(p[0].clone()).or_default() += 1;
                }
            }
            // (a block inside: its statements' bindings and changes too)
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } => {
                let mut ignore = Vec::new();
                stmts(&b.stmts, &mut cands, &mut bad, &mut ignore);
            }
            ExprKind::Lambda { body: lb, .. } => lb.walk(&mut |y| {
                if let ExprKind::Path(p) = &y.kind
                    && p.len() == 1
                {
                    bad.push(p[0].clone());
                }
            }),
            _ => {}
        });
    }
    cands.sort();
    cands.dedup();
    cands.retain(|n| !bad.contains(n) && all.get(n).copied().unwrap_or(0) == ok.get(n).copied().unwrap_or(0));
    cands
}

fn stmt_names(s: &Stmt) -> Vec<String> {
    let mut out = Vec::new();
    match s {
        Stmt::Let { value, .. } | Stmt::Expr(value) | Stmt::LetTuple { value, .. } => expr_names(value, &mut out),
        Stmt::Assign { name, index, value, .. } => {
            out.push(name.clone());
            if let Some(i) = index {
                expr_names(i, &mut out);
            }
            expr_names(value, &mut out);
        }
        Stmt::Return(e, _) => {
            if let Some(e) = e {
                expr_names(e, &mut out);
            }
        }
        Stmt::LetElse { value, .. } => expr_names(value, &mut out),
        // (every name the loop reads or changes)
        Stmt::While { cond, body, .. } => {
            expr_names(cond, &mut out);
            for t in &body.stmts {
                out.extend(stmt_names(t));
            }
            if let Some(t) = &body.tail {
                expr_names(t, &mut out);
            }
        }
        Stmt::Break(_) => {}
    }
    out
}

struct Cg<'ctx, 'p> {
    /// runtime type schemas (`json::decode[User]`), by static type
    schemas: HashMap<Ty, PointerValue<'ctx>>,
    /// implicit futures still pending, per enclosing block (awaited at `return`)
    futures: Vec<Vec<Pending<'ctx>>>,
    ctx: &'ctx Context,
    module: Module<'ctx>,
    b: Builder<'ctx>,
    p: &'p Program,
    ptr: PointerType<'ctx>,
    /// C's `size_t` / `usize`: as wide as a pointer (32 bits on wasm32, …).
    size: inkwell::types::IntType<'ctx>,
    specs: HashMap<Key, Rc<Spec>>,
    fns: HashMap<(Key, Kind), FunctionValue<'ctx>>,
    thunks: HashMap<(Key, Kind), FunctionValue<'ctx>>,
    /// thunks that take over consumed arguments (owned.rs)
    own_thunks: HashMap<(Key, Kind), FunctionValue<'ctx>>,
    queue: Vec<(Key, Kind)>,
    purity: mimic_check::Purity,
    /// Descriptors of function values already emitted (`fn:<id>`, `op:<n>`).
    fn_descs: HashMap<String, PointerValue<'ctx>>,
    plan: tonet::NetPlan,
    net_ensure: Option<FunctionValue<'ctx>>,
    // current function
    cur_fn: Option<FunctionValue<'ctx>>,
    cur_mod: ModId,
    /// the function being compiled (its parameters count in purity questions)
    cur_fid: Option<usize>,
    /// The stack block (and the elements it holds) the IR's next map writes
    /// its list into when it fits (escape.rs; fuse.rs stack_vec).
    stack_out: Option<(PointerValue<'ctx>, u64)>,
    /// For each function, whether it may call itself again before it
    /// returns (ir.rs `in_cycle`), worked out once.
    cycles: Option<Vec<bool>>,
    /// The bodies inlined in the IR function being compiled (its
    /// `Function::inlined`): a map's elements in one compiled with its types.
    ir_inlined: Vec<(usize, Rc<Spec>)>,
    /// What lowering's `enter` replaced (the function, its module and types).
    hint_saved: Vec<(Option<Rc<Spec>>, ModId, Option<usize>)>,
    cur_spec: Option<Rc<Spec>>,
    cur_ret: Ty,
    ret_what: String,
    /// The function declares a sized list of floats longer than registers
    /// hold (`-> [f64 × 20]`): integers it returns are made floats.
    ret_floats: bool,
    scopes: Vec<Vec<Local<'ctx>>>,
    native_frame: bool,
    /// Recursion depth (hidden `i32` argument of `Native` bodies).
    cur_depth: Option<IntValue<'ctx>>,
    lambdas: usize,
    /// Runtime descriptors of record types / union variants.
    descs: std::cell::RefCell<HashMap<(TypeId, Option<usize>), PointerValue<'ctx>>>,
    /// `let` bindings of array expressions that are fused into their uses
    /// instead of being materialised (pointers into the Program's AST).
    lazies: Vec<(String, *const Expr)>,
    /// `let`s computed at their one use instead (see `sink_candidate`)
    sunk: Vec<(String, *const Expr)>,
    /// LLVM optimisation level (tail recursion becomes loops at ≥ 2).
    opt_level: u8,
    memcheck: bool,
    /// A profiling build (Settings::frame_pointers): every allocation goes
    /// through the runtime's allocator, which counts them.
    profiling: bool,
    /// Coverage counters by (file, line), and their order (Settings::coverage).
    cov: Option<HashMap<(usize, u32), inkwell::values::GlobalValue<'ctx>>>,
    cov_order: Vec<(usize, u32)>,
    /// Float `+ - ×` may fuse into multiply-adds (Settings::strict_math off).
    contract: bool,
    /// --fast-math (see Settings::fast_math)
    fast: bool,
    /// Debug information being written (debug builds; dbg.rs).
    dbg: Option<dbg::Dbg<'ctx>>,
    /// The program's `main`, when its last values need not be freed: the
    /// process ends right after it (release builds, no leak check). Freeing
    /// ten million records one by one only to exit costs more than making
    /// them; the system takes the memory back at once.
    exit_fid: Option<mimic_check::FnId>,
    /// Building a list of literals for its cache (the cached path is off).
    building_literal: bool,
    /// The scope depth of that function's body while it is compiled.
    body_exit: Option<usize>,
    /// The function's calls to itself that are its result, and the locals
    /// each one's arguments may still use (see owned::tail_self_calls)
    tail_calls: HashMap<usize, Vec<owned::TailArg>>,
    /// The functions that call themselves last (their LLVM names): in debug
    /// builds only these are optimised (into loops), the rest stay as written
    /// for the debugger
    tail_fns: std::collections::HashSet<String>,
    /// the names of the kernels made (a function over a chunk `lo ‥ hi`
    /// of a map; by name: LLVM deletes the ones it inlines or finds unused)
    kernels: Vec<String>,
    /// The IR region of `main`'s body while it is compiled (its address):
    /// what an expression there is handed is not released after it either,
    /// as main's own values are not (the process exits next)
    ir_exit_top: Vec<usize>,
    /// IR values of lists of i64 a loop keeps held once with their length
    /// and room in registers (see mimic_ir::list_in_registers): the list,
    /// its length (the header's is behind until the loop ends or the
    /// runtime is called) and its room in bytes
    reg_lists: std::collections::HashMap<u32, (PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)>,
    /// those of `reg_lists` that are lists of bytes (the code generator's,
    /// proven bytes): their elements one byte each (`reg_u8`)
    reg_bytes: std::collections::HashSet<u32>,
    /// Compiling a gathering loop's kernel (assoc.rs): loops inside it run
    /// in place.
    in_assoc: bool,
    /// The IR loop being compiled next: its step's index (Op::Loop's
    /// `index`), given the value of its counter.
    ir_index: Option<mimic_ir::Val>,
    /// In the IR function being compiled: the range of each number whose
    /// range is known (see range.rs), by value.
    ir_ranges: std::collections::HashMap<u32, range::Range>,
    /// the same without what calls give parameters (for bounds checks)
    ir_ranges0: std::collections::HashMap<u32, range::Range>,
    /// lengths known on the path being compiled (ir.rs `len_facts`): a
    /// list's value and a length it has at least (`if ≢ d >= 20 { … }`)
    ir_len_ge: Vec<(u32, Option<u32>, i64)>,
    /// values known not to be negative on that path (`if n >= 0 { … }`)
    ir_nonneg: Vec<u32>,
    /// values known to be at most a list's length on that path (`if ≢ d -
    /// at >= n { … }`, `at` not negative): no sum of a few of them wraps
    ir_small: Vec<u32>,
    /// lists whose kind an element read has checked earlier on the path:
    /// the reads after it check only the index (so bytes read one after
    /// another stay in one block, and LLVM joins them into one load)
    ir_kinded: Vec<u32>,
    /// what is known of the IR loops being compiled (ir.rs)
    ir_loops: ir::LoopFacts<'ctx>,
    /// the ranges of a tuple's parts made in registers, by value
    ir_tuples: std::collections::HashMap<u32, Vec<Option<range::Range>>>,
    /// Facts on variables, by slot (see range.rs): (c, xs), `c` below
    /// `≢ xs`; (a, b), `a >= b` in the branch being compiled.
    below: Vec<(PointerValue<'ctx>, PointerValue<'ctx>)>,
    ge: Vec<(PointerValue<'ctx>, PointerValue<'ctx>)>,
    /// lists whose kind was checked before the kernel reading them
    kinded: Vec<PointerValue<'ctx>>,
    /// `⍳ (≢ xs) ¨ (c => …)`: `xs`, for the lambda compiled next, and
    /// whether its kind was checked before the kernel
    pending_below: Option<(String, bool)>,
    /// `⍳ n ¨ (c => …)`: `n`, for the lambda compiled next (and
    /// `a ‥ b ¨ (c => …)`: `a` and `b`)
    pending_iota: Option<(Option<Expr>, Expr)>,
    /// The next lambda made writes its list result (a map of numbers) in
    /// a stack block of this many elements its caller hands it as one more
    /// argument (`rows_all_any`: a row lent to a pure test).
    pending_stack: Option<u64>,
    /// a captured list's kind and length, read once where its lambda
    /// starts (keyed by its slot): read there, before anything that may
    /// leave the loop, the reads leave the loop the lambda runs in
    hdr_pre: HashMap<PointerValue<'ctx>, (IntValue<'ctx>, IntValue<'ctx>)>,
    /// those of the list the next `index_fast` reads
    hdr_use: Option<(IntValue<'ctx>, IntValue<'ctx>)>,
    /// a kernel's copy counting its index in 32 bits is being made
    /// (fuse.rs, `index32_pays`)
    iv32: bool,
    /// the next lambda's loop has a few steps: no runtime ranges in it
    rt_skip: bool,
    /// a kernel writing bytes is being made: a map's function in it runs
    /// as its narrow version where it has one (narrow.rs)
    narrow_bytes: bool,
    /// in a kernel writing bytes, its function's result proven 0 … 255
    /// (range.rs): stored without a check
    bytes_known: bool,
    /// `⍳ m ¨ (p => … p div w … p % w …)`, `w` a capture: `w`, for the
    /// lambda compiled next, which then takes `p div w` and `p % w` as two
    /// more arguments (its kernel runs rows and columns as two loops)
    pending_split: Option<String>,
    /// in such a lambda: the slots of `p` and `w`, and the two arguments
    split: Option<(PointerValue<'ctx>, PointerValue<'ctx>, IntValue<'ctx>, IntValue<'ctx>)>,
    /// in such a kernel's row loop: the row and the column of the element
    split_ij: Option<(IntValue<'ctx>, IntValue<'ctx>)>,
    /// the range of the numbers each list holds, for the whole program
    /// (elems.rs)
    elems: elems::Elems,
    /// `--verify-opt` (mimic_ir::verify_opt): the numbers (by expression)
    /// proven bytes where a list is written (`Elems::proven`), each checked
    /// there
    vo_bytes: HashSet<usize>,
    /// `--verify-opt`: where the code being made comes from (the last
    /// place `dbg_at` was given) and the function's path, for the message
    /// of a check that fails
    vo_at: std::cell::Cell<mimic_syntax::Span>,
    vo_fn: String,
    /// Each place a failure is reported from (`file:line`, by file and
    /// line): the string a failure's stub hands on (fail_stub), so a panic
    /// says where it happened (release builds too)
    fail_sites: std::cell::RefCell<HashMap<(usize, u32), PointerValue<'ctx>>>,
    /// a list variable's slot → the range of its numbers
    elem_slots: HashMap<PointerValue<'ctx>, range::Range>,
    /// an IR list value → the range of its numbers
    ir_elems: HashMap<u32, range::Range>,
    /// While a map's body's range is worked out from its syntax (ir.rs
    /// `tree_range`): the ranges of the numbers of the IR's lists it reads,
    /// by name (range.rs `elems_of`)
    ast_elems: std::cell::RefCell<Vec<(String, range::Range)>>,
    /// an IR tuple value → the range of the numbers of each list part
    ir_tuple_elems: HashMap<u32, Vec<Option<range::Range>>>,
    /// While a record's field of bytes kept in registers is changed (ir.rs
    /// `reg_with`): the list kept in registers is of bytes, not of i64
    reg_u8: bool,
    /// Lists of records stored flat (runtime MIM_RECS, fuse.rs): the `¨`
    /// (by expression) that may make one, whether it did, the number of
    /// fields of each record while its loop stores them, the variables'
    /// slots holding one (→ record type), and IR values that are one
    recs_out: Option<usize>,
    recs_made: bool,
    recs_store: Option<u64>,
    /// a record literal (by expression) written straight into these
    /// fields of records stored flat (`Cg::lambda_into`), not made
    record_into: Option<(usize, PointerValue<'ctx>)>,
    /// a map making records stored flat: its function's version writing
    /// each record into its place (`Cg::lambda_into`), by the function's
    /// name; while the kernel is made, the version and the fields of each
    recs_into_fn: Option<(String, String)>,
    recs_into: Option<(String, u64)>,
    recs_slots: HashMap<PointerValue<'ctx>, usize>,
    /// a record only starting a loop that keeps it in registers, not
    /// made (`Cg::seed_unmade`): its fields' values, by the record's IR
    /// value, for the loop to start from
    ir_seeds: HashMap<u32, Vec<V<'ctx>>>,
    /// such a loop's last record, not made either: its fields in
    /// registers (each list's length written into its header), read by
    /// field and dropped, by the loop's IR value
    ir_unmade: HashMap<u32, ir::RegRec<'ctx>>,
    ir_recs: HashSet<u32>,
    /// a list variable's slot → its numbers, when it is a literal of
    /// numbers written out (`let g = [1 4 6 4 1]`): range.rs reads an
    /// element at a place known when compiling as that number
    const_slots: HashMap<PointerValue<'ctx>, std::rc::Rc<[i64]>>,
    /// an IR list value → its numbers, as `const_slots`
    ir_consts: HashMap<u32, std::rc::Rc<[i64]>>,
    /// rows of a list of lists changed in place (`mimic_ir::row_changes`),
    /// by IR value: see ir::RowCh
    ir_rows: HashMap<u32, ir::RowCh<'ctx>>,
    /// the range of the element the next `index_fast` reads
    elem_hint: Option<range::Range>,
    /// in a kernel's lambda: its index and the `n` of its `⍳`, and its
    /// captures (the same at every step), for runtime ranges (range.rs)
    iota_param: Option<(PointerValue<'ctx>, Option<Expr>, Expr)>,
    rt_caps: Vec<PointerValue<'ctx>>,
    /// the expressions of `let`s of numbers (not `mut`), by slot
    defs: std::collections::HashMap<PointerValue<'ctx>, Expr>,
    /// IR values of records a loop keeps as loop variables, field by field
    /// (see mimic_ir::record_in_registers)
    reg_recs: std::collections::HashMap<u32, ir::RegRec<'ctx>>,
    /// IR values on the heap the function owns whose count was read here
    /// (a field taken out, see ir.rs), with whether it was 1: nothing else
    /// holds such a value, so the count stays as read until the IR hands it
    /// on (an instruction reading it whole), and the next field taken or
    /// `with` on it reuses the test.
    rc_once: Vec<(u32, inkwell::values::IntValue<'ctx>)>,
    /// In a native function of plain numbers: its key (the depth is checked
    /// before each call it makes; see `scalars_only`).
    lazy_deep: Option<Key>,
    /// The kind of the function being defined.
    cur_kind: Kind,
    /// Pattern variables borrow what they bind (see the `match` codegen).
    borrow_binds: bool,
    /// The tag of the value a `match` looks at, read once before its arms
    /// when the first arm tests it (each arm after it compares the same tag)
    match_tag: Option<(FunctionValue<'ctx>, PointerValue<'ctx>, IntValue<'ctx>)>,
    /// The `let` about to be compiled may move (owned.rs).
    let_moves: bool,
    /// The names of the `let (a, b) = …` being compiled that move at their
    /// one use (as a `let`'s, see let_move_site)
    tuple_moves: Vec<String>,
    /// For the call being compiled: its arguments that are a variable at its
    /// last use (argument index, name), released once every argument is
    /// evaluated when the callee takes them (see call_user)
    after_args: Vec<(usize, String)>,
    /// A tuple of a few numbers and values on the heap returned as its parts
    /// (a struct in registers, no tuple made): the functions compiled that
    /// way (each beside its ordinary version), the ones still to compile,
    /// whether the function being compiled is one, whether the block being
    /// compiled is in its tail position, the call site that asked for
    /// parts, and the parts that call gave
    parts_fns: HashMap<(Key, Kind), FunctionValue<'ctx>>,
    parts_queue: Vec<(Key, Kind)>,
    /// Text views (view.rs): which specialisations have a version over
    /// views, those versions, and the ones still to compile
    view_oks: HashMap<Key, bool>,
    view_fns: HashMap<Key, FunctionValue<'ctx>>,
    view_queue: Vec<Key>,
    /// `let`s that bind a view (view.rs), the length slot of each such
    /// local (by its pointer slot), and the locals views point into (kept
    /// to the end of their scope, never moved or released early)
    view_let_ids: HashSet<usize>,
    view_lens: HashMap<PointerValue<'ctx>, PointerValue<'ctx>>,
    view_pins: HashSet<String>,
    /// Chars views (chars.rs): which parameters qualify, the versions over
    /// one, those still to compile, the one being compiled (its
    /// specialisation and parameter, the parameter's slot, the table of
    /// one-letter strings) and how the call being compiled goes to one
    chars_oks: HashMap<(Key, usize), bool>,
    /// Whether a specialisation's parameter is only borrowed (borrow.rs).
    borrow_oks: HashMap<(Key, usize), bool>,
    chars_fns: HashMap<(Key, Kind, usize, bool), FunctionValue<'ctx>>,
    chars_queue: Vec<(Key, Kind, usize, bool)>,
    chars_mode: Option<(Key, usize)>,
    chars_slot: Option<PointerValue<'ctx>>,
    chars_tab: Option<PointerValue<'ctx>>,
    chars_alt: Option<chars::CharsAlt<'ctx>>,
    /// `let cs = chars(s)` of the function being compiled kept as the text
    /// where it is ASCII (chars.rs dual_lets: their values' ids), and the
    /// one being compiled with what it holds there
    dual_lets: HashSet<usize>,
    dual: Option<(String, chars::Dual)>,
    /// A function's version handed a list in registers (regs.rs), by
    /// specialisation and kind; those still to compile (with the parameter)
    regs_fns: HashMap<(Key, Kind), FunctionValue<'ctx>>,
    regs_queue: Vec<(Key, Kind, usize)>,
    /// compiling such a version: the parameter; and its length and room
    regs_mode: Option<usize>,
    regs_in: Option<(IntValue<'ctx>, IntValue<'ctx>)>,
    /// the next call_user calls that version, with this length and room
    regs_alt: Option<(IntValue<'ctx>, IntValue<'ctx>)>,
    /// The block the call being compiled hands its callee's `.into`
    /// version (into.rs).
    into_alt: Option<PointerValue<'ctx>>,
    /// In an `.into` version: the caller's block, its last parameter.
    into_buf: Option<PointerValue<'ctx>>,
    into_fns: HashMap<Key, FunctionValue<'ctx>>,
    into_queue: Vec<Key>,
    /// Which `[u8]` parameters of each specialisation take a view of bytes
    /// (mimic_ir::views::param_views, found once), and the versions over
    /// views declared (bview.rs), those still to compile, and the one being
    /// compiled (its parameters taking views).
    byte_views: Option<Rc<HashMap<Key, Vec<bool>>>>,
    bview_fns: HashMap<(Key, Vec<bool>), FunctionValue<'ctx>>,
    bview_queue: Vec<(Key, Vec<bool>)>,
    bview_mode: Option<Vec<bool>>,
    /// What variables (not `mut`) of numbers and lists of the blocks being
    /// compiled were bound to (the program's own expressions, so their
    /// types are known), and the variables each read then (same.rs);
    /// forgotten when their block ends
    #[allow(clippy::type_complexity)]
    let_exprs: HashMap<PointerValue<'ctx>, (*const Expr, Vec<(String, Option<PointerValue<'ctx>>)>)>,
    /// The ranges of the indices of maps' functions (their variables'
    /// slots), where known when compiling (same.rs)
    index_ranges: HashMap<PointerValue<'ctx>, (i64, i64)>,
    /// `.join` versions of functions giving a text (join_fn_ok): the text
    /// appended to a join's text as it is made, no text of its own
    join_fns: HashMap<Key, FunctionValue<'ctx>>,
    join_queue: Vec<Key>,
    /// In a `.join` version: the text appended to, the separator, and
    /// whether the separator is left out (its last three parameters)
    join_mode: Option<(PointerValue<'ctx>, PointerValue<'ctx>, IntValue<'ctx>)>,
    /// The call (by site) to compile as its `.join` version, appending to
    /// this text; `join_done` says it was
    join_site: Option<(usize, PointerValue<'ctx>, PointerValue<'ctx>, IntValue<'ctx>)>,
    join_done: bool,
    /// The callers' block a specialisation's result may be made in.
    ret_blocks: HashMap<Key, Option<u64>>,
    /// the IR function being compiled keeps this parameter's list in
    /// registers; the IR values that are that list
    regs_param: Option<usize>,
    regs_vals: std::collections::HashSet<u32>,
    /// the specialisation being compiled
    cur_key: Option<Key>,
    /// IR values that are `chars(s)` made a view where ASCII: the argument
    /// of the call they go to, and whether they are
    ir_chars: HashMap<u32, (usize, IntValue<'ctx>)>,
    /// IR values `chars(s)` gave, kept as the text where it is ASCII
    /// (chars.rs ir_dual_vals)
    ir_dual: HashSet<u32>,
    parts_mode: bool,
    tail_ctx: bool,
    /// The function being compiled made a reduction's parallel way a
    /// function of its own (fuse.rs): its length was not known when
    /// compiling
    reduce_outlined: bool,
    want_parts_site: Option<usize>,
    parts_result: Option<inkwell::values::StructValue<'ctx>>,
    /// The loops (`while`, `for`) being compiled, innermost last: where
    /// each ends, and how many scopes were open around it (a `break`
    /// releases the locals of the scopes inside it)
    loops: Vec<(inkwell::basic_block::BasicBlock<'ctx>, usize)>,
    /// `let mut` lists of numbers the loops being compiled only read and
    /// write element by element (element_only_names): held once from the
    /// loop's start, their kind and length checked there, so an element
    /// write is a bounds check and a store
    loop_lists: Vec<(String, LoopList<'ctx>)>,
    /// `s = { s with … }` on a record held on the heap: the variable whose
    /// reference the `with` takes over (from its slot, not retained: inside
    /// a loop nothing moves, and a retained record looks shared and is
    /// copied, its lists with it); `took_var` once it has
    take_var: Option<String>,
    /// tuple field reads (`s.1`, by expression id) that take the field out
    /// of a loop step's owned state (tuple_takes)
    take_fields: Vec<usize>,
    /// compiling the parallel way of a join that has a fused one too
    no_iota_join: bool,
    took_var: bool,
    /// `m[k] = … m[k] …` compiled on the place of k's value (`map_cells`),
    /// and `if has(m, k) { … m[k] … }` reading it there: the expressions
    /// reading it (ids), the place and the value's kind, innermost last
    map_cells: Vec<(Vec<usize>, Cell<'ctx>, u64)>,
    /// The variable uses (expression ids) where a value moves (owned.rs).
    move_at: std::collections::HashSet<usize>,
    /// compiling both arms of an `if` ahead of its choice (spec_if): where
    /// an element read out of bounds goes instead of stopping the program
    spec_slow: Option<BasicBlock<'ctx>>,
    /// a map's kernel writing records over those of the list it reads (held
    /// once: see fused_each_obj)
    reuse_obj: bool,
    /// Fork-join state of the function being defined (see forkjoin.rs).
    fj: forkjoin::State<'ctx>,
    /// the fused expression being compiled (for the GPU decision's note)
    /// The element functions inlined into fused loops (see inline_in_loops)
    elem_fns: std::cell::RefCell<Vec<String>>,
    fused_at: std::cell::Cell<Option<mimic_syntax::Span>>,
}

/// Does `fid` call itself only in tail position, or as one operand of `+` / `×`
/// whose other operand has no self-call (LLVM's accumulator tail-recursion
/// elimination)? Then optimised builds compile the recursion to a loop.
/// Does every value in `d` (parameters, result, every expression and
/// binding) live in registers as a plain number or truth value? Then it
/// holds nothing on the heap at any point, and a call can be abandoned and
/// started over (on the net) without leaking.
fn scalars_only(spec: &Spec, d: &FnDecl) -> bool {
    let plain = |t: Ty| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Never | Ty::Unit);
    if !spec.params.iter().all(|t| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool)) || !plain(spec.ret) {
        return false;
    }
    let mut ok = true;
    d.body.walk(&mut |x| {
        match spec.exprs.get(&id(x)).copied() {
            Some(t) => ok &= plain(t),
            // a function's name in a call (values all have a type)
            None => ok &= matches!(x.kind, ExprKind::Path(_)),
        }
    });
    ok && spec.binds.values().all(|t| plain(*t)) && spec.lets.values().all(|t| plain(*t))
}

fn loops_only(p: &Program, fid: usize, d: &FnDecl) -> bool {
    struct W<'a> {
        p: &'a Program,
        fid: usize,
        module: ModId,
        ok: bool,
    }
    impl W<'_> {
        fn is_self(&self, e: &Expr) -> bool {
            matches!(&e.kind, ExprKind::Call { callee, .. }
                if matches!(&callee.kind, ExprKind::Path(path) if matches!(self.p.lookup(self.module, path), Some(Resolved::Fn(f)) if f == self.fid)))
        }
        /// any self-call anywhere in `e` is a non-tail call
        fn none(&mut self, e: &Expr) {
            if self.is_self(e) {
                self.ok = false;
            }
            self.children(e, false);
        }
        /// `e` is in tail position
        fn tail(&mut self, e: &Expr) {
            match &e.kind {
                ExprKind::Call { args, .. } if self.is_self(e) => args.iter().for_each(|a| self.none(a)),
                ExprKind::Binary { op: BinOp::Add | BinOp::Mul, lhs, rhs } if self.is_self(lhs) || self.is_self(rhs) => {
                    let (call, other) = if self.is_self(lhs) { (lhs, rhs) } else { (rhs, lhs) };
                    self.tail(call);
                    self.none(other);
                }
                ExprKind::If { cond, then, els } => {
                    self.none(cond);
                    self.block(then, true);
                    if let Some(x) = els {
                        self.tail(x);
                    }
                }
                ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b, true),
                ExprKind::Match { scrut, arms } => {
                    self.none(scrut);
                    for a in arms {
                        if let Some(g) = &a.guard {
                            self.none(g);
                        }
                        self.tail(&a.body);
                    }
                }
                _ => self.none(e),
            }
        }
        fn block(&mut self, b: &Block, tail: bool) {
            for s in &b.stmts {
                match s {
                    Stmt::Return(Some(x), _) => self.tail(x),
                    Stmt::LetElse { value, els, .. } => {
                        self.none(value);
                        self.block(els, false);
                    }
                    Stmt::Let { value, .. } | Stmt::Expr(value) | Stmt::LetTuple { value, .. } => self.none(value),
                    Stmt::Assign { index, value, .. } => {
                        if let Some(i) = index {
                            self.none(i);
                        }
                        self.none(value);
                    }
                    Stmt::Return(None, _) | Stmt::Break(_) => {}
                    // (a loop's body is never in tail position)
                    Stmt::While { cond, body, .. } => {
                        self.none(cond);
                        self.block(body, false);
                    }
                }
            }
            if let Some(t) = &b.tail {
                if tail { self.tail(t) } else { self.none(t) }
            }
        }
        fn children(&mut self, e: &Expr, _: bool) {
            match &e.kind {
                ExprKind::Array(xs) | ExprKind::Tuple(xs) | ExprKind::Prim { args: xs, .. } => xs.iter().for_each(|x| self.none(x)),
                ExprKind::Call { callee, args } => {
                    self.none(callee);
                    args.iter().for_each(|x| self.none(x));
                }
                ExprKind::Index { base, index } => {
                    self.none(base);
                    self.none(index);
                }
                ExprKind::Unary { expr, .. } | ExprKind::Field { base: expr, .. } | ExprKind::Named { value: expr, .. } => self.none(expr),
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.none(lhs);
                    self.none(rhs);
                }
                ExprKind::If { cond, then, els } => {
                    self.none(cond);
                    self.block(then, false);
                    if let Some(x) = els {
                        self.none(x);
                    }
                }
                ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b, false),
                ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, x, _)| self.none(x)),
                ExprKind::With { base, fields } => {
                    self.none(base);
                    fields.iter().for_each(|(_, x, _)| self.none(x));
                }
                ExprKind::Match { scrut, arms } => {
                    self.none(scrut);
                    for a in arms {
                        if let Some(g) = &a.guard {
                            self.none(g);
                        }
                        self.none(&a.body);
                    }
                }
                ExprKind::Interp(parts) => parts.iter().for_each(|p| {
                    if let InterpPart::Expr(x) = p {
                        self.none(x)
                    }
                }),
                ExprKind::Lambda { body, .. } => self.none(body),
                _ => {}
            }
        }
    }
    let mut w = W { p, fid, module: p.fns[fid].module, ok: true };
    w.block(&d.body, true);
    w.ok
}

/// What a kernel whose loop exit was rewritten goes through: its checks
/// against the edges split off its middle (`irce`), and the middle then
/// simplified and vectorised as `default<O3>` would.
const KERNEL_SPLIT: &str = concat!(
    "sroa<modify-cfg>,early-cse<memssa>,jump-threading,correlated-propagation,",
    "simplifycfg<keep-loops>,instcombine<no-verify-fixpoint>,aggressive-instcombine,reassociate,",
    "constraint-elimination,",
    "loop-mssa(loop-instsimplify,loop-simplifycfg,licm<no-allowspeculation>,loop-rotate,licm<allowspeculation>,simple-loop-unswitch<nontrivial;trivial>),",
    "simplifycfg<keep-loops>,instcombine<no-verify-fixpoint>,",
    "loop(loop-idiom,indvars,loop-deletion,loop-unroll-full),sroa<modify-cfg>,",
    "vector-combine,mldst-motion,gvn,sccp,bdce,instcombine<no-verify-fixpoint>,jump-threading,",
    "correlated-propagation,adce,memcpyopt,dse,loop-mssa(licm<allowspeculation>),",
    "simplifycfg<keep-loops;hoist-common-insts;sink-common-insts>,instcombine<no-verify-fixpoint>,",
    "float2int,loop(loop-rotate,loop-deletion),loop-distribute,inject-tli-mappings,",
    "loop-vectorize,infer-alignment,loop-load-elim,instcombine<no-verify-fixpoint>,",
    "simplifycfg<hoist-common-insts;sink-common-insts;switch-to-lookup>,",
    "slp-vectorizer,vector-combine,instcombine<no-verify-fixpoint>,loop-unroll<O3>,sroa<preserve-cfg>,",
    "infer-alignment,instcombine<no-verify-fixpoint>,loop-mssa(licm<allowspeculation>),",
    "alignment-from-assumptions,loop-sink,instsimplify,div-rem-pairs,simplifycfg",
);

/// Native recursion is bounded: deeper calls go to the heap-allocated net.
const NATIVE_LIMIT: u64 = 2048;
/// On WebAssembly (one ~1 MB engine stack); must match runtime/mimic_net.c.
const NATIVE_LIMIT_WASM: u64 = 256;

/// Runtime type codes (`TY_*` in mimic_rt.c) for checked unboxing.
fn type_code(t: Ty) -> i32 {
    match t {
        Ty::I64 => 1,
        Ty::F64 => 2,
        Ty::Bool => 3,
        Ty::F32 => 11,
        Ty::I32 => 12,
        Ty::C64 | Ty::C128 => 15,
        // (the sized integers: TY_SIZED plus the dtype, a list TY_SIZEDVEC plus it)
        Ty::Int(k) => 64 + k.dtype(),
        Ty::Arr(El::Int(k), _) => 96 + k.dtype(),
        _ => 0,
    }
}

/// A list type whose values are kept in registers: (element, length).
/// `g[i0] = put(g[i0], i1, put(g[i0][i1], i2, … v))`, as the parser writes
/// `g[i0][i1]…[in] = v`: the indices (two or more) and the value, or None.
fn set_chain<'a>(name: &str, first: &'a Expr, value: &'a Expr) -> Option<(Vec<&'a Expr>, &'a Expr)> {
    fn same(a: &Expr, b: &Expr) -> bool {
        match (&a.kind, &b.kind) {
            (ExprKind::Path(x), ExprKind::Path(y)) => x == y,
            (ExprKind::Int(x), ExprKind::Int(y)) => x == y,
            _ => false,
        }
    }
    // `e` is `name[idxs[0]]…[idxs[last]]`
    fn place(e: &Expr, name: &str, idxs: &[&Expr]) -> bool {
        match (&e.kind, idxs.split_last()) {
            (ExprKind::Path(p), None) => p.len() == 1 && p[0] == name,
            (ExprKind::Index { base, index }, Some((last, rest))) => same(index, last) && place(base, name, rest),
            _ => false,
        }
    }
    let mut idxs = vec![first];
    let mut cur = value;
    while let ExprKind::Call { callee, args } = &cur.kind {
        if !matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == "put") || args.len() != 3 || !place(&args[0], name, &idxs) {
            break;
        }
        if !matches!(args[1].kind, ExprKind::Path(_) | ExprKind::Int(_)) {
            break;
        }
        idxs.push(&args[1]);
        cur = &args[2];
    }
    (idxs.len() >= 2 && idxs.iter().all(|e| matches!(e.kind, ExprKind::Path(_) | ExprKind::Int(_)))).then_some((idxs, cur))
}

/// The fields of a loop step's tuple state `name` that the step can take out
/// instead of sharing (by expression id): `s.k` read once in the whole step,
/// as the list `put`, `push` or `concat` changes, where `s` is used only
/// through its fields (never whole, never in a lambda). The state is the
/// step's own, so with nothing else holding it the list is changed in place.
fn tuple_takes(name: &str, body: &Expr) -> Vec<usize> {
    let is_s = |e: &Expr| matches!(&e.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
    let (mut paths, mut fields) = (0usize, Vec::new());
    let mut in_lambda = false;
    body.walk(&mut |e| match &e.kind {
        ExprKind::Path(_) if is_s(e) => paths += 1,
        ExprKind::Field { base, name: f } if is_s(base) => fields.push((f.clone(), id(e))),
        ExprKind::Lambda { body: lb, .. } => lb.walk(&mut |y| {
            if is_s(y) {
                in_lambda = true;
            }
        }),
        _ => {}
    });
    if in_lambda || paths != fields.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    body.walk(&mut |e| {
        if let ExprKind::Call { callee, args } = &e.kind
            && matches!(&callee.kind, ExprKind::Path(p) if p.len() == 1 && matches!(p[0].as_str(), "put" | "push" | "concat"))
            && let Some(ExprKind::Field { base, name: f }) = args.first().map(|a| &a.kind)
            && is_s(base)
            && fields.iter().filter(|(g, _)| g == f).count() == 1
        {
            out.push(id(&args[0]));
        }
    });
    out
}

/// The runtime allocator's size classes (`SIZE_CLASSES` in mimic_rt.c,
/// the length of `heap_state`'s two arrays), and how many of them, 16
/// bytes apart up to 256, the inline allocator serves (`INLINE_CLASSES`).
const SIZE_CLASSES: u32 = 24;
const INLINE_CLASSES: u64 = 16;

/// A list in registers this long or longer, read at an index known only
/// when running, is read through a stack slot (a store of the list, one
/// load) rather than a select per element: vm's 16-slot stack 0.18 s to
/// 0.15 s, brainf's 0.24 s to 0.14 s on Apple's cores. On x86 (Windows'
/// speed gate) vm was 8% slower than with the selects, so there only on
/// ARM64. (A write the same way, the list stored and loaded back whole,
/// was slower than its selects: brainf 0.31 s)
/// In an optimised build for a CPU such reads and writes are made through
/// tape.rs instead (the list kept in one stack slot where it can be).
const DYN_IN_MEMORY: u32 = 8;

/// The elements a stack block holds for a list lent to a call that cannot
/// keep it (`lend_on_stack`): a longer one is made on the heap.
const LEND_SHORT: u64 = 64;

/// Whether LLVM is told a fact the compiler has proved about lists:
/// "range", a length's range (`len_ranges`); "header", a new list's kind
/// and length (`known_header`); "tape", a stack slot of a list in
/// registers apart from the heap (tape.rs); "bases", a list's first
/// element's address read in a loop as a value of its own (bases.rs).
/// `MIMIC_LLVM_FACTS=0`: none,
/// to compare; a list of names (`range,tape`): only those.
pub(crate) fn facts_on(name: &str) -> bool {
    static ON: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    let on = ON.get_or_init(|| std::env::var("MIMIC_LLVM_FACTS").ok().map(|v| v.split(',').map(str::to_string).collect()));
    on.as_ref().is_none_or(|l| l.iter().any(|x| x == name))
}

/// Every length is below this: it counts elements, each at least a byte.
const LEN_LIMIT: i64 = 1 << 48;

/// Whether typed reads check their list's kind in an optimised build
/// (`MIMIC_KIND_CHECK=1`: they do, to compare). Every list of numbers is
/// the kind its type says: a list of a kind not known is converted and
/// checked where it is bound to a declared type (#521, #544), and a list
/// inside a result where it is made (#542). So a read of `xs: [u8]` needs
/// only its bounds: the length bounds it whatever the kind, and an empty
/// list is never read. Debug builds keep the check, as a test of that.
/// It is dropped from every typed read at once (the index's own check,
/// the checks made before a loop, a kernel's and `put`'s): dropped from
/// the index's own check only, LLVM unswitched loops on the kinds still
/// tested before them (`tokenize` +7%, `kmp` +7% instructions).
fn kind_checks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_KIND_CHECK").as_deref() == Ok("1"))
}

fn fixed(t: Ty) -> Option<(El, u32)> {
    match t {
        Ty::Arr(el, n) if types::reg_el(el) && n > 0 && n as usize <= types::MAX_FIXED => Some((el, n)),
        _ => None,
    }
}

/// The version of `fid` for its declared parameter types, when every
/// parameter is declared with a type known when compiling (no type
/// parameter, nothing dynamic): numbers, truth values, text and lists of
/// numbers, truth values or bytes.
fn declared_key(p: &mimic_check::Program, fid: usize) -> Option<Key> {
    let FnKind::User(d) = &p.fns[fid].kind else { return None };
    if d.params.is_empty() {
        return None;
    }
    let m = p.fns[fid].module;
    let tys = d.params.iter().map(|prm| prm.ty.as_ref().and_then(|t| types::ann_in(p, m, t))).collect::<Option<Vec<Ty>>>()?;
    tys.iter().all(|t| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Int(_) | Ty::Arr(El::I64 | El::F64 | El::Bool | El::U8 | El::Char, 0))).then_some((fid, tys))
}

fn ty_suffix(tys: &[Ty]) -> String {
    tys.iter()
        .map(|t| match t {
            Ty::I64 => "i".to_string(),
            Ty::F64 => "f".to_string(),
            Ty::Bool => "b".to_string(),
            Ty::Dyn => "d".to_string(),
            Ty::Map(id) => format!("m{id}"),
            Ty::Shaped(id) => format!("s{id}"),
            // a list of known length: its own specialisation
            Ty::Arr(e, n) if *n > 0 => format!("{}x{n}", Ty::Arr(*e, 0)).replace(['[', ']'], "_"),
            other => format!("{other}").replace(['[', ']', '(', ')', '?'], "_"),
        })
        .collect::<Vec<_>>()
        .join("")
}

impl<'ctx> Cg<'ctx, '_> {
    // ---- types & values -----------------------------------------------

    fn repr(&self, t: Ty) -> BasicTypeEnum<'ctx> {
        match t {
            Ty::I64 => self.ctx.i64_type().into(),
            Ty::F64 => self.ctx.f64_type().into(),
            Ty::Bool => self.ctx.bool_type().into(),
            Ty::F32 => self.ctx.f32_type().into(),
            Ty::I32 => self.ctx.i32_type().into(),
            Ty::Int(k) => self.int_ty(k).into(),
            Ty::C64 | Ty::C128 => self.cplx_ty().into(),
            _ => match fixed(t) {
                Some((el, n)) => self.el_ty(el).array_type(n).into(),
                None => match self.flat(t) {
                    Some(fs) => {
                        let ts: Vec<BasicTypeEnum> = fs.iter().map(|f| self.repr(*f)).collect();
                        self.ctx.struct_type(&ts, false).into()
                    }
                    None => self.ptr.into(),
                },
            },
        }
    }

    /// A record kept in registers: one whose fields are all numbers, truth
    /// values or lists of known length (a shaped record; at most 64 numbers in
    /// all). Its field types, in declaration order.
    fn flat(&self, t: Ty) -> Option<Vec<Ty>> {
        // a tuple of numbers and truth values: in registers too (a `settle`
        // over (position, crc) keeps its state there, not on the heap)
        if let Ty::Tup(id) = t {
            // (numbers, truth values and short lists of known length, as a
            // flat record holds: a round counter and its 8 working words)
            let es = types::tuple_elems(id);
            let mut n = 0;
            for e in &es {
                match e {
                    Ty::I64 | Ty::F64 | Ty::Bool => n += 1,
                    _ => match fixed(*e) {
                        Some((_, k)) => n += k as usize,
                        None => return None,
                    },
                }
            }
            return (!es.is_empty() && n <= 64).then_some(es);
        }
        let Ty::Obj(id) = t else { return None };
        let tid = types::obj_tid(id);
        let mimic_syntax::ast::TypeKind::Record(fs) = &self.p.types[tid].decl.kind else { return None };
        if fs.is_empty() {
            return None;
        }
        let mut n = 0;
        let mut out = Vec::new();
        for (_, ft, _) in fs {
            let f = types::field_type(self.p, tid, t, ft);
            match f {
                Ty::I64 | Ty::F64 | Ty::Bool => n += 1,
                _ => match fixed(f) {
                    Some((_, k)) => n += k as usize,
                    None => return None,
                },
            }
            out.push(f);
        }
        (n <= 64).then_some(out)
    }

    /// Kept in registers: a list of known length or a flat record.
    fn in_regs(&self, t: Ty) -> bool {
        matches!(t, Ty::F32 | Ty::I32 | Ty::Int(_)) || fixed(t).is_some() || self.flat(t).is_some()
    }

    /// The LLVM type of one element of a list kept in registers.
    /// `+/ ×/ ⌈/ ⌊/` of a list in registers (at least one element), as the
    /// runtime's `mim_reduce_*` gives it: left to right from the first
    /// element, integers wrapping, `⌈`/`⌊` keeping the earlier on a tie;
    /// truth values as 0 and 1. `None` for a result of another type.
    fn fold_regs(&self, prim: Prim, a: inkwell::values::ArrayValue<'ctx>, el: El, ty: Ty) -> R<Option<V<'ctx>>> {
        let n = a.get_type().len();
        let i64t = self.ctx.i64_type();
        match (el, ty) {
            (El::I64 | El::Bool, Ty::I64) => {
                let get = |k: u32| -> R<IntValue<'ctx>> {
                    let x = self.b.build_extract_value(a, k, "").s()?.into_int_value();
                    Ok(if el == El::Bool { self.b.build_int_z_extend(x, i64t, "").s()? } else { x })
                };
                let mut acc = get(0)?;
                for k in 1..n {
                    let x = get(k)?;
                    acc = match prim {
                        Prim::Sum => self.b.build_int_add(acc, x, "").s()?,
                        Prim::Product => self.b.build_int_mul(acc, x, "").s()?,
                        Prim::Maximum => {
                            let gt = self.b.build_int_compare(IntPredicate::SGT, x, acc, "").s()?;
                            self.b.build_select(gt, x, acc, "").s()?.into_int_value()
                        }
                        _ => {
                            let lt = self.b.build_int_compare(IntPredicate::SLT, x, acc, "").s()?;
                            self.b.build_select(lt, x, acc, "").s()?.into_int_value()
                        }
                    };
                }
                Ok(Some(V::I(acc)))
            }
            (El::F64, Ty::F64) => {
                let get = |k: u32| -> R<FloatValue<'ctx>> { Ok(self.b.build_extract_value(a, k, "").s()?.into_float_value()) };
                let mut acc = get(0)?;
                for k in 1..n {
                    let x = get(k)?;
                    acc = match prim {
                        Prim::Sum => self.b.build_float_add(acc, x, "").s()?,
                        Prim::Product => self.b.build_float_mul(acc, x, "").s()?,
                        Prim::Maximum => {
                            let gt = self.b.build_float_compare(FloatPredicate::OGT, x, acc, "").s()?;
                            self.b.build_select(gt, x, acc, "").s()?.into_float_value()
                        }
                        _ => {
                            let lt = self.b.build_float_compare(FloatPredicate::OLT, x, acc, "").s()?;
                            self.b.build_select(lt, x, acc, "").s()?.into_float_value()
                        }
                    };
                }
                Ok(Some(V::F(acc)))
            }
            _ => Ok(None),
        }
    }

    /// An element of a list in registers: the register of the element's own
    /// type (`f32` a `float`, a `u16` an `i16`, a byte an `i8`), laid out
    /// as the list on the heap lays it out (but a truth value, an `i1`).
    fn el_ty(&self, el: El) -> BasicTypeEnum<'ctx> {
        match el {
            El::F64 => self.ctx.f64_type().into(),
            El::Bool => self.ctx.bool_type().into(),
            El::F32 => self.ctx.f32_type().into(),
            El::I32 => self.ctx.i32_type().into(),
            El::Int(k) => self.int_ty(k).into(),
            El::U8 => self.ctx.i8_type().into(),
            _ => self.ctx.i64_type().into(),
        }
    }

    /// An element of a list on the heap: a byte for a truth value or a
    /// byte, else as in registers.
    fn el_mem_ty(&self, el: El) -> BasicTypeEnum<'ctx> {
        match el {
            El::Bool | El::U8 => self.ctx.i8_type().into(),
            _ => self.el_ty(el),
        }
    }

    /// An element read from the heap (of [`Self::el_mem_ty`]) as it is held
    /// in registers.
    fn el_from_mem(&self, x: BasicValueEnum<'ctx>, el: El) -> R<V<'ctx>> {
        Ok(match el {
            El::Bool => V::B(self.b.build_int_compare(IntPredicate::NE, x.into_int_value(), self.ctx.i8_type().const_zero(), "").s()?),
            _ => self.el_val(x, el),
        })
    }

    /// An element in registers (of [`Self::el_ty`]) as the heap holds it.
    fn el_to_mem(&self, x: BasicValueEnum<'ctx>, el: El) -> R<BasicValueEnum<'ctx>> {
        Ok(match el {
            El::Bool => self.b.build_int_z_extend(x.into_int_value(), self.ctx.i8_type(), "").s()?.into(),
            _ => x,
        })
    }

    /// An element of a list in registers as a scalar value (a byte reads
    /// as an i64).
    fn el_val(&self, x: BasicValueEnum<'ctx>, el: El) -> V<'ctx> {
        if el == El::U8
            && let Ok(w) = self.b.build_int_z_extend(x.into_int_value(), self.ctx.i64_type(), "")
        {
            return V::I(w);
        }
        self.val_of(x, Ty::of_el(el), false)
    }

    /// `v` converted to an element of `el` in registers (a byte: the low
    /// 8 bits of a number checked to be one).
    fn el_basic(&self, v: V<'ctx>, el: El) -> R<BasicValueEnum<'ctx>> {
        Ok(match el {
            El::F64 => self.to_f64(v)?.into(),
            El::Bool => self.truth(v)?.into(),
            El::I64 => self.to_i64(v)?.into(),
            El::U8 => self.basic(self.as_ty(v, Ty::Int(types::Ik::U8), "a byte")?),
            _ => self.basic(self.as_ty(v, Ty::of_el(el), "an element of a list")?),
        })
    }

    /// Element `k` (a constant) of a list in registers, as a scalar value.
    fn elem_at(&self, a: inkwell::values::ArrayValue<'ctx>, el: El, k: u32) -> R<V<'ctx>> {
        let x = self.b.build_extract_value(a, k, "").s()?;
        Ok(self.el_val(x, el))
    }

    /// A list in registers from its elements (converted to `el`).
    fn fixed_from(&self, el: El, elems: &[V<'ctx>]) -> R<V<'ctx>> {
        let at = self.el_ty(el).array_type(elems.len() as u32);
        let mut a = at.get_undef();
        for (k, v) in elems.iter().enumerate() {
            let x = self.el_basic(*v, el)?;
            a = self.b.build_insert_value(a, x, k as u32, "").s()?.into_array_value();
        }
        Ok(V::A(a, el))
    }

    /// A function's address as a plain data pointer. On targets that keep code
    /// in its own address space (AVR's program memory) this is a cast.
    /// A stack slot as a plain pointer. On targets whose stack lives in its own
    /// address space (AMDGPU: 5) this is a cast to the generic one.
    pub(crate) fn to_generic(&self, b: &inkwell::builder::Builder<'ctx>, p: PointerValue<'ctx>) -> R<PointerValue<'ctx>> {
        if p.get_type().get_address_space() == self.ptr.get_address_space() {
            Ok(p)
        } else {
            b.build_address_space_cast(p, self.ptr, "").s()
        }
    }

    /// A global's address as a plain pointer (GPU targets keep globals in
    /// their own address space).
    pub(crate) fn gaddr(&self, g: inkwell::values::GlobalValue<'ctx>) -> PointerValue<'ctx> {
        let p = g.as_pointer_value();
        if p.get_type().get_address_space() == self.ptr.get_address_space() { p } else { p.const_address_space_cast(self.ptr) }
    }

    pub(crate) fn fn_addr(&self, f: FunctionValue<'ctx>) -> PointerValue<'ctx> {
        let p = f.as_global_value().as_pointer_value();
        if p.get_type().get_address_space() == self.ptr.get_address_space() { p } else { p.const_address_space_cast(self.ptr) }
    }

    fn fn_type(&self, params: &[Ty], ret: Ty) -> inkwell::types::FunctionType<'ctx> {
        let ps: Vec<BasicMetadataTypeEnum> = params.iter().map(|t| self.repr(*t).into()).collect();
        self.repr(ret).fn_type(&ps, false)
    }

    fn basic(&self, v: V<'ctx>) -> BasicValueEnum<'ctx> {
        match v {
            V::P(p, _) => p.into(),
            V::I(i) | V::B(i) | V::N(i, _) => i.into(),
            V::F(f) | V::F32(f) => f.into(),
            V::A(a, _) => a.into(),
            V::R(r, _) | V::C(r, _) => r.into(),
        }
    }

    fn val_of(&self, bv: BasicValueEnum<'ctx>, t: Ty, owned: bool) -> V<'ctx> {
        match t {
            Ty::I64 => V::I(bv.into_int_value()),
            Ty::F64 => V::F(bv.into_float_value()),
            Ty::Bool => V::B(bv.into_int_value()),
            Ty::F32 => V::F32(bv.into_float_value()),
            Ty::I32 => V::N(bv.into_int_value(), types::Ik::I32),
            Ty::Int(k) => V::N(bv.into_int_value(), k),
            Ty::C64 | Ty::C128 => V::C(bv.into_struct_value(), t == Ty::C64),
            _ => match fixed(t) {
                Some((el, _)) => V::A(bv.into_array_value(), el),
                None if self.flat(t).is_some() => V::R(bv.into_struct_value(), t),
                None => V::P(bv.into_pointer_value(), owned),
            },
        }
    }

    fn null(&self) -> V<'ctx> {
        V::P(self.ptr.const_null(), true)
    }

    fn own(&self, v: V<'ctx>) -> R<V<'ctx>> {
        if let V::P(p, false) = v {
            // (a text literal is immortal: nothing to count)
            if !lit_text_ptr(p) { self.call_rt("mim_retain", &[p.into()])?; }
            return Ok(V::P(p, true));
        }
        Ok(v)
    }

    fn drop_tmp(&self, v: V<'ctx>) -> R<()> {
        if let V::P(p, true) = v {
            self.release(p)?;
        }
        Ok(())
    }

    /// In the functions that call themselves last, and those they call (two
    /// levels: what inlining may bring into them): a runtime call given an
    /// array of values on the stack, which it reads during the call and does
    /// not keep (runtime/mimic_rt.c), says so to LLVM (`captures(none)`). The
    /// array then does not escape, and the call to itself can still be a
    /// jump (a recursion that builds a string or a record on the way runs as
    /// a loop). Only there: said everywhere, LLVM marked other calls as tail
    /// calls too, and `vm` and `http_parse` ran 6-10% slower.
    fn mark_arg_arrays(&self) {
        use inkwell::values::{CallSiteValue, InstructionOpcode};
        let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("captures");
        if kind == 0 || self.tail_fns.is_empty() {
            return;
        }
        let calls = |f: FunctionValue<'ctx>| -> Vec<CallSiteValue<'ctx>> {
            f.get_basic_blocks()
                .into_iter()
                .flat_map(|b| b.get_instructions())
                .filter(|i| i.get_opcode() == InstructionOpcode::Call)
                .filter_map(|i| CallSiteValue::try_from(i).ok())
                .collect()
        };
        let mut set: Vec<FunctionValue<'ctx>> = self.module.get_functions().filter(|f| self.tail_fns.contains(f.get_name().to_string_lossy().as_ref())).collect();
        let mut frontier = set.clone();
        for _ in 0..2 {
            let mut next = Vec::new();
            for f in &frontier {
                for c in calls(*f) {
                    if let Some(g) = c.get_called_fn_value()
                        && g.count_basic_blocks() > 0
                        && !set.contains(&g)
                    {
                        set.push(g);
                        next.push(g);
                    }
                }
            }
            frontier = next;
        }
        for f in set {
            for c in calls(f) {
                let Some(g) = c.get_called_fn_value() else { continue };
                let i = match g.get_name().to_bytes() {
                    b"mim_concat" | b"mim_array_lit" => 1,
                    b"mim_obj" | b"mim_closure" => 2,
                    b"mim_closure_checked" => 3,
                    _ => continue,
                };
                c.add_attribute(inkwell::attributes::AttributeLoc::Param(i), self.ctx.create_enum_attribute(kind, 0));
            }
        }
    }

    /// Release a value: short numeric vectors held once go straight back to
    /// this thread's free list, inline; everything else through mim_release.
    /// [`Self::release`] of a value the type says is a list of bytes: held
    /// once, given back without the runtime (`_mimic_release_bytes`).
    pub(crate) fn release_bytes(&self, p: PointerValue<'ctx>) -> R<()> {
        if self.heap_ok() {
            self.b.build_call(self.release_bytes_fn(false), &[p.into()], "").s()?;
            return Ok(());
        }
        self.release(p)
    }

    fn release(&self, p: PointerValue<'ctx>) -> R<()> {
        // (this thread's heap fetched inside, only when it frees)
        match self.heap_ok() {
            true => {
                self.b.build_call(self.release_fn(false), &[p.into()], "").s()?;
            }
            false if !self.tail_calls.is_empty() => self.release_out(p)?,
            false => {
                self.call_rt("mim_release", &[p.into()])?;
            }
        }
        Ok(())
    }

    /// `mim_release`, out of line, after a check for null (a value moved
    /// away): once the variable is a register, a release after a moved
    /// value folds away, and a call before it can still be the function's
    /// last act (a recursion that runs as a loop)
    fn release_out(&self, p: PointerValue<'ctx>) -> R<()> {
        let f = self.b.get_insert_block().and_then(|b| b.get_parent()).ok_or("internal compiler error: release outside a function")?;
        let go = self.ctx.append_basic_block(f, "rel");
        let done = self.ctx.append_basic_block(f, "rel_done");
        let null = self.b.build_is_null(p, "").s()?;
        self.b.build_conditional_branch(null, done, go).s()?;
        self.b.position_at_end(go);
        self.call_rt("mim_release", &[p.into()])?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// release_out for a value of type `ty`: a list of lists of numbers,
    /// where there is a heap, through `_mimic_release_rows` (rows and list
    /// given back without the runtime: sudokucheck's grid, released before
    /// each self-call); anything else as release_out.
    fn release_typed(&self, p: PointerValue<'ctx>, ty: Ty) -> R<()> {
        if !(self.heap_ok() && self.rows_in(ty)) {
            return self.release_out(p);
        }
        let f = self.b.get_insert_block().and_then(|b| b.get_parent()).ok_or("internal compiler error: release outside a function")?;
        let go = self.ctx.append_basic_block(f, "rel");
        let done = self.ctx.append_basic_block(f, "rel_done");
        let null = self.b.build_is_null(p, "").s()?;
        self.b.build_conditional_branch(null, done, go).s()?;
        self.b.position_at_end(go);
        self.b.build_call(self.release_rows_fn(false), &[p.into()], "").s()?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// A fresh vector of `n` elements of `dtype` (uninitialised elements).
    fn alloc_vec(&self, dtype: i32, n: IntValue<'ctx>) -> R<V<'ctx>> {
        let v = match self.heap()? {
            Some(h) => {
                let f = self.alloc_vec_fn();
                let r = self.b.build_call(f, &[h.into(), self.i32c(dtype), n.into()], "").s()?;
                V::P(r.try_as_basic_value().basic().unwrap().into_pointer_value(), true)
            }
            None => self.call_rt_ptr("mim_alloc_vec", &[self.i32c(dtype), n.into()])?,
        };
        if let V::P(p, _) = v {
            self.known_header(p, dtype, n)?;
        }
        Ok(v)
    }

    /// The kind word of a vector of `dtype` (its dtype and rank 1, as one
    /// i64 read them, kind_want).
    pub(crate) fn kind_word(&self, dtype: i32) -> u64 {
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        if little { (1u64 << 32) | dtype as u32 as u64 } else { ((dtype as u32 as u64) << 32) | 1 }
    }

    /// A vector just made by a call (`_mimic_alloc_vec`, `_mimic_stack_vec`,
    /// the runtime's `mim_alloc_vec`): its kind and length, which the call
    /// wrote, written again here as the same words, so LLVM knows them. A
    /// call kept apart is opaque: a loop reading the list under a test
    /// (`vm`'s `arg[v.pc]` after `code[v.pc]`) loaded its kind and length
    /// at every step, a load LLVM may not move above the test; now each
    /// read takes the stored words, the length a number in a register and
    /// the kind's test known to pass.
    pub(crate) fn known_header(&self, p: PointerValue<'ctx>, dtype: i32, n: IntValue<'ctx>) -> R<()> {
        if !facts_on("header") {
            return Ok(());
        }
        let (i64t, vt) = (self.ctx.i64_type(), self.val_ty());
        let k = self.b.build_store(self.b.build_struct_gep(vt, p, 1, "").s()?, i64t.const_int(self.kind_word(dtype), false)).s()?;
        self.tbaa(k, "header")?;
        let l = self.b.build_store(self.b.build_struct_gep(vt, p, 3, "").s()?, n).s()?;
        self.tbaa(l, "header")?;
        Ok(())
    }

    /// Whether this build allocates and frees inline: optimised builds, on
    /// targets with the atomic loads the inline paths use (not eBPF).
    fn heap_ok(&self) -> bool {
        self.cur_fn.is_some() && self.opt_level >= 2 && !self.module.get_triple().as_str().to_string_lossy().starts_with("bpf")
    }

    /// Whether a record held once is updated in place by `with` (its lists
    /// taken out and changed, not copied): every build, debug included (it
    /// needs only atomic loads, which eBPF lacks), unlike the inline heap.
    fn in_place_ok(&self) -> bool {
        self.cur_fn.is_some() && !self.module.get_triple().as_str().to_string_lossy().starts_with("bpf")
    }

    /// This thread's heap, fetched where it is needed (not at the top of the
    /// function): `mim_heap` reads no memory the program sees and may run
    /// anywhere, so LLVM merges the fetches one dominates and lifts them out
    /// of loops, while a path that neither makes nor frees a value (a
    /// recursive call's way down, its base case) fetches nothing. (A
    /// function with a loop gets one fetch at its top again:
    /// `heap_once_in_loops`.)
    fn heap(&self) -> R<Option<PointerValue<'ctx>>> {
        if self.cur_fn.is_none() || !self.heap_ok() {
            return Ok(None);
        }
        let h = self.b.build_call(self.rt("mim_heap"), &[], "heap").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        Ok(Some(h))
    }

    /// LLVM types shared with the runtime: `mim_val` and `heap_state`.
    /// Marks a load or store with the kind of memory it touches (TBAA): a
    /// value's header ("header": count, kind, length) or a list's numbers
    /// ("elem"), a list's handles ("handle": its rows, records, strings) or
    /// a record's fields ("slot"), which never overlap. So a loop writing numbers keeps the
    /// headers it reads in registers, while a call (a release, a free) still
    /// stops any load from moving past it, which `invariant.load` did not.
    /// Accesses not marked may touch either.
    pub(crate) fn tbaa<T: inkwell::values::AsValueRef + Copy>(&self, v: T, kind: &str) -> R<()> {
        let i = unsafe { inkwell::values::InstructionValue::new(v.as_value_ref()) };
        i.set_metadata(self.tbaa_tag(kind), self.ctx.get_kind_id("tbaa")).map_err(|e| e.to_string())
    }

    /// The TBAA tag of a kind of memory (nodes are uniqued: the same one
    /// each time, so tags compare equal)
    fn tbaa_tag(&self, kind: &str) -> inkwell::values::MetadataValue<'ctx> {
        let root = self.ctx.metadata_node(&[self.ctx.metadata_string("mimic memory").into()]);
        let zero = self.ctx.i64_type().const_zero();
        let ty = self.ctx.metadata_node(&[self.ctx.metadata_string(kind).into(), root.into(), zero.into()]);
        self.ctx.metadata_node(&[ty.into(), ty.into(), zero.into()])
    }

    /// The functions an element function of a fused loop calls go inside
    /// the loop too, when small and not recursive (`life`'s `neighbours`
    /// and the eight `cell`s it reads): their checks that hold for the
    /// whole loop (each row's kind, the grid's length) then leave it, as
    /// in C's loop, where LLVM's own measure of their size kept them out.
    fn inline_in_loops(&self) {
        use inkwell::values::{FunctionValue, InstructionOpcode};
        const LIMIT: usize = 1500;
        fn calls<'c>(f: FunctionValue<'c>) -> Vec<(inkwell::values::CallSiteValue<'c>, FunctionValue<'c>)> {
            let mut out = Vec::new();
            for bb in f.get_basic_blocks() {
                let mut at = bb.get_first_instruction();
                while let Some(i) = at {
                    at = i.get_next_instruction();
                    // (not one kept apart on purpose, `noinline`: a
                    // reduction's parallel way, fuse.rs, which stays a call
                    // known to change nothing the loop reads)
                    if i.get_opcode() == InstructionOpcode::Call
                        && let Ok(c) = inkwell::values::CallSiteValue::try_from(i)
                        && let Some(g) = c.get_called_fn_value()
                        && g.count_basic_blocks() > 0
                        && g.get_enum_attribute(inkwell::attributes::AttributeLoc::Function, inkwell::attributes::Attribute::get_named_enum_kind_id("noinline")).is_none()
                    {
                        out.push((c, g));
                    }
                }
            }
            out
        }
        fn size(f: FunctionValue) -> usize {
            f.get_basic_blocks().iter().map(|b| b.get_instructions().count()).sum()
        }
        // the whole size of g with what it calls; None: recursion or too big
        fn total<'c>(g: FunctionValue<'c>, path: &mut Vec<FunctionValue<'c>>) -> Option<usize> {
            if path.contains(&g) {
                return None;
            }
            path.push(g);
            let mut n = size(g);
            for (_, h) in calls(g) {
                n += total(h, path)?;
                if n > LIMIT {
                    path.pop();
                    return None;
                }
            }
            path.pop();
            (n <= LIMIT).then_some(n)
        }
        fn mark<'c>(ctx: &'c inkwell::context::Context, f: FunctionValue<'c>) {
            let always = ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0);
            for (c, g) in calls(f) {
                if total(g, &mut vec![f]).is_some() {
                    c.add_attribute(inkwell::attributes::AttributeLoc::Function, always);
                    mark(ctx, g);
                }
            }
        }
        for name in self.elem_fns.borrow().iter() {
            if let Some(f) = self.module.get_function(name) {
                mark(self.ctx, f);
            }
        }
    }

    /// A function with a loop fetches this thread's heap once, first thing,
    /// and hands it to its releases (`_mimic_release_h`), as all functions
    /// did before the fetch moved to each use (`heap`): the fetches LLVM
    /// lifts out of a loop changed the layout of hot loops it did not
    /// speed up (an interpreter's dispatch loop crossing a 64-byte line,
    /// +9% on x86; a reduction's tail loop crossing one, +10% on Apple
    /// cores). So does one that calls itself last (a loop after LLVM's
    /// tail calls: `sudoku`'s search). A function without a loop (a
    /// recursion's way down, its base case) keeps them where values are
    /// made or freed.
    fn heap_once_in_loops(&self) -> R<()> {
        use inkwell::values::{BasicMetadataValueEnum, CallSiteValue, InstructionOpcode};
        if self.module.get_function("mim_heap").is_none() {
            return Ok(());
        }
        let names = |c: &CallSiteValue| c.get_called_fn_value().map(|g| g.get_name().to_string_lossy().to_string());
        for f in self.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            let mut heaps = Vec::new();
            let mut releases = Vec::new();
            for bb in f.get_basic_blocks() {
                for i in bb.get_instructions() {
                    if i.get_opcode() != InstructionOpcode::Call {
                        continue;
                    }
                    let Ok(c) = CallSiteValue::try_from(i) else { continue };
                    match names(&c).as_deref() {
                        Some("mim_heap") => heaps.push(i),
                        Some("_mimic_release") => releases.push((i, 0)),
                        Some("_mimic_release_rows") => releases.push((i, 1)),
                        Some("_mimic_release_bytes") => releases.push((i, 2)),
                        _ => {}
                    }
                }
            }
            // (a function calling itself last is a loop once LLVM is done)
            if heaps.is_empty() || !(has_cycle(f) || self.tail_fns.contains(f.get_name().to_string_lossy().as_ref())) {
                continue;
            }
            let entry = f.get_first_basic_block().ok_or("function without a body")?;
            let b = self.ctx.create_builder();
            match entry.get_first_instruction() {
                Some(i) => b.position_before(&i),
                None => b.position_at_end(entry),
            }
            let h = b.build_call(self.rt("mim_heap"), &[], "heap").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            let hi = h.as_instruction().ok_or("internal compiler error: the heap is no instruction")?;
            for i in heaps {
                i.replace_all_uses_with(&hi);
                i.erase_from_basic_block();
            }
            for (i, kind) in releases {
                let v = i.get_operand(0).and_then(|o| o.value()).ok_or("internal compiler error: a release without its value")?;
                let g = match kind {
                    1 => self.release_rows_fn(true),
                    2 => self.release_bytes_fn(true),
                    _ => self.release_fn(true),
                };
                b.position_before(&i);
                let args: [BasicMetadataValueEnum; 2] = [h.into(), v.into()];
                b.build_call(g, &args, "").s()?;
                i.erase_from_basic_block();
            }
        }
        Ok(())
    }

    /// Every load of a value's kind or length (a header's fields 1 and 3)
    /// not yet marked is marked "header" (see `tbaa`): the paths reading
    /// lengths are many (`≢`, indexing, the IR's lists …), and one unmarked
    /// read was enough to keep a loop writing numbers from leaving it out
    /// (`life`'s `≢ grid` in each of a cell's eight neighbours). Safe: a
    /// store into a header is marked "header" or not marked at all, and an
    /// unmarked store may touch anything.
    fn tag_header_loads(&self) -> R<()> {
        use inkwell::values::{AsValueRef, BasicValue, InstructionOpcode};
        let vt = self.val_ty();
        let kind = self.ctx.get_kind_id("tbaa");
        let mut found = Vec::new();
        for f in self.module.get_functions() {
            for bb in f.get_basic_blocks() {
                let mut at = bb.get_first_instruction();
                while let Some(i) = at {
                    at = i.get_next_instruction();
                    if i.get_opcode() != InstructionOpcode::Load || i.get_metadata(kind).is_some() || !i.get_type().is_int_type() {
                        continue;
                    }
                    let Some(gep) = i.get_operand(0).and_then(|o| o.value()).and_then(|o| o.as_instruction_value()) else { continue };
                    if gep.get_opcode() != InstructionOpcode::GetElementPtr || gep.get_num_operands() != 3 {
                        continue;
                    }
                    // SAFETY: a GEP instruction of this module
                    let src = unsafe { inkwell::llvm_sys::core::LLVMGetGEPSourceElementType(gep.as_value_ref()) };
                    if src != inkwell::types::AsTypeRef::as_type_ref(&vt) {
                        continue;
                    }
                    let idx = |k: u32| gep.get_operand(k).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_zero_extended_constant());
                    if idx(1) == Some(0) && matches!(idx(2), Some(1 | 3)) {
                        found.push(i);
                    }
                }
            }
        }
        for i in found {
            self.tbaa(i, "header")?;
        }
        if facts_on("range") {
            self.len_ranges()?;
        }
        Ok(())
    }

    /// Every load of a value's length (a header's field 3, as i64) told
    /// its range, `0 ≤ len < 2^48`: a length counts elements, each at
    /// least a byte of memory. With it LLVM knows `len - 1` does not wrap
    /// and an index tested `0 ≤ i < len` signed is the same as unsigned.
    fn len_ranges(&self) -> R<()> {
        use inkwell::values::{AsValueRef, BasicValue, InstructionOpcode};
        let vt = self.val_ty();
        let kind = self.ctx.get_kind_id("range");
        let mut found = Vec::new();
        for f in self.module.get_functions() {
            for bb in f.get_basic_blocks() {
                let mut at = bb.get_first_instruction();
                while let Some(i) = at {
                    at = i.get_next_instruction();
                    if i.get_opcode() != InstructionOpcode::Load || i.get_metadata(kind).is_some() || !i.get_type().is_int_type() || i.get_type().into_int_type().get_bit_width() != 64 {
                        continue;
                    }
                    let Some(gep) = i.get_operand(0).and_then(|o| o.value()).and_then(|o| o.as_instruction_value()) else { continue };
                    if gep.get_opcode() != InstructionOpcode::GetElementPtr || gep.get_num_operands() != 3 {
                        continue;
                    }
                    // SAFETY: a GEP instruction of this module
                    let src = unsafe { inkwell::llvm_sys::core::LLVMGetGEPSourceElementType(gep.as_value_ref()) };
                    if src != inkwell::types::AsTypeRef::as_type_ref(&vt) {
                        continue;
                    }
                    let idx = |k: u32| gep.get_operand(k).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_zero_extended_constant());
                    if idx(1) == Some(0) && idx(2) == Some(3) {
                        found.push(i);
                    }
                }
            }
        }
        for i in found {
            // SAFETY: a load of this module
            let v = unsafe { BasicValueEnum::new(i.as_value_ref()) };
            self.range_md(v, (0, LEN_LIMIT - 1))?;
        }
        Ok(())
    }

    /// After optimising: each kernel's loop exit, which LLVM turns into
    /// `i + 1 == hi`, written back as `i + 1 < hi` continuing the loop (the
    /// same where `i` counts up by one from `lo < hi`, as a kernel's does),
    /// the form LLVM's range check elimination (`irce`) takes a loop in.
    /// The names of the kernels rewritten.
    fn kernel_latches(&self) -> R<Vec<String>> {
        use inkwell::values::{BasicValue, InstructionOpcode};
        let mut any = Vec::new();
        for (k, f) in self.kernels.iter().filter_map(|k| Some((k, self.module.get_function(k)?))) {
            let (Some(lo), Some(hi)) = (f.get_nth_param(1), f.get_nth_param(2)) else { continue };
            for bb in f.get_basic_blocks() {
                let Some(br) = bb.get_terminator() else { continue };
                if br.get_opcode() != InstructionOpcode::CondBr || br.get_num_operands() != 3 {
                    continue;
                }
                let Some(cmp) = br.get_operand(0).and_then(|o| o.value()).and_then(|v| v.as_instruction_value()) else { continue };
                if cmp.get_opcode() != InstructionOpcode::ICmp || cmp.get_icmp_predicate() != Some(IntPredicate::EQ) {
                    continue;
                }
                let (Some(x), Some(y)) = (cmp.get_operand(0).and_then(|o| o.value()), cmp.get_operand(1).and_then(|o| o.value())) else { continue };
                if y != hi {
                    continue;
                }
                // x = phi + 1, the phi in the block the loop goes back to
                let Some(inc) = x.as_instruction_value() else { continue };
                if inc.get_opcode() != InstructionOpcode::Add {
                    continue;
                }
                let one = inc.get_operand(1).and_then(|o| o.value()).filter(|v| v.is_int_value()).and_then(|v| v.into_int_value().get_zero_extended_constant());
                let Some(phi) = inc.get_operand(0).and_then(|o| o.value()).and_then(|v| v.as_instruction_value()) else { continue };
                if one != Some(1) || phi.get_opcode() != InstructionOpcode::Phi {
                    continue;
                }
                // `br (x == hi), exit, header`: successor 0 is where it goes
                // when the test holds (LLVMGetSuccessor; the operands' order
                // changed with LLVM 23)
                let succ = |k: u32| -> Option<inkwell::basic_block::BasicBlock<'ctx>> {
                    use inkwell::values::AsValueRef;
                    // SAFETY: a conditional branch of this module has two successors
                    let b = unsafe { inkwell::llvm_sys::core::LLVMGetSuccessor(br.as_value_ref(), k) };
                    unsafe { inkwell::basic_block::BasicBlock::new(b) }
                };
                let (Some(exit), Some(header)) = (succ(0), succ(1)) else { continue };
                // (and starting at `lo`: below `hi`, past the kernel's test)
                let starts = inkwell::values::PhiValue::try_from(phi).map(|p| (0..p.count_incoming()).any(|k| p.get_incoming(k).is_some_and(|(v, _)| v == lo))).unwrap_or(false);
                if !starts || phi.get_parent() != Some(header) || cmp.get_first_use().and_then(|u| u.get_next_use()).is_some() {
                    continue;
                }
                // (a builder of its own: one left placed at the branch erased
                // here would point at freed memory)
                let b = self.ctx.create_builder();
                b.position_before(&br);
                let lt = b.build_int_compare(IntPredicate::SLT, x.into_int_value(), hi.into_int_value(), "more").s()?;
                b.build_conditional_branch(lt, header, exit).s()?;
                br.erase_from_basic_block();
                cmp.erase_from_basic_block();
                if !any.contains(k) {
                    any.push(k.clone());
                }
            }
        }
        Ok(any)
    }

    /// Every loop of kernel `f` but its own (over its positions, or its
    /// rows and their columns: blocks `body`, `row` and `col`) and the
    /// maps over `⍳ n` written out in it (`sm_body`: `⍳ ≢ n.kind ¨ (s => …
    /// n.lo[s] …)`, a check of `s` against each other list it reads at
    /// every step, `regex` 14% of its instructions) hidden from `irce`:
    /// its exit's test behind a `freeze` named `hold`, which `irce` does
    /// not see through, undone by `release_loops`. A loop's exit here is a
    /// branch back to a block before it with a phi it feeds.
    fn hold_inner_loops(&self, f: FunctionValue<'ctx>) -> R<()> {
        use inkwell::values::{AsValueRef, BasicValue, InstructionOpcode};
        use inkwell::llvm_sys::core::{LLVMBuildFreeze, LLVMGetCondition, LLVMGetSuccessor, LLVMSetCondition};
        let blocks = f.get_basic_blocks();
        let b = self.ctx.create_builder();
        for (at, bb) in blocks.iter().enumerate() {
            let Some(br) = bb.get_terminator() else { continue };
            if br.get_opcode() != InstructionOpcode::CondBr || br.get_num_operands() != 3 {
                continue;
            }
            // SAFETY: a conditional branch of this function
            let cond = unsafe { LLVMGetCondition(br.as_value_ref()) };
            let is_cmp = br.get_operand(0).and_then(|o| o.value()).and_then(|v| v.as_instruction_value()).is_some_and(|i| i.get_opcode() == InstructionOpcode::ICmp);
            if !is_cmp {
                continue;
            }
            let back = (0..2).any(|k| {
                // SAFETY: a conditional branch has two successors
                let s = unsafe { BasicBlock::new(LLVMGetSuccessor(br.as_value_ref(), k)) };
                s.is_some_and(|s| {
                    let own = s.get_name().to_bytes().split(|&c| c == b'.').next().is_some_and(|n| matches!(n, b"body" | b"col" | b"row" | b"sm_body"));
                    !own && blocks[..=at].contains(&s)
                        && s.get_first_instruction().and_then(|i| inkwell::values::PhiValue::try_from(i).ok()).is_some_and(|p| p.get_incomings().any(|(_, from)| from == *bb))
                })
            });
            if !back {
                continue;
            }
            b.position_before(&br);
            let name = std::ffi::CString::new("hold").s()?;
            // SAFETY: the builder is placed in this function, and the
            // condition an i1 of it
            unsafe {
                let fr = LLVMBuildFreeze(b.as_mut_ptr(), cond, name.as_ptr());
                LLVMSetCondition(br.as_value_ref(), fr);
            }
        }
        Ok(())
    }

    /// The `freeze`s `hold_inner_loops` put in `f` (and in the copies `irce`
    /// made of them) taken out. Whether `irce` split a loop of `f` (its
    /// blocks after the middle named `postloop`).
    fn release_loops(&self, f: FunctionValue<'ctx>) -> bool {
        use inkwell::values::{AsValueRef, InstructionOpcode};
        let mut split = false;
        for bb in f.get_basic_blocks() {
            split |= bb.get_name().to_bytes().ends_with(b"postloop");
            let mut at = bb.get_first_instruction();
            while let Some(i) = at {
                at = i.get_next_instruction();
                if i.get_opcode() == InstructionOpcode::Freeze
                    && i.get_name().is_some_and(|n| n.to_bytes().starts_with(b"hold"))
                    && let Some(v) = i.get_operand(0).and_then(|o| o.value())
                {
                    // SAFETY: both values of this function, of one type
                    unsafe { inkwell::llvm_sys::core::LLVMReplaceAllUsesWith(i.as_value_ref(), v.as_value_ref()) };
                    i.erase_from_basic_block();
                }
            }
        }
        split
    }

    /// LLVM's passes `passes` run over the one function `f`.
    fn run_on(&self, f: FunctionValue<'ctx>, passes: &str, tm: &TargetMachine) -> R<()> {
        use inkwell::values::AsValueRef;
        let opts = PassBuilderOptions::create();
        let p = std::ffi::CString::new(passes).s()?;
        // SAFETY: a function of this module, and a target machine and
        // options alive for the call
        let err = unsafe {
            inkwell::llvm_sys::transforms::pass_builder::LLVMRunPassesOnFunction(f.as_value_ref(), p.as_ptr(), tm.as_mut_ptr(), opts.as_mut_ptr())
        };
        if err.is_null() {
            return Ok(());
        }
        // SAFETY: an error just returned, read and freed once
        let msg = unsafe {
            let m = inkwell::llvm_sys::error::LLVMGetErrorMessage(err);
            let s = std::ffi::CStr::from_ptr(m).to_string_lossy().into_owned();
            inkwell::llvm_sys::error::LLVMDisposeErrorMessage(m);
            s
        };
        Err(format!("internal compiler error: {msg}"))
    }

    /// The range of the i64 a load reads (`!range`), known to LLVM.
    pub(crate) fn range_md(&self, x: BasicValueEnum<'ctx>, (lo, hi): range::Range) -> R<()> {
        if hi == i64::MAX || lo > hi {
            return Ok(());
        }
        let i64t = self.ctx.i64_type();
        let md = self.ctx.metadata_node(&[i64t.const_int(lo as u64, true).into(), i64t.const_int((hi + 1) as u64, true).into()]);
        let inst = unsafe { inkwell::values::InstructionValue::new(inkwell::values::AsValueRef::as_value_ref(&x)) };
        inst.set_metadata(md, self.ctx.get_kind_id("range")).map_err(|e| e.to_string())
    }

    fn val_ty(&self) -> inkwell::types::StructType<'ctx> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        // rc, dtype, rank, len, desc; the elements follow (mim_val in mimic_rt.c)
        self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false)
    }

    /// A list of numbers in registers put on the heap in runs of 4 (then
    /// 2, then 1): the pairs of 16-byte registers a test reading it next
    /// loads them in on arm64, each load finding its numbers in one store
    /// (gridcheck's boxes 4% fewer cycles than a number at a time).
    fn boxed_in_runs(&self, a: inkwell::values::ArrayValue<'ctx>, el: El) -> R<V<'ctx>> {
        if !matches!(el, El::I64 | El::F64) {
            return self.boxed(V::A(a, el));
        }
        let n = a.get_type().len();
        let i64t = self.ctx.i64_type();
        let r = self.alloc_vec(if el == El::F64 { 1 } else { 0 }, i64t.const_int(n as u64, false))?;
        let V::P(p, _) = r else { unreachable!() };
        self.store_runs(a, el, p)?;
        Ok(r)
    }

    /// The numbers of `a` stored as the elements of the list at `p`: in
    /// runs of 4, 2 and 1 (numbers), a byte each (truth values).
    fn store_runs(&self, a: inkwell::values::ArrayValue<'ctx>, el: El, p: PointerValue<'ctx>) -> R<()> {
        let n = a.get_type().len();
        let i64t = self.ctx.i64_type();
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
        if el == El::Bool {
            let i8t = self.ctx.i8_type();
            for k in 0..n {
                let x = self.b.build_extract_value(a, k, "").s()?.into_int_value();
                let x = self.b.build_int_z_extend(x, i8t, "").s()?;
                let ep = unsafe { self.b.build_in_bounds_gep(i8t, data, &[i64t.const_int(k as u64, false)], "").s()? };
                self.b.build_store(ep, x).s()?;
            }
            return Ok(());
        }
        let et = self.el_ty(el);
        let mut k = 0;
        for w in [4u32, 2, 1] {
            while k + w <= n {
                let ep = unsafe { self.b.build_in_bounds_gep(et, data, &[i64t.const_int(k as u64, false)], "").s()? };
                if w == 1 {
                    self.b.build_store(ep, self.b.build_extract_value(a, k, "").s()?).s()?;
                } else {
                    // (a vector of the elements' own type: i8 for bytes,
                    // f32, …; aligned as its offset in the list allows)
                    let mut vec = match et {
                        BasicTypeEnum::FloatType(t) => t.vec_type(w).get_undef(),
                        _ => et.into_int_type().vec_type(w).get_undef(),
                    };
                    for j in 0..w {
                        let x = self.b.build_extract_value(a, k + j, "").s()?;
                        vec = self.b.build_insert_element(vec, x, i64t.const_int(j as u64, false), "").s()?;
                    }
                    let size = match et {
                        BasicTypeEnum::FloatType(t) if t == self.ctx.f32_type() => 4,
                        BasicTypeEnum::IntType(t) => t.get_bit_width().div_ceil(8),
                        _ => 8,
                    };
                    let align = if k == 0 { 8 } else { 1 << (k * size).trailing_zeros().min(3) };
                    self.b.build_store(ep, vec).s()?.set_alignment(align).map_err(|e| e.to_string())?;
                }
                k += w;
            }
        }
        Ok(())
    }

    /// Code for an x86 machine (32 or 64 bits).
    fn is_x86(&self) -> bool {
        let t = self.module.get_triple();
        let t = t.as_str().to_string_lossy();
        t.starts_with("x86") || t.starts_with("i686") || t.starts_with("i386")
    }

    fn heap_ty(&self) -> inkwell::types::StructType<'ctx> {
        let i32t = self.ctx.i32_type();
        self.ctx.struct_type(&[self.ptr.array_type(SIZE_CLASSES).into(), i32t.array_type(SIZE_CLASSES).into(), self.ptr.into()], false)
    }

    /// The size class of a payload of `bytes` served inline (0 … 15:
    /// payloads of 16, 32, … 256 bytes, as the runtime's size_class gives
    /// them), or [`INLINE_CLASSES`] past 256 bytes (the runtime's classes
    /// up to 1 KB, and blocks of their own): `(max(bytes, 1) - 1) >> 4`.
    fn size_class_of(&self, b: &Builder<'ctx>, bytes: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let one = i64t.const_int(1, false);
        let at_least = b.build_select(b.build_int_compare(IntPredicate::EQ, bytes, i64t.const_zero(), "").s()?, one, bytes, "").s()?.into_int_value();
        let c = b.build_right_shift(b.build_int_sub(at_least, one, "").s()?, i64t.const_int(4, false), false, "").s()?;
        let inline = b.build_int_compare(IntPredicate::ULE, bytes, i64t.const_int(256, false), "").s()?;
        Ok(b.build_select(inline, c, i64t.const_int(INLINE_CLASSES, false), "class").s()?.into_int_value())
    }

    /// The payload bytes of the pool block a text of `bytes` payload bytes
    /// takes: 16, 64 or 256 up to 256 bytes (texts keep these classes, as
    /// the runtime's class_of gives them); past 256, 0 (not known here: the
    /// runtime's append reads it, as before the finer classes).
    pub(crate) fn text_pool_room(&self, bytes: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let b = &self.b;
        let le = |n: u64| b.build_int_compare(IntPredicate::ULE, bytes, i64t.const_int(n, false), "");
        let r = b.build_select(le(256).s()?, i64t.const_int(256, false), i64t.const_zero(), "").s()?.into_int_value();
        let r = b.build_select(le(64).s()?, i64t.const_int(64, false), r, "").s()?.into_int_value();
        Ok(b.build_select(le(16).s()?, i64t.const_int(16, false), r, "text_room").s()?.into_int_value())
    }

    /// The payload bytes of the runtime's pool block that a value of
    /// `bytes` payload bytes takes (16-byte steps to 256, then 64-byte steps
    /// to 512 and 128-byte steps to 1 KB, as its class_bytes); 0 past them
    /// (a block of its own, whose room the runtime records or asks for).
    pub(crate) fn pool_room(&self, bytes: IntValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let b = &self.b;
        let one = i64t.const_int(1, false);
        let at_least = b.build_select(b.build_int_compare(IntPredicate::EQ, bytes, i64t.const_zero(), "").s()?, one, bytes, "").s()?.into_int_value();
        // rounded up to a multiple of `step` (a power of two)
        let up = |step: u64| -> R<IntValue<'ctx>> {
            let plus = b.build_int_add(at_least, i64t.const_int(step - 1, false), "").s()?;
            b.build_and(plus, i64t.const_int(!(step - 1), false), "").s()
        };
        let le = |n: u64| b.build_int_compare(IntPredicate::ULE, at_least, i64t.const_int(n, false), "");
        let r = b.build_select(le(1024).s()?, up(128)?, i64t.const_zero(), "").s()?.into_int_value();
        let r = b.build_select(le(512).s()?, up(64)?, r, "").s()?.into_int_value();
        Ok(b.build_select(le(256).s()?, up(16)?, r, "pool_room").s()?.into_int_value())
    }

    /// `_mimic_alloc_vec(heap, dtype, n)`: alloc (mimic_rt.c) for a vector,
    /// inline when its size class has a free block, else mim_alloc_vec.
    fn alloc_vec_fn(&self) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function("_mimic_alloc_vec") {
            return f;
        }
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let f = self.module.add_function("_mimic_alloc_vec", self.ptr.fn_type(&[self.ptr.into(), i32t.into(), i64t.into()], false), Some(Linkage::Internal));
        // a new vector: nothing else points into it
        f.add_attribute(inkwell::attributes::AttributeLoc::Return, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("noalias"), 0));
        let build = || -> R<()> {
            let (vt, ht) = (self.val_ty(), self.heap_ty());
            let b = self.ctx.create_builder();
            let entry = self.ctx.append_basic_block(f, "entry");
            let pop = self.ctx.append_basic_block(f, "pop");
            let take = self.ctx.append_basic_block(f, "take");
            let slow = self.ctx.append_basic_block(f, "slow");
            let h = f.get_nth_param(0).unwrap().into_pointer_value();
            let dt = f.get_nth_param(1).unwrap().into_int_value();
            let n = f.get_nth_param(2).unwrap().into_int_value();
            b.position_at_end(entry);
            // bool, char and byte vectors take 1 byte per element, numbers 8
            let small = |k: u64| b.build_int_compare(IntPredicate::EQ, dt, i32t.const_int(k, false), "");
            let one = b.build_or(b.build_or(small(2).s()?, small(3).s()?, "").s()?, small(8).s()?, "").s()?;
            // f32 and i32: 4 bytes
            let four = b.build_or(small(9).s()?, small(10).s()?, "").s()?;
            let es = b.build_select(four, i64t.const_int(4, false), i64t.const_int(8, false), "").s()?.into_int_value();
            let es = b.build_select(one, i64t.const_int(1, false), es, "").s()?.into_int_value();
            // c128: 16 bytes (made 8, a list of them overran its block)
            let es = b.build_select(small(11).s()?, i64t.const_int(16, false), es, "").s()?.into_int_value();
            // (1-byte elements: one more byte, kept 0; see payload_bytes)
            let extra = b.build_int_z_extend(one, i64t, "").s()?;
            let bytes = b.build_int_add(b.build_int_mul(n, es, "").s()?, extra, "bytes").s()?;
            let c = self.size_class_of(&b, bytes)?;
            // (a text: the classes of 16, 64 and 256 bytes, 0, 3 and 15, as
            // the runtime's class_of gives them)
            let is_text = small(3).s()?;
            let le = |n: u64| b.build_int_compare(IntPredicate::ULE, bytes, i64t.const_int(n, false), "");
            let coarse = b.build_select(le(64).s()?, i64t.const_int(3, false), b.build_select(le(256).s()?, i64t.const_int(15, false), c, "").s()?.into_int_value(), "").s()?.into_int_value();
            let coarse = b.build_select(le(16).s()?, i64t.const_zero(), coarse, "").s()?.into_int_value();
            let c = b.build_select(is_text, coarse, c, "class").s()?.into_int_value();
            let fits = b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(INLINE_CLASSES, false), "").s()?;
            // (a profiling build counts every allocation: the runtime's path)
            let fits = if self.profiling { self.ctx.bool_type().const_zero() } else { fits };
            // the free block is the likely way: the runtime's mim_alloc_vec,
            // optimised with the program, stays out of line on the slow way
            // (inlined there, this helper grew past inlining into its
            // callers, and every allocation became a call: `tree`)
            let expect = self.module.get_function("llvm.expect.i1").unwrap_or_else(|| {
                let bt = self.ctx.bool_type();
                self.module.add_function("llvm.expect.i1", bt.fn_type(&[bt.into(), bt.into()], false), None)
            });
            let likely = |c: IntValue<'ctx>| -> R<IntValue<'ctx>> { Ok(b.build_call(expect, &[c.into(), self.ctx.bool_type().const_int(1, false).into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value()) };
            let fits = if self.profiling { fits } else { likely(fits)? };
            b.build_conditional_branch(fits, pop, slow).s()?;
            b.position_at_end(pop);
            let zero = i32t.const_zero();
            let slot = unsafe { b.build_in_bounds_gep(ht, h, &[zero, zero, c], "").s()? };
            let v = b.build_load(self.ptr, slot, "v").s()?.into_pointer_value();
            let some = likely(b.build_is_not_null(v, "").s()?)?;
            b.build_conditional_branch(some, take, slow).s()?;
            b.position_at_end(take);
            let next = b.build_load(self.ptr, v, "").s()?;
            b.build_store(slot, next).s()?;
            let lenp = unsafe { b.build_in_bounds_gep(ht, h, &[zero, i32t.const_int(1, false), c], "").s()? };
            let fl = b.build_load(i32t, lenp, "").s()?.into_int_value();
            b.build_store(lenp, b.build_int_sub(fl, i32t.const_int(1, false), "").s()?).s()?;
            // the header, as alloc writes it
            let fld = |k: u32| b.build_struct_gep(vt, v, k, "");
            b.build_store(fld(0).s()?, i64t.const_int(1, false)).s()?;
            b.build_store(fld(1).s()?, dt).s()?;
            b.build_store(fld(2).s()?, i32t.const_int(1, false)).s()?;
            b.build_store(fld(3).s()?, n).s()?;
            let data = unsafe { b.build_in_bounds_gep(vt, v, &[i32t.const_int(1, false)], "data").s()? };
            b.build_store(fld(4).s()?, self.ptr.const_null()).s()?;
            // the NUL after 1-byte elements (an 8-byte element vector has
            // none: index n × es of a 1-byte vector is its last byte)
            let nul = self.ctx.append_basic_block(f, "nul");
            let counted = self.ctx.append_basic_block(f, "counted");
            b.build_conditional_branch(one, nul, counted).s()?;
            b.position_at_end(nul);
            let last = unsafe { b.build_in_bounds_gep(i8t, data, &[n], "").s()? };
            b.build_store(last, i8t.const_zero()).s()?;
            b.build_unconditional_branch(counted).s()?;
            b.position_at_end(counted);
            // one more live value on this thread
            let livep = b.build_struct_gep(ht, h, 2, "").s()?;
            let live = b.build_load(self.ptr, livep, "").s()?.into_pointer_value();
            let cnt = b.build_load(i64t, live, "").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cnt).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            let st = b.build_store(live, b.build_int_add(cnt.into_int_value(), i64t.const_int(1, false), "").s()?).s()?;
            st.set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            b.build_return(Some(&v)).s()?;
            b.position_at_end(slow);
            let r = b.build_call(self.rt("mim_alloc_vec"), &[dt.into(), n.into()], "").s()?.try_as_basic_value().basic().unwrap();
            b.build_return(Some(&r)).s()?;
            Ok(())
        };
        build().expect("building _mimic_alloc_vec");
        f
    }

    /// numbers held once whose block fits a free list (this thread's heap is
    /// fetched only then: releases that free nothing cost nothing more).
    /// (`with_heap`: `_mimic_release_h(heap, v)`, for functions that have it.)
    fn release_fn(&self, with_heap: bool) -> FunctionValue<'ctx> {
        self.release_fn_of(with_heap, false)
    }

    /// [`Self::release_fn`] for a list of bytes (`_mimic_release_bytes`):
    /// called only where the type says so, the plain one left as it is
    /// (every release passes there: see `release_fn`'s callers).
    fn release_bytes_fn(&self, with_heap: bool) -> FunctionValue<'ctx> {
        self.release_fn_of(with_heap, true)
    }

    fn release_fn_of(&self, with_heap: bool, bytes: bool) -> FunctionValue<'ctx> {
        let name = match (bytes, with_heap) {
            (false, true) => "_mimic_release_h",
            (false, false) => "_mimic_release",
            (true, true) => "_mimic_release_bytes_h",
            (true, false) => "_mimic_release_bytes",
        };
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let params: Vec<BasicMetadataTypeEnum> = if with_heap { vec![self.ptr.into(), self.ptr.into()] } else { vec![self.ptr.into()] };
        let f = self.module.add_function(name, self.ctx.void_type().fn_type(&params, false), Some(Linkage::Internal));
        // (the memory check: the runtime frees everything, and marks it)
        if self.memcheck {
            let b = self.ctx.create_builder();
            b.position_at_end(self.ctx.append_basic_block(f, "entry"));
            let v = f.get_nth_param(if with_heap { 1 } else { 0 }).unwrap();
            b.build_call(self.rt("mim_release"), &[v.into()], "").expect("building _mimic_release");
            b.build_return(None).expect("building _mimic_release");
            return f;
        }
        let build = || -> R<()> {
            let (vt, ht) = (self.val_ty(), self.heap_ty());
            let b = self.ctx.create_builder();
            let entry = self.ctx.append_basic_block(f, "entry");
            let check = self.ctx.append_basic_block(f, "check");
            let kind_bb = self.ctx.append_basic_block(f, "kind");
            let push_bb = self.ctx.append_basic_block(f, "push");
            let done = self.ctx.append_basic_block(f, "done");
            let slow = self.ctx.append_basic_block(f, "slow");
            let v = f.get_nth_param(if with_heap { 1 } else { 0 }).unwrap().into_pointer_value();
            b.position_at_end(entry);
            let null = b.build_is_null(v, "").s()?;
            b.build_conditional_branch(null, done, check).s()?;
            b.position_at_end(check);
            let rcp = b.build_struct_gep(vt, v, 0, "").s()?;
            let rc = b.build_load(i64t, rcp, "rc").s()?;
            inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
            let once = b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
            b.build_conditional_branch(once, kind_bb, slow).s()?;
            // a vector (rank 1) of i64 or f64: nothing inside to release
            b.position_at_end(kind_bb);
            let kp = b.build_struct_gep(vt, v, 1, "").s()?;
            let kind = b.build_load(i64t, kp, "").s()?.into_int_value();
            let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
            let k = |dt: u64| if little { (1u64 << 32) | dt } else { (dt << 32) | 1 };
            let (num, bytes) = if bytes {
                // (a vector of bytes: one each and the 0 after them, as
                // the runtime's payload_bytes)
                let num = b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(k(crate::fuse::dtype_of(El::U8) as u64), false), "").s()?;
                let len = b.build_load(i64t, b.build_struct_gep(vt, v, 3, "").s()?, "").s()?.into_int_value();
                (num, b.build_int_add(len, i64t.const_int(1, false), "").s()?)
            } else {
                let is_i = b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(k(0), false), "").s()?;
                let is_f = b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(k(1), false), "").s()?;
                let num = b.build_or(is_i, is_f, "").s()?;
                let len = b.build_load(i64t, b.build_struct_gep(vt, v, 3, "").s()?, "").s()?.into_int_value();
                (num, b.build_int_mul(len, i64t.const_int(8, false), "").s()?)
            };
            let c = self.size_class_of(&b, bytes)?;
            let fits = b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(INLINE_CLASSES, false), "").s()?;
            let zero = i32t.const_zero();
            // (a list that records its room, grown into a bigger block than
            // its length's or shrunk in place, mimic_std.c's grow_owned: the
            // runtime frees it by that room. Freed here by its length, its
            // block went to a smaller pool for good, and the bigger pool
            // took new memory each time: a merge sort pushing its runs from
            // [] needed 2.6 times the memory with pools 16 bytes apart)
            let descp = b.build_struct_gep(vt, v, 4, "").s()?;
            let desc = b.build_load(self.ptr, descp, "desc").s()?.into_pointer_value();
            let plain = b.build_is_null(desc, "").s()?;
            let numfit = b.build_and(b.build_and(num, fits, "").s()?, plain, "").s()?;
            let heap_bb = self.ctx.append_basic_block(f, "heap");
            b.build_conditional_branch(numfit, heap_bb, slow).s()?;
            b.position_at_end(heap_bb);
            let h = if with_heap {
                f.get_nth_param(0).unwrap().into_pointer_value()
            } else {
                b.build_call(self.rt("mim_heap"), &[], "heap").s()?.try_as_basic_value().basic().unwrap().into_pointer_value()
            };
            // c < INLINE_CLASSES is checked before the free-list length is read
            let c_safe = b.build_select(fits, c, i64t.const_zero(), "").s()?.into_int_value();
            let lenp = unsafe { b.build_in_bounds_gep(ht, h, &[zero, i32t.const_int(1, false), c_safe], "").s()? };
            let fl = b.build_load(i32t, lenp, "").s()?.into_int_value();
            let room = b.build_int_compare(IntPredicate::ULT, fl, i32t.const_int(1 << 18, false), "").s()?; // FREE_LIST_CAP
            b.build_conditional_branch(room, push_bb, slow).s()?;
            b.position_at_end(push_bb);
            // (MIMIC_COUNT_RC=1: the one release that does not reach the
            // runtime, counted there; the code around stays as it is)
            if counting_rc() {
                b.build_call(self.rt("mim_rc_inline_free"), &[], "").s()?;
            }
            let slot = unsafe { b.build_in_bounds_gep(ht, h, &[zero, zero, c_safe], "").s()? };
            let head = b.build_load(self.ptr, slot, "").s()?;
            b.build_store(v, head).s()?;
            b.build_store(slot, v).s()?;
            b.build_store(lenp, b.build_int_add(fl, i32t.const_int(1, false), "").s()?).s()?;
            let livep = b.build_struct_gep(ht, h, 2, "").s()?;
            let live = b.build_load(self.ptr, livep, "").s()?.into_pointer_value();
            let cnt = b.build_load(i64t, live, "").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cnt).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            let st = b.build_store(live, b.build_int_sub(cnt.into_int_value(), i64t.const_int(1, false), "").s()?).s()?;
            st.set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            b.build_unconditional_branch(done).s()?;
            // an immortal value (a small number, true, false, a literal):
            // never counted or freed, so nothing to call the runtime for
            b.position_at_end(slow);
            let call_bb = self.ctx.append_basic_block(f, "call");
            let immortal = b.build_int_compare(IntPredicate::SGE, rc.into_int_value(), i64t.const_int(1 << 62, false), "").s()?; // MIM_IMMORTAL
            b.build_conditional_branch(immortal, done, call_bb).s()?;
            b.position_at_end(call_bb);
            b.build_call(self.rt("mim_release"), &[v.into()], "").s()?;
            b.build_unconditional_branch(done).s()?;
            b.position_at_end(done);
            b.build_return(None).s()?;
            Ok(())
        };
        build().expect("building _mimic_release");
        f
    }

    /// `_mimic_release_rows(v)` (`_h`: with the heap): a list of lists held
    /// once (MIM_BOXED, rank 1, its block in a free list) given back here,
    /// each row through the plain release (`_mimic_release_h`: no nesting
    /// followed, so no depth of calls), then its own block; anything else
    /// to mim_release. Called only where the value is known to be a list of
    /// lists of numbers (release_typed): a sudoku grid of nine rows, made
    /// and dropped 400,000 times, cost ten runtime frees each (a third of
    /// sudokucheck's time). Kept out of the plain release: a larger
    /// `_mimic_release` everywhere made x86 text loops 5-10% slower (regex,
    /// translit, utf8) and diff 6%.
    fn release_rows_fn(&self, with_heap: bool) -> FunctionValue<'ctx> {
        let name = if with_heap { "_mimic_release_rows_h" } else { "_mimic_release_rows" };
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let params: Vec<BasicMetadataTypeEnum> = if with_heap { vec![self.ptr.into(), self.ptr.into()] } else { vec![self.ptr.into()] };
        let f = self.module.add_function(name, self.ctx.void_type().fn_type(&params, false), Some(Linkage::Internal));
        let flat = self.release_fn(true);
        let build = || -> R<()> {
            let (vt, ht) = (self.val_ty(), self.heap_ty());
            let b = self.ctx.create_builder();
            let bb = |n: &str| self.ctx.append_basic_block(f, n);
            let (entry, check, kind_bb, rows_bb, head, step, push, slow, done) = (bb("entry"), bb("check"), bb("kind"), bb("rows"), bb("rows_head"), bb("rows_step"), bb("push"), bb("slow"), bb("done"));
            let v = f.get_nth_param(if with_heap { 1 } else { 0 }).unwrap().into_pointer_value();
            b.position_at_end(entry);
            let null = b.build_is_null(v, "").s()?;
            b.build_conditional_branch(null, done, check).s()?;
            b.position_at_end(check);
            let rc = b.build_load(i64t, b.build_struct_gep(vt, v, 0, "").s()?, "rc").s()?;
            inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
            let once = b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
            b.build_conditional_branch(once, kind_bb, slow).s()?;
            // a list of references (MIM_BOXED, rank 1) whose block fits a pool
            b.position_at_end(kind_bb);
            let kind = b.build_load(i64t, b.build_struct_gep(vt, v, 1, "").s()?, "").s()?.into_int_value();
            let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
            let want = if little { (1u64 << 32) | 4 } else { (4u64 << 32) | 1 };
            let is_rows = b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
            let len = b.build_load(i64t, b.build_struct_gep(vt, v, 3, "").s()?, "").s()?.into_int_value();
            // (a reference is as wide as a pointer: 4 bytes on wasm32, where
            // counting 8 put a list's block on the free list of a larger
            // size, and the block was later handed out at that size, over
            // its neighbour)
            let bytes = b.build_int_mul(len, i64t.const_int(self.size.get_bit_width() as u64 / 8, false), "").s()?;
            let c = self.size_class_of(&b, bytes)?;
            let fits = b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(INLINE_CLASSES, false), "").s()?;
            let go = b.build_and(is_rows, fits, "").s()?;
            b.build_conditional_branch(go, rows_bb, slow).s()?;
            b.position_at_end(rows_bb);
            let h = if with_heap {
                f.get_nth_param(0).unwrap().into_pointer_value()
            } else {
                b.build_call(self.rt("mim_heap"), &[], "heap").s()?.try_as_basic_value().basic().unwrap().into_pointer_value()
            };
            let zero = i32t.const_zero();
            let c_safe = b.build_select(fits, c, i64t.const_zero(), "").s()?.into_int_value();
            // room for the block after the rows (each row checks its own)
            let lenp = unsafe { b.build_in_bounds_gep(ht, h, &[zero, i32t.const_int(1, false), c_safe], "").s()? };
            let fl = b.build_load(i32t, lenp, "").s()?.into_int_value();
            let after = b.build_int_add(b.build_int_z_extend(fl, i64t, "").s()?, len, "").s()?;
            let room = b.build_int_compare(IntPredicate::ULT, after, i64t.const_int(1 << 18, false), "").s()?; // FREE_LIST_CAP
            let data = unsafe { b.build_in_bounds_gep(vt, v, &[i64t.const_int(1, false)], "rows").s()? };
            b.build_conditional_branch(room, head, slow).s()?;
            b.position_at_end(head);
            let jp = b.build_phi(i64t, "j").s()?;
            let j = jp.as_basic_value().into_int_value();
            let more = b.build_int_compare(IntPredicate::SLT, j, len, "").s()?;
            b.build_conditional_branch(more, step, push).s()?;
            b.position_at_end(step);
            let rp = unsafe { b.build_in_bounds_gep(self.ptr, data, &[j], "").s()? };
            let row = b.build_load(self.ptr, rp, "row").s()?;
            b.build_call(flat, &[h.into(), row.into()], "").s()?;
            let j1 = b.build_int_add(j, i64t.const_int(1, false), "").s()?;
            b.build_unconditional_branch(head).s()?;
            jp.add_incoming(&[(&i64t.const_zero(), rows_bb), (&j1, step)]);
            // the list's own block onto its free list
            b.position_at_end(push);
            if counting_rc() {
                b.build_call(self.rt("mim_rc_inline_free"), &[], "").s()?;
            }
            let fl = b.build_load(i32t, lenp, "").s()?.into_int_value();
            let slot = unsafe { b.build_in_bounds_gep(ht, h, &[zero, zero, c_safe], "").s()? };
            let headv = b.build_load(self.ptr, slot, "").s()?;
            b.build_store(v, headv).s()?;
            b.build_store(slot, v).s()?;
            b.build_store(lenp, b.build_int_add(fl, i32t.const_int(1, false), "").s()?).s()?;
            let livep = b.build_struct_gep(ht, h, 2, "").s()?;
            let live = b.build_load(self.ptr, livep, "").s()?.into_pointer_value();
            let cnt = b.build_load(i64t, live, "").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cnt).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            let st = b.build_store(live, b.build_int_sub(cnt.into_int_value(), i64t.const_int(1, false), "").s()?).s()?;
            st.set_atomic_ordering(inkwell::AtomicOrdering::Monotonic).map_err(|e| e.to_string())?;
            b.build_unconditional_branch(done).s()?;
            // shared, immortal, or not such a list: the runtime (or nothing)
            b.position_at_end(slow);
            let call_bb = bb("call");
            let immortal = b.build_int_compare(IntPredicate::SGE, rc.into_int_value(), i64t.const_int(1 << 62, false), "").s()?; // MIM_IMMORTAL
            b.build_conditional_branch(immortal, done, call_bb).s()?;
            b.position_at_end(call_bb);
            b.build_call(self.rt("mim_release"), &[v.into()], "").s()?;
            b.build_unconditional_branch(done).s()?;
            b.position_at_end(done);
            b.build_return(None).s()?;
            Ok(())
        };
        if self.memcheck {
            let b = self.ctx.create_builder();
            b.position_at_end(self.ctx.append_basic_block(f, "entry"));
            let v = f.get_nth_param(if with_heap { 1 } else { 0 }).unwrap();
            b.build_call(self.rt("mim_release"), &[v.into()], "").expect("building _mimic_release_rows");
            b.build_return(None).expect("building _mimic_release_rows");
            return f;
        }
        build().expect("building _mimic_release_rows");
        f
    }


    /// Box a value into a runtime handle (owned for new boxes).
    fn boxed(&self, v: V<'ctx>) -> R<V<'ctx>> {
        Ok(match v {
            V::P(..) => v,
            V::F32(_) => self.call_rt_ptr("mim_float32", &[self.to_f64(v)?.into()])?,
            V::N(_, k) => self.call_rt_ptr("mim_intk", &[self.i32c(k.dtype()), self.to_i64(v)?.into()])?,
            V::C(z, c64) => {
                let re = self.b.build_extract_value(z, 0, "").s()?;
                let im = self.b.build_extract_value(z, 1, "").s()?;
                self.call_rt_ptr(if c64 { "mim_complex64" } else { "mim_complex" }, &[re.into(), im.into()])?
            }
            // a flat record becomes a record on the heap
            V::R(r, t) => {
                let fs = self.flat(t).ok_or("internal compiler error: not a flat record")?;
                let mut vals = Vec::new();
                for (k, ft) in fs.iter().enumerate() {
                    let x = self.b.build_extract_value(r, k as u32, "").s()?;
                    vals.push(self.val_of(x, *ft, false));
                }
                match t {
                    Ty::Obj(id) => self.construct_in(types::obj_tid(id), None, vals)?,
                    // (a tuple: what `(a, b)` makes on the heap)
                    _ => self.construct_in(usize::MAX, None, vals)?,
                }
            }
            // a list in registers becomes a vector on the heap
            V::A(a, el) => {
                let n = a.get_type().len();
                let r = self.alloc_vec(fuse::dtype_of(el), self.ctx.i64_type().const_int(n as u64, false))?;
                let V::P(p, _) = r else { unreachable!() };
                let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
                let et = self.el_mem_ty(el);
                for k in 0..n {
                    let x = self.b.build_extract_value(a, k, "").s()?;
                    let x = self.el_to_mem(x, el)?;
                    let ep = unsafe { self.b.build_in_bounds_gep(et, data, &[self.ctx.i64_type().const_int(k as u64, false)], "").s()? };
                    self.b.build_store(ep, x).s()?;
                }
                r
            }
            V::I(i) => self.call_rt_ptr("mim_int", &[i.into()])?,
            V::F(f) => self.call_rt_ptr("mim_float", &[f.into()])?,
            V::B(b) => {
                let i = self.b.build_int_z_extend(b, self.ctx.i64_type(), "").s()?;
                self.call_rt_ptr("mim_bool", &[i.into()])?
            }
        })
    }

    /// A key for the typed map entry points (class `'i'`, `'f'` or `'s'`):
    /// the number, or the text's handle, with the handle to drop after.
    fn map_key(&mut self, class: char, k: &Expr) -> R<(BasicMetadataValueEnum<'ctx>, Option<V<'ctx>>)> {
        let v = self.expr(k)?;
        Ok(match class {
            'i' => (self.to_i64(v)?.into(), None),
            'f' => (self.to_f64(v)?.into(), None),
            _ => {
                let b = self.boxed(v)?;
                (self.basic(b).into(), Some(b))
            }
        })
    }

    /// `if has(m, k) { m[k] } else { d }` with `m` a variable holding a typed
    /// map, `k` a variable or a literal of its key type and `d` one of its
    /// value type (nothing computed twice or skipped that has an effect):
    /// the map, the key, `d`, the key's class and the value's kind.
    fn map_get_or<'e>(&self, cond: &'e Expr, then: &'e Block, els: &'e Expr, ty: Ty) -> Option<(&'e Expr, &'e Expr, &'e Expr, char, u64)> {
        let ExprKind::Call { callee, args } = &cond.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let [m, k] = args.as_slice() else { return None };
        let fid = self.resolve_fn(path).ok()?;
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || decl.name != "has" || self.p.mods[self.p.fns[fid].module].name != "prelude" || !then.stmts.is_empty() {
            return None;
        }
        let ExprKind::Index { base, index } = &then.tail.as_ref()?.kind else { return None };
        let same = |a: &Expr, b: &Expr| match (&a.kind, &b.kind) {
            (ExprKind::Path(x), ExprKind::Path(y)) => x.len() == 1 && x == y,
            (ExprKind::Int(x), ExprKind::Int(y)) => x == y,
            _ => false,
        };
        // (`else { d }`: the block's value)
        let els = match &els.kind {
            ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref()?,
            _ => els,
        };
        let simple = |a: &Expr| matches!(&a.kind, ExprKind::Path(x) if x.len() == 1) || matches!(a.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_));
        if !same(m, base) || !same(k, index) || !simple(els) || !matches!(&m.kind, ExprKind::Path(_)) {
            return None;
        }
        let mt = self.ty_of(m);
        let class = map_key_class(mt).filter(|c| key_fits(*c, self.ty_of(k)))?;
        let (vt, vk) = map_val_word(mt).filter(|(vt, _)| *vt == ty)?;
        (self.ty_of(els) == vt).then_some((m, k, els, class, vk))
    }

    /// A map literal whose own type leaves its keys or values unknown (`[:]`)
    /// given the type it is declared with (`let m: [i64: i64] = [:]`): its
    /// numbers kept unboxed from the start.
    fn typed_map_lit(&self, v: V<'ctx>, value: &Expr, t: Ty) -> R<V<'ctx>> {
        match (&value.kind, map_kinds(t), v) {
            (ExprKind::Map(_), Some(kinds), V::P(p, _)) if map_kinds(self.ty_of(value)).is_none() => self.call_rt_ptr("mim_map_typed", &[p.into(), self.ctx.i64_type().const_int(kinds, false).into()]),
            _ => Ok(v),
        }
    }

    /// `name[k] = value` on a typed map whose value reads `name[k]` only as
    /// `name[k]` or as `if has(name, k) { name[k] } else { d }` (one `d` for
    /// all), inside arithmetic on numbers, variables and literals (nothing
    /// that could change or read the map otherwise, nor stop the program
    /// before the read): the key's class, the value's kind, the reads and
    /// `d` (none: the key must be there). (The runtime adds a missing key
    /// with `d` before the value is computed: right only while nothing in
    /// the value can see the map or stop the program first, which these
    /// limits keep; widen them only with that in mind.)
    fn map_cells_plan<'e>(&self, name: &str, t: Ty, k: &'e Expr, value: &'e Expr) -> Option<(char, u64, Vec<usize>, Option<&'e Expr>)> {
        let class = map_key_class(t).filter(|c| key_fits(*c, self.ty_of(k)))?;
        let (vt, vk) = map_val_word(t)?;
        if self.ty_of(value) != vt {
            return None;
        }
        match &k.kind {
            ExprKind::Path(p) if p.len() == 1 && p[0] != name => {}
            ExprKind::Int(_) | ExprKind::Str(_) => {}
            _ => return None,
        }
        let same_k = |x: &Expr| match (&x.kind, &k.kind) {
            (ExprKind::Path(a), ExprKind::Path(b)) => a == b,
            (ExprKind::Int(a), ExprKind::Int(b)) => a == b,
            (ExprKind::Str(a), ExprKind::Str(b)) => a == b,
            _ => false,
        };
        let is_m = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name);
        let mut cells = Vec::new();
        let mut default: Option<Option<&'e Expr>> = None;
        let mut stack = vec![value];
        while let Some(x) = stack.pop() {
            match &x.kind {
                ExprKind::Index { base, index } if is_m(base) && same_k(index) => {
                    if default.replace(None).is_some_and(|d| d.is_some()) {
                        return None;
                    }
                    cells.push(id(x));
                }
                ExprKind::If { cond, then, els: Some(els) } => {
                    let (m, kk, d, _, _) = self.map_get_or(cond, then, els, vt)?;
                    if !is_m(m) || !same_k(kk) || !matches!(d.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_)) {
                        return None;
                    }
                    if let Some(prev) = default.replace(Some(d)) {
                        // (one default: the same literal each time)
                        let same = match (prev.map(|p| &p.kind), &d.kind) {
                            (Some(ExprKind::Int(a)), ExprKind::Int(b)) => a == b,
                            (Some(ExprKind::Float(a)), ExprKind::Float(b)) => a == b,
                            (Some(ExprKind::Bool(a)), ExprKind::Bool(b)) => a == b,
                            _ => false,
                        };
                        if !same {
                            return None;
                        }
                    }
                    cells.push(id(x));
                }
                // (not `and`/`or`: a read their left side skips)
                ExprKind::Binary { op, lhs, rhs } if !matches!(op, BinOp::And | BinOp::Or) => {
                    stack.push(lhs);
                    stack.push(rhs);
                }
                ExprKind::Unary { expr, .. } => stack.push(expr),
                ExprKind::Block(b) if b.stmts.is_empty() && b.tail.is_some() => stack.push(b.tail.as_deref().unwrap()),
                ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => {}
                ExprKind::Path(p) if p.len() == 1 && p[0] != name && self.lookup(&p[0]).is_some() => {}
                _ => return None,
            }
        }
        (!cells.is_empty()).then(|| (class, vk, cells, default.flatten()))
    }

    /// `if has(m, k) { … }` with `m` a variable holding a typed map, `k` a
    /// variable or a literal of its key type, and the branch reading
    /// `m[k]` while changing neither (no assignment or new binding of
    /// either, no lambda): the map, the key, the key's class, the value's
    /// kind and the reads. (The branch reads the value once, where it
    /// starts: right only while nothing in it can change the map or the
    /// key, which `block_keeps` rejecting assignments, new bindings, lambdas
    /// and `match` ensures; widen it only with that in mind.)
    fn has_then_reads<'e>(&self, cond: &'e Expr, then: &'e Block) -> Option<(&'e Expr, &'e Expr, char, u64, Vec<usize>)> {
        let ExprKind::Call { callee, args } = &cond.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let [m, k] = args.as_slice() else { return None };
        let ExprKind::Path(mp) = &m.kind else { return None };
        if mp.len() != 1 || self.lookup(&mp[0]).is_none() {
            return None;
        }
        let kname = match &k.kind {
            ExprKind::Path(p) if p.len() == 1 && p != mp => Some(p[0].as_str()),
            ExprKind::Int(_) | ExprKind::Str(_) => None,
            _ => return None,
        };
        let fid = self.resolve_fn(path).ok()?;
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || decl.name != "has" || self.p.mods[self.p.fns[fid].module].name != "prelude" {
            return None;
        }
        let mt = self.ty_of(m);
        let class = map_key_class(mt).filter(|c| key_fits(*c, self.ty_of(k)))?;
        let (_, vk) = map_val_word(mt)?;
        let names: Vec<&str> = std::iter::once(mp[0].as_str()).chain(kname).collect();
        if !block_keeps(then, &names) {
            return None;
        }
        let same_k = |x: &Expr| match (&x.kind, &k.kind) {
            (ExprKind::Path(a), ExprKind::Path(b)) => a == b,
            (ExprKind::Int(a), ExprKind::Int(b)) => a == b,
            (ExprKind::Str(a), ExprKind::Str(b)) => a == b,
            _ => false,
        };
        let mut cells = Vec::new();
        let mut visit = |x: &Expr| {
            if let ExprKind::Index { base, index } = &x.kind
                && matches!(&base.kind, ExprKind::Path(p) if p == mp)
                && same_k(index)
            {
                cells.push(id(x));
            }
        };
        for st in &then.stmts {
            stmt_exprs(st).into_iter().for_each(|x| x.walk(&mut visit));
        }
        if let Some(t) = &then.tail {
            t.walk(&mut visit);
        }
        (!cells.is_empty()).then_some((m, k, class, vk, cells))
    }

    /// The map and the key for a typed map entry point: a map in a variable
    /// read in place after the key (not retained for the call and released
    /// after it), else in order; the map, the key and the key's handle to
    /// drop after.
    fn map_and_key(&mut self, m: &Expr, class: char, k: &Expr) -> R<(V<'ctx>, BasicMetadataValueEnum<'ctx>, Option<V<'ctx>>)> {
        if let ExprKind::Path(p) = &m.kind
            && p.len() == 1
            && let Some(l) = self.lookup(&p[0])
            && !(l.owned && l.moves && self.move_at.contains(&id(m)))
        {
            let (slot, lt) = (l.slot, l.ty);
            let (kv, held) = self.map_key(class, k)?;
            let bv = self.b.build_load(self.repr(lt), slot, &p[0]).s()?;
            let mv = self.val_of(bv, lt, false);
            return Ok((mv, kv, held));
        }
        let mv = self.expr(m)?;
        let mv = self.boxed(mv)?;
        let (kv, held) = self.map_key(class, k)?;
        Ok((mv, kv, held))
    }

    /// A number as the word a map keeps it in (its kind: see `word_kind`).
    fn to_word(&self, v: V<'ctx>, kind: u64) -> R<IntValue<'ctx>> {
        Ok(match kind {
            1 => self.to_i64(v)?,
            2 => {
                let f = self.to_f64(v)?;
                self.b.build_bit_cast(f, self.ctx.i64_type(), "").s()?.into_int_value()
            }
            _ => {
                let t = self.truth(v)?;
                self.b.build_int_z_extend(t, self.ctx.i64_type(), "").s()?
            }
        })
    }

    /// The number a map's word holds.
    fn of_word(&self, w: IntValue<'ctx>, kind: u64) -> R<V<'ctx>> {
        Ok(match kind {
            1 => V::I(w),
            2 => V::F(self.b.build_bit_cast(w, self.ctx.f64_type(), "").s()?.into_float_value()),
            _ => V::B(self.b.build_int_compare(IntPredicate::NE, w, self.ctx.i64_type().const_zero(), "").s()?),
        })
    }

    /// The LLVM integer of the width of `k`.
    pub(crate) fn int_ty(&self, k: types::Ik) -> inkwell::types::IntType<'ctx> {
        match k.bits() {
            8 => self.ctx.i8_type(),
            16 => self.ctx.i16_type(),
            32 => self.ctx.i32_type(),
            _ => self.ctx.i64_type(),
        }
    }

    /// A sized whole number of `k` (an LLVM integer of its width) as an
    /// i64: extended as its sign says (a u64: its bit pattern).
    pub(crate) fn ext_int(&self, i: IntValue<'ctx>, k: types::Ik) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        Ok(if k.bits() == 64 {
            i
        } else if k.signed() {
            self.b.build_int_s_extend(i, i64t, "").s()?
        } else {
            self.b.build_int_z_extend(i, i64t, "").s()?
        })
    }

    /// An i64 wrapped to the width of `k` (the low bits, as C's casts).
    pub(crate) fn trunc_int(&self, x: IntValue<'ctx>, k: types::Ik) -> R<IntValue<'ctx>> {
        let t = self.int_ty(k);
        Ok(if x.get_type().get_bit_width() == k.bits() { x } else { self.b.build_int_truncate(x, t, "").s()? })
    }

    fn to_i64(&self, v: V<'ctx>) -> R<IntValue<'ctx>> {
        Ok(match v {
            V::I(i) => i,
            V::B(b) => self.b.build_int_z_extend(b, self.ctx.i64_type(), "").s()?,
            V::N(i, k) => self.ext_int(i, k)?,
            V::F(f) | V::F32(f) => self.b.build_float_to_signed_int(f, self.ctx.i64_type(), "").s()?,
            V::P(p, _) => self.call_rt("mim_as_i64", &[p.into()])?.unwrap().into_int_value(),
            // a list where a number is expected: the runtime reports it
            V::A(..) | V::R(..) | V::C(..) => return self.to_i64(self.boxed(v)?),
        })
    }

    fn to_f64(&self, v: V<'ctx>) -> R<FloatValue<'ctx>> {
        Ok(match v {
            V::F(f) => f,
            V::F32(f) => self.b.build_float_ext(f, self.ctx.f64_type(), "").s()?,
            V::I(i) => self.b.build_signed_int_to_float(i, self.ctx.f64_type(), "").s()?,
            V::N(i, k) if k.signed() => self.b.build_signed_int_to_float(i, self.ctx.f64_type(), "").s()?,
            V::N(i, _) | V::B(i) => self.b.build_unsigned_int_to_float(i, self.ctx.f64_type(), "").s()?,
            V::P(p, _) => self.call_rt("mim_as_f64", &[p.into()])?.unwrap().into_float_value(),
            V::A(..) | V::R(..) | V::C(..) => return self.to_f64(self.boxed(v)?),
        })
    }

    /// Truth of a condition (`i1`).
    fn truth(&self, v: V<'ctx>) -> R<IntValue<'ctx>> {
        Ok(match v {
            V::B(b) => b,
            V::I(i) | V::N(i, _) => self.b.build_int_compare(IntPredicate::NE, i, i.get_type().const_zero(), "").s()?,
            V::F(f) | V::F32(f) => self.b.build_float_compare(FloatPredicate::UNE, f, f.get_type().const_zero(), "").s()?,
            V::P(p, _) => {
                let t = self.call_rt("mim_truthy", &[p.into()])?.unwrap().into_int_value();
                self.drop_tmp(v)?;
                self.b.build_int_compare(IntPredicate::NE, t, self.ctx.i64_type().const_zero(), "").s()?
            }
            V::A(..) | V::R(..) | V::C(..) => return self.truth(self.boxed(v)?),
        })
    }

    /// Convert a value to the representation of static type `t`. Unboxing a
    /// handle checks its run-time type (`what` names the slot in the message).
    fn as_ty(&self, v: V<'ctx>, t: Ty, what: &str) -> R<V<'ctx>> {
        if let Some((el, n)) = fixed(t) {
            return self.as_fixed(v, el, n, what);
        }
        if t == Ty::F32 || t.int_k().is_some() {
            return self.narrow_to(v, t, what);
        }
        // an f32 where an f64 is wanted (`fn wide(x: f32) -> f64 { x }`):
        // widened, exactly (it went to the runtime as a handle, and a
        // function returning it gave a pointer where a double was declared)
        if t == Ty::F64 && matches!(v, V::F32(_)) {
            return Ok(V::F(self.to_f64(v)?));
        }
        if t.is_complex() {
            let (re, im) = self.cplx_parts(v)?;
            self.drop_tmp(v)?;
            return self.cplx_make(re, im, t == Ty::C64);
        }
        // lists of f32 and i32: converted by the runtime, which rounds to
        // f32 and range-checks i32
        let narrow = match t {
            Ty::Arr(El::F32, _) => Some(9),
            Ty::Arr(El::I32, _) => Some(10),
            // (complex numbers of the type's width, a value made here: `let
            // h: [c64] = [1j1 2j0]` held c128s, which a loop reading c64s
            // reads wrong)
            Ty::Arr(El::C128, _) if matches!(v, V::P(_, true)) => Some(11),
            Ty::Arr(El::C64, _) if matches!(v, V::P(_, true)) => Some(12),
            // (the other sized types: only when not already such a list, a
            // test of its header)
            Ty::Arr(El::Int(k), _) => return self.list_as_int(v, k),
            _ => None,
        };
        if let Some(dt) = narrow {
            let b = self.boxed(v)?;
            let f = if matches!(t, Ty::Arr(..)) { "mim_vec_as" } else { "mim_scalar_as" };
            let r = self.call_rt_ptr(f, &[self.basic(b).into(), self.i32c(dt)])?;
            self.drop_tmp(b)?;
            return Ok(r);
        }
        if let Some(fs) = self.flat(t) {
            return self.as_flat(v, t, &fs, what);
        }
        // an array of rank 2 or more (`[f64 × _ × 3]`): held as the runtime
        // holds it, checked here (its rank, elements and known dimensions)
        if let Ty::Shaped(id) = t {
            let el = types::shape_el(id);
            let b = self.boxed(v)?;
            let V::P(p, _) = b else { return Ok(b) };
            let i64t = self.ctx.i64_type();
            let dims = types::known_dims(id);
            let dt = match el {
                El::F64 => 1,
                El::Bool => 2,
                _ => 0,
            };
            // (no dimension known: its kind and rank, one 64-bit load and
            // compare, the runtime called only when they differ)
            let f = self.cur_fn.unwrap();
            let (check, done) = (self.ctx.append_basic_block(f, "shape_check"), self.ctx.append_basic_block(f, "shape_ok"));
            if types::known_dims(id).iter().all(|d| *d == 0) {
                let look = self.ctx.append_basic_block(f, "shape_look");
                let null = self.b.build_is_null(p, "").s()?;
                self.b.build_conditional_branch(null, check, look).s()?;
                self.b.position_at_end(look);
                let i32t = self.ctx.i32_type();
                let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into()], false);
                let kind = self.b.build_load(i64t, self.b.build_struct_gep(hdr, p, 1, "").s()?, "kind").s()?.into_int_value();
                let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
                let (r, d) = (dims.len() as u64, dt as u64);
                let want = if little { (r << 32) | d } else { (d << 32) | r };
                let ok = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
                self.b.build_conditional_branch(ok, done, check).s()?;
            } else {
                self.b.build_unconditional_branch(check).s()?;
            }
            self.b.position_at_end(check);
            self.check_shape(p, t, what, false)?;
            self.b.build_unconditional_branch(done).s()?;
            self.b.position_at_end(done);
            return Ok(b);
        }
        match (t, v) {
            (Ty::I64, V::I(_)) | (Ty::F64, V::F(_)) | (Ty::Bool, V::B(_)) => Ok(v),
            (Ty::I64, V::B(_)) => Ok(V::I(self.to_i64(v)?)),
            (Ty::F64, V::I(_) | V::B(_)) => Ok(V::F(self.to_f64(v)?)),
            (Ty::I64 | Ty::F64 | Ty::Bool, V::P(p, _)) => {
                // a scalar of exactly that type read in place; anything else
                // (another number type to convert, or the wrong value, which
                // the runtime reports) through the runtime
                let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
                let f = self.cur_fn.unwrap();
                let look = self.ctx.append_basic_block(f, "unbox_look");
                let fast = self.ctx.append_basic_block(f, "unbox_fast");
                let slow = self.ctx.append_basic_block(f, "unbox_slow");
                let done = self.ctx.append_basic_block(f, "unboxed");
                let null = self.b.build_is_null(p, "").s()?;
                self.b.build_conditional_branch(null, slow, look).s()?;
                self.b.position_at_end(look);
                let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into()], false);
                let dt = self.b.build_load(i32t, self.b.build_struct_gep(hdr, p, 1, "").s()?, "dtype").s()?;
                self.tbaa(dt, "header")?;
                let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, p, 2, "").s()?, "rank").s()?;
                self.tbaa(rank, "header")?;
                let want = match t {
                    Ty::I64 => 0, // MIM_I64
                    Ty::F64 => 1, // MIM_F64
                    _ => 2,       // MIM_BOOL
                };
                let same = self.b.build_int_compare(IntPredicate::EQ, dt.into_int_value(), i32t.const_int(want, false), "").s()?;
                let scalar = self.b.build_int_compare(IntPredicate::EQ, rank.into_int_value(), i32t.const_zero(), "").s()?;
                let good = self.b.build_and(same, scalar, "").s()?;
                self.b.build_conditional_branch(good, fast, slow).s()?;
                self.b.position_at_end(fast);
                let data = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), p, &[i64t.const_int(32, false)], "data").s()? };
                let quick: BasicValueEnum = match t {
                    Ty::I64 => self.b.build_load(i64t, data, "").s()?,
                    Ty::F64 => self.b.build_load(self.ctx.f64_type(), data, "").s()?,
                    _ => {
                        let byte = self.b.build_load(self.ctx.i8_type(), data, "").s()?.into_int_value();
                        self.b.build_int_compare(IntPredicate::NE, byte, self.ctx.i8_type().const_zero(), "").s()?.into()
                    }
                };
                let fast_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(slow);
                let w = self.cstring(what)?;
                self.call_rt("mim_check_type", &[p.into(), self.i32c(type_code(t)), w.into()])?;
                let slowv: BasicValueEnum = match t {
                    Ty::I64 => self.to_i64(v)?.into(),
                    Ty::F64 => self.to_f64(v)?.into(),
                    _ => {
                        let i = self.call_rt("mim_as_i64", &[p.into()])?.unwrap().into_int_value();
                        self.b.build_int_compare(IntPredicate::NE, i, i64t.const_zero(), "").s()?.into()
                    }
                };
                let slow_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let phi = self.b.build_phi(quick.get_type(), "scalar").s()?;
                phi.add_incoming(&[(&quick, fast_end), (&slowv, slow_end)]);
                let x = phi.as_basic_value();
                let r = match t {
                    Ty::I64 => V::I(x.into_int_value()),
                    Ty::F64 => V::F(x.into_float_value()),
                    _ => V::B(x.into_int_value()),
                };
                self.drop_tmp(v)?;
                Ok(r)
            }
            (Ty::I64, V::F(_)) => Ok(V::I(self.to_i64(v)?)),
            (Ty::Bool, V::I(_) | V::F(_) | V::N(..)) => Ok(V::B(self.truth(v)?)),
            // a sized whole number widened (a u64 of 2^63 or more does not
            // fit an i64: the program stops)
            // (a u64 as its bit pattern, as in C)
            (Ty::I64, V::N(..)) => Ok(V::I(self.to_i64(v)?)),
            (Ty::F64, V::N(..)) => Ok(V::F(self.to_f64(v)?)),
            _ => self.boxed(v),
        }
    }

    /// The runtime's check of a value given where an array of rank 2 or
    /// more (`t`) is declared: its rank, elements and known dimensions; with
    /// `loose`, integers taken for floats (before they are converted, so a
    /// wrong rank is reported with the elements the value held).
    fn check_shape(&self, p: PointerValue<'ctx>, t: Ty, what: &str, loose: bool) -> R<()> {
        let Ty::Shaped(id) = t else { return Ok(()) };
        let i64t = self.ctx.i64_type();
        let dims: Vec<_> = types::known_dims(id).iter().map(|d| i64t.const_int(*d as u64, false)).collect();
        let arr = i64t.const_array(&dims);
        let g = self.module.add_global(arr.get_type(), None, "mim.dims");
        g.set_linkage(Linkage::Internal);
        g.set_initializer(&arr);
        g.set_constant(true);
        let dt = match types::shape_el(id) {
            El::F64 => 1,
            El::Bool => 2,
            _ => 0,
        };
        let want = self.cstring(&t.to_string())?;
        let w = self.cstring(what)?;
        self.call_rt("mim_check_shape", &[p.into(), self.i32c(dt), self.i32c(dims.len() as i32), self.gaddr(g).into(), want.into(), w.into(), self.i32c(loose as i32)])?;
        Ok(())
    }

    /// A value as an f32 (rounded, as the runtime's `(float)` of a double)
    /// or an i32 (one that does not fit stops the program, as the runtime
    /// does).
    pub(crate) fn narrow_to(&self, v: V<'ctx>, t: Ty, what: &str) -> R<V<'ctx>> {
        let f32t = self.ctx.f32_type();
        if let Some(k) = t.int_k() {
            return self.int_to(v, k, what);
        }
        match (t, v) {
            (Ty::F32, V::F32(_)) => Ok(v),
            (Ty::F32, V::F(_) | V::I(_) | V::N(..) | V::B(_)) => {
                let d = self.to_f64(v)?;
                Ok(V::F32(self.b.build_float_trunc(d, f32t, "").s()?))
            }
            _ => {
                // anything else (a handle): the runtime
                let b = self.boxed(v)?;
                let r = self.call_rt_ptr("mim_scalar_as", &[self.basic(b).into(), self.i32c(9)])?;
                self.drop_tmp(b)?;
                let d = self.to_f64(r)?;
                self.drop_tmp(r)?;
                Ok(V::F32(self.b.build_float_trunc(d, f32t, "").s()?))
            }
        }
    }

    /// A value given where a sized whole number of `k` is declared: the
    /// same number (a wider one checked: one the type cannot hold stops the
    /// program, as the runtime's conversion does; a constant was checked
    /// when checking). A u64 takes an i64's bit pattern, as in C.
    pub(crate) fn int_to(&self, v: V<'ctx>, k: types::Ik, _what: &str) -> R<V<'ctx>> {
        use types::Ik;
        let i64t = self.ctx.i64_type();
        let x = match v {
            V::N(_, k2) if k2 == k => return Ok(v),
            // (a narrower type this one holds: no check)
            V::N(i, k2) if k.holds(k2) => return Ok(V::N(self.trunc_int(self.ext_int(i, k2)?, k)?, k)),
            V::B(b) => return Ok(V::N(self.trunc_int(self.b.build_int_z_extend(b, i64t, "").s()?, k)?, k)),
            V::I(x) => x,
            V::N(i, k2) => {
                // (a u64 to a signed type: one of 2^63 or more does not fit)
                let x = self.ext_int(i, k2)?;
                if k2 == Ik::U64 && k != Ik::U64 {
                    let neg = self.b.build_int_compare(IntPredicate::SLT, x, i64t.const_zero(), "").s()?;
                    self.int_range_fail(neg, v, k)?;
                }
                // (into a u64: the bit pattern, as from an i64)
                if k == Ik::U64 {
                    return Ok(V::N(x, k));
                }
                x
            }
            _ => {
                // a float or a handle: the runtime converts (and checks)
                let b = self.boxed(v)?;
                let r = self.call_rt_ptr("mim_scalar_as", &[self.basic(b).into(), self.i32c(k.dtype())])?;
                self.drop_tmp(b)?;
                let x = self.to_i64(r)?;
                self.drop_tmp(r)?;
                if !k.exact() {
                    self.width_check(x, k)?;
                }
                return Ok(V::N(self.trunc_int(x, k)?, k));
            }
        };
        if let Some(c) = x.get_sign_extended_constant()
            && (k == Ik::U64 || k.fits(c))
        {
            return Ok(V::N(self.trunc_int(x, k)?, k));
        }
        // an i64 and a u64 convert into each other by their bit pattern,
        // as in C: neither holds all of the other's values, and hashing code
        // moves between them
        if k == Ik::U64 {
            return Ok(V::N(x, k));
        }
        // `u4`, `i12`: the range of their own width
        if !k.exact() {
            self.width_check(x, k)?;
            return Ok(V::N(self.trunc_int(x, k)?, k));
        }
        let n = self.trunc_int(x, k)?;
        let back = self.ext_int(n, k)?;
        let bad = self.b.build_int_compare(IntPredicate::NE, back, x, "").s()?;
        self.int_range_fail(bad, V::I(x), k)?;
        Ok(V::N(n, k))
    }

    /// Stop the program unless the i64 `x` is a value of `k` (`u4`: 0 … 15).
    fn width_check(&self, x: IntValue<'ctx>, k: types::Ik) -> R<()> {
        let i64t = self.ctx.i64_type();
        let (lo, hi) = k.range();
        let below = self.b.build_int_compare(IntPredicate::SLT, x, i64t.const_int(lo as u64, true), "").s()?;
        let above = self.b.build_int_compare(IntPredicate::SGT, x, i64t.const_int(hi as u64, true), "").s()?;
        let bad = self.b.build_or(below, above, "").s()?;
        let f = self.cur_fn.unwrap();
        let (bb, ok) = (self.ctx.append_basic_block(f, "width_range"), self.ctx.append_basic_block(f, "width_ok"));
        self.b.build_conditional_branch(bad, bb, ok).s()?;
        self.b.position_at_end(bb);
        let name = self.global_cstr(k.name());
        self.call_rt("mim_width_fail", &[x.into(), name.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok);
        Ok(())
    }

    /// When `bad`: the runtime says that `v` does not fit `k` and stops.
    fn int_range_fail(&self, bad: IntValue<'ctx>, v: V<'ctx>, k: types::Ik) -> R<()> {
        let f = self.cur_fn.unwrap();
        let (bb, ok) = (self.ctx.append_basic_block(f, "int_range"), self.ctx.append_basic_block(f, "int_ok"));
        self.b.build_conditional_branch(bad, bb, ok).s()?;
        self.b.position_at_end(bb);
        let boxed = self.boxed(v)?;
        self.call_rt("mim_scalar_as", &[self.basic(boxed).into(), self.i32c(k.dtype())])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok);
        Ok(())
    }

    /// A list given where a list of the sized type `k` is declared: as it
    /// is when it is one already (a test of its header), else converted by
    /// the runtime (each value checked).
    fn list_as_int(&self, v: V<'ctx>, k: types::Ik) -> R<V<'ctx>> {
        let b = self.boxed(v)?;
        let V::P(p, owned) = b else { return Ok(b) };
        let i64t = self.ctx.i64_type();
        let f = self.cur_fn.ok_or("internal compiler error: a conversion outside a function")?;
        let (check, keep, slow, done) = (
            self.ctx.append_basic_block(f, "int_list"),
            self.ctx.append_basic_block(f, "int_list_keep"),
            self.ctx.append_basic_block(f, "int_list_conv"),
            self.ctx.append_basic_block(f, "int_list_done"),
        );
        let null = self.b.build_is_null(p, "").s()?;
        self.b.build_conditional_branch(null, slow, check).s()?;
        self.b.position_at_end(check);
        let vt = self.val_ty();
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 1, "").s()?, "kind").s()?.into_int_value();
        let ok = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(self.kind_want(El::Int(k)), false), "").s()?;
        self.b.build_conditional_branch(ok, keep, slow).s()?;
        // (the result is owned either way, as a converted list is)
        self.b.position_at_end(keep);
        if !owned {
            self.call_rt("mim_retain", &[p.into()])?;
        }
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_vec_as", &[p.into(), self.i32c(k.dtype())])?;
        let r = self.basic(r).into_pointer_value();
        if owned {
            self.call_rt("mim_release", &[p.into()])?;
        }
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "").s()?;
        phi.add_incoming(&[(&p, keep), (&r, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// The `n` elements of a vector `q` known to hold exactly that many of
    /// `el`, into registers (no checks: the caller knows).
    fn load_fixed(&self, q: PointerValue<'ctx>, el: El, n: u32) -> R<V<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), q, &[i32t.const_int(1, false)], "data").s()? };
        let et = self.el_mem_ty(el);
        let mut elems = Vec::new();
        for k in 0..n {
            let ep = unsafe { self.b.build_in_bounds_gep(et, data, &[i64t.const_int(k as u64, false)], "").s()? };
            let x = self.b.build_load(et, ep, "").s()?;
            elems.push(self.el_from_mem(x, el)?);
        }
        self.fixed_from(el, &elems)
    }

    /// The field `name` of record `b` (of type `t`, boxed), read straight
    /// from the record: its fields follow its header (alloc in mimic_rt.c).
    /// Borrowed while the record is.
    fn field_ptr(&self, b: V<'ctx>, t: u32, name: &str, ty: Ty) -> R<PointerValue<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let i = self.p.types[types::obj_tid(t)].field_index(name).ok_or_else(|| format!("no field {name}"))?;
        let bp = self.basic(b).into_pointer_value();
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), bp, &[i32t.const_int(1, false)], "fields").s()? };
        let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[i64t.const_int(i as u64, false)], "").s()? };
        let fv = self.b.build_load(self.ptr, fp, "").s()?;
        self.tbaa(fv, "slot")?;
        // a shaped list field is a heap vector like any other: same facts
        self.assume_live(fv, if fixed(ty).is_some() { Ty::Arr(El::F64, 0) } else { ty })?;
        Ok(fv.into_pointer_value())
    }

    /// `v` as the flat record type `t` (fields `fs`): another flat record of
    /// the same declared type converted field by field, or a record on the
    /// heap read field by field (each checked as usual).
    fn as_flat(&self, v: V<'ctx>, t: Ty, fs: &[Ty], what: &str) -> R<V<'ctx>> {
        self.as_flat_in(v, t, fs, what, true)
    }

    /// (`check`: false when the value is known to be a record of type `t`,
    /// an element of a list of them)
    fn as_flat_in(&self, v: V<'ctx>, t: Ty, fs: &[Ty], what: &str, check: bool) -> R<V<'ctx>> {
        let st = self.repr(t).into_struct_type();
        let mut out = st.get_undef();
        match v {
            V::R(_, u) if u == t => return Ok(v),
            V::R(r, u) => {
                let us = self.flat(u).ok_or("internal compiler error: not a flat record")?;
                for (k, ft) in fs.iter().enumerate() {
                    let x = self.b.build_extract_value(r, k as u32, "").s()?;
                    let x = self.as_ty(self.val_of(x, us[k], false), *ft, what)?;
                    out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                }
            }
            V::P(p, _) if matches!(t, Ty::Tup(_)) && fs.iter().all(|f| matches!(f, Ty::I64 | Ty::F64 | Ty::Bool)) && self.heap_ok() => {
                // a tuple of numbers on the heap: its fields read in place
                // when it is a tuple long enough (each field then read as
                // as_ty reads a number); anything else through the runtime
                let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
                let f = self.cur_fn.unwrap();
                let look = self.ctx.append_basic_block(f, "tup_look");
                let fast = self.ctx.append_basic_block(f, "tup_fast");
                let slow = self.ctx.append_basic_block(f, "tup_slow");
                let done = self.ctx.append_basic_block(f, "tup_read");
                let null = self.b.build_is_null(p, "").s()?;
                self.b.build_conditional_branch(null, slow, look).s()?;
                self.b.position_at_end(look);
                let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                let load = |k: u32, ty: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
                    let v = self.b.build_load(ty, self.b.build_struct_gep(hdr, p, k, "").s()?, "").s()?;
                    self.tbaa(v, "header")?;
                    Ok(v)
                };
                let dt = load(1, i32t.into())?.into_int_value();
                let rank = load(2, i32t.into())?.into_int_value();
                let len = load(3, i64t.into())?.into_int_value();
                let dp = load(4, self.ptr.into())?.into_pointer_value();
                let d = self.desc(usize::MAX, None);
                let is_obj = self.b.build_int_compare(IntPredicate::EQ, dt, i32t.const_int(5, false), "").s()?; // MIM_OBJ
                let scalar = self.b.build_int_compare(IntPredicate::EQ, rank, i32t.const_zero(), "").s()?;
                let tuple = self.b.build_int_compare(IntPredicate::EQ, dp, d, "").s()?;
                let long = self.b.build_int_compare(IntPredicate::SGE, len, i64t.const_int(fs.len() as u64, false), "").s()?;
                let good = self.b.build_and(self.b.build_and(is_obj, scalar, "").s()?, self.b.build_and(tuple, long, "").s()?, "").s()?;
                self.b.build_conditional_branch(good, fast, slow).s()?;
                self.b.position_at_end(fast);
                let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "fields").s()? };
                let mut quick = st.get_undef();
                for (k, ft) in fs.iter().enumerate() {
                    let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(k as u64, false)], "").s()? };
                    let fv = self.b.build_load(self.ptr, fp, "").s()?.into_pointer_value();
                    let x = self.as_ty(V::P(fv, false), *ft, what)?;
                    quick = self.b.build_insert_value(quick, self.basic(x), k as u32, "").s()?.into_struct_value();
                }
                let fast_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(slow);
                for (k, ft) in fs.iter().enumerate() {
                    let x = self.call_rt_ptr("mim_obj_get", &[p.into(), i64t.const_int(k as u64, false).into()])?;
                    let x = self.as_ty(x, *ft, what)?;
                    out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                }
                let slow_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let phi = self.b.build_phi(st, "tuple").s()?;
                phi.add_incoming(&[(&quick, fast_end), (&out, slow_end)]);
                out = phi.as_basic_value().into_struct_value();
                self.drop_tmp(v)?;
            }
            V::P(p, _) if matches!(t, Ty::Tup(_)) => {
                // a tuple on the heap: element by element (the runtime checks
                // that it is a tuple long enough)
                for (k, ft) in fs.iter().enumerate() {
                    let x = self.call_rt_ptr("mim_obj_get", &[p.into(), self.ctx.i64_type().const_int(k as u64, false).into()])?;
                    let x = self.as_ty(x, *ft, what)?;
                    out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                }
                self.drop_tmp(v)?;
            }
            V::P(p, _) => {
                let Ty::Obj(id) = t else { unreachable!() };
                // a record of this type (else the runtime reports it)
                if check {
                    // (compared here: a record of the type, not null, then
                    // its fields; the runtime is called only to report one
                    // that is not, where a call each read cost more than the
                    // read: a list of records updated in a loop)
                    let d = self.desc(types::obj_tid(id), None);
                    let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
                    let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                    let f = self.cur_fn.unwrap();
                    let look = self.ctx.append_basic_block(f, "rec_look");
                    let bad = self.ctx.append_basic_block(f, "rec_bad");
                    let ok = self.ctx.append_basic_block(f, "rec_ok");
                    let null = self.b.build_is_null(p, "").s()?;
                    self.b.build_conditional_branch(null, bad, look).s()?;
                    self.b.position_at_end(look);
                    let field = |k: u32, ty: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
                        let fp = self.b.build_struct_gep(hdr, p, k, "").s()?;
                        let v = self.b.build_load(ty, fp, "").s()?;
                        self.tbaa(v, "header")?;
                        Ok(v)
                    };
                    let dt = field(1, i32t.into())?.into_int_value();
                    let rank = field(2, i32t.into())?.into_int_value();
                    let dp = field(4, self.ptr.into())?.into_pointer_value();
                    let is_obj = self.b.build_int_compare(IntPredicate::EQ, dt, i32t.const_int(5, false), "").s()?; // MIM_OBJ
                    let scalar = self.b.build_int_compare(IntPredicate::EQ, rank, i32t.const_zero(), "").s()?;
                    let same = self.b.build_int_compare(IntPredicate::EQ, dp, d, "").s()?;
                    let good = self.b.build_and(self.b.build_and(is_obj, scalar, "").s()?, same, "").s()?;
                    self.b.build_conditional_branch(good, ok, bad).s()?;
                    self.b.position_at_end(bad);
                    let w = self.cstring(what)?;
                    self.call_rt("mim_check_record", &[p.into(), d.into(), w.into()])?;
                    self.b.build_unreachable().s()?;
                    self.b.position_at_end(ok);
                }
                let i32t = self.ctx.i32_type();
                let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "fields").s()? };
                for (k, ft) in fs.iter().enumerate() {
                    let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[self.ctx.i64_type().const_int(k as u64, false)], "").s()? };
                    if let Some(el) = self.raw_field(types::obj_tid(id), None, k) {
                        let x = self.load_raw(fp, el)?;
                        let x = self.as_ty(x, *ft, what)?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                        continue;
                    }
                    let fv = self.b.build_load(self.ptr, fp, "").s()?.into_pointer_value();
                    let x = self.as_ty(V::P(fv, false), *ft, what)?;
                    out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                }
                self.drop_tmp(v)?;
            }
            other => {
                let b = self.boxed(other)?;
                return self.as_flat(b, t, fs, what);
            }
        }
        Ok(V::R(out, t))
    }

    /// `v` as a list of `n` elements of `el` in registers: converted from
    /// another list in registers, or read from a vector (checked once: a
    /// vector of that length; integers where floats are wanted are converted
    /// by the runtime, anything else is an error).
    fn as_fixed(&self, v: V<'ctx>, el: El, n: u32, what: &str) -> R<V<'ctx>> {
        match v {
            V::A(a, e) if e == el && a.get_type().len() == n => Ok(v),
            V::A(a, e) => {
                let elems: Vec<V> = (0..a.get_type().len().min(n)).map(|k| self.elem_at(a, e, k)).collect::<R<_>>()?;
                self.fixed_from(el, &elems)
            }
            V::P(p, _) => {
                let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
                let dt = fuse::dtype_of(el) as u64;
                let w = self.cstring(what)?;
                // the runtime returns a vector of that type and length (a new
                // reference), or stops the program
                let q = self.call_rt("mim_fixed_in", &[p.into(), i32t.const_int(dt, false).into(), i64t.const_int(n as u64, false).into(), w.into()])?.unwrap().into_pointer_value();
                let r = self.load_fixed(q, el, n)?;
                self.release(q)?;
                self.drop_tmp(v)?;
                Ok(r)
            }
            // a scalar where a list is expected: let the runtime report it
            other => {
                let b = self.boxed(other)?;
                self.as_fixed(b, el, n, what)
            }
        }
    }

    // ---- runtime declarations ---------------------------------------

    fn rt(&self, name: &str) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function(name) {
            return f;
        }
        let p: BasicMetadataTypeEnum = self.ptr.into();
        let i64t: BasicMetadataTypeEnum = self.ctx.i64_type().into();
        let i32t: BasicMetadataTypeEnum = self.ctx.i32_type().into();
        let f64t: BasicMetadataTypeEnum = self.ctx.f64_type().into();
        let ptr = self.ptr;
        let void = self.ctx.void_type();
        let ty = match name {
            "mim_int" | "mim_bool" => ptr.fn_type(&[i64t], false),
            "mim_float" | "mim_float32" => ptr.fn_type(&[f64t], false),
            "mim_complex" | "mim_complex64" => ptr.fn_type(&[f64t, f64t], false),
            "mim_cplx_re" | "mim_cplx_im" => self.ctx.f64_type().fn_type(&[p], false),
            "mim_cplx_sqrt" | "mim_cplx_exp" => void.fn_type(&[f64t, f64t, p, p], false),
            "mim_int32" => ptr.fn_type(&[i64t], false),
            "mim_intk" => ptr.fn_type(&[i32t, i64t], false),
            "mim_lit_variant" => ptr.fn_type(&[p, p], false),
            "mim_array_lit" => ptr.fn_type(&[i64t, p], false),
            "mim_retain" | "mim_release" | "mim_panic" => void.fn_type(&[p], false),
            "mim_rc_inline_free" => void.fn_type(&[], false),
            "mim_binop" | "mim_prim2" => ptr.fn_type(&[i32t, p, p], false),
            "mim_matmul_t" => ptr.fn_type(&[p, p, i32t], false),
            "mim_unop" | "mim_prim1" => ptr.fn_type(&[i32t, p], false),
            "mim_index" | "mim_text_add_own" | "mim_take_push" => ptr.fn_type(&[p, p], false),
            "mim_text_add_char_own" => ptr.fn_type(&[p, i64t], false),
            "mim_pat_is" => self.ctx.i64_type().fn_type(&[p, p], false),
            "mim_pat_len" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_pat_at" | "mim_pat_rest" => ptr.fn_type(&[p, i64t], false),
            "mim_bytes_part" => ptr.fn_type(&[p, i64t, i64t], false),
            "mim_list_part" => ptr.fn_type(&[p, i64t, i64t], false),
            "mim_each" | "mim_each_own" => ptr.fn_type(&[p, p, i32t], false),
            "mim_each_raw" => ptr.fn_type(&[p, p, i32t, i32t], false),
            "mim_each_memo" => ptr.fn_type(&[p, p, i32t, p], false),
            "mim_each_fn_memo" => ptr.fn_type(&[p, p, p], false),
            "mim_set_index" => void.fn_type(&[p, p, p], false),
            "mim_set_index_v" => ptr.fn_type(&[p, p, p], false),
            "mim_map_has_i" | "mim_map_get_ii" => self.ctx.i64_type().fn_type(&[p, i64t], false),
            "mim_map_set_ii" => ptr.fn_type(&[p, i64t, i64t], false),
            "mim_map_has_f" => self.ctx.i64_type().fn_type(&[p, f64t], false),
            "mim_map_has_s" => self.ctx.i64_type().fn_type(&[p, p], false),
            "mim_map_get_iw" | "mim_map_get_sw" => self.ctx.i64_type().fn_type(&[p, if name == "mim_map_get_iw" { i64t } else { p }, i64t], false),
            "mim_map_get_fw" => self.ctx.i64_type().fn_type(&[p, f64t, i64t], false),
            "mim_map_get_or_iw" | "mim_map_get_or_sw" => self.ctx.i64_type().fn_type(&[p, if name == "mim_map_get_or_iw" { i64t } else { p }, i64t, i64t], false),
            "mim_map_get_or_fw" => self.ctx.i64_type().fn_type(&[p, f64t, i64t, i64t], false),
            "mim_map_set_iw" | "mim_map_set_sw" => ptr.fn_type(&[p, if name == "mim_map_set_iw" { i64t } else { p }, i64t, i64t], false),
            "mim_map_set_fw" => ptr.fn_type(&[p, f64t, i64t, i64t], false),
            "mim_map_new_k" => ptr.fn_type(&[i64t], false),
            "mim_map_entry_i" | "mim_map_entry_s" => self.ctx.i64_type().fn_type(&[p, if name == "mim_map_entry_i" { i64t } else { p }], false),
            "mim_map_entry_f" => self.ctx.i64_type().fn_type(&[p, f64t], false),
            "mim_map_word_at" => self.ctx.i64_type().fn_type(&[p, i64t, i64t], false),
            "mim_map_ref_iw" | "mim_map_ref_sw" => ptr.fn_type(&[p, if name == "mim_map_ref_iw" { i64t } else { p }, i64t, i64t, i64t], false),
            "mim_map_ref_fw" => ptr.fn_type(&[p, f64t, i64t, i64t, i64t], false),
            "mim_map_typed" => ptr.fn_type(&[p, i64t], false),
            "mim_std_io_flush" => ptr.fn_type(&[], false),
            "mim_thread_count" => self.ctx.i64_type().fn_type(&[], false),
            "mim_join_share" => self.ctx.i32_type().fn_type(&[p, i64t, i64t], false),
            "mim_text_join_rest" => ptr.fn_type(&[p, p, p, i64t, i64t], false),
            "mim_set_in_v" => ptr.fn_type(&[p, i64t, p, p], false),
            "mim_shrink_own" | "mim_take_drop_i" => ptr.fn_type(&[p, i64t, i32t], false),
            "mim_truthy" | "mim_as_i64" | "mim_text_ascii" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_ascii_table" => ptr.fn_type(&[], false),
            "mim_reduce_i64" => self.ctx.i64_type().fn_type(&[i32t, p], false),
            "mim_word_count" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_count_u8_table" => self.ctx.i64_type().fn_type(&[p, i64t, p], false),
            "mim_decides" => self.ctx.i64_type().fn_type(&[p, self.ctx.i64_type().into()], false),
            "mim_as_f64" => self.ctx.f64_type().fn_type(&[p], false),
            "mim_cstr" | "mim_dataptr" | "mim_from_cstr" => ptr.fn_type(&[p], false),
            "mim_check_type" => void.fn_type(&[p, i32t, p], false),
            "mim_check_shape" => void.fn_type(&[p, i32t, i32t, p, p, p, i32t], false),
            "mim_is_type" => self.ctx.i32_type().fn_type(&[p, i32t], false),
            "mim_rt_init" => void.fn_type(&[i32t, p], false),
            "mim_rt_ensure" => void.fn_type(&[], false),
            "mim_closure" => ptr.fn_type(&[p, i64t, p], false),
            "mim_closure_checked" => ptr.fn_type(&[p, p, i64t, p], false),
            "mim_index_fail" | "mim_text_index_fail" => void.fn_type(&[p, i64t, p], false),
            "mim_dim_fail" => void.fn_type(&[i64t, i64t, i64t, p], false),
            "mim_char_of_i64" => ptr.fn_type(&[i64t], false),
            "mim_is_int_raw" | "mim_to_int_raw" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_perm_range" => self.ctx.i64_type().fn_type(&[p, i64t, i64t], false),
            "mim_byte_fail" => void.fn_type(&[i64t, i64t, p], false),
            "mim_width_fail" => void.fn_type(&[i64t, p, p], false),
            "mim_bounds_fail" => void.fn_type(&[i64t, i64t, p], false),
            "mim_at_fail" => void.fn_type(&[p], false),
            "mim_panic_at" => void.fn_type(&[p, p], false),
            "mim_sized_len" => void.fn_type(&[self.ptr.into(), i64t, self.ptr.into()], false),
            "mim_sort_i64_small" | "mim_sort_f64_small" => void.fn_type(&[p, i64t], false),
            "mim_vec_as" | "mim_vec_as_memo" => ptr.fn_type(&[p, i32t], false),
            "mim_list_as" => ptr.fn_type(&[p, i32t, i32t, p], false),
            "mim_call" => ptr.fn_type(&[p, i32t, p], false),
            "mim_spawn" => ptr.fn_type(&[p, i32t, p], false),
            "mim_await" => ptr.fn_type(&[p], false),
            "mim_each_fn" => ptr.fn_type(&[p, p], false),
            "mim_map_lit" => ptr.fn_type(&[i64t, p, p], false),
            "mim_gather" | "mim_trail" | "mim_trail_own" => ptr.fn_type(&[p, p], false),
            "mim_reserve_own" => ptr.fn_type(&[p, i64t], false),
            "mim_evolve" => ptr.fn_type(&[p, i64t, p], false),
            "mim_settle" => ptr.fn_type(&[p, p, p], false),
            "mim_cstr_dup" => ptr.fn_type(&[p], false),
            "mim_rt_shutdown" => self.ctx.i32_type().fn_type(&[i32t], false),
            "mim_net_book_once" => void.fn_type(&[p, p, i32t, p, p, p], false),
            "mim_deep_enter" | "mim_deep_leave" => void.fn_type(&[], false),
            "mim_net_call" => ptr.fn_type(&[i32t, i32t, p], false),
            "mim_obj" => ptr.fn_type(&[p, i64t, p], false),
            "mim_obj_tag" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_obj_get" => ptr.fn_type(&[p, i64t], false),
            "mim_obj_take" => ptr.fn_type(&[p, i64t], false),
            "mim_obj_get_named" => ptr.fn_type(&[p, p], false),
            "mim_obj_with" => ptr.fn_type(&[p, i64t, p], false),
            "mim_lit_list" => ptr.fn_type(&[p, p], false),
            "mim_obj_unique" => ptr.fn_type(&[p], false),
            "mim_format" | "mim_std_char_code" => ptr.fn_type(&[p], false),
            "mim_concat" => ptr.fn_type(&[i64t, p], false),
            "mim_str_eq" | "mim_str_cmp" | "mim_equal" => self.ctx.i64_type().fn_type(&[p, p], false),
            "mim_unwrap_ok" => self.ctx.i64_type().fn_type(&[p], false),
            "mim_par_for" => void.fn_type(&[i64t, p, p], false),
            "mim_par_for_grain" | "mim_par_for_contig" => void.fn_type(&[i64t, i64t, p, p], false),
            "mim_gpu_wants" => self.ctx.i32_type().fn_type(&[i64t, i64t], false),
            "mim_gpu_run" => self.ctx.i32_type().fn_type(&[p, i64t, i32t, p, p, p, i32t, p, i64t], false),
            "mim_par_for_timed" => void.fn_type(&[i64t, p, p], false),
            "mim_scalar_as" => ptr.fn_type(&[p, i32t], false),
            "mim_format_i64" => ptr.fn_type(&[i64t], false),
            "mim_fj_enter" => self.ctx.i32_type().fn_type(&[], false),
            "mim_fj_leave" => void.fn_type(&[], false),
            "mim_fj_fork" => void.fn_type(&[p, p, p], false),
            "mim_fj_join" => void.fn_type(&[p], false),
            "mim_par_grain" => self.ctx.i64_type().fn_type(&[], false),
            "mim_alloc_vec" => ptr.fn_type(&[i32t, i64t], false),
            "mim_fill" => ptr.fn_type(&[i32t, i64t, i64t], false),
            "mim_heap" => ptr.fn_type(&[], false),
            "mim_fixed_in" => ptr.fn_type(&[p, i32t, i64t, p], false),
            "mim_check_record" => void.fn_type(&[p, p, p], false),
            "mim_vec_len" => self.ctx.i64_type().fn_type(&[p, i32t], false),
            "mim_route" => self.ctx.i64_type().fn_type(&[p, i64t, p, p, p], false),
            "mim_route_spans" => self.ctx.i64_type().fn_type(&[p, i64t, p, p, p], false),
            "mim_route_text" => ptr.fn_type(&[p, p, i64t], false),
            "mim_route_int" => self.ctx.i64_type().fn_type(&[p, p, i64t], false),
            "mim_route_float" => self.ctx.f64_type().fn_type(&[p, p, i64t], false),
            "mim_std_bytes_from_lists" | "mim_std_sort" | "mim_std_chars" => ptr.fn_type(&[p], false),
            "mim_std_bytes_from_each" | "mim_take_reshape" => ptr.fn_type(&[p, p], false),
            "mim_shape_like" => ptr.fn_type(&[p, p, i64t], false),
            "mim_same_shape2" => void.fn_type(&[p, i64t, p, i64t], false),
            "mim_str" | "mim_text_of_bytes" => ptr.fn_type(&[p, i64t], false),
            other => panic!("unknown runtime function {other}"),
        };
        let f = self.module.add_function(name, ty, Some(Linkage::External));
        let attr = |n: &str| self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(n), 0);
        if matches!(name, "mim_alloc_vec" | "mim_fill") {
            // a new vector: nothing else points into it
            f.add_attribute(inkwell::attributes::AttributeLoc::Return, attr("noalias"));
        }
        // these never free a value nor synchronise with other threads: values
        // read before them stay readable after them (so reads may move
        // around them, out of loops)
        // this thread's heap is the same for the whole call (a coroutine never
        // moves between threads): one fetch serves inlined callees too
        if name == "mim_heap" {
            let none = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("memory"), 0);
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, none);
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nounwind"));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("willreturn"));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("speculatable"));
        }
        // a few numbers sorted where they lie (`sort(⍳ 9 ¨ f)[4]`): it
        // touches only them, memory(argmem: readwrite), so a list's header
        // read in the loop around it leaves the loop, and with it the
        // checks made on it (`filters`' median)
        if matches!(name, "mim_sort_i64_small" | "mim_sort_f64_small") {
            let argmem = self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("memory"), 3);
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, argmem);
            for n in ["nounwind", "willreturn", "nofree", "nosync"] {
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr(n));
            }
        }
        // (a failure never returns: it reports and exits, or parks when
        // another thread already reports, so the values stay readable)
        if matches!(name, "mim_alloc_vec" | "mim_heap" | "mim_index_fail" | "mim_dim_fail" | "mim_text_index_fail" | "mim_bounds_fail" | "mim_byte_fail" | "mim_width_fail" | "mim_panic" | "mim_panic_at" | "mim_vec_len" | "mim_at_fail") {
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nofree"));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nosync"));
        }
        f
    }

    fn call_rt(&self, name: &str, args: &[BasicMetadataValueEnum<'ctx>]) -> R<Option<BasicValueEnum<'ctx>>> {
        // a failure: through a stub for its place (see fail_stub)
        if matches!(name, "mim_index_fail" | "mim_dim_fail" | "mim_text_index_fail" | "mim_bounds_fail" | "mim_byte_fail" | "mim_width_fail" | "mim_panic") {
            let f = self.fail_stub(name)?;
            return Ok(self.b.build_call(f, args, "").s()?.try_as_basic_value().basic());
        }
        let f = self.rt(name);
        Ok(self.b.build_call(f, args, "").s()?.try_as_basic_value().basic())
    }

    /// The failure `name` (`mim_index_fail`, …) reported from where the
    /// code being made comes from: a small function of its own per place,
    /// taking the failure's usual arguments and handing them on with the
    /// place (`src/main.mim:4`). The call at the check is then the call it
    /// always was (the same arguments: a function with checks weighs what
    /// it weighed for LLVM's inliner, which one more argument at each
    /// check tipped, `xxhash32`'s `word` kept out of its loop, 3.5× the
    /// instructions). Never inlined, cold, at no 64-byte boundary.
    fn fail_stub(&self, name: &str) -> R<FunctionValue<'ctx>> {
        let target = self.rt(if name == "mim_panic" { "mim_panic_at" } else { name });
        let text = self.fail_site_text();
        // (named by what it does, the failure and the place, never by a
        // count: machine code kept from another build, or another program,
        // that calls it by name gets this same stub; named to end in
        // `_fail`: a failure, for fuse.rs's checks)
        let kind = name.trim_start_matches("mim_").trim_end_matches("_fail");
        let stub = format!("_mimic_at{:016x}_{kind}_fail", mimic_syntax::fnv1a(format!("{name}\0{}", text.as_deref().unwrap_or("")).as_bytes()));
        if let Some(f) = self.module.get_function(&stub) {
            return Ok(f);
        }
        let at = self.fail_site();
        // the failure's usual arguments: the runtime's, less the place
        let ps = target.get_type().get_param_types();
        let ps: Vec<BasicMetadataTypeEnum<'ctx>> = ps[..ps.len() - 1].to_vec();
        let f = self.module.add_function(&stub, self.ctx.void_type().fn_type(&ps, false), Some(Linkage::Internal));
        for a in ["noinline", "cold", "noreturn", "nounwind", "nofree", "nosync"] {
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(a), 0));
        }
        let b = self.ctx.create_builder();
        b.position_at_end(self.ctx.append_basic_block(f, "entry"));
        let mut args: Vec<BasicMetadataValueEnum<'ctx>> = f.get_param_iter().map(|p| p.into()).collect();
        args.push(at.into());
        let c = b.build_call(target, &args, "").s()?;
        c.set_tail_call(true);
        b.build_unreachable().s()?;
        Ok(f)
    }

    /// The place a failure is reported from, as the panic says it
    /// (`src/main.mim:4`), when it is known.
    fn fail_site_text(&self) -> Option<String> {
        let at = self.vo_at.get();
        let fid = self.cur_fid.filter(|_| at.line > 0)?;
        Some(format!("{}:{}", self.p.files[self.p.fns[fid].file].display, at.line))
    }

    /// Where in the source a failure is reported from, for the panic's
    /// message (`src/main.mim:4: index 5 out of bounds for length 3`): a
    /// constant string handed to the failure's call, in its cold block (a
    /// null pointer when the place is not known).
    fn fail_site(&self) -> PointerValue<'ctx> {
        let at = self.vo_at.get();
        let Some(fid) = self.cur_fid.filter(|_| at.line > 0) else { return self.ptr.const_null() };
        let file = self.p.fns[fid].file;
        let key = (file, at.line);
        let cached = self.fail_sites.borrow().get(&key).copied();
        match cached {
            Some(s) => s,
            None => {
                let s = self.global_cstr(&format!("{}:{}", self.p.files[file].display, at.line));
                self.fail_sites.borrow_mut().insert(key, s);
                s
            }
        }
    }

    /// How `xs ¨ f` runs: 0 in order; 1 pure (spread over the cores); 2
    /// effects that may overlap, such as waiting on the network (a task per
    /// element on the event loop, so thousands can wait at once).
    fn each_mode(&self, f: &Expr) -> i32 {
        let src = |e: &Expr| self.cur_fid.and_then(|k| self.p.files[self.p.fns[k].file].src.get(e.span.start..e.span.end)).unwrap_or("f").to_string();
        if self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, f) {
            self.note(f.span, "parallel", format!("`¨` applies `{}` to every element on all cores: it is pure", src(f)));
            1
        } else if self.purity.operand_overlaps(self.p, self.cur_mod, self.cur_fid, f) {
            self.note(f.span, "task", format!("`¨` runs `{}` as a task per element on the event loop: its effects may overlap (reading, waiting), so thousands can wait at once", src(f)));
            2
        } else {
            self.note(f.span, "ordered", format!("`¨` applies `{}` to one element after another: it has effects that keep their order (printing, writing files, C calls). Without them (return the values and print after the `¨`) it would run on all cores", src(f)));
            0
        }
    }

    /// Record a decision about the code at `span` of the function being
    /// compiled (the program's own functions only).
    fn note(&self, span: mimic_syntax::Span, kind: &'static str, why: String) {
        if let Some(f) = self.cur_fid
            && self.p.mods[self.p.fns[f].module].package == self.p.root_package
        {
            note_at(Some(f), self.p.fns[f].file, span, kind, why);
        }
    }

    fn call_rt_ptr(&self, name: &str, args: &[BasicMetadataValueEnum<'ctx>]) -> R<V<'ctx>> {
        let v = self.call_rt(name, args)?.ok_or("runtime call returned void")?.into_pointer_value();
        Ok(V::P(v, true))
    }

    fn i32c(&self, x: i32) -> BasicMetadataValueEnum<'ctx> {
        self.ctx.i32_type().const_int(x as u64, true).into()
    }

    fn cstring(&self, s: &str) -> R<PointerValue<'ctx>> {
        let g = self.b.build_global_string_ptr(s, "s").s()?;
        Ok(self.gaddr(g))
    }

    /// The 128 one-letter texts of ASCII, immortal, laid out in the program
    /// one after another (and the type of one): a letter is an address in
    /// it, and what LLVM reads of one it knows (its length is 1, and a test
    /// of its byte is a test of where it is).
    fn letter_ty(&self) -> inkwell::types::StructType<'ctx> {
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), i64t.into(), i8t.array_type(8).into()], false)
    }

    pub(crate) fn letters(&self) -> (PointerValue<'ctx>, inkwell::types::ArrayType<'ctx>) {
        let ty = self.letter_ty();
        let at = ty.array_type(128);
        if let Some(g) = self.module.get_global("mim.letters") {
            return (self.gaddr(g), at);
        }
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let vals: Vec<_> = (0..128u64)
            .map(|c| {
                let mut b = [i8t.const_zero(); 8];
                b[0] = i8t.const_int(c, false);
                ty.const_named_struct(&[
                    i64t.const_int(1 << 62, false).into(), // MIM_IMMORTAL
                    i32t.const_int(3, false).into(),       // MIM_CHAR
                    i32t.const_int(1, false).into(),
                    i64t.const_int(1, false).into(),
                    i64t.const_zero().into(),
                    i8t.const_array(&b).into(),
                ])
            })
            .collect();
        let g = self.module.add_global(at, None, "mim.letters");
        g.set_linkage(Linkage::Internal);
        g.set_initializer(&ty.const_array(&vals));
        g.set_constant(true);
        g.set_alignment(8);
        (self.gaddr(g), at)
    }

    /// A text literal: an immortal value laid out in the program itself
    /// (count, dtype, rank, length, desc, the bytes and a 0), so using
    /// one is its address, with no call to make it and none to hold it.
    fn lit_text(&self, s: &str) -> PointerValue<'ctx> {
        self.lit_bytes(s.as_bytes(), 1)
    }

    /// A byte of a text written as a one-letter literal (`w[i] == "("`, the
    /// checker typed it `char`): the same immortal layout, of rank 0.
    fn lit_char(&self, c: u8) -> PointerValue<'ctx> {
        self.lit_bytes(&[c], 0)
    }

    fn lit_bytes(&self, s: &[u8], rank: u64) -> PointerValue<'ctx> {
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let bytes = self.ctx.const_string(s, true);
        let ty = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), i64t.into(), i8t.array_type(s.len() as u32 + 1).into()], false);
        let v = ty.const_named_struct(&[
            i64t.const_int(1 << 62, false).into(), // MIM_IMMORTAL
            i32t.const_int(3, false).into(),       // MIM_CHAR
            i32t.const_int(rank, false).into(),
            i64t.const_int(s.len() as u64, false).into(),
            i64t.const_zero().into(),
            bytes.into(),
        ]);
        let g = self.module.add_global(ty, None, "text");
        g.set_linkage(Linkage::Internal);
        g.set_initializer(&v);
        g.set_constant(true);
        g.set_unnamed_addr(true);
        g.set_alignment(8);
        self.gaddr(g)
    }

    fn intrinsic(&self, name: &str) -> R<FunctionValue<'ctx>> {
        let i = Intrinsic::find(name).ok_or_else(|| format!("missing LLVM intrinsic {name}"))?;
        i.get_declaration(&self.module, &[self.ctx.f64_type().into()]).ok_or_else(|| format!("cannot declare {name}"))
    }

    /// `--verify-opt`: stops the program when `cond` holds, naming the
    /// optimisation whose assumption it broke (`what`) and where.
    pub(crate) fn verify_fail_if(&self, cond: IntValue<'ctx>, what: &str) -> R<()> {
        let at = self.vo_at.get();
        let place = if at.line > 0 { format!(" at line {}:{}", at.line, at.col) } else { String::new() };
        self.panic_if(cond, &format!("--verify-opt: {what} (in `{}`{place})", self.vo_fn))
    }

    /// Branch to a panic when `cond` holds; continue in a fresh block otherwise.
    fn panic_if(&self, cond: IntValue<'ctx>, msg: &str) -> R<()> {
        let f = self.cur_fn.unwrap();
        let bad = self.ctx.append_basic_block(f, "panic");
        let ok = self.ctx.append_basic_block(f, "ok");
        self.b.build_conditional_branch(cond, bad, ok).s()?;
        self.b.position_at_end(bad);
        let m = self.cstring(msg)?;
        self.call_rt("mim_panic", &[m.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok);
        Ok(())
    }

    // ---- specialisations ----------------------------------------------

    fn spec(&self, k: &Key) -> R<Rc<Spec>> {
        self.specs.get(k).cloned().ok_or_else(|| format!("internal compiler error: no type information for {}", self.p.fn_path(k.0).join("::")))
    }

    /// The LLVM function for a specialisation, declared on first use.
    fn request(&mut self, k: &Key, kind: Kind) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.fns.get(&(k.clone(), kind)) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let suffix = match kind {
            Kind::Plain => "",
            Kind::NetWrap => ".net",
            Kind::Native => ".native",
            Kind::Seq => ".seq",
            Kind::NativeSeq => ".nseq",
            Kind::Fork => ".fork",
        };
        let name = format!("{}${}{}", self.p.fns[k.0].symbol, ty_suffix(&k.1), suffix);
        let mut ft = self.fn_type(&s.params, s.ret);
        if kind.has_depth() {
            // hidden trailing argument: the native recursion depth
            let mut ps: Vec<BasicMetadataTypeEnum> = s.params.iter().map(|t| self.repr(*t).into()).collect();
            ps.push(self.ctx.i32_type().into());
            ft = self.repr(s.ret).fn_type(&ps, false);
        }
        let f = self.module.add_function(&name, ft, Some(Linkage::Internal));
        // (MIMIC_LLVM_KEEP=swap,lift: these functions kept whole and named
        // in the LLVM code, for the tests that read it, tests/fixtures/llvm)
        if let Ok(keep) = std::env::var("MIMIC_LLVM_KEEP")
            && keep.split(',').any(|n| n == self.p.fns[k.0].name)
        {
            f.set_linkage(Linkage::External);
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("noinline"), 0));
        }
        // a vector parameter always points at a live header (rc, dtype, rank,
        // len, data): LLVM may read it early, so header checks leave loops
        // (not one the function consumes: it may be gone before the end)
        let consumed = self.consumed(k);
        for (i, t) in s.params.iter().enumerate() {
            if matches!(t, Ty::Arr(El::F64 | El::I64 | El::Bool | El::U8 | El::I32 | El::F32, 0) | Ty::Obj(_)) && self.flat(*t).is_none() && !consumed.get(i).copied().unwrap_or(false) {
                let attr = |name: &str, v: u64| self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(name), v);
                f.add_attribute(inkwell::attributes::AttributeLoc::Param(i as u32), attr("nonnull", 0));
                f.add_attribute(inkwell::attributes::AttributeLoc::Param(i as u32), attr("dereferenceable", self.live_bytes(*t)));
                f.add_attribute(inkwell::attributes::AttributeLoc::Param(i as u32), attr("align", 8));
            }
        }
        self.fns.insert((k.clone(), kind), f);
        self.queue.push((k.clone(), kind));
        Ok(f)
    }

    fn drain(&mut self) -> R<()> {
        loop {
            if let Some((k, kind)) = self.queue.pop() {
                self.define(&k, kind)?;
            } else if let Some(k) = self.view_queue.pop() {
                self.define_view(&k)?;
            } else if let Some((k, kind, j, parts)) = self.chars_queue.pop() {
                let fv = self.chars_fns[&(k.clone(), kind, j, parts)];
                self.chars_mode = Some((k.clone(), j));
                self.parts_mode = parts;
                let r = self.define_with(fv, &k, kind);
                self.parts_mode = false;
                self.tail_ctx = false;
                self.chars_mode = None;
                self.chars_slot = None;
                self.chars_tab = None;
                r?;
            } else if let Some((k, kind, n)) = self.regs_queue.pop() {
                let fv = self.regs_fns[&(k.clone(), kind)];
                self.regs_mode = Some(n);
                let r = self.define_with(fv, &k, kind);
                self.regs_mode = None;
                self.regs_in = None;
                self.tail_ctx = false;
                r?;
            } else if let Some(k) = self.join_queue.pop() {
                let fv = self.join_fns[&k];
                let n = fv.count_params();
                let p = |i: u32| fv.get_nth_param(i).unwrap();
                self.join_mode = Some((p(n - 3).into_pointer_value(), p(n - 2).into_pointer_value(), p(n - 1).into_int_value()));
                let r = self.define_with(fv, &k, Kind::Plain);
                self.join_mode = None;
                self.tail_ctx = false;
                r?;
            } else if let Some((k, mask)) = self.bview_queue.pop() {
                let fv = self.bview_fns[&(k.clone(), mask.clone())];
                self.bview_mode = Some(mask);
                let r = self.define_with(fv, &k, Kind::Plain);
                self.bview_mode = None;
                r?;
            } else if let Some(k) = self.into_queue.pop() {
                let fv = self.into_fns[&k];
                self.into_buf = fv.get_last_param().map(|p| p.into_pointer_value());
                let r = self.define_with(fv, &k, Kind::Plain);
                self.into_buf = None;
                r?;
            } else if let Some((k, kind)) = self.parts_queue.pop() {
                let fv = self.parts_fns[&(k.clone(), kind)];
                self.parts_mode = true;
                let r = self.define_with(fv, &k, kind);
                self.parts_mode = false;
                self.tail_ctx = false;
                r?;
            } else {
                return Ok(());
            }
        }
    }

    /// The parts a tuple of type `t` is returned as, when it is returned so:
    /// 2 to 4 of them, each a number, a truth value or a value on the heap
    /// (a tuple of numbers alone is in registers anyway: `flat`)
    fn parts_tys(&self, t: Ty) -> Option<Vec<Ty>> {
        let Ty::Tup(id) = t else { return None };
        if self.flat(t).is_some() {
            return None;
        }
        let es = types::tuple_elems(id);
        let ok = (2..=4).contains(&es.len())
            && es.iter().all(|e| matches!(e, Ty::I64 | Ty::F64 | Ty::Bool) || (fixed(*e).is_none() && self.flat(*e).is_none() && !matches!(e, Ty::Unit | Ty::Never | Ty::F32 | Ty::I32 | Ty::Int(_)) && self.repr(*e).is_pointer_type()));
        ok.then_some(es)
    }

    fn parts_struct(&self, es: &[Ty]) -> inkwell::types::StructType<'ctx> {
        let ts: Vec<BasicTypeEnum<'ctx>> = es.iter().map(|e| self.repr(*e)).collect();
        self.ctx.struct_type(&ts, false)
    }

    /// The version of `k` that returns its tuple as parts.
    fn request_parts(&mut self, k: &Key, kind: Kind) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.parts_fns.get(&(k.clone(), kind)) {
            return Ok(*f);
        }
        let s = self.spec(k)?;
        let es = self.parts_tys(s.ret).ok_or("internal compiler error: not a tuple of parts")?;
        let st = self.parts_struct(&es);
        let mut ps: Vec<BasicMetadataTypeEnum> = s.params.iter().map(|t| self.repr(*t).into()).collect();
        if kind.has_depth() {
            ps.push(self.ctx.i32_type().into());
        }
        let name = format!("{}${}.parts", self.p.fns[k.0].symbol, ty_suffix(&k.1));
        let f = self.module.add_function(&name, st.fn_type(&ps, false), Some(Linkage::Internal));
        self.parts_fns.insert((k.clone(), kind), f);
        self.parts_queue.push((k.clone(), kind));
        Ok(f)
    }

    /// A tuple value (boxed) as its parts, each owned.
    fn unpack_parts(&mut self, v: V<'ctx>, es: &[Ty]) -> R<inkwell::values::StructValue<'ctx>> {
        let b = self.boxed(v)?;
        let mut out = self.parts_struct(es).get_undef();
        for (i, t) in es.iter().enumerate() {
            let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
            let fv = self.as_ty(fv, *t, "part of the result")?;
            let fv = self.own(fv)?;
            out = self.b.build_insert_value(out, self.basic(fv), i as u32, "").s()?.into_struct_value();
        }
        self.drop_tmp(b)?;
        Ok(out)
    }

    /// Leave the function with its parts (as `ret` does: tasks first, then
    /// every owned local released).
    fn ret_parts(&mut self, sv: inkwell::values::StructValue<'ctx>) -> R<()> {
        let pending: Vec<Pending<'ctx>> = self.futures.iter().flatten().cloned().collect();
        for p in pending {
            let h = self.b.build_load(self.ptr, p.hslot, "").s()?;
            let r = self.call_rt("mim_await", &[h.into()])?.unwrap().into_pointer_value();
            self.call_rt("mim_release", &[r.into()])?;
        }
        for scope in self.scopes.iter().rev() {
            self.release_scope(scope)?;
        }
        self.b.build_return(Some(&sv)).s()?;
        Ok(())
    }

    /// `e`, the result of a function returning parts: a tuple written out
    /// gives them as they are (no tuple made), an `if` gives them from each
    /// branch, a call of such a function hands its parts on; anything else
    /// is a tuple taken apart.
    fn ret_tail(&mut self, e: &Expr) -> R<()> {
        let es = self.parts_tys(self.cur_ret).ok_or("internal compiler error: not a tuple of parts")?;
        match &e.kind {
            ExprKind::Tuple(xs) if xs.len() == es.len() => {
                let mut out = self.parts_struct(&es).get_undef();
                for (i, (x, t)) in xs.iter().zip(&es).enumerate() {
                    let v = self.expr(x)?;
                    let v = self.as_ty(v, *t, "part of the result")?;
                    let v = self.own(v)?;
                    out = self.b.build_insert_value(out, self.basic(v), i as u32, "").s()?.into_struct_value();
                }
                if !self.terminated() {
                    self.ret_parts(out)?;
                }
                Ok(())
            }
            ExprKind::If { cond, then, els: Some(els) } => {
                let c = self.expr(cond)?;
                let bit = self.truth(c)?;
                let f = self.cur_fn.unwrap();
                let then_bb = self.ctx.append_basic_block(f, "then");
                let else_bb = self.ctx.append_basic_block(f, "else");
                self.b.build_conditional_branch(bit, then_bb, else_bb).s()?;
                self.b.position_at_end(then_bb);
                self.tail_ctx = true;
                let v = self.block(then)?;
                if !self.terminated() {
                    self.ret(v)?;
                }
                self.b.position_at_end(else_bb);
                match &els.kind {
                    ExprKind::Block(b) => {
                        self.tail_ctx = true;
                        let v = self.block(b)?;
                        if !self.terminated() {
                            self.ret(v)?;
                        }
                    }
                    _ => self.ret_tail(els)?,
                }
                Ok(())
            }
            ExprKind::Block(b) => {
                self.tail_ctx = true;
                let v = self.block(b)?;
                if !self.terminated() {
                    self.ret(v)?;
                }
                Ok(())
            }
            ExprKind::Call { .. } => {
                self.want_parts_site = Some(id(e));
                let v = self.expr(e)?;
                self.want_parts_site = None;
                match self.parts_result.take() {
                    Some(sv) => {
                        if !self.terminated() {
                            self.ret_parts(sv)?;
                        }
                    }
                    None => {
                        if !self.terminated() {
                            self.ret(v)?;
                        }
                    }
                }
                Ok(())
            }
            _ => {
                let v = self.expr(e)?;
                if !self.terminated() {
                    self.ret(v)?;
                }
                Ok(())
            }
        }
    }

    /// Which kind of a callee to call from the current context.
    fn kind_for(&self, fid: usize) -> Kind {
        let base = if self.plan.entered.contains(&fid) {
            if self.native_frame {
                Kind::Native
            } else if self.plan.wide.contains(&fid) && self.fj_target() {
                // a recursion that splits itself: fork-join from ordinary code
                Kind::Plain
            } else {
                Kind::NetWrap
            }
        } else {
            Kind::Plain
        };
        // a sequential or fork version calls itself sequentially (a loop
        // stays a loop: it calls the same function)
        if Some(fid) == self.cur_fid && matches!(self.cur_kind, Kind::Seq | Kind::NativeSeq | Kind::Fork) {
            return forkjoin::seq_of(base);
        }
        base
    }

    fn entry_alloca(&self, t: Ty, name: &str) -> R<PointerValue<'ctx>> {
        let f = self.cur_fn.unwrap();
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(i) => tmp.position_before(&i),
            None => tmp.position_at_end(entry),
        }
        let a = tmp.build_alloca(self.repr(t), name).s()?;
        self.to_generic(&tmp, a)
    }

    /// A stack slot of an arbitrary LLVM type, in the entry block.
    /// Whether code for this target may keep lists on the stack past a
    /// page: Windows probes big frames itself (`__chkstk`); x86-64,
    /// AArch64 and RISC-V elsewhere are told to (`probe-stack`). Others
    /// keep a page at most.
    fn stack_probed(&self) -> bool {
        let t = self.module.get_triple().as_str().to_string_lossy().to_string();
        t.contains("windows") || ["x86_64", "aarch64", "arm64", "riscv64"].iter().any(|a| t.starts_with(a))
    }

    /// The bytes of lists a function may keep on its stack (escape.rs).
    pub(crate) fn stack_budget_bytes(&self) -> u64 {
        let t = self.module.get_triple().as_str().to_string_lossy().to_string();
        if t.starts_with("bpf") || t.starts_with("nvptx") || t.starts_with("amdgcn") || t.starts_with("spirv") {
            0
        } else if self.stack_probed() {
            64 << 10
        } else {
            4 << 10
        }
    }

    /// A stack block for a list of up to `cap` numbers (header and
    /// elements, laid out as a list on the heap), in the function's entry
    /// block. A function holding any probes its stack as it grows past a
    /// page (LLVM probes only a frame larger than that, whatever its blocks
    /// add up to; Windows does so on its own).
    pub(crate) fn stack_block(&self, cap: u64) -> R<PointerValue<'ctx>> {
        let words = (mimic_ir::escape::HEADER / 8 + cap) as u32;
        let at = self.ctx.i64_type().array_type(words);
        let buf = self.entry_alloca_ty(at.into(), "stack_list")?;
        // (on a cache line of its own: where it fell decided whether vector
        // loads of its elements split across lines, and so the speed)
        if let Some(i) = buf.as_instruction()
            && i.get_opcode() == inkwell::values::InstructionOpcode::Alloca
        {
            i.set_alignment(64).map_err(|e| e.to_string())?;
        }
        let t = self.module.get_triple().as_str().to_string_lossy().to_string();
        if self.stack_probed() && !t.contains("windows") && let Some(f) = self.cur_fn {
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_string_attribute("probe-stack", "inline-asm"));
        }
        Ok(buf)
    }

    fn entry_alloca_ty(&self, t: BasicTypeEnum<'ctx>, name: &str) -> R<PointerValue<'ctx>> {
        let f = self.cur_fn.unwrap();
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(i) => tmp.position_before(&i),
            None => tmp.position_at_end(entry),
        }
        let a = tmp.build_alloca(t, name).s()?;
        self.to_generic(&tmp, a)
    }

    fn define(&mut self, k: &Key, kind: Kind) -> R<()> {
        let fv = self.fns[&(k.clone(), kind)];
        self.define_with(fv, k, kind)
    }

    fn define_with(&mut self, fv: FunctionValue<'ctx>, k: &Key, kind: Kind) -> R<()> {
        let spec = self.spec(k)?;
        // the Program's own AST: expression types are keyed by node address
        let p = self.p;
        let FnKind::User(decl) = &p.fns[k.0].kind else { return Ok(()) };
        let path = self.p.fn_path(k.0).join("::");
        self.cur_fn = Some(fv);
        self.match_tag = None;
        self.cur_mod = self.p.fns[k.0].module;
        self.cur_fid = Some(k.0);
        self.cur_spec = Some(spec.clone());
        self.cur_key = Some(k.clone());
        // where it falls back to dynamic types (`mimic why`, editors), once
        // per function (its first specialisation compiled)
        if matches!(kind, Kind::Plain | Kind::Seq | Kind::Native | Kind::NativeSeq) && self.chars_mode.is_none() {
            for (span, why) in types::dynamic_origins(self.p, k.0, &spec) {
                self.note(span, "dynamic", why);
            }
        }
        self.cur_ret = spec.ret;
        self.ret_what = format!("return value of `{path}`");
        self.vo_fn = path.clone();
        // (and `-> [f64 × _ × _]`: integers made floats, as for `let`)
        self.ret_floats = mimic_check::types::long_floats(decl.ret.as_ref()) || matches!(decl.ret, Some(mimic_syntax::ast::Type::Shaped(..)));
        // (`-> [i64]` giving bytes or sized numbers, `-> [u8]` giving other
        // whole numbers: converted as a `let` converts them)
        let tail = decl.body.tail.as_deref().and_then(|t| spec.exprs.get(&id(t)).copied());
        if matches!((tail, spec.ret), (Some(Ty::Arr(El::U8 | El::I32 | El::Int(_), _)), Ty::Arr(El::I64 | El::F64, _)) | (Some(Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _)), Ty::Arr(El::U8, _))) {
            self.ret_floats = true;
        }
        // (`-> [u8]` giving a list of a kind not known: made and checked as
        // it is returned, as a `let` makes it)
        if let Some(t) = tail
            && dynish(t)
            && list_conv(t, spec.ret).is_some()
        {
            self.ret_floats = true;
        }
        self.native_frame = false;
        self.lazy_deep = None;
        self.cur_kind = kind;
        let entry = self.ctx.append_basic_block(fv, "entry");
        self.b.position_at_end(entry);
        self.dbg_enter(fv, &path, Some(self.cur_mod), decl.span.line, false);
        self.scopes = vec![Vec::new()];
        self.reduce_outlined = false;
        self.let_exprs.clear();
        self.dual = None;
        self.dual_lets = if matches!(kind, Kind::Plain | Kind::Seq) && self.chars_mode.is_none() && self.regs_mode.is_none() && !self.parts_mode && self.bview_mode.is_none() { self.dual_lets(k) } else { HashSet::new() };
        self.fj_begin(fv, kind, decl)?;
        // parameters it consumes arrive owned (released at the end unless moved on)
        let mut sites = self.consumed_sites(k);
        let mut consumed = self.consumed(k);
        // (a version over views: a parameter taking one is the list it
        // reads, lent)
        if let Some(mask) = self.bview_mode.clone() {
            for (i, m) in mask.iter().enumerate() {
                if *m {
                    if let Some(c) = consumed.get_mut(i) {
                        *c = false;
                    }
                    if let Some(s) = sites.get_mut(i) {
                        s.clear();
                    }
                }
            }
        }
        self.move_at.clear();
        self.move_at.extend(sites.iter().flatten());
        self.view_pins.clear();
        for (i, prm) in decl.params.iter().enumerate() {
            let t = spec.params[i];
            let slot = self.entry_alloca(t, &prm.name)?;
            self.b.build_store(slot, fv.get_nth_param(i as u32).unwrap()).s()?;
            self.dbg_var(&prm.name, slot, t, decl.span.line, Some(i as u32 + 1));
            // a sized list longer than registers hold (`b: [f64 × 81]`): its
            // length checked as the function starts, as a `let`'s is
            if let Some(mimic_syntax::ast::Type::Sized(_, n, _)) = &prm.ty
                && *n as usize > types::MAX_FIXED
                && matches!(t, Ty::Arr(_, 0))
            {
                let w = self.b.build_global_string_ptr(&format!("parameter `{}`", prm.name), "").s()?;
                let p = fv.get_nth_param(i as u32).unwrap().into_pointer_value();
                self.call_rt("mim_sized_len", &[p.into(), self.ctx.i64_type().const_int(*n, false).into(), w.as_pointer_value().into()])?;
            }
            let c = consumed.get(i).copied().unwrap_or(false);
            let mut m = sites.get(i).is_some_and(|s| !s.is_empty());
            // a list (or a value of unknown type) taken over: it moves on at
            // its last use in each branch (into the `push` that grows it in
            // place, into the call that takes it)
            if c && !m && matches!(t, Ty::Arr(_, 0) | Ty::Dyn | Ty::Map(_) | Ty::Tup(_)) {
                let at = owned::last_use_sites(&prm.name, &decl.body);
                if !at.is_empty() {
                    self.move_at.extend(at);
                    m = true;
                }
            }
            if matches!(t, Ty::Arr(El::I64, _))
                && let Some(r) = self.cur_fid.and_then(|f| self.elems.get(elems::FKey::Param(f, i)))
            {
                self.elem_slots.insert(slot, r);
            }
            self.scopes[0].push(Local { name: prm.name.clone(), slot, ty: t, owned: c, mutable: false, moves: m, range: None });
            if self.chars_mode.as_ref().is_some_and(|(_, j)| *j == i) {
                self.chars_slot = Some(slot);
            }
        }
        // a version over views: each view's offset and length, after the
        // parameters (the IR's parameters of those names)
        if let Some(mask) = self.bview_mode.clone() {
            let np = decl.params.len() as u32;
            for q in 0..mask.iter().filter(|m| **m).count() as u32 {
                for (j, what) in ["off", "len"].iter().enumerate() {
                    let name = format!("\u{1}{what}{q}");
                    let slot = self.entry_alloca(Ty::I64, &name)?;
                    self.b.build_store(slot, fv.get_nth_param(np + 2 * q + j as u32).ok_or("internal compiler error: a view without its parts")?).s()?;
                    self.scopes[0].push(Local { name, slot, ty: Ty::I64, owned: false, mutable: false, moves: false, range: None });
                }
            }
        }
        if self.chars_mode.is_some() {
            // (the same table at every call, built once: marked as reading
            // and writing no memory, so a function calling itself last, a
            // loop once LLVM has turned the call around, fetches it once
            // before the loop, not at every letter: caesar's make_text spent
            // 13% here. Its letters are read only through what it gives.)
            self.chars_tab = Some(self.letters().0);
        }
        // a version handed a list in registers: its length and room, after
        // the parameters
        if self.regs_mode.is_some() {
            let np = decl.params.len() as u32;
            let (len, room) = (fv.get_nth_param(np).unwrap().into_int_value(), fv.get_nth_param(np + 1).unwrap().into_int_value());
            self.regs_in = Some((len, room));
        }
        if self.opt_level >= 2 {
            for (i, t) in spec.params.iter().enumerate() {
                if !consumed.get(i).copied().unwrap_or(false) {
                    self.assume_params_live(fv.get_nth_param(i as u32).unwrap(), *t)?;
                }
            }
        }
        match kind {
            Kind::NetWrap => {
                // Parallel by default: run this function as an interaction net.
                let def = self.plan.def_index[&k.0];
                self.b.build_call(self.net_ensure.unwrap(), &[], "").s()?;
                let n = decl.params.len() as u32;
                let arr_ty = self.ptr.array_type(n.max(1));
                let arr = self.b.build_alloca(arr_ty, "args").s()?;
                let arr = self.to_generic(&self.b, arr)?;
                let i64t = self.ctx.i64_type();
                let mut temps = Vec::new();
                for i in 0..n {
                    let v = self.val_of(fv.get_nth_param(i).unwrap(), spec.params[i as usize], false);
                    let b = self.boxed(v)?;
                    let V::P(bp, _) = b else { unreachable!() };
                    let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                    self.b.build_store(slot, bp).s()?;
                    temps.push(b);
                }
                let r = self.call_rt_ptr("mim_net_call", &[self.i32c(def as i32), self.i32c(n as i32), arr.into()])?;
                for t in temps {
                    self.drop_tmp(t)?;
                }
                self.ret(r)?;
                self.scopes.clear();
                return Ok(());
            }
            // (an accumulated float sum is not a loop to LLVM: it may not
            // reorder float additions, so only integer results qualify)
            Kind::Native | Kind::NativeSeq if self.opt_level >= 2 && matches!(spec.ret, Ty::I64 | Ty::Bool | Ty::Unit) && loops_only(self.p, k.0, decl) => {
                // every self-call is a tail call (or `x + f(…)` / `x × f(…)`):
                // LLVM turns the recursion into a loop, so it cannot grow the stack
                let depth = fv.get_nth_param(decl.params.len() as u32).unwrap().into_int_value();
                self.native_frame = true;
                self.cur_depth = Some(depth);
            }
            Kind::Native | Kind::NativeSeq if self.opt_level >= 2 && scalars_only(spec.as_ref(), decl) => {
                // a function of plain numbers only: the depth is checked just
                // before it calls itself (calls that end the recursion pay
                // nothing); past the limit it starts over on the net, which is
                // safe: it is pure, and holds nothing that needs releasing
                let depth = fv.get_nth_param(decl.params.len() as u32).unwrap().into_int_value();
                self.native_frame = true;
                self.cur_depth = Some(depth);
                self.lazy_deep = Some(k.clone());
            }
            Kind::Native | Kind::NativeSeq => {
                // Bounded native recursion: past the limit, hand the call to the net.
                let depth = fv.get_nth_param(decl.params.len() as u32).unwrap().into_int_value();
                let wasm = self.module.get_triple().as_str().to_string_lossy().starts_with("wasm");
                let limit = self.ctx.i32_type().const_int(if wasm { NATIVE_LIMIT_WASM } else { NATIVE_LIMIT }, false);
                let is_deep = self.b.build_int_compare(IntPredicate::UGT, depth, limit, "deep").s()?;
                let deep_bb = self.ctx.append_basic_block(fv, "deep");
                let body_bb = self.ctx.append_basic_block(fv, "body");
                self.b.build_conditional_branch(is_deep, deep_bb, body_bb).s()?;
                self.b.position_at_end(deep_bb);
                let wrap = self.request(k, Kind::NetWrap)?;
                let args: Vec<BasicMetadataValueEnum> = (0..decl.params.len()).map(|i| fv.get_nth_param(i as u32).unwrap().into()).collect();
                self.call_rt("mim_deep_enter", &[])?;
                let r = self.b.build_call(wrap, &args, "").s()?.try_as_basic_value().basic().unwrap();
                self.call_rt("mim_deep_leave", &[])?;
                if self.parts_mode {
                    // (the net gives the tuple: taken apart)
                    let es = self.parts_tys(spec.ret).ok_or("internal compiler error: not a tuple of parts")?;
                    let sv = self.unpack_parts(V::P(r.into_pointer_value(), true), &es)?;
                    self.b.build_return(Some(&sv)).s()?;
                } else {
                    self.b.build_return(Some(&r)).s()?;
                }
                self.b.position_at_end(body_bb);
                self.native_frame = true;
                self.cur_depth = Some(depth);
            }
            Kind::Fork => {
                // at most `mim_fj_cut` deep: no depth checks of its own; the
                // fork depth counts as the native depth of what it calls
                let depth = fv.get_nth_param(decl.params.len() as u32).unwrap().into_int_value();
                self.native_frame = true;
                self.cur_depth = Some(depth);
                self.fj.mode = forkjoin::Mode::Fork(depth);
            }
            Kind::Plain | Kind::Seq => {}
        }
        self.body_exit = (self.exit_fid == Some(k.0) && kind == Kind::Plain && k.1.is_empty()).then_some(self.scopes.len() + 1);
        // (the IR's embedded expressions too: one that is the function's
        // result ends with the call as well)
        self.tail_calls = if self.heap_ok_target() { owned::tail_self_calls(p, p.fns[k.0].module, k.0, &decl.body) } else { HashMap::new() };
        if !self.tail_calls.is_empty() {
            self.tail_fns.insert(fv.get_name().to_string_lossy().into_owned());
        }
        // a constant whose value lives on the heap (a list, text, a record):
        // computed the first time, then that immortal value every time after
        let cache_slot = if decl.is_const
            && !matches!(spec.ret, Ty::I64 | Ty::F64 | Ty::Bool | Ty::F32 | Ty::I32 | Ty::Int(_) | Ty::Unit | Ty::Never)
            && fixed(spec.ret).is_none()
            && self.flat(spec.ret).is_none()
        {
            let g = self.module.add_global(self.ptr, None, "const");
            g.set_linkage(Linkage::Internal);
            g.set_initializer(&self.ptr.const_null());
            let slot = self.gaddr(g);
            let cached = self.b.build_load(self.ptr, slot, "cached").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cached)
                .unwrap()
                .set_atomic_ordering(inkwell::AtomicOrdering::Acquire)
                .map_err(|e| e.to_string())?;
            let cached = cached.into_pointer_value();
            let hit = self.ctx.append_basic_block(fv, "const_hit");
            let compute = self.ctx.append_basic_block(fv, "const_compute");
            let have = self.b.build_is_not_null(cached, "").s()?;
            self.b.build_conditional_branch(have, hit, compute).s()?;
            self.b.position_at_end(hit);
            self.ret(V::P(cached, true))?;
            self.b.position_at_end(compute);
            Some(slot)
        } else {
            None
        };
        // through the Mimic IR, when it covers the function (MIMIC_IR, ir.rs)
        let (use_ir, print_ir) = ir::wanted();
        let use_ir = use_ir && cache_slot.is_none() && self.chars_mode.is_none() && self.join_mode.is_none();
        // (MIMIC_IR_ONLY=text: only functions whose path holds it, to find
        // which function an IR difference comes from)
        let only = std::env::var("MIMIC_IR_ONLY").ok();
        // (not in coverage builds: the IR counts no lines)
        // (in a build with debug info, a function taking a map stays on the
        // old path, as it did before maps had an IR type: the IR gives its
        // `let`s no debug variables yet, and the debugger showed them there)
        let dbg_map = self.dbg.is_some() && spec.params.iter().any(|t| matches!(t, Ty::Map(_)));
        let lowered = if use_ir && !dbg_map && self.cov.is_none() && matches!(kind, Kind::Plain | Kind::Seq | Kind::Native | Kind::NativeSeq) && self.fj.quiet() && only.as_ref().is_none_or(|o| path.contains(o.as_str())) {
            let takes = self.consumed(k);
            let lowered = match self.bview_mode.clone() {
                Some(mask) => mimic_ir::lower::function_views(self.p, k.0, spec.clone(), &takes, &mask, self),
                None => mimic_ir::lower::function(self.p, k.0, spec.clone(), &takes, self),
            };
            lowered.filter(|f| match mimic_ir::verify(f) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!("mimic: IR check failed, compiling `{path}` without it: {e}");
                    false
                }
            })
        } else {
            None
        };
        // (a version over views the IR does not cover: its views made lists
        // for the ordinary version)
        if lowered.is_none()
            && let Some(mask) = self.bview_mode.clone()
        {
            self.bview_wrapper(fv, k, &mask)?;
            self.tail_calls.clear();
            self.scopes.clear();
            self.native_frame = false;
            self.cur_depth = None;
            self.fj_end();
            self.dbg_leave();
            return Ok(());
        }
        let v = match &lowered {
            Some(f) => {
                if print_ir {
                    eprint!("{f}");
                }
                self.ir_body(f)?
            }
            None => {
                // (a version handed a list in registers, compiled without
                // the IR after all: the length written back first)
                if let (Some(n), Some((len, _))) = (self.regs_mode, self.regs_in.take()) {
                    self.reg_sync(fv.get_nth_param(n as u32).unwrap().into_pointer_value(), len)?;
                }
                self.tail_ctx = self.parts_mode || self.join_mode.is_some();
                self.block(&decl.body)?
            }
        };
        let v = match cache_slot {
            Some(slot) if !self.terminated() => {
                let b = self.own(self.boxed(v)?)?;
                self.call_rt_ptr("mim_lit_list", &[slot.into(), self.basic(b).into()])?
            }
            _ => v,
        };
        self.body_exit = None;
        if !self.terminated() {
            self.ret(v)?;
        }
        // a function that is one reduction over a map of a length known only
        // when running, `⍳ ≢ xs ¨ (i => …) ▷ gather(|)` (an automaton's
        // step): its body put where it is called, so a loop calling it reads
        // the lists it is lent once, not at every call; its parallel way
        // stays a call of its own (fuse.rs). (A length known when compiling
        // makes one loop LLVM writes out, no parallel way: not forced, as
        // a loop of a known count around it could be written out whole.)
        if kind == Kind::Plain
            && std::mem::take(&mut self.reduce_outlined)
            && !self.plan.entered.contains(&k.0)
            && decl.body.stmts.is_empty()
            && let Some(ExprKind::Prim { prim: Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum | Prim::Gather, args }) = decl.body.tail.as_deref().map(|t| &t.kind)
            && matches!(args.first().map(|a| &a.kind), Some(ExprKind::Prim { prim: Prim::Each, .. }))
            // (not one MIMIC_LLVM_KEEP keeps whole, `noinline`: both would
            // make the module invalid, E0905)
            && fv.get_enum_attribute(inkwell::attributes::AttributeLoc::Function, inkwell::attributes::Attribute::get_named_enum_kind_id("noinline")).is_none()
        {
            fv.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id("alwaysinline"), 0));
        }
        // (after the return: its releases check for null too)
        self.tail_calls.clear();
        self.scopes.clear();
        self.native_frame = false;
        self.cur_depth = None;
        self.fj_end();
        self.dbg_leave();
        Ok(())
    }

    fn terminated(&self) -> bool {
        self.b.get_insert_block().and_then(|b| b.get_terminator()).is_some()
    }

    /// Convert to the return type, release every owned local, and return.
    fn ret(&mut self, v: V<'ctx>) -> R<()> {
        if self.parts_mode {
            // (the IR gives the parts themselves: see ir.rs, Op::Record)
            if let V::R(sv, Ty::Tup(_)) = v
                && self.flat(self.cur_ret).is_none()
            {
                return self.ret_parts(sv);
            }
            let es = self.parts_tys(self.cur_ret).ok_or("internal compiler error: not a tuple of parts")?;
            let sv = self.unpack_parts(v, &es)?;
            return self.ret_parts(sv);
        }
        // leaving the function: every implicit future still running finishes first
        let pending: Vec<Pending<'ctx>> = self.futures.iter().flatten().cloned().collect();
        for p in pending {
            let h = self.b.build_load(self.ptr, p.hslot, "").s()?;
            let r = self.call_rt("mim_await", &[h.into()])?.unwrap().into_pointer_value();
            self.call_rt("mim_release", &[r.into()])?;
        }
        let v = match self.cur_ret {
            Ty::Unit | Ty::Never => {
                self.drop_tmp(v)?;
                self.null()
            }
            t => {
                let w = self.ret_what.clone();
                // (`-> [f64 × 20]`: integers made floats; the runtime gives a
                // list of floats back as it is)
                let v = if self.ret_floats { self.convert_slot(v, Ty::Dyn, t, &w)? } else { self.as_ty(v, t, &w)? };
                self.own(v)?
            }
        };
        for scope in self.scopes.iter().rev() {
            self.release_scope(scope)?;
        }
        let bv = self.basic(v);
        self.b.build_return(Some(&bv)).s()?;
        Ok(())
    }

    // ---- boxed-ABI thunks ---------------------------------------------

    /// Run `f` with the builder positioned in a fresh function, restoring the
    /// current function state afterwards.
    /// Count one run of the line of `span` (coverage builds, the program's
    /// own functions, not tests).
    fn cover(&mut self, span: mimic_syntax::Span) -> R<()> {
        let (Some(fid), true) = (self.cur_fid, self.cov.is_some()) else { return Ok(()) };
        if span.line == 0 {
            return Ok(());
        }
        let f = &self.p.fns[fid];
        if self.p.mods[f.module].package != self.p.root_package || f.name.starts_with("test ") || f.name.starts_with("prop_") {
            return Ok(());
        }
        let key = (f.file, span.line);
        let i64t = self.ctx.i64_type();
        let g = match self.cov.as_ref().unwrap().get(&key) {
            Some(g) => *g,
            None => {
                let g = self.module.add_global(i64t, None, &format!("__mimic_cov_{}", self.cov_order.len()));
                g.set_linkage(Linkage::Internal);
                g.set_initializer(&i64t.const_zero());
                self.cov.as_mut().unwrap().insert(key, g);
                self.cov_order.push(key);
                g
            }
        };
        self.b
            .build_atomicrmw(inkwell::AtomicRMWBinOp::Add, g.as_pointer_value(), i64t.const_int(1, false), inkwell::AtomicOrdering::Monotonic)
            .s()?;
        Ok(())
    }

    /// The table of coverage counters, registered with the runtime before
    /// `main` (a constructor), and the map of which line each counts.
    fn emit_coverage(&mut self, obj: &Path) -> R<()> {
        let i64t = self.ctx.i64_type();
        let ptrs: Vec<PointerValue<'ctx>> = self.cov_order.iter().map(|k| self.cov.as_ref().unwrap()[k].as_pointer_value()).collect();
        let arr = self.ptr.const_array(&ptrs);
        let table = self.module.add_global(arr.get_type(), None, "__mimic_cov_table");
        table.set_linkage(Linkage::Internal);
        table.set_constant(true);
        table.set_initializer(&arr);
        let reg = self.module.add_function("mim_cov_register", self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into()], false), Some(Linkage::External));
        let init = self.module.add_function("__mimic_cov_init", self.ctx.void_type().fn_type(&[], false), Some(Linkage::Internal));
        let b = self.ctx.create_builder();
        b.position_at_end(self.ctx.append_basic_block(init, "entry"));
        b.build_call(reg, &[table.as_pointer_value().into(), i64t.const_int(ptrs.len() as u64, false).into()], "").s()?;
        b.build_return(None).s()?;
        // llvm.global_ctors: { priority, function, data }
        let i32t = self.ctx.i32_type();
        let entry_ty = self.ctx.struct_type(&[i32t.into(), self.ptr.into(), self.ptr.into()], false);
        let entry = entry_ty.const_named_struct(&[i32t.const_int(65535, false).into(), init.as_global_value().as_pointer_value().into(), self.ptr.const_null().into()]);
        let ctors = self.module.add_global(entry_ty.array_type(1), None, "llvm.global_ctors");
        ctors.set_linkage(Linkage::Appending);
        ctors.set_initializer(&entry_ty.const_array(&[entry]));
        // the lines of functions nothing compiled (never called) count too,
        // as never run: after the counters, in the map only
        let mut order = self.cov_order.clone();
        let mut seen: std::collections::HashSet<(usize, u32)> = order.iter().copied().collect();
        for f in &self.p.fns {
            let FnKind::User(d) = &f.kind else { continue };
            if self.p.mods[f.module].package != self.p.root_package || f.name.starts_with("test ") || f.name.starts_with("prop_") {
                continue;
            }
            let mut blocks: Vec<*const Block> = vec![&d.body];
            d.body.walk(&mut |e| match &e.kind {
                ExprKind::Block(b) | ExprKind::Unsafe(b) => blocks.push(b),
                ExprKind::If { then, .. } => blocks.push(then),
                ExprKind::Arms { body, .. } => blocks.push(body),
                _ => {}
            });
            for b in blocks {
                // SAFETY: pointers into `self.p`, alive for this call
                let b = unsafe { &*b };
                let spans = b.stmts.iter().map(stmt_span).chain(b.tail.as_deref().map(|t| t.span));
                for sp in spans {
                    if sp.line > 0 && seen.insert((f.file, sp.line)) {
                        order.push((f.file, sp.line));
                    }
                }
            }
        }
        // the map: [["src/main.mim", "/abs/src/main.mim", 12], …], in counter order
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let rows: Vec<String> = order
            .iter()
            .map(|(f, line)| {
                let file = &self.p.files[*f];
                format!("[\"{}\", \"{}\", {line}]", esc(&file.display), esc(&file.path.display().to_string()))
            })
            .collect();
        std::fs::write(obj.with_extension("covmap"), format!("[\n{}\n]\n", rows.join(",\n"))).map_err(|e| format!("cannot write the coverage map: {e}"))?;
        Ok(())
    }

    /// A fused kernel's name: the function it comes from, so profiles and
    /// debuggers show where its time belongs (`…main__f$i$kernel3`).
    fn kernel_name(&self) -> String {
        // (with the line it was made for: a profile and a crash name it
        // `main::scale::kernel@12`)
        let line = if self.names_made_fns() { self.vo_at.get().line } else { 0 };
        let at = if line > 0 { format!(".{line}") } else { String::new() };
        match self.cur_fn {
            Some(f) => format!("{}$kernel{}{at}", f.get_name().to_string_lossy(), self.lambdas),
            None => format!("_mimic_kernel_{}{at}", self.lambdas),
        }
    }

    /// Whether the functions the compiler makes are named after their
    /// function and line: in builds a profiler or a debugger reads
    /// (profiling, debug, unoptimised). Not in release builds: their
    /// machine code is made in parts split by the functions' names
    /// (shim.cpp), and names of another length moved functions between
    /// parts (`tsp` 2.5% more instructions on x86).
    fn names_made_fns(&self) -> bool {
        self.profiling || self.dbg.is_some() || self.opt_level == 0
    }

    /// A function the compiler makes for a lambda (`_mimic_lambda_3`, an
    /// `¨`'s body, …), named after the function it is in and the line it
    /// comes from (`_mimic_app__main__scale$lambda3.12`): profiles, crashes
    /// and debuggers then say whose code it is (`main::scale::lambda@12`).
    fn name_made_fn(&self, fv: FunctionValue<'ctx>, outer: Option<FunctionValue<'ctx>>) {
        if !self.names_made_fns() {
            return;
        }
        let name = fv.get_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix("_mimic_") else { return };
        let Some((kind, n)) = ["simd_lambda_", "lambda_", "each_", "into_", "chain_"].iter().find_map(|k| rest.strip_prefix(k).map(|n| (k.trim_end_matches('_'), n))) else { return };
        // (the counter, and what follows it: `_mimic_lambda_3$box`)
        let digits = n.bytes().take_while(u8::is_ascii_digit).count();
        let (n, rest) = n.split_at(digits);
        if n.is_empty() || !(rest.is_empty() || rest.starts_with('$')) {
            return;
        }
        let Some(fid) = self.cur_fid else { return };
        let line = self.vo_at.get().line;
        let owner = match outer {
            // (a lambda in a lambda: after the one it is in)
            Some(f) if f != fv => f.get_name().to_string_lossy().into_owned(),
            _ => self.p.fns[fid].symbol.clone(),
        };
        let owner = if owner.starts_with("_mimic_") { owner } else { self.p.fns[fid].symbol.clone() };
        let kind = if kind == "simd_lambda" { "lambda" } else { kind };
        let at = if line > 0 { format!(".{line}") } else { String::new() };
        fv.as_global_value().set_name(&format!("{owner}${kind}{n}{at}{rest}"));
    }

    fn in_new_fn<T>(&mut self, fv: FunctionValue<'ctx>, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let saved_bb = self.b.get_insert_block();
        let saved_fn = self.cur_fn.replace(fv);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_native = std::mem::replace(&mut self.native_frame, false);
        let saved_depth = self.cur_depth.take();
        let saved_lazy = self.lazy_deep.take();
        let saved_ret = self.cur_ret;
        let saved_what = std::mem::take(&mut self.ret_what);
        let saved_floats = std::mem::replace(&mut self.ret_floats, false);
        let saved_futures = std::mem::take(&mut self.futures);
        let saved_kind = std::mem::replace(&mut self.cur_kind, Kind::Plain);
        let saved_takes = std::mem::take(&mut self.take_fields);
        // (a function made inside one returning parts returns its own way)
        let saved_parts = (std::mem::replace(&mut self.parts_mode, false), std::mem::replace(&mut self.tail_ctx, false), self.want_parts_site.take());
        let saved_dbg = self.dbg_save();
        self.name_made_fn(fv, saved_fn);
        let entry = self.ctx.append_basic_block(fv, "entry");
        self.b.position_at_end(entry);
        // (made by the compiler: described in the file and at the line of
        // the code it was made for)
        let line = saved_dbg.as_ref().and_then(|(_, l)| l.map(|l| l.get_line())).unwrap_or(0);
        let name = fv.get_name().to_string_lossy().into_owned();
        self.dbg_enter(fv, &name, None, line, true);
        let r = f(self);
        (self.parts_mode, self.tail_ctx, self.want_parts_site) = saved_parts;
        self.dbg_restore(saved_dbg);
        self.cur_fn = saved_fn;
        self.scopes = saved_scopes;
        self.native_frame = saved_native;
        self.cur_depth = saved_depth;
        self.lazy_deep = saved_lazy;
        self.cur_ret = saved_ret;
        self.ret_what = saved_what;
        self.ret_floats = saved_floats;
        self.futures = saved_futures;
        self.cur_kind = saved_kind;
        self.take_fields = saved_takes;
        if let Some(bb) = saved_bb {
            self.b.position_at_end(bb);
        }
        r
    }

    /// `ptr thunk(ptr…)`: unbox arguments (checked), call the typed function, box the result.
    fn thunk(&mut self, k: &Key, kind: Kind) -> R<FunctionValue<'ctx>> {
        self.thunk_with(k, kind, false)
    }

    /// `owning`: the arguments for parameters the function consumes are
    /// handed over by the caller (mim_each_own), else they are lent.
    fn thunk_with(&mut self, k: &Key, kind: Kind, owning: bool) -> R<FunctionValue<'ctx>> {
        if let Some(f) = (if owning { &self.own_thunks } else { &self.thunks }).get(&(k.clone(), kind)) {
            return Ok(*f);
        }
        let target = self.request(k, kind)?;
        let spec = self.spec(k)?;
        let n = spec.params.len();
        let name = format!("{}$box{}", target.get_name().to_str().unwrap(), if owning { "_own" } else { "" });
        let ps: Vec<BasicMetadataTypeEnum> = (0..n).map(|_| self.ptr.into()).collect();
        let f = self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::Internal));
        if owning {
            self.own_thunks.insert((k.clone(), kind), f);
        } else {
            self.thunks.insert((k.clone(), kind), f);
        }
        let consumed = self.consumed(k);
        let path = self.p.fn_path(k.0).join("::");
        let pnames: Vec<String> = match &self.p.fns[k.0].kind {
            FnKind::User(d) => d.params.iter().map(|p| p.name.clone()).collect(),
            _ => vec![],
        };
        self.in_new_fn(f, |cg| {
            let mut args = Vec::new();
            for (i, pname) in pnames.iter().enumerate().take(n) {
                let p = f.get_nth_param(i as u32).unwrap().into_pointer_value();
                let v = cg.as_ty(V::P(p, false), spec.params[i], &format!("argument `{pname}` of `{path}`"))?;
                // a consumed parameter: handed over (owning), else a new reference
                let v = if consumed.get(i).copied().unwrap_or(false) && !owning { cg.hand_over(v)? } else { v };
                args.push(cg.basic(v).into());
            }
            if kind.has_depth() {
                args.push(cg.ctx.i32_type().const_zero().into()); // a fresh native stack
            }
            let r = cg.b.build_call(target, &args, "").s()?.try_as_basic_value().basic().unwrap();
            let v = cg.val_of(r, spec.ret, true);
            let b = cg.boxed(v)?;
            let bv = cg.basic(b);
            cg.b.build_return(Some(&bv)).s()?;
            Ok(())
        })?;
        Ok(f)
    }

    /// A boxed entry for the version `k` of a function whose parameters
    /// are all declared (`declared_key`): each argument, of any kind,
    /// converted to its declared type as a call from dynamic code does
    /// (a list of another kind copied and released after the call, a
    /// wrong value an error naming the argument), then the call.
    fn declared_thunk(&mut self, k: &Key, kind: Kind) -> R<FunctionValue<'ctx>> {
        if let Some(f) = self.thunks.get(&(k.clone(), kind)) {
            return Ok(*f);
        }
        let target = self.request(k, kind)?;
        let spec = self.spec(k)?;
        let n = spec.params.len();
        let name = format!("{}$decl", target.get_name().to_str().unwrap());
        let ps: Vec<BasicMetadataTypeEnum> = (0..n).map(|_| self.ptr.into()).collect();
        let f = self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::Internal));
        self.thunks.insert((k.clone(), kind), f);
        let consumed = self.consumed(k);
        let path = self.p.fn_path(k.0).join("::");
        let pnames: Vec<String> = match &self.p.fns[k.0].kind {
            FnKind::User(d) => d.params.iter().map(|p| p.name.clone()).collect(),
            _ => vec![],
        };
        self.in_new_fn(f, |cg| {
            let mut args = Vec::new();
            let mut copies = Vec::new();
            for (i, pname) in pnames.iter().enumerate().take(n) {
                let p = f.get_nth_param(i as u32).unwrap().into_pointer_value();
                let what = format!("argument `{pname}` of `{path}`");
                let v = if consumed.get(i).copied().unwrap_or(false) {
                    let v = cg.convert_slot(V::P(p, false), Ty::Dyn, spec.params[i], &what)?;
                    cg.hand_over(v)?
                } else {
                    let (v, copy) = cg.convert_arg(V::P(p, false), spec.params[i], &what)?;
                    copies.extend(copy);
                    v
                };
                args.push(cg.basic(v).into());
            }
            if kind.has_depth() {
                args.push(cg.ctx.i32_type().const_zero().into()); // a fresh native stack
            }
            let r = cg.b.build_call(target, &args, "").s()?.try_as_basic_value().basic().unwrap();
            for (p, copied) in copies {
                let free = cg.ctx.append_basic_block(f, "conv_free");
                let after = cg.ctx.append_basic_block(f, "conv_after");
                cg.b.build_conditional_branch(copied, free, after).s()?;
                cg.b.position_at_end(free);
                cg.release(p)?;
                cg.b.build_unconditional_branch(after).s()?;
                cg.b.position_at_end(after);
            }
            let v = cg.val_of(r, spec.ret, true);
            let b = cg.boxed(v)?;
            let bv = cg.basic(b);
            cg.b.build_return(Some(&bv)).s()?;
            Ok(())
        })?;
        Ok(f)
    }

    /// The native-table entry of a net definition without a dynamic version:
    /// each typed version (but the last) whose parameters' kinds a test can
    /// tell (numbers, truth values, text, lists of numbers, truth values or
    /// bytes) is called when the arguments are of those kinds; the last is
    /// called with its arguments converted ([`Self::declared_thunk`]), which
    /// stops the program naming the argument if one cannot be.
    fn typed_dispatch(&mut self, fid: usize, kind: Kind) -> R<FunctionValue<'ctx>> {
        let n = self.p.fns[fid].arity();
        let mut typed: Vec<Key> = self.specs.keys().filter(|k| k.0 == fid && !k.1.contains(&Ty::Dyn)).cloned().collect();
        typed.sort_by_key(|k| ty_suffix(&k.1));
        let last = typed.pop().ok_or("internal compiler error: a net definition no typed code calls")?;
        // (a number or truth value: the runtime's test, as `dispatch_thunk`'s;
        // a list: its element kind and rank 1 exactly, as `convert_arg` reads
        // them, negative codes here)
        let code = |t: &Ty| match t {
            Ty::Arr(El::I64, 0) => Some(-1),
            Ty::Arr(El::F64, 0) => Some(-2),
            Ty::Arr(El::Bool, 0) => Some(-3),
            Ty::Arr(El::U8, 0) => Some(-9),
            Ty::I64 | Ty::F64 | Ty::Bool => Some(type_code(*t)),
            _ => None,
        };
        let tested: Vec<(Key, Vec<i32>)> = typed.into_iter().filter_map(|k| Some((k.clone(), k.1.iter().map(code).collect::<Option<Vec<i32>>>()?))).collect();
        let fallback = self.declared_thunk(&last, kind)?;
        if tested.is_empty() {
            return Ok(fallback);
        }
        let mut thunks = Vec::new();
        for (k, _) in &tested {
            thunks.push(self.thunk(k, kind)?);
        }
        let name = format!("{}$typed", self.p.fns[fid].symbol);
        let ps: Vec<BasicMetadataTypeEnum> = (0..n).map(|_| self.ptr.into()).collect();
        let f = self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::Internal));
        self.in_new_fn(f, |cg| {
            let args: Vec<BasicMetadataValueEnum> = (0..n).map(|i| f.get_nth_param(i as u32).unwrap().into()).collect();
            for ((_, codes), t) in tested.iter().zip(&thunks) {
                let mut ok = cg.ctx.bool_type().const_int(1, false);
                for (i, c) in codes.iter().enumerate() {
                    let p = f.get_nth_param(i as u32).unwrap();
                    let b = if *c > 0 {
                        let r = cg.call_rt("mim_is_type", &[p.into(), cg.i32c(*c)])?.unwrap().into_int_value();
                        cg.b.build_int_compare(IntPredicate::NE, r, cg.ctx.i32_type().const_zero(), "").s()?
                    } else {
                        cg.list_kind_is(p.into_pointer_value(), (-c - 1) as u64, f)?
                    };
                    ok = cg.b.build_and(ok, b, "").s()?;
                }
                let yes = cg.ctx.append_basic_block(f, "typed");
                let no = cg.ctx.append_basic_block(f, "next");
                cg.b.build_conditional_branch(ok, yes, no).s()?;
                cg.b.position_at_end(yes);
                let r = cg.b.build_call(*t, &args, "").s()?.try_as_basic_value().basic().unwrap();
                cg.b.build_return(Some(&r)).s()?;
                cg.b.position_at_end(no);
            }
            let r = cg.b.build_call(fallback, &args, "").s()?.try_as_basic_value().basic().unwrap();
            cg.b.build_return(Some(&r)).s()?;
            Ok(())
        })?;
        Ok(f)
    }

    /// Whether `p` (a value of any type, not null-checked by the caller) is
    /// a list of rank 1 whose elements are of kind `dt`: its kind and rank
    /// read as one word, as [`Self::convert_arg`] reads them.
    fn list_kind_is(&mut self, p: PointerValue<'ctx>, dt: u64, f: FunctionValue<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let pre = self.b.get_insert_block().unwrap();
        let check = self.ctx.append_basic_block(f, "kind_check");
        let done = self.ctx.append_basic_block(f, "kind_done");
        let null = self.b.build_is_null(p, "").s()?;
        self.b.build_conditional_branch(null, done, check).s()?;
        self.b.position_at_end(check);
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let kind_p = self.b.build_struct_gep(hdr, p, 1, "").s()?;
        let kind = self.b.build_load(i64t, kind_p, "kind").s()?.into_int_value();
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want = if little { (1u64 << 32) | dt } else { (dt << 32) | 1 };
        let ok = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
        let check_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ctx.bool_type(), "is_list").s()?;
        phi.add_incoming(&[(&self.ctx.bool_type().const_zero(), pre), (&ok, check_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    /// The native-table entry for a net definition: dispatch to the typed
    /// specialisation when the run-time arguments fit it, else the dynamic one.
    fn dispatch_thunk(&mut self, fid: usize) -> R<FunctionValue<'ctx>> {
        let n = self.p.fns[fid].arity();
        let dyn_key: Key = (fid, vec![Ty::Dyn; n]);
        let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
        // every parameter declared: no dynamic version, the declared one
        // called with the arguments converted (as a call of unknown types)
        if let Some(dk) = declared_key(self.p, fid)
            && self.specs.contains_key(&dk)
        {
            return self.declared_thunk(&dk, kind);
        }
        // no dynamic version (no dynamic code calls it): the versions typed
        // code made, the first whose kinds the arguments have, else the
        // last with its arguments converted
        if !self.specs.contains_key(&dyn_key) {
            return self.typed_dispatch(fid, kind);
        }
        // the preferred typed specialisation: all-unboxed parameters, deterministic choice
        let mut typed: Vec<&Key> = self.specs.keys().filter(|k| k.0 == fid && !k.1.is_empty() && k.1.iter().all(|t| t.is_unboxed())).collect();
        typed.sort_by_key(|k| ty_suffix(&k.1));
        let Some(tk) = typed.first().map(|k| (*k).clone()) else { return self.thunk(&dyn_key, kind) };
        let typed_thunk = self.thunk(&tk, kind)?;
        let dyn_thunk = self.thunk(&dyn_key, kind)?;
        let name = format!("{}$dispatch", self.p.fns[fid].symbol);
        let ps: Vec<BasicMetadataTypeEnum> = (0..n).map(|_| self.ptr.into()).collect();
        let f = self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::Internal));
        let tys = tk.1.clone();
        self.in_new_fn(f, |cg| {
            let mut ok = cg.ctx.bool_type().const_int(1, false);
            for (i, t) in tys.iter().enumerate() {
                let p = f.get_nth_param(i as u32).unwrap();
                let r = cg.call_rt("mim_is_type", &[p.into(), cg.i32c(type_code(*t))])?.unwrap().into_int_value();
                let b = cg.b.build_int_compare(IntPredicate::NE, r, cg.ctx.i32_type().const_zero(), "").s()?;
                ok = cg.b.build_and(ok, b, "").s()?;
            }
            let yes = cg.ctx.append_basic_block(f, "typed");
            let no = cg.ctx.append_basic_block(f, "dyn");
            cg.b.build_conditional_branch(ok, yes, no).s()?;
            let args: Vec<BasicMetadataValueEnum> = (0..n).map(|i| f.get_nth_param(i as u32).unwrap().into()).collect();
            for (bb, t) in [(yes, typed_thunk), (no, dyn_thunk)] {
                cg.b.position_at_end(bb);
                let r = cg.b.build_call(t, &args, "").s()?.try_as_basic_value().basic().unwrap();
                cg.b.build_return(Some(&r)).s()?;
            }
            Ok(())
        })?;
        Ok(f)
    }

    /// `extern "C" fn name(…)`: a C-ABI function named `name` that starts the
    /// runtime if needed, converts its C arguments to Mimic values, runs the
    /// Mimic function and converts the result back.
    fn export_c(&mut self, fid: usize) -> R<()> {
        let FnKind::User(d) = &self.p.fns[fid].kind else { return Ok(()) };
        let d = d.clone();
        let n = d.params.len();
        let k: Key = (fid, vec![Ty::Dyn; n]);
        let kind = self.kind_for(fid);
        let inner = self.thunk(&k, kind)?;
        let ctys: Vec<Type> = d.params.iter().map(|p| p.ty.clone().unwrap()).collect();
        let ps: Vec<BasicMetadataTypeEnum> = ctys.iter().map(|t| self.ctype(t).into()).collect();
        let fty = match &d.ret {
            Some(t) => self.ctype(t).fn_type(&ps, false),
            None => self.ctx.void_type().fn_type(&ps, false),
        };
        if self.module.get_function(&d.name).is_some() {
            return Err(format!("`{}` is exported to C, but a C function of that name is also declared", d.name));
        }
        let f = self.module.add_function(&d.name, fty, Some(Linkage::External));
        self.in_new_fn(f, |cg| {
            cg.call_rt("mim_rt_ensure", &[])?;
            let mut boxes = Vec::new();
            for (i, t) in ctys.iter().enumerate() {
                let v = cg.c_to_mimic(f.get_nth_param(i as u32).unwrap(), t)?;
                boxes.push(cg.boxed(v)?);
            }
            let args: Vec<BasicMetadataValueEnum> = boxes.iter().map(|b| cg.basic(*b).into()).collect();
            let r = cg.b.build_call(inner, &args, "").s()?.try_as_basic_value().basic().unwrap();
            let rv = V::P(r.into_pointer_value(), true);
            let out = match &d.ret {
                // a string for C: a copy the caller frees, not memory Mimic owns
                Some(Type::Named(n, _)) if n == "cstr" => Some(cg.call_rt("mim_cstr_dup", &[r.into()])?.unwrap()),
                Some(t) => Some(match cg.mimic_to_c(rv, t)? {
                    BasicMetadataValueEnum::IntValue(i) => i.into(),
                    BasicMetadataValueEnum::FloatValue(x) => x.into(),
                    BasicMetadataValueEnum::PointerValue(x) => x.into(),
                    _ => return Err("unsupported C return type".into()),
                }),
                None => None,
            };
            for b in boxes {
                cg.drop_tmp(b)?;
            }
            cg.drop_tmp(rv)?;
            match out {
                Some(v) => cg.b.build_return(Some(&v)).s()?,
                None => cg.b.build_return(None).s()?,
            };
            Ok(())
        })
    }

    /// A library export: the boxed ABI under the function's public symbol.
    fn export(&mut self, fid: usize) -> R<()> {
        let n = self.p.fns[fid].arity();
        let k: Key = (fid, vec![Ty::Dyn; n]);
        let kind = self.kind_for(fid);
        let inner = self.thunk(&k, kind)?;
        let ps: Vec<BasicMetadataTypeEnum> = (0..n).map(|_| self.ptr.into()).collect();
        let f = self.module.add_function(&self.p.fns[fid].symbol, self.ptr.fn_type(&ps, false), Some(Linkage::External));
        self.in_new_fn(f, |cg| {
            let args: Vec<BasicMetadataValueEnum> = (0..n).map(|i| f.get_nth_param(i as u32).unwrap().into()).collect();
            let r = cg.b.build_call(inner, &args, "").s()?.try_as_basic_value().basic().unwrap();
            cg.b.build_return(Some(&r)).s()?;
            Ok(())
        })
    }

    // ---- interaction-net book --------------------------------------------

    fn emit_book(&mut self) -> R<()> {
        let Some(ensure) = self.net_ensure else { return Ok(()) };
        let enc = mimic_net::encode(&self.plan.book).map_err(|e| format!("internal compiler error: {e}"))?;
        let i64t = self.ctx.i64_type();
        let global = |m: &Module<'ctx>, name: &str, data: &[u64]| {
            let vals: Vec<_> = data.iter().map(|w| i64t.const_int(*w, false)).collect();
            let arr = i64t.const_array(&vals);
            let g = m.add_global(arr.get_type(), None, name);
            g.set_linkage(Linkage::Internal);
            g.set_constant(true);
            g.set_initializer(&arr);
            self.gaddr(g)
        };
        let words = global(&self.module, "mimic_net_words", &enc.words);
        let offsets = global(&self.module, "mimic_net_offsets", &enc.offsets);
        // def index → native function (boxed ABI) and arity, for native fallback
        let ndefs = enc.offsets.len();
        let mut fptrs = vec![self.ptr.const_null(); ndefs];
        let mut arity = vec![0u64; ndefs];
        let mut defs: Vec<(usize, u32)> = self.plan.def_index.iter().map(|(f, d)| (*f, *d)).collect();
        defs.sort();
        for (fid, def) in defs {
            let n = self.p.fns[fid].arity();
            // (none for a function no typed code calls: only the dynamic
            // way would reach it, and the net then reduces it itself)
            let typed_use = self.specs.keys().any(|k| k.0 == fid && !k.1.contains(&Ty::Dyn));
            if n <= 6 && typed_use {
                let f = self.dispatch_thunk(fid)?;
                fptrs[def as usize] = self.fn_addr(f);
                arity[def as usize] = n as u64;
            }
        }
        let ftab = self.ptr.const_array(&fptrs);
        let gf = self.module.add_global(ftab.get_type(), None, "mimic_net_natives");
        gf.set_linkage(Linkage::Internal);
        gf.set_constant(true);
        gf.set_initializer(&ftab);
        let i8t = self.ctx.i8_type();
        let atab = i8t.const_array(&arity.iter().map(|a| i8t.const_int(*a, false)).collect::<Vec<_>>());
        let ga = self.module.add_global(atab.get_type(), None, "mimic_net_arity");
        ga.set_linkage(Linkage::Internal);
        ga.set_constant(true);
        ga.set_initializer(&atab);
        let msgs_src = self.plan.check_msgs.clone();
        self.in_new_fn(ensure, |cg| {
            let msgs: Vec<PointerValue> = msgs_src.iter().map(|m| cg.cstring(m)).collect::<R<_>>()?;
            let mtab = cg.ptr.const_array(&if msgs.is_empty() { vec![cg.ptr.const_null()] } else { msgs });
            let gm = cg.module.add_global(mtab.get_type(), None, "mimic_net_check_msgs");
            gm.set_linkage(Linkage::Internal);
            gm.set_constant(true);
            gm.set_initializer(&mtab);
            let n = cg.i32c(ndefs as i32);
            cg.call_rt(
                "mim_net_book_once",
                &[words.into(), offsets.into(), n, cg.gaddr(gf).into(), cg.gaddr(ga).into(), cg.gaddr(gm).into()],
            )?;
            cg.b.build_return(None).s()?;
            Ok(())
        })
    }

    fn emit_main(&mut self, entry: FunctionValue<'ctx>, leak_check: bool) -> R<()> {
        let i32t = self.ctx.i32_type();
        let ty = i32t.fn_type(&[i32t.into(), self.ptr.into()], false);
        // WebAssembly's C ABI names a `main(argc, argv)` `__main_argc_argv`
        // (Clang renames it; the WASI start code calls that name)
        let wasm = self.module.get_triple().as_str().to_string_lossy().starts_with("wasm");
        let main = self.module.add_function(if wasm { "__main_argc_argv" } else { "main" }, ty, None);
        let bb = self.ctx.append_basic_block(main, "entry");
        self.b.position_at_end(bb);
        self.dbg_leave();
        let argc = main.get_nth_param(0).unwrap();
        let argv = main.get_nth_param(1).unwrap();
        self.call_rt("mim_rt_init", &[argc.into(), argv.into()])?;
        self.debug_pad(main)?;
        let r = self.b.build_call(entry, &[], "").s()?.try_as_basic_value().basic().unwrap();
        if r.is_pointer_value() {
            self.call_rt("mim_release", &[r.into()])?;
        }
        let code = self.call_rt("mim_rt_shutdown", &[self.i32c(leak_check as i32)])?.unwrap();
        self.b.build_return(Some(&code)).s()?;
        Ok(())
    }

    /// MIMIC_DEBUG_PAD=N: N turns of an empty loop the optimizer must keep
    /// (an `asm sideeffect` in it) before the program starts, a known
    /// amount of extra work on purpose: the speed gate's self-check shows a
    /// 1% rise in instructions fails it (bench/run.py --inject-pad).
    fn debug_pad(&mut self, f: FunctionValue<'ctx>) -> R<()> {
        let Some(n) = std::env::var("MIMIC_DEBUG_PAD").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0) else {
            return Ok(());
        };
        let i64t = self.ctx.i64_type();
        let pre = self.b.get_insert_block().unwrap();
        let body = self.ctx.append_basic_block(f, "pad");
        let done = self.ctx.append_basic_block(f, "pad.done");
        self.b.build_unconditional_branch(body).s()?;
        self.b.position_at_end(body);
        let i = self.b.build_phi(i64t, "pad.i").s()?;
        let void_fn = self.ctx.void_type().fn_type(&[], false);
        let asm = self.ctx.create_inline_asm(void_fn, String::new(), String::new(), true, false, None, false);
        self.b.build_indirect_call(void_fn, asm, &[], "").s()?;
        let next = self.b.build_int_add(i.as_basic_value().into_int_value(), i64t.const_int(1, false), "pad.next").s()?;
        let more = self.b.build_int_compare(inkwell::IntPredicate::ULT, next, i64t.const_int(n, false), "pad.more").s()?;
        i.add_incoming(&[(&i64t.const_zero(), pre), (&next, body)]);
        self.b.build_conditional_branch(more, body, done).s()?;
        self.b.position_at_end(done);
        Ok(())
    }

    /// `main` of a test build: the runtime's mim_test_main with every test's
    /// name and function (it lists them, runs one, or runs all).
    fn emit_test_main(&mut self, tests: &[(String, FunctionValue<'ctx>)], leak_check: bool) -> R<()> {
        let i32t = self.ctx.i32_type();
        let ty = i32t.fn_type(&[i32t.into(), self.ptr.into()], false);
        let wasm = self.module.get_triple().as_str().to_string_lossy().starts_with("wasm");
        let main = self.module.add_function(if wasm { "__main_argc_argv" } else { "main" }, ty, None);
        let bb = self.ctx.append_basic_block(main, "entry");
        self.b.position_at_end(bb);
        self.dbg_leave();
        self.call_rt("mim_rt_init", &[main.get_nth_param(0).unwrap().into(), main.get_nth_param(1).unwrap().into()])?;
        let n = tests.len().max(1) as u32;
        let names: Vec<PointerValue> = tests.iter().map(|(t, _)| self.global_cstr(t)).collect();
        let fns: Vec<PointerValue> = tests.iter().map(|(_, f)| self.fn_addr(*f)).collect();
        let arr = |cg: &Self, vals: Vec<PointerValue<'ctx>>, name: &str| {
            let vals = if vals.is_empty() { vec![cg.ptr.const_null()] } else { vals };
            let a = cg.ptr.const_array(&vals);
            let g = cg.module.add_global(cg.ptr.array_type(n), None, name);
            g.set_initializer(&a);
            g.set_constant(true);
            g.set_linkage(Linkage::Private);
            cg.gaddr(g)
        };
        let (np, fp) = (arr(self, names, "test_names"), arr(self, fns, "test_fns"));
        let f = self.module.get_function("mim_test_main").unwrap_or_else(|| {
            let t = i32t.fn_type(&[i32t.into(), self.ptr.into(), self.ptr.into(), i32t.into()], false);
            self.module.add_function("mim_test_main", t, Some(Linkage::External))
        });
        let code = self.b.build_call(f, &[i32t.const_int(tests.len() as u64, false).into(), np.into(), fp.into(), self.i32c(leak_check as i32)], "").s()?;
        let code = code.try_as_basic_value().basic().unwrap();
        self.b.build_return(Some(&code)).s()?;
        Ok(())
    }

    // ---- FFI ------------------------------------------------------------

    fn extern_fn(&self, decl: &ExternFn) -> FunctionValue<'ctx> {
        if decl.link_name.is_none()
            && let Some(f) = self.module.get_function(&decl.name)
        {
            return f;
        }
        let params: Vec<BasicMetadataTypeEnum> = decl.params.iter().map(|(_, t)| self.ctype(t).into()).collect();
        let ty = match &decl.ret {
            Some(t) => self.ctype(t).fn_type(&params, decl.variadic),
            None => self.ctx.void_type().fn_type(&params, decl.variadic),
        };
        let symbol = decl.link_name.as_deref().unwrap_or(&decl.name);
        if let Some(f) = self.module.get_function(symbol) {
            return f;
        }
        self.module.add_function(symbol, ty, Some(Linkage::External))
    }

    fn ctype(&self, t: &Type) -> BasicTypeEnum<'ctx> {
        match t {
            Type::Named(n, _) => match n.as_str() {
                "i8" | "u8" | "c_char" => self.ctx.i8_type().into(),
                "i16" | "u16" => self.ctx.i16_type().into(),
                "i32" | "u32" => self.ctx.i32_type().into(),
                "f32" => self.ctx.f32_type().into(),
                "f64" => self.ctx.f64_type().into(),
                "bool" => self.ctx.bool_type().into(),
                "cstr" | "cptr" | "fnref" => self.ptr.into(),
                "isize" | "usize" => self.size.into(),
                _ => self.ctx.i64_type().into(),
            },
            Type::Ptr(..) | Type::Array(..) | Type::Sized(..) | Type::Shaped(..) | Type::Fn(..) | Type::App(..) | Type::Map(..) | Type::Tuple(..) => self.ptr.into(),
        }
    }

    /// Mimic value → C argument (unboxed values go straight through).
    fn mimic_to_c(&self, v: V<'ctx>, t: &Type) -> R<BasicMetadataValueEnum<'ctx>> {
        Ok(match t {
            Type::Named(n, _) if n == "f64" || n == "f32" => {
                let f = self.to_f64(v)?;
                if n == "f32" { self.b.build_float_trunc(f, self.ctx.f32_type(), "").s()?.into() } else { f.into() }
            }
            Type::Named(n, _) if n == "bool" => self.truth(v)?.into(),
            Type::Named(n, _) if n == "cstr" => {
                let V::P(p, _) = v else { return Err("FFI: cstr expects a string".into()) };
                self.call_rt("mim_cstr", &[p.into()])?.unwrap().into()
            }
            // a Mimic function for a C callback: the generated wrapper gets the value itself
            Type::Named(n, _) if n == "fnref" => {
                let b = self.boxed(v)?;
                self.basic(b).into()
            }
            // an opaque C pointer travels through Mimic as its address (an integer)
            Type::Named(n, _) if n == "cptr" => {
                let i = self.to_i64(v)?;
                self.b.build_int_to_ptr(i, self.ptr, "").s()?.into()
            }
            Type::Ptr(..) => {
                let V::P(p, _) = v else { return Err("FFI: ptr[T] expects an array".into()) };
                self.call_rt("mim_dataptr", &[p.into()])?.unwrap().into()
            }
            _ => {
                let i = self.to_i64(v)?;
                let it = self.ctype(t).into_int_type();
                if it.get_bit_width() < 64 { self.b.build_int_truncate(i, it, "").s()?.into() } else { i.into() }
            }
        })
    }

    /// C return value → Mimic value.
    fn c_to_mimic(&self, r: BasicValueEnum<'ctx>, t: &Type) -> R<V<'ctx>> {
        Ok(match t {
            Type::Named(n, _) if n == "f64" => V::F(r.into_float_value()),
            Type::Named(n, _) if n == "f32" => V::F(self.b.build_float_ext(r.into_float_value(), self.ctx.f64_type(), "").s()?),
            Type::Named(n, _) if n == "bool" => V::B(r.into_int_value()),
            Type::Named(n, _) if n == "cstr" => self.call_rt_ptr("mim_from_cstr", &[r.into()])?,
            Type::Named(n, _) if n == "cptr" => V::I(self.b.build_ptr_to_int(r.into_pointer_value(), self.ctx.i64_type(), "").s()?),
            // C's sized whole numbers (uint16_t, …): of that type, as they are
            Type::Named(n, _) if matches!(n.as_str(), "i8" | "i16" | "u8" | "u16" | "u32" | "u64") => {
                let k = types::Ik::of_name(n).ok_or("internal compiler error: a C type")?;
                V::N(r.into_int_value(), k)
            }
            Type::Named(n, _) => {
                let i = r.into_int_value();
                V::I(if i.get_type().get_bit_width() < 64 {
                    if n.starts_with('u') {
                        self.b.build_int_z_extend(i, self.ctx.i64_type(), "").s()?
                    } else {
                        self.b.build_int_s_extend(i, self.ctx.i64_type(), "").s()?
                    }
                } else {
                    i
                })
            }
            _ => return Err("unsupported FFI return type".into()),
        })
    }

    // ---- statements & blocks --------------------------------------------

    fn ty_of(&self, e: &Expr) -> Ty {
        self.cur_spec.as_ref().and_then(|s| s.exprs.get(&id(e)).copied()).unwrap_or(Ty::Dyn)
    }

    fn lookup(&self, name: &str) -> Option<&Local<'ctx>> {
        self.scopes.iter().rev().flat_map(|s| s.iter().rev()).find(|l| l.name == name)
    }

    fn dead_block(&self) {
        let bb = self.ctx.append_basic_block(self.cur_fn.unwrap(), "dead");
        self.b.position_at_end(bb);
    }

    fn release_scope(&self, scope: &[Local<'ctx>]) -> R<()> {
        for l in scope.iter().rev() {
            if l.owned {
                let cur = self.b.build_load(self.ptr, l.slot, "").s()?;
                if l.moves {
                    // (inline: a value that moved away left a null, which
                    // LLVM sees and drops the release entirely)
                    self.release(cur.into_pointer_value())?;
                } else if !self.tail_calls.is_empty() {
                    // (a function that calls itself last: checked for the
                    // null an early release left, see release_out)
                    self.release_typed(cur.into_pointer_value(), l.ty)?;
                } else {
                    self.call_rt("mim_release", &[cur.into()])?;
                }
            }
        }
        Ok(())
    }

    /// `let name = value`, read once after it, on the right of an `and` /
    /// `or` (reached through operators, calls, primitives and indexing only:
    /// nothing that binds names on the way), with only pure `let`s between:
    /// computed there instead, when that side is. The value is pure, and
    /// nothing after it binds a name it reads, so it means the same there;
    /// not computed when not needed, the "lazy `let`" of design.md.
    fn sink_candidate(&self, name: &str, value: &Expr, rest: &[Stmt], tail: Option<&Expr>) -> bool {
        let Some(tail) = tail else { return false };
        if self.lookup(name).is_some() || self.p.lookup(self.cur_mod, &[name.to_string()]).is_some() {
            return false;
        }
        let mut reads: Vec<String> = Vec::new();
        value.walk(&mut |x| {
            if let ExprKind::Path(p) = &x.kind
                && p.len() == 1
            {
                reads.push(p[0].clone());
            }
        });
        let mut uses = 0;
        let mut site = None;
        let mut look = |e: &Expr| {
            e.walk(&mut |x| uses += matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == name) as usize);
            site = site.or_else(|| cond_use(e, name, false));
        };
        for s in rest {
            let Stmt::Let { name: n, value: v, .. } = s else { return false };
            if n == name || reads.contains(n) || !self.purity.expr_is_pure(self.p, self.cur_mod, self.cur_fid, v) {
                return false;
            }
            look(v);
        }
        look(tail);
        uses == 1 && site == Some(true) && self.purity.expr_is_pure(self.p, self.cur_mod, self.cur_fid, value)
    }

    fn block(&mut self, b: &Block) -> R<V<'ctx>> {
        // (the tail of a function returning parts: returned from here)
        let tail_here = std::mem::take(&mut self.tail_ctx);
        self.scopes.push(Vec::new());
        // texts only looked into, kept as views (view.rs)
        self.view_lets(b);
        // the end of `main`: the process exits next (see Cg::exit_fid)
        let at_exit = self.body_exit == Some(self.scopes.len());
        let lazy_mark = self.lazies.len();
        let sunk_mark = self.sunk.len();
        // implicit futures started in this block and not awaited yet
        let mut pending: Vec<Pending<'ctx>> = Vec::new();
        self.futures.push(Vec::new());
        for (i, s) in b.stmts.iter().enumerate() {
            if !pending.is_empty() {
                if self.purity.stmt_may_overlap(self.p, self.cur_mod, self.cur_fid, s) {
                    self.await_used(&mut pending, &stmt_names(s))?;
                } else {
                    let names: Vec<&str> = pending.iter().map(|p| p.name.as_str()).collect();
                    self.note(stmt_span(s), "waits", format!("waits here for the tasks still running ({}): this changes what they might read (files, the environment, programs) or leaves early", names.join(", ")));
                    self.await_all(&mut pending)?; // an ordered effect, or leaving the block
                }
            }
            // `let a = f(…)` `let b = f(…)`: independent calls in parallel
            if pending.is_empty() {
                self.fork_lets(&b.stmts[i..])?;
            }
            // `let cs = chars(s)`: the text itself where it is ASCII (chars.rs)
            if let Stmt::Let { name, mutable: false, value, .. } = s
                && self.dual_lets.contains(&id(value))
                && self.dual.is_none()
            {
                self.dual_bind(name, value)?;
                continue;
            }
            // `let x = f(…)` with only overlapping effects: start it, await at first use
            if let Stmt::Let { name, mutable: false, value, .. } = s
                && let Some(p) = self.start_future(s, name, value)?
            {
                pending.push(p);
                continue;
            }
            // an array `let` used only inside other array expressions is fused
            // into those uses rather than materialised
            // (not a list of bytes, `[u8]` from the byte-list facts, made
            // where it is bound: the fused loops write numbers of eight bytes)
            if let Stmt::Let { name, mutable: false, ty: None, value, .. } = s
                && !matches!(self.cur_spec.as_ref().and_then(|sp| sp.lets.get(&id(s)).copied()), Some(Ty::Arr(El::U8, _)))
                && self.lazy_candidate(name, value, &b.stmts[i + 1..], b.tail.as_deref())
            {
                self.lazies.push((name.clone(), value as *const Expr));
                continue;
            }
            // a pure `let` read once, on the right of an `and` / `or`: computed
            // there, only when that side is (`all(rows ¨ ok) and all(columns ¨
            // ok)` builds no columns once a row fails)
            if let Stmt::Let { name, mutable: false, ty: None, value, .. } = s
                && self.sink_candidate(name, value, &b.stmts[i + 1..], b.tail.as_deref())
            {
                self.sunk.push((name.clone(), value as *const Expr));
                continue;
            }
            *self.futures.last_mut().unwrap() = pending.clone(); // for `return`s inside
            self.let_moves = false;
            if let Stmt::Let { name, mutable: false, .. } = s
                && let Some(site) = self.let_move_site(name, &b.stmts[i + 1..], b.tail.as_deref())
            {
                self.let_moves = true;
                self.move_at.insert(site);
            }
            // `let mut v`: it moves at its one read after its last change
            // (`fill(n - 1, y, c)` after `c[bin] = c[bin] + 1`), when every
            // change is a statement of this block (none further in)
            if let Stmt::Let { name, mutable: true, .. } = s
                && let Some(site) = owned::mut_move_site(name, &b.stmts[i + 1..], b.tail.as_deref()).filter(|_| self.heap_ok_target())
            {
                self.let_moves = true;
                self.move_at.insert(site);
            }
            // (each name of a tuple `let` likewise: `let (p, root) = find(…)`
            // then `let mut c = p` changes the list in place, not a copy)
            // (only a function's result, which nothing else holds: a tuple
            // a variable still holds, `let (i, open, jump) = s`, keeps its
            // parts, and moving those of a `settle`'s state gained nothing
            // but code; one taken over at this, its last use, owned.rs
            // tuple_taken, is released once its parts are read: they move)
            let taken_here = |cg: &Self, value: &Expr| match &value.kind {
                ExprKind::Path(p) if p.len() == 1 => cg.lookup(&p[0]).is_some_and(|l| l.owned && l.moves && matches!(l.ty, Ty::Tup(_))) && cg.move_at.contains(&id(value)),
                _ => false,
            };
            if let Stmt::LetTuple { names, value, .. } = s
                && (matches!(value.kind, ExprKind::Call { .. }) || taken_here(self, value))
            {
                for n in names.iter().filter(|n| *n != "_") {
                    if let Some(site) = self.let_move_site(n, &b.stmts[i + 1..], b.tail.as_deref()) {
                        self.move_at.insert(site);
                        self.tuple_moves.push(n.clone());
                    }
                }
            }
            self.stmt(s)?;
            self.let_moves = false;
            self.tuple_moves.clear();
        }
        if !pending.is_empty() && !self.terminated() {
            match &b.tail {
                Some(e) if self.purity.expr_may_overlap(self.p, self.cur_mod, self.cur_fid, e) => {
                    let mut names = Vec::new();
                    expr_names(e, &mut names);
                    self.await_used(&mut pending, &names)?
                }
                _ => self.await_all(&mut pending)?,
            }
        }
        if self.terminated() {
            self.dead_block();
        }
        *self.futures.last_mut().unwrap() = pending.clone();
        let v = match &b.tail {
            Some(e) if tail_here && self.parts_mode && !self.terminated() => {
                self.cover(e.span)?;
                self.ret_tail(e)?;
                self.null()
            }
            Some(e) if tail_here && !self.terminated() && let Some((acc, sep, first)) = self.join_mode => {
                self.cover(e.span)?;
                self.join_tail(e, acc, sep, first)?
            }
            Some(e) => {
                if !self.terminated() {
                    self.cover(e.span)?;
                }
                self.expr(e)?
            }
            None => self.null(),
        };
        // every future finishes before the block does
        if !pending.is_empty() && !self.terminated() {
            self.await_all(&mut pending)?;
        }
        self.futures.pop();
        let v = self.own(v)?;
        let scope = self.scopes.pop().unwrap();
        for l in &scope {
            self.let_exprs.remove(&l.slot);
        }
        self.lazies.truncate(lazy_mark);
        self.sunk.truncate(sunk_mark);
        if !self.terminated() && !at_exit {
            self.release_scope(&scope)?;
        }
        Ok(v)
    }

    /// Start `let name = f(args)` as an implicit future when `f` qualifies.
    fn start_future(&mut self, s: &Stmt, name: &str, value: &Expr) -> R<Option<Pending<'ctx>>> {
        if self.purity.future_call(self.p, self.cur_mod, self.cur_fid, value).is_none() {
            return Ok(None);
        }
        self.note(value.span, "task", format!("starts now as a task (its effects may overlap: reading, waiting) and the code after it goes on; it is waited for where `{name}` is first used"));
        let Some(k) = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(value)).cloned()) else { return Ok(None) };
        let ExprKind::Call { args, .. } = &value.kind else { return Ok(None) };
        let t = self.cur_spec.as_ref().and_then(|sp| sp.lets.get(&id(s)).copied()).unwrap_or(Ty::Dyn);
        // arguments now, in order; the call itself on its own thread
        let mut vals = Vec::new();
        for a in args {
            let v = self.expr(a)?;
            vals.push(self.boxed(v)?);
        }
        let n = vals.len();
        let arr_ty = self.ptr.array_type(n.max(1) as u32);
        let arr = self.entry_array(arr_ty)?;
        let i64t = self.ctx.i64_type();
        for (i, v) in vals.iter().enumerate() {
            let at = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
            self.b.build_store(at, self.basic(*v)).s()?;
        }
        let f = self.spec_value(&k)?;
        let h = self.call_rt("mim_spawn", &[self.basic(f).into(), self.i32c(n as i32), arr.into()])?.unwrap();
        self.drop_tmp(f)?;
        for v in vals {
            self.drop_tmp(v)?;
        }
        let hslot = self.entry_alloca_ty(self.ptr.into(), &format!("{name}.future"))?;
        self.b.build_store(hslot, h).s()?;
        Ok(Some(Pending { name: name.to_string(), hslot, ty: t }))
    }

    /// Await the futures whose variables `names` mentions.
    fn await_used(&mut self, pending: &mut Vec<Pending<'ctx>>, names: &[String]) -> R<()> {
        let (now, later): (Vec<_>, Vec<_>) = std::mem::take(pending).into_iter().partition(|p| names.contains(&p.name));
        *pending = later;
        for p in now {
            self.await_one(p)?;
        }
        Ok(())
    }

    fn await_all(&mut self, pending: &mut Vec<Pending<'ctx>>) -> R<()> {
        for p in std::mem::take(pending) {
            self.await_one(p)?;
        }
        Ok(())
    }

    /// Wait for a future and bind its variable (from here on an ordinary local).
    fn await_one(&mut self, p: Pending<'ctx>) -> R<()> {
        let h = self.b.build_load(self.ptr, p.hslot, "").s()?;
        let r = self.call_rt("mim_await", &[h.into()])?.unwrap().into_pointer_value();
        let v = self.as_ty(V::P(r, true), p.ty, &format!("`let {}`", p.name))?;
        let v = self.own(v)?;
        let slot = self.entry_alloca(p.ty, &p.name)?;
        self.b.build_store(slot, self.basic(v)).s()?;
        let owned = matches!(v, V::P(..));
        self.scopes.last_mut().unwrap().push(Local { name: p.name, slot, ty: p.ty, owned, mutable: false, moves: false, range: None });
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> R<()> {
        if self.terminated() {
            self.dead_block();
        }
        self.cover(stmt_span(s))?;
        match s {
            Stmt::Let { name, value, .. } if self.view_let_ids.contains(&id(s)) && !self.fj.pre.contains_key(&id(value)) && self.view_stable(value) => {
                self.view_let(name, value)?;
            }
            Stmt::Let { name, mutable, value, span, .. } => {
                let t = self.cur_spec.as_ref().and_then(|sp| sp.lets.get(&id(s)).copied()).unwrap_or(Ty::Dyn);
                // whole numbers computed element by element, bound as bytes
                // (`let b: [u8] = pixels + 40`): written as bytes in the one
                // loop that computes them, each checked, as `bytes::from`'s
                let bytes_fused = matches!(t, Ty::Arr(El::U8 | El::Int(_), _)) && fuse::num_el(self.ty_of(value)) == Some(El::I64) && self.is_fae(value);
                let v = if let (true, Ty::Arr(el, _)) = (bytes_fused, t) { self.fused_as(value, el)? } else { self.expr(value)? };
                let v = self.typed_map_lit(v, value, t)?;
                let what = if matches!(&value.kind, ExprKind::Path(p) if p.len() == 1 && p[0].contains('·')) { format!("parameter `{name}`") } else { format!("`let {name}`") };
                // integers bound to a sized list of floats longer than
                // registers hold (`let b: [f64 × 40] = ⍳ 40`): made floats
                let v = match s {
                    Stmt::Let { ty, .. } if mimic_check::types::long_floats(ty.as_ref()) && matches!(self.ty_of(value), Ty::Arr(El::I64 | El::Bool, _)) => self.convert_slot(v, self.ty_of(value), t, &what)?,
                    // (integers bound to `[f64 × _ × _]`: made floats)
                    _ if matches!((self.ty_of(value), t), (Ty::Shaped(a), Ty::Shaped(b)) if types::shape_el(a) != types::shape_el(b)) || matches!((self.ty_of(value), t), (Ty::Dyn, Ty::Shaped(..))) => {
                        self.convert_slot(v, self.ty_of(value), t, &what)?
                    }
                    // (bytes or sized numbers widened, whole numbers made bytes)
                    _ if !bytes_fused && matches!((self.ty_of(value), t), (Ty::Arr(El::U8 | El::I32 | El::Int(_), _), Ty::Arr(El::I64 | El::F64, _)) | (Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _), Ty::Arr(El::U8, _))) => {
                        self.convert_slot(v, self.ty_of(value), t, &what)?
                    }
                    // (lists of lists of other numbers, `let rs: [[u8]] =
                    // rows(3)`; a value of unknown type for a list of numbers)
                    _ if !bytes_fused && list_conv(self.ty_of(value), t).is_some_and(|(_, d)| d >= 2 || dynish(self.ty_of(value))) => self.convert_slot(v, self.ty_of(value), t, &what)?,
                    _ => v,
                };
                let v = self.as_ty(v, t, &what)?;
                // a sized list longer than registers hold (`[i64 × 81]`): its
                // length checked here, as a shorter one's is
                if let Stmt::Let { ty: Some(mimic_syntax::ast::Type::Sized(_, n, _)), .. } = s
                    && matches!(t, Ty::Arr(_, 0))
                    && let V::P(p, _) = v
                {
                    let w = self.b.build_global_string_ptr(&what, "").s()?;
                    self.call_rt("mim_sized_len", &[p.into(), self.ctx.i64_type().const_int(*n, false).into(), w.as_pointer_value().into()])?;
                }
                let v = self.own(v)?;
                let slot = self.entry_alloca(t, name)?;
                self.b.build_store(slot, self.basic(v)).s()?;
                self.dbg_var(name, slot, t, span.line, None);
                let range = if !*mutable && t == Ty::I64 { self.range_of(value) } else { None };
                if !*mutable && matches!(t, Ty::I64 | Ty::Arr(El::I64 | El::U8, _)) {
                    self.keep_let_expr(slot, value);
                }
                if !*mutable && t == Ty::I64 && range.is_none() {
                    self.defs.insert(slot, value.clone());
                }
                let owned = matches!(v, V::P(..));
                let moves = std::mem::take(&mut self.let_moves);
                if !*mutable
                    && matches!(t, Ty::Arr(El::I64, _))
                    && let Some(r) = self.elems.get(elems::FKey::Let(id(s)))
                {
                    self.elem_slots.insert(slot, r);
                }
                if !*mutable
                    && matches!(t, Ty::Arr(El::I64, _))
                    && let Some(xs) = range::const_list(value)
                {
                    self.const_slots.insert(slot, xs.into());
                }
                self.scopes.last_mut().unwrap().push(Local { name: name.clone(), slot, ty: t, owned, mutable: *mutable, moves, range });
            }
            Stmt::Assign { name, index, value, .. } => {
                let (slot, t) = {
                    let l = self.lookup(name).ok_or_else(|| format!("unknown variable {name}"))?;
                    (l.slot, l.ty)
                };
                match index {
                    None => {
                        // `s = { s with … }`: the record taken from the slot
                        // (its old value is the new one's, not released)
                        let takes = matches!(&value.kind, ExprKind::With { base, .. } if matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == *name))
                            && matches!(t, Ty::Obj(_))
                            && self.flat(t).is_none();
                        if takes {
                            self.take_var = Some(name.clone());
                            self.took_var = false;
                        }
                        let v = self.expr(value);
                        self.take_var = None;
                        let v = v?;
                        let v = self.typed_map_lit(v, value, t)?;
                        let v = self.as_ty(v, t, &format!("`{name}`"))?;
                        let v = self.own(v)?;
                        if std::mem::take(&mut self.took_var) {
                            self.b.build_store(slot, self.basic(v)).s()?;
                        } else if matches!(v, V::P(..)) {
                            let old = self.b.build_load(self.ptr, slot, "").s()?;
                            self.b.build_store(slot, self.basic(v)).s()?;
                            self.call_rt("mim_release", &[old.into()])?;
                        } else {
                            self.b.build_store(slot, self.basic(v)).s()?;
                        }
                    }
                    // `g[r][c] = v` (the parser's `g[r] = put(g[r], c, v)`):
                    // one runtime call down the whole path, each level written
                    // in place unless shared, so the row is never read out and
                    // copied while the list still holds it
                    Some(i) if fixed(t).is_none() && let Some((idxs, leaf)) = set_chain(name, i, value) => {
                        let n = idxs.len();
                        let arr_ty = self.ptr.array_type(n as u32);
                        let arr = self.entry_alloca_ty(arr_ty.into(), "path")?;
                        let mut tmps = Vec::with_capacity(n);
                        for (k, e) in idxs.iter().enumerate() {
                            let iv = self.expr(e)?;
                            let iv = self.boxed(iv)?;
                            let at = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[self.ctx.i32_type().const_zero(), self.ctx.i32_type().const_int(k as u64, false)], "").s()? };
                            self.b.build_store(at, self.basic(iv)).s()?;
                            tmps.push(iv);
                        }
                        let v = self.expr(leaf)?;
                        let v = self.boxed(v)?;
                        let cur = self.b.build_load(self.ptr, slot, "").s()?;
                        let nv = self.ctx.i64_type().const_int(n as u64, false);
                        let out = self.call_rt_ptr("mim_set_in_v", &[cur.into(), nv.into(), arr.into(), self.basic(v).into()])?;
                        self.b.build_store(slot, self.basic(out)).s()?;
                        for iv in tmps {
                            self.drop_tmp(iv)?;
                        }
                        self.drop_tmp(v)?;
                    }
                    // a list the loop around only reads and writes element by
                    // element (loop_lists): its kind and count checked at the
                    // loop's start, so here a bounds check and a store; else
                    // the general way
                    Some(i)
                        if self.ty_of(i) == Ty::I64
                            && let Some(ll) = self.loop_lists.iter().rev().find(|(n, _)| n == name).map(|x| x.1)
                            && match ll.el {
                                El::I64 => self.ty_of(value) == Ty::I64,
                                El::F64 => matches!(self.ty_of(value), Ty::F64 | Ty::I64),
                                _ => false,
                            } =>
                    {
                        let i64t = self.ctx.i64_type();
                        let iv = self.expr(i)?;
                        let iv = self.to_i64(iv)?;
                        let v = self.expr(value)?;
                        let x: BasicValueEnum = if ll.el == El::F64 { self.to_f64(v)?.into() } else { self.to_i64(v)?.into() };
                        let inside = self.b.build_int_compare(IntPredicate::ULT, iv, ll.len, "").s()?;
                        let ok = self.b.build_and(ll.fast, inside, "").s()?;
                        let f = self.cur_fn.unwrap();
                        let fast_bb = self.ctx.append_basic_block(f, "loop_set");
                        let slow_bb = self.ctx.append_basic_block(f, "loop_set_slow");
                        let done_bb = self.ctx.append_basic_block(f, "loop_set_done");
                        self.b.build_conditional_branch(ok, fast_bb, slow_bb).s()?;
                        self.b.position_at_end(fast_bb);
                        let list = self.b.build_load(self.ptr, ll.slot, "").s()?.into_pointer_value();
                        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), list, &[self.ctx.i32_type().const_int(1, false)], "data").s()? };
                        let et: BasicTypeEnum = if ll.el == El::F64 { self.ctx.f64_type().into() } else { i64t.into() };
                        let at = unsafe { self.b.build_in_bounds_gep(et, data, &[iv], "").s()? };
                        let st = self.b.build_store(at, x).s()?;
                        self.tbaa(st, "elem")?;
                        self.b.build_unconditional_branch(done_bb).s()?;
                        self.b.position_at_end(slow_bb);
                        let cur = self.b.build_load(self.ptr, ll.slot, "").s()?;
                        let bi = self.boxed(V::I(iv))?;
                        let bx = self.boxed(self.val_of(x, if ll.el == El::F64 { Ty::F64 } else { Ty::I64 }, true))?;
                        let out = self.call_rt_ptr("mim_set_index_v", &[cur.into(), self.basic(bi).into(), self.basic(bx).into()])?;
                        self.b.build_store(ll.slot, self.basic(out)).s()?;
                        self.drop_tmp(bi)?;
                        self.drop_tmp(bx)?;
                        self.b.build_unconditional_branch(done_bb).s()?;
                        self.b.position_at_end(done_bb);
                    }
                    // an element of a list in registers: checked against its
                    // known length, stored in place
                    Some(i) if fixed(t).is_some() && self.ty_of(i) == Ty::I64 => {
                        let (el, n) = fixed(t).unwrap();
                        let i64t = self.ctx.i64_type();
                        let iv = self.expr(i)?;
                        let iv = self.to_i64(iv)?;
                        let v = self.expr(value)?;
                        let x = self.el_basic(v, el)?;
                        let ok = self.b.build_int_compare(IntPredicate::ULT, iv, i64t.const_int(n as u64, false), "").s()?;
                        let f = self.cur_fn.unwrap();
                        let good = self.ctx.append_basic_block(f, "set_ok");
                        let bad = self.ctx.append_basic_block(f, "set_bad");
                        self.b.build_conditional_branch(ok, good, bad).s()?;
                        self.b.position_at_end(bad);
                        let cur = self.b.build_load(self.repr(t), slot, "").s()?;
                        let b = self.boxed(self.val_of(cur, t, false))?;
                        self.call_rt("mim_index_fail", &[self.basic(b).into(), iv.into()])?;
                        self.b.build_unreachable().s()?;
                        self.b.position_at_end(good);
                        let ep = unsafe { self.b.build_in_bounds_gep(self.repr(t), slot, &[i64t.const_zero(), iv], "").s()? };
                        self.b.build_store(ep, x).s()?;
                    }
                    // a number into a list of i64: written in place where
                    // the list is held once, of i64 and the index in range;
                    // anything else as below (the same checks and messages)
                    Some(i) if self.opt_level >= 2 && t == Ty::Arr(El::I64, 0) && self.ty_of(i) == Ty::I64 && self.ty_of(value) == Ty::I64 && self.cur_fn.is_some() => {
                        let iv = self.expr(i)?;
                        let iv = self.to_i64(iv)?;
                        let v = self.expr(value)?;
                        let x = self.to_i64(v)?;
                        let cur = self.b.build_load(self.ptr, slot, "").s()?.into_pointer_value();
                        let out = self.put_i64_inline_or(cur, iv, x, &mut |cg: &mut Self| {
                            let bi = cg.boxed(V::I(iv))?;
                            let bx = cg.boxed(V::I(x))?;
                            let r = cg.call_rt_ptr("mim_set_index_v", &[cur.into(), cg.basic(bi).into(), cg.basic(bx).into()])?;
                            cg.drop_tmp(bi)?;
                            cg.drop_tmp(bx)?;
                            Ok(cg.basic(r).into_pointer_value())
                        })?;
                        self.b.build_store(slot, out).s()?;
                    }
                    // `m[k] = … m[k] …`, `m[k] = … (if has(m, k) { m[k] }
                    // else { d }) …`: one probe, the value computed and
                    // stored in its place
                    Some(i) if self.cur_fn.is_some() && self.map_cells_plan(name, t, i, value).is_some() => {
                        let (class, vk, cells, d) = self.map_cells_plan(name, t, i, value).unwrap();
                        let i64t = self.ctx.i64_type();
                        let (k, held) = self.map_key(class, i)?;
                        let dw = match d {
                            Some(d) => {
                                let dv = self.expr(d)?;
                                self.to_word(dv, vk)?
                            }
                            None => i64t.const_zero(),
                        };
                        let vkc = i64t.const_int(vk, false);
                        let p = self.call_rt(&format!("mim_map_ref_{class}w"), &[slot.into(), k, vkc.into(), dw.into(), i64t.const_int(d.is_none() as u64, false).into()])?.ok_or("internal compiler error: mim_map_ref gave nothing")?.into_pointer_value();
                        let f = self.cur_fn.unwrap();
                        let fast_bb = self.ctx.append_basic_block(f, "cell");
                        let slow_bb = self.ctx.append_basic_block(f, "cell_slow");
                        let done_bb = self.ctx.append_basic_block(f, "cell_done");
                        let none = self.b.build_is_null(p, "").s()?;
                        self.b.build_conditional_branch(none, slow_bb, fast_bb).s()?;
                        self.b.position_at_end(fast_bb);
                        self.map_cells.push((cells, Cell::At(p), vk));
                        let v = self.expr(value);
                        self.map_cells.pop();
                        let w = self.to_word(v?, vk)?;
                        self.b.build_store(p, w).s()?;
                        self.b.build_unconditional_branch(done_bb).s()?;
                        self.b.position_at_end(slow_bb);
                        let v = self.expr(value)?;
                        let w = self.to_word(v, vk)?;
                        let cur = self.b.build_load(self.ptr, slot, "").s()?;
                        let out = self.call_rt_ptr(&format!("mim_map_set_{class}w"), &[cur.into(), k, w.into(), vkc.into()])?;
                        self.b.build_store(slot, self.basic(out)).s()?;
                        self.b.build_unconditional_branch(done_bb).s()?;
                        self.b.position_at_end(done_bb);
                        if let Some(h) = held {
                            self.drop_tmp(h)?;
                        }
                    }
                    // into a map keyed by numbers or texts, of numbers or
                    // truth values: the key and the value as themselves, a
                    // value already there changed in place, a new one added
                    // unboxed where the map keeps it so
                    Some(i) if map_key_class(t).is_some_and(|c| key_fits(c, self.ty_of(i))) && map_val_word(t).is_some_and(|(vt, _)| self.ty_of(value) == vt) && self.cur_fn.is_some() => {
                        let class = map_key_class(t).unwrap();
                        let (_, vk) = map_val_word(t).unwrap();
                        let (k, held) = self.map_key(class, i)?;
                        let v = self.expr(value)?;
                        let w = self.to_word(v, vk)?;
                        let cur = self.b.build_load(self.ptr, slot, "").s()?;
                        let out = self.call_rt_ptr(&format!("mim_map_set_{class}w"), &[cur.into(), k, w.into(), self.ctx.i64_type().const_int(vk, false).into()])?;
                        self.b.build_store(slot, self.basic(out)).s()?;
                        if let Some(h) = held {
                            self.drop_tmp(h)?;
                        }
                    }
                    Some(i) => {
                        let iv = self.expr(i)?;
                        let iv = self.boxed(iv)?;
                        let v = self.expr(value)?;
                        let v = self.boxed(v)?;
                        // (the list in, the list out: the variable's slot is
                        // not handed to the runtime, so it stays a register
                        // and a call after it can still be a tail call, as
                        // `run(k - 1, bump(cells, i))` with `bump` inlined)
                        // (everywhere: a function that does this may be
                        // inlined into one that calls itself last)
                        // (a list kept in registers, its index or value not
                        // a number the compiler knows: put on the heap for
                        // the runtime and back into registers after; its
                        // slot holds the numbers, not a pointer, and read as
                        // one its first number, 0, was taken for `()`: found
                        // by the random programs, `m[n] = 9` with `n` of
                        // unknown type)
                        if fixed(t).is_some() {
                            let cur = self.b.build_load(self.repr(t), slot, "").s()?;
                            let b = self.boxed(self.val_of(cur, t, false))?;
                            let out = self.call_rt_ptr("mim_set_index_v", &[self.basic(b).into(), self.basic(iv).into(), self.basic(v).into()])?;
                            let back = self.as_ty(out, t, &format!("`{name}`"))?;
                            self.b.build_store(slot, self.basic(back)).s()?;
                            self.drop_tmp(iv)?;
                            self.drop_tmp(v)?;
                            return Ok(());
                        }
                        let cur = self.b.build_load(self.ptr, slot, "").s()?;
                        let out = self.call_rt_ptr("mim_set_index_v", &[cur.into(), self.basic(iv).into(), self.basic(v).into()])?;
                        self.b.build_store(slot, self.basic(out)).s()?;
                        self.drop_tmp(iv)?;
                        self.drop_tmp(v)?;
                    }
                }
            }
            Stmt::Expr(e) => {
                let v = self.expr(e)?;
                if !self.terminated() {
                    self.drop_tmp(v)?;
                }
            }
            Stmt::Return(e, _) => {
                let v = match e {
                    // (a list of a kind not known returned where a list of
                    // numbers is declared: made and checked here)
                    Some(e) if dynish(self.ty_of(e)) && list_conv(self.ty_of(e), self.cur_ret).is_some() => {
                        let v = self.expr(e)?;
                        let (t, w) = (self.cur_ret, self.ret_what.clone());
                        self.convert_slot(v, Ty::Dyn, t, &w)?
                    }
                    Some(e) => self.expr(e)?,
                    None => self.null(),
                };
                if !self.terminated() {
                    self.ret(v)?;
                }
            }
            Stmt::LetTuple { names, value, .. } if self.let_tuple_in_regs(s, names, value)? => {}
            // `let (x, b, prev) = (t.a[t.i], t.b, t.row)`: each part
            // evaluated in order, then bound (no tuple made, nothing boxed)
            Stmt::LetTuple { names, value, .. } if matches!(&value.kind, ExprKind::Tuple(xs) if xs.len() == names.len()) => {
                let ExprKind::Tuple(xs) = &value.kind else { unreachable!() };
                let mut parts = Vec::new();
                for (i, x) in xs.iter().enumerate() {
                    // (a list's numbers' range, a record field's: kept by
                    // the name it is bound to, as a `let`'s)
                    let er = self.elems_of(x);
                    let v = self.expr(x)?;
                    if names[i] == "_" {
                        self.drop_tmp(v)?;
                        parts.push(None);
                        continue;
                    }
                    let t = self.cur_spec.as_ref().and_then(|sp| sp.tuple_lets.get(&(id(s), i)).copied()).unwrap_or(Ty::Dyn);
                    let fv = self.as_ty(v, t, &format!("`{}`", names[i]))?;
                    let fv = self.own(fv)?;
                    parts.push(Some((fv, t, er)));
                }
                for (n, p) in names.iter().zip(parts) {
                    let Some((fv, t, er)) = p else { continue };
                    let slot = self.entry_alloca(t, n)?;
                    self.b.build_store(slot, self.basic(fv)).s()?;
                    if let Some(r) = er
                        && matches!(t, Ty::Arr(El::I64, _))
                    {
                        self.elem_slots.insert(slot, r);
                    }
                    let owned = matches!(fv, V::P(..));
                    let moves = owned && self.tuple_moves.contains(n);
                    self.scopes.last_mut().unwrap().push(Local { name: n.clone(), slot, ty: t, owned, mutable: false, moves, range: None });
                }
            }
            Stmt::LetTuple { names, value, .. } => {
                // a call of a function returning parts: each part straight
                // into its variable (no tuple made)
                if let ExprKind::Call { .. } = &value.kind {
                    self.want_parts_site = Some(id(value));
                }
                let v = self.expr(value)?;
                self.want_parts_site = None;
                if let Some(sv) = self.parts_result.take() {
                    let k = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(value)).cloned()).ok_or("internal compiler error: a call of parts")?;
                    let es = self.parts_tys(self.spec(&k)?.ret).ok_or("internal compiler error: not a tuple of parts")?;
                    for (i, et) in es.iter().enumerate() {
                        let x = self.b.build_extract_value(sv, i as u32, "").s()?;
                        let part = self.val_of(x, *et, true);
                        let n = names.get(i).map(String::as_str).unwrap_or("_");
                        if n == "_" {
                            self.drop_tmp(part)?;
                            continue;
                        }
                        let t = self.cur_spec.as_ref().and_then(|sp| sp.tuple_lets.get(&(id(s), i)).copied()).unwrap_or(Ty::Dyn);
                        let fv = self.as_ty(part, t, &format!("`{n}`"))?;
                        let fv = self.own(fv)?;
                        let slot = self.entry_alloca(t, n)?;
                        self.b.build_store(slot, self.basic(fv)).s()?;
                        let owned = matches!(fv, V::P(..));
                        let moves = owned && self.tuple_moves.contains(&n.to_string());
                        self.scopes.last_mut().unwrap().push(Local { name: n.to_string(), slot, ty: t, owned, mutable: false, moves, range: None });
                    }
                    return Ok(());
                }
                if let V::R(r, rt) = v
                    && let Some(fs) = self.flat(rt)
                    && fs.len() >= names.len()
                {
                    // in registers: each part straight from them
                    for (i, n) in names.iter().enumerate() {
                        if n == "_" {
                            continue;
                        }
                        let t = self.cur_spec.as_ref().and_then(|sp| sp.tuple_lets.get(&(id(s), i)).copied()).unwrap_or(Ty::Dyn);
                        let x = self.b.build_extract_value(r, i as u32, n).s()?;
                        let fv = self.as_ty(self.val_of(x, fs[i], false), t, &format!("`{n}`"))?;
                        let slot = self.entry_alloca(t, n)?;
                        self.b.build_store(slot, self.basic(fv)).s()?;
                        let owned = matches!(fv, V::P(..));
                        self.scopes.last_mut().unwrap().push(Local { name: n.clone(), slot, ty: t, owned, mutable: false, moves: false, range: None });
                    }
                    return Ok(());
                }
                let b = self.boxed(v)?;
                for (i, n) in names.iter().enumerate() {
                    if n == "_" {
                        continue;
                    }
                    let t = self.cur_spec.as_ref().and_then(|sp| sp.tuple_lets.get(&(id(s), i)).copied()).unwrap_or(Ty::Dyn);
                    let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
                    let fv = self.as_ty(fv, t, &format!("`{n}`"))?;
                    let slot = self.entry_alloca(t, n)?;
                    self.b.build_store(slot, self.basic(fv)).s()?;
                    let owned = matches!(fv, V::P(..));
                    let moves = owned && self.tuple_moves.contains(n);
                    self.scopes.last_mut().unwrap().push(Local { name: n.clone(), slot, ty: t, owned, mutable: false, moves, range: None });
                }
                self.drop_tmp(b)?;
            }
            // `while cond { … }`: the test, the body, back to the test;
            // `break` goes to the end
            Stmt::While { cond, body, .. } => {
                let f = self.cur_fn.ok_or("internal compiler error: a loop outside a function")?;
                // `let mut` lists of numbers the loop only reads and writes
                // element by element: held once from here, their kind and
                // length checked once (an element write in the loop is then
                // a bounds check and a store, no atomic count read)
                let mark = self.loop_lists.len();
                if self.opt_level >= 2 {
                    for name in element_only_names(cond, body) {
                        let Some((slot, lt, mutable)) = self.lookup(&name).map(|l| (l.slot, l.ty, l.mutable)) else { continue };
                        let Ty::Arr(el @ (El::I64 | El::F64), 0) = lt else { continue };
                        if !mutable {
                            continue;
                        }
                        let i64t = self.ctx.i64_type();
                        let lf = self.module.get_function("mim_loop_list").unwrap_or_else(|| {
                            self.module.add_function("mim_loop_list", self.ptr.fn_type(&[self.ptr.into(), self.ctx.i32_type().into(), self.ptr.into()], false), Some(Linkage::External))
                        });
                        // (the list in, the list out, as a store: the
                        // variable's slot stays a register)
                        let len_slot = self.entry_alloca(Ty::I64, "loop_len")?;
                        let cur = self.b.build_load(self.ptr, slot, "").s()?;
                        let out = self.b.build_call(lf, &[cur.into(), self.ctx.i32_type().const_int(fuse::dtype_of(el) as u64, false).into(), len_slot.into()], "").s()?.try_as_basic_value().basic().unwrap();
                        self.b.build_store(slot, out).s()?;
                        let len = self.b.build_load(i64t, len_slot, "len").s()?.into_int_value();
                        let fast = self.b.build_int_compare(IntPredicate::SGE, len, i64t.const_zero(), "fast").s()?;
                        self.loop_lists.push((name, LoopList { slot, fast, len, el }));
                    }
                }
                let head = self.ctx.append_basic_block(f, "while");
                let body_bb = self.ctx.append_basic_block(f, "while_body");
                let done = self.ctx.append_basic_block(f, "while_done");
                self.b.build_unconditional_branch(head).s()?;
                self.b.position_at_end(head);
                let c = self.expr(cond)?;
                let bit = self.truth(c)?;
                self.b.build_conditional_branch(bit, body_bb, done).s()?;
                self.b.position_at_end(body_bb);
                self.loops.push((done, self.scopes.len()));
                let v = self.block(body);
                self.loops.pop();
                let v = v?;
                if !self.terminated() {
                    self.drop_tmp(v)?;
                    self.b.build_unconditional_branch(head).s()?;
                }
                self.b.position_at_end(done);
                self.loop_lists.truncate(mark);
            }
            // (the locals of the scopes inside the loop released, as a
            // block's end would)
            Stmt::Break(_) => {
                let (done, depth) = *self.loops.last().ok_or("internal compiler error: `break` outside a loop")?;
                for k in (depth..self.scopes.len()).rev() {
                    self.release_scope(&self.scopes[k])?;
                }
                self.b.build_unconditional_branch(done).s()?;
            }
            Stmt::LetElse { name, value, els, .. } => {
                let v = self.expr(value)?;
                let b = self.boxed(v)?;
                let ok = self.call_rt("mim_unwrap_ok", &[self.basic(b).into()])?.unwrap().into_int_value();
                let c = self.b.build_int_compare(IntPredicate::NE, ok, self.ctx.i64_type().const_zero(), "").s()?;
                let f = self.cur_fn.unwrap();
                let some_bb = self.ctx.append_basic_block(f, "some");
                let none_bb = self.ctx.append_basic_block(f, "none");
                self.b.build_conditional_branch(c, some_bb, none_bb).s()?;
                // the `else` block runs (and returns) when there is no value
                self.b.position_at_end(none_bb);
                self.drop_tmp(b)?;
                let ev = self.block(els)?;
                if !self.terminated() {
                    self.drop_tmp(ev)?;
                    self.b.build_unreachable().s()?;
                }
                self.b.position_at_end(some_bb);
                let t = self.cur_spec.as_ref().and_then(|sp| sp.lets.get(&id(s)).copied()).unwrap_or(Ty::Dyn);
                let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_zero().into()])?;
                let fv = self.as_ty(fv, t, &format!("`{name}`"))?;
                self.drop_tmp(b)?;
                let slot = self.entry_alloca(t, name)?;
                self.b.build_store(slot, self.basic(fv)).s()?;
                let owned = matches!(fv, V::P(..));
                self.scopes.last_mut().unwrap().push(Local { name: name.clone(), slot, ty: t, owned, mutable: false, moves: false, range: None });
            }
        }
        Ok(())
    }

    // ---- expressions ----------------------------------------------------

    /// Compile a lambda without captures as a typed function `(params…) -> ret`.
    /// A lambda as a native function whose captured variables are extra
    /// parameters after its own (used by fused `¨` kernels).
    fn lambda_fn_with(&mut self, e: &Expr, caps: &[(String, Ty)]) -> R<(FunctionValue<'ctx>, Vec<Ty>, Ty)> {
        self.lambda_fn_owning(e, caps, false)
    }

    /// `own_first`: the lambda takes its first argument owned (a loop's
    /// state, handed over each step), moving it on where it is used once or
    /// ends in `{ s with … }` (owned.rs), else releasing it at the end.
    fn lambda_fn_owning(&mut self, e: &Expr, caps: &[(String, Ty)], own_first: bool) -> R<(FunctionValue<'ctx>, Vec<Ty>, Ty)> {
        let ExprKind::Lambda { params, body } = &e.kind else { return Err("expected a lambda".into()) };
        let (pts, rt) = self
            .cur_spec
            .as_ref()
            .and_then(|s| s.lambdas.get(&id(e)).cloned())
            .unwrap_or_else(|| (vec![Ty::Dyn; params.len()], Ty::Dyn));
        let rt = if rt == Ty::Never { Ty::Dyn } else { rt };
        let mut all: Vec<Ty> = pts.clone();
        all.extend(caps.iter().map(|(_, t)| *t));
        // (row and column as two more arguments: see `pending_split`)
        let split_w = self.pending_split.take().filter(|_| params.len() == 1 && pts.first() == Some(&Ty::I64)).and_then(|w| caps.iter().position(|(n, _)| *n == w));
        let mut sig = all.clone();
        if split_w.is_some() {
            sig.extend([Ty::I64, Ty::I64]);
        }
        let stack_cap = self.pending_stack.take().filter(|_| matches!(body.kind, ExprKind::Prim { prim: Prim::Each, .. }) && matches!(rt, Ty::Arr(El::I64 | El::F64, _)) && fixed(rt).is_none());
        if stack_cap.is_some() {
            sig.push(Ty::Arr(El::I64, 0));
        }
        self.lambdas += 1;
        let f = self.module.add_function(&format!("_mimic_each_{}", self.lambdas), self.fn_type(&sig, rt), Some(Linkage::Internal));
        let names: Vec<String> = params.iter().cloned().chain(caps.iter().map(|(n, _)| n.clone())).collect();
        // a captured number keeps its range; `⍳ (≢ xs) ¨ (c => …)`: `c` is
        // below `≢ xs` (the facts of the enclosing function set aside)
        let mut ranges: Vec<Option<range::Range>> = vec![None; params.len()];
        ranges.extend(caps.iter().map(|(n, _)| self.lookup(n).and_then(|l| l.range)));
        let mut cap_elems: Vec<Option<range::Range>> = vec![None; params.len()];
        cap_elems.extend(caps.iter().map(|(n, _)| self.lookup(n).and_then(|l| self.elem_slots.get(&l.slot).copied())));
        let mut cap_consts: Vec<Option<std::rc::Rc<[i64]>>> = vec![None; params.len()];
        cap_consts.extend(caps.iter().map(|(n, _)| self.lookup(n).and_then(|l| self.const_slots.get(&l.slot).cloned())));
        let below_of = self.pending_below.take().filter(|_| params.len() == 1 && pts.first() == Some(&Ty::I64)).and_then(|(l, kinded)| caps.iter().position(|(n, _)| *n == l).map(|k| (params.len() + k, kinded)));
        let iota = self.pending_iota.take().filter(|_| params.len() == 1 && pts.first() == Some(&Ty::I64));
        // (the index of a map over `⍳ n` or `lo ‥ hi`: its range where n's
        // (lo's, hi's) is known, for same.rs; the checks keep using
        // `iota_param`, computed when running)
        let index_range = iota.as_ref().and_then(|(lo, n)| {
            let a = match lo {
                None => 0,
                Some(l) => self.range_of(l)?.0,
            };
            let hi = self.range_of(n)?.1.checked_sub(1)?;
            (hi >= a).then_some((a, hi))
        });
        let rt_skip = std::mem::take(&mut self.rt_skip);
        let facts = (std::mem::take(&mut self.below), std::mem::take(&mut self.ge), std::mem::take(&mut self.kinded));
        let rt_facts = (self.iota_param.take(), std::mem::take(&mut self.rt_caps), std::mem::take(&mut self.hdr_pre));
        let outer_split = self.split.take();
        let r = self.in_new_fn(f, |cg| {
            cg.cur_ret = rt;
            cg.ret_what = "lambda result".into();
            // the kernel already runs in parallel: calls stay native (not the
            // net), each element starting on a fresh native stack
            cg.native_frame = true;
            cg.cur_depth = Some(cg.ctx.i32_type().const_zero());
            let mut locals = Vec::new();
            for (i, (name, pt)) in names.iter().zip(&all).enumerate() {
                let slot = cg.entry_alloca(*pt, name)?;
                cg.b.build_store(slot, f.get_nth_param(i as u32).unwrap()).s()?;
                let owned = own_first && i == 0;
                if owned {
                    let sites = owned::move_site(name, &[body.as_ref()]).map(|s| vec![s]).or_else(|| owned::tail_with_sites_expr(name, body)).unwrap_or_default();
                    cg.move_at.extend(sites);
                    if matches!(pt, Ty::Tup(_)) {
                        cg.take_fields = tuple_takes(name, body);
                    }
                }
                if let Some(r) = cap_elems[i] {
                    cg.elem_slots.insert(slot, r);
                }
                if let Some(xs) = cap_consts[i].clone() {
                    cg.const_slots.insert(slot, xs);
                }
                locals.push(Local { name: name.clone(), slot, ty: *pt, owned, mutable: false, moves: owned, range: ranges[i] });
            }
            if let Some((k, kinded)) = below_of {
                cg.below.push((locals[0].slot, locals[k].slot));
                if kinded {
                    cg.kinded.push(locals[k].slot);
                    // and so known to LLVM: the lambda runs for an element,
                    // so the list is not empty, and its kind was checked;
                    // reads of it in functions inlined here lose that test
                    if let Some(el) = fuse::index_el(locals[k].ty) {
                        let p = f.get_nth_param(k as u32).unwrap();
                        if p.is_pointer_value() {
                            let i64t = cg.ctx.i64_type();
                            let kp = cg.b.build_struct_gep(cg.val_ty(), p.into_pointer_value(), 1, "").s()?;
                            let kind = cg.b.build_load(i64t, kp, "kind").s()?;
                            cg.tbaa(kind, "header")?;
                            let eq = cg.b.build_int_compare(IntPredicate::EQ, kind.into_int_value(), i64t.const_int(cg.kind_want(el), false), "").s()?;
                            let a = Intrinsic::find("llvm.assume").ok_or("no llvm.assume")?.get_declaration(&cg.module, &[]).ok_or("no llvm.assume")?;
                            cg.b.build_call(a, &[eq.into()], "").s()?;
                        }
                    }
                }
            }
            // a captured list lives through the kernel: its header may be
            // read early, and its checks leave the loop
            for (i, pt) in all.iter().enumerate().skip(params.len()) {
                cg.assume_params_live(f.get_nth_param(i as u32).unwrap(), *pt)?;
                let p = f.get_nth_param(i as u32).unwrap();
                if fuse::index_el(*pt).is_some() && p.is_pointer_value() {
                    let (i64t, p) = (cg.ctx.i64_type(), p.into_pointer_value());
                    let kp = cg.b.build_struct_gep(cg.val_ty(), p, 1, "").s()?;
                    let kind = cg.b.build_load(i64t, kp, "kind").s()?;
                    cg.tbaa(kind, "header")?;
                    let lp = cg.b.build_struct_gep(cg.val_ty(), p, 3, "").s()?;
                    let len = cg.b.build_load(i64t, lp, "len").s()?;
                    cg.tbaa(len, "header")?;
                    cg.hdr_pre.insert(locals[i].slot, (kind.into_int_value(), len.into_int_value()));
                }
            }
            if let Some(r) = index_range {
                cg.index_ranges.insert(locals[0].slot, r);
            }
            if !own_first && !rt_skip {
                cg.rt_caps = locals[params.len()..].iter().map(|l| l.slot).collect();
                cg.iota_param = iota.map(|(a, n)| (locals[0].slot, a, n));
            }
            if let Some(k) = split_w {
                let n = all.len() as u32;
                let (si, sj) = (f.get_nth_param(n).unwrap().into_int_value(), f.get_nth_param(n + 1).unwrap().into_int_value());
                cg.split = Some((locals[0].slot, locals[params.len() + k].slot, si, sj));
            }
            let index_slot = locals.first().map(|l| l.slot);
            cg.scopes = vec![locals];
            if let Some(cap) = stack_cap {
                let buf = f.get_nth_param(sig.len() as u32 - 1).unwrap().into_pointer_value();
                cg.stack_out = Some((buf, cap));
            }
            let v = cg.expr(body);
            cg.stack_out = None;
            if let Some(sl) = index_slot {
                cg.index_ranges.remove(&sl);
            }
            let v = v?;
            if !cg.terminated() {
                cg.ret(v)?;
            }
            Ok(())
        });
        self.split = outer_split;
        (self.below, self.ge, self.kinded) = facts;
        (self.iota_param, self.rt_caps, self.hdr_pre) = rt_facts;
        r?;
        Ok((f, pts, rt))
    }

    /// `x => T { … }` making records of type `tid` stored flat: a version
    /// writing each field into the record's place among them, `void
    /// (params…, captures…, ptr place)` (`place`: where a record's header
    /// would be before its fields), no record made, copied and freed.
    pub(crate) fn lambda_into(&mut self, e: &Expr, caps: &[(String, Ty)], tid: usize) -> R<Option<FunctionValue<'ctx>>> {
        let ExprKind::Lambda { params, body } = &e.kind else { return Ok(None) };
        let ExprKind::Record { path, .. } = &body.kind else { return Ok(None) };
        if !matches!(self.p.lookup(self.cur_mod, path), Some(Resolved::Type(t)) if t == tid) || self.flat(self.ty_of(body)).is_some() {
            return Ok(None);
        }
        let Some((pts, _)) = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(e)).cloned()) else { return Ok(None) };
        if pts.len() != params.len() || pts.iter().chain(caps.iter().map(|(_, t)| t)).any(|t| matches!(t, Ty::Dyn | Ty::Never)) {
            return Ok(None);
        }
        let names: Vec<(String, Ty)> = params.iter().cloned().zip(pts.iter().copied()).chain(caps.iter().cloned()).collect();
        let mut sig: Vec<BasicMetadataTypeEnum> = names.iter().map(|(_, t)| self.repr(*t).into()).collect();
        sig.push(self.ptr.into());
        self.lambdas += 1;
        let f = self.module.add_function(&format!("_mimic_into_{}", self.lambdas), self.ctx.void_type().fn_type(&sig, false), Some(Linkage::Internal));
        let body_id = id(body.as_ref());
        self.in_new_fn(f, |cg| {
            let mut locals = Vec::new();
            for (i, (name, t)) in names.iter().enumerate() {
                let slot = cg.entry_alloca(*t, name)?;
                cg.b.build_store(slot, f.get_nth_param(i as u32).unwrap()).s()?;
                locals.push(Local { name: name.clone(), slot, ty: *t, owned: false, mutable: false, moves: false, range: None });
            }
            cg.scopes = vec![locals];
            let dst = f.get_nth_param(names.len() as u32).unwrap().into_pointer_value();
            let saved = cg.record_into.replace((body_id, dst));
            let r = cg.expr(body);
            cg.record_into = saved;
            r?;
            cg.b.build_return(None).s()?;
            Ok(())
        })?;
        Ok(Some(f))
    }

    fn lambda_fn(&mut self, e: &Expr) -> R<(FunctionValue<'ctx>, Vec<Ty>, Ty)> {
        let ExprKind::Lambda { params, body } = &e.kind else { return Err("expected a lambda".into()) };
        let (pts, rt) = self
            .cur_spec
            .as_ref()
            .and_then(|s| s.lambdas.get(&id(e)).cloned())
            .unwrap_or_else(|| (vec![Ty::Dyn; params.len()], Ty::Dyn));
        let rt = if rt == Ty::Never { Ty::Dyn } else { rt };
        self.lambdas += 1;
        let f = self.module.add_function(&format!("_mimic_lambda_{}", self.lambdas), self.fn_type(&pts, rt), Some(Linkage::Internal));
        self.in_new_fn(f, |cg| {
            cg.cur_ret = rt;
            cg.ret_what = "lambda result".into();
            let mut locals = Vec::new();
            for (i, (name, pt)) in params.iter().zip(&pts).enumerate() {
                let slot = cg.entry_alloca(*pt, name)?;
                cg.b.build_store(slot, f.get_nth_param(i as u32).unwrap()).s()?;
                locals.push(Local { name: name.clone(), slot, ty: *pt, owned: false, mutable: false, moves: false, range: None });
            }
            cg.scopes = vec![locals];
            let v = cg.expr(body)?;
            if !cg.terminated() {
                cg.ret(v)?;
            }
            Ok(())
        })?;
        Ok((f, pts, rt))
    }

    /// `x ▷ evolve(n, step)` as a loop: `step` (a lambda) compiled as a
    /// typed function taking the state and its captured variables.
    fn evolve_loop(&mut self, x: &Expr, n: &Expr, step: &Expr, st: Ty) -> R<V<'ctx>> {
        let ExprKind::Lambda { params, body } = &step.kind else { return Err("internal compiler error: evolve step".into()) };
        let i64t = self.ctx.i64_type();
        let x0 = self.expr(x)?;
        let x0 = self.as_ty(x0, st, "evolve state")?;
        // the loop owns its state (each step's result replaces it)
        let x0 = self.own(x0)?;
        let nv = self.expr(n)?;
        let nv = self.to_i64(nv)?;
        let neg = self.b.build_int_compare(IntPredicate::SLT, nv, i64t.const_zero(), "").s()?;
        self.panic_if(neg, "evolve: the number of steps cannot be negative")?;
        let caps = self.captures(params, body);
        let mut capv = Vec::new();
        for (name, t) in &caps {
            let l = self.lookup(name).ok_or("internal error: captured variable")?;
            let (slot, lt) = (l.slot, l.ty);
            let bv = self.b.build_load(self.repr(lt), slot, name).s()?;
            let v = self.as_ty(self.val_of(bv, lt, false), *t, name)?;
            capv.push(v);
        }
        // a record on the heap is handed to the step, which may change it
        // in place (it holds the only reference); anything else is lent
        // (and a list of flat records: `ps ¨ move` then writes each record
        // over the old one)
        let own_state = ((matches!(st, Ty::Obj(_) | Ty::Tup(_)) && self.flat(st).is_none()) || self.flat_list(st)) && self.in_place_ok();
        let (f, _, _) = self.lambda_fn_owning(step, &caps, own_state)?;
        let fun = self.cur_fn.unwrap();
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "evolve");
        let spares = matches!(st, Ty::Arr(..)) || (matches!(st, Ty::Obj(_)) && self.flat(st).is_none());
        if spares {
            self.loop_spares(true)?;
        }
        let count_flag = self.count_loop()?;
        let body_bb = self.ctx.append_basic_block(fun, "evolve_step");
        let done = self.ctx.append_basic_block(fun, "evolve_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let xp = self.b.build_phi(self.repr(st), "x").s()?;
        let i = ip.as_basic_value().into_int_value();
        let more = self.b.build_int_compare(IntPredicate::SLT, i, nv, "").s()?;
        self.b.build_conditional_branch(more, body_bb, done).s()?;
        self.b.position_at_end(body_bb);
        let cur = self.val_of(xp.as_basic_value(), st, true);
        let mut argv: Vec<BasicMetadataValueEnum> = vec![self.basic(cur).into()];
        argv.extend(capv.iter().map(|v| BasicMetadataValueEnum::from(self.basic(*v))));
        let counted = self.count_step(count_flag)?;
        let r = self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().ok_or("evolve: step returns nothing")?;
        let next = self.val_of(r, st, true);
        let next = self.as_ty(next, st, "evolve state")?;
        if !own_state {
            self.drop_tmp(cur)?;
        }
        self.count_step_end(counted)?;
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(head).s()?;
        ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        xp.add_incoming(&[(&self.basic(x0), pre), (&self.basic(next), latch)]);
        self.b.position_at_end(done);
        if spares {
            self.loop_spares(false)?;
        }
        for v in capv {
            self.drop_tmp(v)?;
        }
        Ok(self.val_of(xp.as_basic_value(), st, true))
    }

    /// The state type of `x ▷ evolve/settle(step …)` when the step takes and
    /// gives back x's type (a known one).
    fn state_type(&self, x: &Expr, step: &Expr) -> Option<Ty> {
        let t = self.ty_of(x);
        if matches!(t, Ty::Dyn | Ty::Map(_) | Ty::Never | Ty::Unit) {
            return None;
        }
        let (pts, rt) = self.cur_spec.as_ref()?.lambdas.get(&id(step)).cloned()?;
        let p0 = *pts.first()?;
        // x may be the same record with list lengths known (`[x]`): the
        // step's type is the state's, and x converts to it
        // (and a list of known length becomes the step's list of any length)
        let same = p0 == t
            || matches!((p0, t), (Ty::Obj(a), Ty::Obj(b)) if types::obj_tid(a) == types::obj_tid(b))
            || matches!((p0, t), (Ty::Arr(a, 0), Ty::Arr(b, _)) if a == b);
        (same && rt == p0).then_some(p0)
    }

    /// `x ▷ settle(step, done)` whose step keeps the state's type: a loop
    /// here, `done` asked before each step, as the runtime's mim_settle; a
    /// record state is handed to the step owned (as in evolve_loop).
    fn settle_loop(&mut self, x: &Expr, step: &Expr, done: &Expr, st: Ty) -> R<V<'ctx>> {
        let (ExprKind::Lambda { params: sp, body: sb }, ExprKind::Lambda { params: dp, body: db }) = (&step.kind, &done.kind) else {
            return Err("internal compiler error: settle".into());
        };
        let x0 = self.expr(x)?;
        let x0 = self.as_ty(x0, st, "settle state")?;
        let x0 = self.own(x0)?;
        let load_caps = |cg: &mut Self, caps: &[(String, Ty)]| -> R<Vec<V<'ctx>>> {
            let mut out = Vec::new();
            for (name, t) in caps {
                let l = cg.lookup(name).ok_or("internal error: captured variable")?;
                let (slot, lt) = (l.slot, l.ty);
                let bv = cg.b.build_load(cg.repr(lt), slot, name).s()?;
                out.push(cg.as_ty(cg.val_of(bv, lt, false), *t, name)?);
            }
            Ok(out)
        };
        let scaps = self.captures(sp, sb);
        let dcaps = self.captures(dp, db);
        let sv = load_caps(self, &scaps)?;
        let dv = load_caps(self, &dcaps)?;
        let own_state = matches!(st, Ty::Obj(_) | Ty::Tup(_)) && self.flat(st).is_none() && self.in_place_ok();
        let (sf, _, _) = self.lambda_fn_owning(step, &scaps, own_state)?;
        let (df, _, _) = self.lambda_fn_with(done, &dcaps)?;
        let fun = self.cur_fn.unwrap();
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "settle");
        let spares = matches!(st, Ty::Arr(..)) || (matches!(st, Ty::Obj(_)) && self.flat(st).is_none());
        if spares {
            self.loop_spares(true)?;
        }
        let count_flag = self.count_loop()?;
        let body_bb = self.ctx.append_basic_block(fun, "settle_step");
        let out_bb = self.ctx.append_basic_block(fun, "settle_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let xp = self.b.build_phi(self.repr(st), "x").s()?;
        let cur = self.val_of(xp.as_basic_value(), st, true);
        let mut dargs: Vec<BasicMetadataValueEnum> = vec![self.basic(cur).into()];
        dargs.extend(dv.iter().map(|v| BasicMetadataValueEnum::from(self.basic(*v))));
        let d = self.b.build_call(df, &dargs, "").s()?.try_as_basic_value().basic().ok_or("settle: done gives nothing")?;
        let stop = self.val_of(d, self.ty_of(db), true);
        let stop = self.truth(stop)?;
        self.b.build_conditional_branch(stop, out_bb, body_bb).s()?;
        self.b.position_at_end(body_bb);
        let mut sargs: Vec<BasicMetadataValueEnum> = vec![self.basic(cur).into()];
        sargs.extend(sv.iter().map(|v| BasicMetadataValueEnum::from(self.basic(*v))));
        let counted = self.count_step(count_flag)?;
        let r = self.b.build_call(sf, &sargs, "").s()?.try_as_basic_value().basic().ok_or("settle: step gives nothing")?;
        let next = self.val_of(r, st, true);
        let next = self.as_ty(next, st, "settle state")?;
        if !own_state {
            self.drop_tmp(cur)?;
        }
        self.count_step_end(counted)?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(head).s()?;
        xp.add_incoming(&[(&self.basic(x0), pre), (&self.basic(next), latch)]);
        self.b.position_at_end(out_bb);
        if spares {
            self.loop_spares(false)?;
        }
        for v in sv.into_iter().chain(dv) {
            self.drop_tmp(v)?;
        }
        Ok(self.val_of(xp.as_basic_value(), st, true))
    }

    /// `xs ▷ gather(f)` (`trail`: every running value, a new list) with `f`
    /// a typed lambda over the list's numbers, left to right as the
    /// runtime's fold_range: an empty list stops the program (`gather`, as
    /// the runtime does) or gives an empty list (`trail`).
    fn typed_fold(&mut self, trail: bool, xs: &Expr, f: &Expr, el: El) -> R<V<'ctx>> {
        let ExprKind::Lambda { params, body } = &f.kind else { return Err("internal compiler error: fold".into()) };
        let i64t = self.ctx.i64_type();
        let t = Ty::of_el(el);
        let et = self.repr(t);
        let list = self.expr(xs)?;
        let list = self.as_ty(list, Ty::Arr(el, 0), "fold list")?;
        let list = self.own(list)?;
        let (n, data) = self.vec_header(list, el)?;
        let data = data.into_pointer_value();
        let caps = self.captures(params, body);
        let mut capv = Vec::new();
        for (name, ct) in &caps {
            let l = self.lookup(name).ok_or("internal error: captured variable")?;
            let (slot, lt) = (l.slot, l.ty);
            let bv = self.b.build_load(self.repr(lt), slot, name).s()?;
            capv.push(self.as_ty(self.val_of(bv, lt, false), *ct, name)?);
        }
        let (lf, _, _) = self.lambda_fn_with(f, &caps)?;
        let fun = self.cur_fn.unwrap();
        let empty_bb = self.ctx.append_basic_block(fun, "fold_empty");
        let start_bb = self.ctx.append_basic_block(fun, "fold_start");
        let is_empty = self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(is_empty, empty_bb, start_bb).s()?;
        // an empty list
        self.b.position_at_end(empty_bb);
        let empty_end;
        let empty_v = if trail {
            let v = self.alloc_vec(if el == El::F64 { 1 } else { 0 }, i64t.const_zero())?;
            // (what the loop would have released at its end)
            for c in &capv {
                self.drop_tmp(*c)?;
            }
            self.drop_tmp(list)?;
            empty_end = self.b.get_insert_block().unwrap();
            Some(v)
        } else {
            let m = self.cstring("gather of an empty array: there is no first value to start from")?;
            self.call_rt("mim_panic", &[m.into()])?;
            self.b.build_unreachable().s()?;
            empty_end = empty_bb;
            None
        };
        let done_bb = self.ctx.append_basic_block(fun, "fold_done");
        if empty_v.is_some() {
            self.b.build_unconditional_branch(done_bb).s()?;
        }
        // the first value, then each next one folded in
        self.b.position_at_end(start_bb);
        let x0 = self.b.build_load(et, data, "x0").s()?;
        let out = if trail {
            let o = self.alloc_vec(if el == El::F64 { 1 } else { 0 }, n)?;
            let od = self.data_of(o)?.into_pointer_value();
            self.b.build_store(od, x0).s()?;
            Some((o, od))
        } else {
            None
        };
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "fold");
        let step_bb = self.ctx.append_basic_block(fun, "fold_step");
        let end_bb = self.ctx.append_basic_block(fun, "fold_end");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let accp = self.b.build_phi(et, "acc").s()?;
        let i = ip.as_basic_value().into_int_value();
        let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
        self.b.build_conditional_branch(more, step_bb, end_bb).s()?;
        self.b.position_at_end(step_bb);
        let xp = unsafe { self.b.build_in_bounds_gep(et, data, &[i], "").s()? };
        let x = self.b.build_load(et, xp, "x").s()?;
        let mut argv: Vec<BasicMetadataValueEnum> = vec![accp.as_basic_value().into(), x.into()];
        argv.extend(capv.iter().map(|v| BasicMetadataValueEnum::from(self.basic(*v))));
        let next = self.b.build_call(lf, &argv, "").s()?.try_as_basic_value().basic().ok_or("fold: the lambda gives nothing")?;
        if let Some((_, od)) = out {
            let op = unsafe { self.b.build_in_bounds_gep(et, od, &[i], "").s()? };
            self.b.build_store(op, next).s()?;
        }
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(head).s()?;
        ip.add_incoming(&[(&i64t.const_int(1, false), pre), (&i1, latch)]);
        accp.add_incoming(&[(&x0, pre), (&next, latch)]);
        self.b.position_at_end(end_bb);
        for v in capv {
            self.drop_tmp(v)?;
        }
        self.drop_tmp(list)?;
        let full = match out {
            Some((o, _)) => o,
            None => self.val_of(accp.as_basic_value(), t, false),
        };
        let full_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done_bb).s()?;
        self.b.position_at_end(done_bb);
        match empty_v {
            Some(ev) => {
                let phi = self.b.build_phi(self.ptr, "trail").s()?;
                phi.add_incoming(&[(&self.basic(ev), empty_end), (&self.basic(full), full_end)]);
                Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
            }
            None => Ok(full),
        }
    }

    /// The outer variables a lambda's body uses: captured by value.
    fn captures(&self, params: &[String], body: &Expr) -> Vec<(String, Ty)> {
        let mut seen: Vec<(String, Ty)> = Vec::new();
        body.walk(&mut |x| {
            if let ExprKind::Path(path) = &x.kind
                && path.len() == 1
                && !params.contains(&path[0])
                && !seen.iter().any(|(n, _)| n == &path[0])
                && let Some(l) = self.lookup(&path[0])
            {
                seen.push((l.name.clone(), l.ty));
            }
        });
        seen
    }

    /// A descriptor `{ name, code, arity, pure }` for a function value.
    /// A function value's descriptor; `mode`: 0 effects in order, 1 pure, 2
    /// effects that may overlap (see `each_mode`).
    fn fn_desc(&mut self, name: &str, code: FunctionValue<'ctx>, arity: usize, mode: u32) -> PointerValue<'ctx> {
        let i32t = self.ctx.i32_type();
        let st = self.ctx.struct_type(&[self.ptr.into(), self.ptr.into(), i32t.into(), i32t.into()], false);
        let nm = self.global_cstr(name);
        let init = st.const_named_struct(&[
            nm.into(),
            self.fn_addr(code).into(),
            i32t.const_int(arity as u64, false).into(),
            i32t.const_int(mode as u64, false).into(),
        ]);
        let g = self.module.add_global(st, None, "fndesc");
        g.set_linkage(Linkage::Internal);
        g.set_constant(true);
        g.set_initializer(&init);
        self.gaddr(g)
    }

    /// `mim_closure(desc, n, env)`: a function value capturing `env` (by value).
    fn make_closure(&mut self, desc: PointerValue<'ctx>, env: &[V<'ctx>]) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let n = env.len();
        // capturing nothing: one immortal value, made the first time (as a
        // list of literals is). `run(b, p, x => alpha(x) or digit(x))` in
        // a loop made and freed one at every call (`tokenize`)
        if n == 0
            && let Some(f) = self.cur_fn
        {
            let g = self.module.add_global(self.ptr, None, "fnval");
            g.set_linkage(Linkage::Internal);
            g.set_initializer(&self.ptr.const_null());
            let slot = self.gaddr(g);
            let cached = self.b.build_load(self.ptr, slot, "fnval").s()?;
            inkwell::values::BasicValue::as_instruction_value(&cached).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
            let cached = cached.into_pointer_value();
            let pre = self.b.get_insert_block().unwrap();
            let build_bb = self.ctx.append_basic_block(f, "fnval_build");
            let done_bb = self.ctx.append_basic_block(f, "fnval_done");
            let have = self.b.build_is_not_null(cached, "").s()?;
            self.b.build_conditional_branch(have, done_bb, build_bb).s()?;
            self.b.position_at_end(build_bb);
            let built = self.call_rt_ptr("mim_closure", &[desc.into(), i64t.const_zero().into(), self.ptr.const_null().into()])?;
            let V::P(published, _) = self.call_rt_ptr("mim_lit_list", &[slot.into(), self.basic(built).into()])? else { unreachable!() };
            let build_end = self.b.get_insert_block().unwrap();
            self.b.build_unconditional_branch(done_bb).s()?;
            self.b.position_at_end(done_bb);
            let phi = self.b.build_phi(self.ptr, "fnval").s()?;
            phi.add_incoming(&[(&cached, pre), (&published, build_end)]);
            return Ok(V::P(phi.as_basic_value().into_pointer_value(), true));
        }
        let arr = if n == 0 {
            self.ptr.const_null()
        } else {
            let arr_ty = self.ptr.array_type(n as u32);
            let arr = self.entry_alloca_ty(arr_ty.into(), "env")?;
            for (i, v) in env.iter().enumerate() {
                let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                self.b.build_store(slot, self.basic(*v)).s()?;
            }
            arr
        };
        self.call_rt_ptr("mim_closure", &[desc.into(), i64t.const_int(n as u64, false).into(), arr.into()])
    }

    /// `mim_closure_checked(pure, effects, n, env)`: the same, pure when the
    /// function values in `env` are.
    fn make_closure_checked(&mut self, pure: PointerValue<'ctx>, effects: PointerValue<'ctx>, env: &[V<'ctx>]) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let n = env.len();
        let arr_ty = self.ptr.array_type(n as u32);
        let arr = self.entry_alloca_ty(arr_ty.into(), "env")?;
        for (i, v) in env.iter().enumerate() {
            let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
            self.b.build_store(slot, self.basic(*v)).s()?;
        }
        self.call_rt_ptr("mim_closure_checked", &[pure.into(), effects.into(), i64t.const_int(n as u64, false).into(), arr.into()])
    }

    /// A lambda as a value: a closure over the variables it uses.
    fn closure_value(&mut self, e: &Expr) -> R<V<'ctx>> {
        let ExprKind::Lambda { params, body } = &e.kind else { return Err("expected a lambda".into()) };
        let caps = self.captures(params, body);
        let (pts, _) = self
            .cur_spec
            .as_ref()
            .and_then(|s| s.lambdas.get(&id(e)).cloned())
            .unwrap_or_else(|| (vec![Ty::Dyn; params.len()], Ty::Dyn));
        self.lambdas += 1;
        let code = self.module.add_function(
            &format!("_mimic_closure_{}", self.lambdas),
            self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false),
            Some(Linkage::Internal),
        );
        let caps2 = caps.clone();
        let params2 = params.clone();
        // (a captured list of numbers written in the program stays known)
        let consts: Vec<Option<std::rc::Rc<[i64]>>> = caps.iter().map(|(n, _)| self.lookup(n).filter(|l| !l.mutable).and_then(|l| self.const_slots.get(&l.slot).cloned())).collect();
        self.in_new_fn(code, |cg| {
            cg.cur_ret = Ty::Dyn;
            cg.ret_what = "lambda result".into();
            let env = code.get_nth_param(0).unwrap().into_pointer_value();
            let args = code.get_nth_param(1).unwrap().into_pointer_value();
            let mut locals = Vec::new();
            let mut bind = |cg: &mut Self, base: PointerValue<'ctx>, i: usize, name: &str, t: Ty| -> R<()> {
                let at = unsafe { cg.b.build_in_bounds_gep(cg.ptr, base, &[cg.ctx.i64_type().const_int(i as u64, false)], "").s()? };
                let p = cg.b.build_load(cg.ptr, at, name).s()?;
                cg.assume_live(p, t)?;
                let v = cg.as_ty(V::P(p.into_pointer_value(), false), t, "lambda argument")?;
                let owned = matches!(v, V::P(_, true));
                let slot = cg.entry_alloca(t, name)?;
                cg.b.build_store(slot, cg.basic(v)).s()?;
                locals.push(Local { name: name.to_string(), slot, ty: t, owned, mutable: false, moves: false, range: None });
                Ok(())
            };
            for (i, name) in params2.iter().enumerate() {
                bind(cg, args, i, name, pts.get(i).copied().unwrap_or(Ty::Dyn))?;
            }
            for (j, (name, t)) in caps2.iter().enumerate() {
                bind(cg, env, j, name, *t)?;
            }
            for (l, xs) in locals[params2.len()..].iter().zip(&consts) {
                if let Some(xs) = xs {
                    cg.const_slots.insert(l.slot, xs.clone());
                }
            }
            cg.scopes = vec![locals];
            let v = cg.expr(body)?;
            if !cg.terminated() {
                cg.ret(v)?;
            }
            Ok(())
        })?;
        // `¨` runs in parallel when the function is pure or its effects may overlap
        let mode = self.each_mode(e) as u32;
        let desc = self.fn_desc("lambda", code, params.len(), mode);
        // pure only if the functions it captures are: checked when it is made
        let effects_desc = if mode > 0 && !caps.is_empty() { Some(self.fn_desc("lambda", code, params.len(), 0)) } else { None };
        let mut env = Vec::new();
        for (name, _) in &caps {
            let l = self.lookup(name).ok_or("internal error: captured variable")?;
            let (slot, lt) = (l.slot, l.ty);
            let bv = self.b.build_load(self.repr(lt), slot, name).s()?;
            env.push(self.boxed(self.val_of(bv, lt, false))?);
        }
        let r = match effects_desc {
            Some(other) => self.make_closure_checked(desc, other, &env)?,
            None => self.make_closure(desc, &env)?,
        };
        for v in env {
            self.drop_tmp(v)?;
        }
        Ok(r)
    }

    /// A named function as a value.
    fn fn_value(&mut self, fid: usize) -> R<V<'ctx>> {
        let n = self.p.fns[fid].arity();
        self.spec_value(&(fid, vec![Ty::Dyn; n]))
    }

    /// One specialisation of a function as a value (boxed arguments and result).
    fn spec_value(&mut self, k: &Key) -> R<V<'ctx>> {
        let fid = k.0;
        let key = format!("fn:{fid}:{:?}", k.1);
        let desc = match self.fn_descs.get(&key) {
            Some(d) => *d,
            None => {
                let n = self.p.fns[fid].arity();
                let k: Key = k.clone();
                let kind = self.kind_for(fid);
                let inner = self.thunk(&k, kind)?;
                let code = self.module.add_function(
                    &format!("{}$value", self.p.fns[fid].symbol),
                    self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false),
                    Some(Linkage::Internal),
                );
                self.in_new_fn(code, |cg| {
                    let args = code.get_nth_param(1).unwrap().into_pointer_value();
                    let mut av: Vec<BasicMetadataValueEnum> = Vec::new();
                    for i in 0..n {
                        let at = unsafe { cg.b.build_in_bounds_gep(cg.ptr, args, &[cg.ctx.i64_type().const_int(i as u64, false)], "").s()? };
                        av.push(cg.b.build_load(cg.ptr, at, "").s()?.into());
                    }
                    let r = cg.b.build_call(inner, &av, "").s()?.try_as_basic_value().basic().unwrap();
                    cg.b.build_return(Some(&r)).s()?;
                    Ok(())
                })?;
                let name = self.p.fn_path(fid).join("::");
                let mode = if self.purity.fns[fid] { 1 } else if self.purity.overlap[fid] { 2 } else { 0 };
                let d = self.fn_desc(&name, code, n, mode);
                self.fn_descs.insert(key, d);
                d
            }
        };
        self.make_closure(desc, &[])
    }

    /// An operator as a value: `(+)`.
    fn op_value(&mut self, op: mimic_syntax::ast::BinOp) -> R<V<'ctx>> {
        let key = format!("op:{}", op as i32);
        let desc = match self.fn_descs.get(&key) {
            Some(d) => *d,
            None => {
                let code = self.module.add_function(
                    &format!("_mimic_op_{}", op as i32),
                    self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false),
                    Some(Linkage::Internal),
                );
                self.in_new_fn(code, |cg| {
                    let args = code.get_nth_param(1).unwrap().into_pointer_value();
                    let mut av: Vec<BasicMetadataValueEnum> = vec![cg.i32c(op as i32)];
                    for i in 0..2u64 {
                        let at = unsafe { cg.b.build_in_bounds_gep(cg.ptr, args, &[cg.ctx.i64_type().const_int(i, false)], "").s()? };
                        av.push(cg.b.build_load(cg.ptr, at, "").s()?.into());
                    }
                    let r = cg.call_rt("mim_binop", &av)?.unwrap();
                    cg.b.build_return(Some(&r)).s()?;
                    Ok(())
                })?;
                let d = self.fn_desc(&format!("({op:?})"), code, 2, 1);
                self.fn_descs.insert(key, d);
                d
            }
        };
        self.make_closure(desc, &[])
    }

    /// Call a function value: `mim_call(f, n, args)`.
    fn call_value(&mut self, f: V<'ctx>, args: &[Expr], ty: Ty) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let f = self.boxed(f)?;
        let mut vals = Vec::new();
        for a in args {
            let v = self.expr(a)?;
            vals.push(self.boxed(v)?);
        }
        let n = vals.len();
        let arr = if n == 0 {
            self.ptr.const_null()
        } else {
            let arr_ty = self.ptr.array_type(n as u32);
            let arr = self.entry_alloca_ty(arr_ty.into(), "args")?;
            for (i, v) in vals.iter().enumerate() {
                let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                self.b.build_store(slot, self.basic(*v)).s()?;
            }
            arr
        };
        let r = self.call_rt_ptr("mim_call", &[self.basic(f).into(), self.i32c(n as i32), arr.into()])?;
        for v in vals {
            self.drop_tmp(v)?;
        }
        self.drop_tmp(f)?;
        self.as_ty(r, ty, "call result")
    }

    /// A boxed-ABI wrapper around a typed lambda (for `¨`).
    /// `xs ¨ f ¨ g ¨ …` with pure functions (named, or lambdas capturing
    /// nothing): `xs ¨ (x => … g(f(x)))`, one pass and no list between the
    /// stages; each element goes through all of them while it is at hand.
    /// A stage that consumes its record (owned.rs) takes the last stage's
    /// result over, so `with` updates it in place.
    fn each_chain(&mut self, e: &Expr, ty: Ty) -> R<Option<V<'ctx>>> {
        if self.screen_rows(ty) || !self.heap_ok() {
            return Ok(None);
        }
        // the stages, outermost first: (the ¨ expression, its function)
        let mut stages: Vec<(&Expr, &Expr)> = Vec::new();
        let mut cur = e;
        while let ExprKind::Prim { prim: Prim::Each, args } = &cur.kind {
            if args.len() != 2 || !self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]) {
                break;
            }
            let ok = match &args[1].kind {
                ExprKind::Lambda { params, body } => params.len() == 1 && self.captures(params, body).is_empty(),
                ExprKind::Path(path) => {
                    !(path.len() == 1 && self.lookup(&path[0]).is_some())
                        && matches!(self.p.lookup(self.cur_mod, path), Some(Resolved::Fn(f)) if matches!(self.p.fns[f].kind, FnKind::User(_)))
                        && self.cur_spec.as_ref().is_some_and(|sp| sp.calls.contains_key(&id(cur)))
                }
                _ => false,
            };
            if !ok {
                break;
            }
            stages.push((cur, &args[1]));
            let ExprKind::Prim { args, .. } = &cur.kind else { unreachable!() };
            cur = &args[0];
        }
        if stages.len() < 2 {
            return Ok(None);
        }
        stages.reverse(); // innermost first
        let base = cur;
        // a stage as a boxed-ABI function: (thunk, takes its element over)
        let mut thunks = Vec::new();
        for (i, (se, f)) in stages.iter().enumerate() {
            let t = match &f.kind {
                ExprKind::Lambda { .. } => (self.lambda_thunk(f)?, false),
                _ => {
                    let ExprKind::Path(path) = &f.kind else { unreachable!() };
                    let fid = self.resolve_fn(path)?;
                    let k = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(*se)).cloned()).ok_or("internal error: untyped ¨ stage")?;
                    let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                    // (after the first stage, every element is one of our own)
                    if i > 0 && self.consumed(&k) == [true] { (self.thunk_with(&k, kind, true)?, true) } else { (self.thunk(&k, kind)?, false) }
                }
            };
            thunks.push(t);
        }
        // numbers in: the first stage on the number itself
        let raw_first = match (fuse::num_el(self.ty_of(base)), &stages[0].1.kind) {
            (Some(el @ (El::I64 | El::F64)), ExprKind::Lambda { .. }) => {
                let et = if el == El::F64 { Ty::F64 } else { Ty::I64 };
                let (lf, pts, rt) = self.lambda_fn(stages[0].1)?;
                (pts.len() == 1 && pts[0] == et).then_some((lf, et, rt, false, el))
            }
            (Some(el @ (El::I64 | El::F64)), ExprKind::Path(path)) => {
                let et = if el == El::F64 { Ty::F64 } else { Ty::I64 };
                let fid = self.resolve_fn(path)?;
                let k = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(stages[0].0)).cloned()).ok_or("internal error: untyped ¨ stage")?;
                if self.spec(&k)?.params == [et] {
                    let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                    let f = self.request(&k, kind)?;
                    Some((f, et, self.spec(&k)?.ret, kind == Kind::Native, el))
                } else {
                    None
                }
            }
            _ => None,
        };
        // records stored flat in, or wanted out (fuse.rs): each element made
        // a record for the stages, and theirs stored flat
        let recs_in = match &base.kind {
            ExprKind::Path(p) if p.len() == 1 => self.lookup(&p[0]).filter(|l| self.recs_slots.contains_key(&l.slot)).map(|l| (l.slot, l.owned && self.move_at.contains(&id(base)))),
            _ => None,
        };
        let recs_out = match ty {
            Ty::Arr(El::Obj(oid), _) if self.recs_out == Some(id(e)) && raw_first.is_none() => self.recs_fields(types::obj_tid(oid)).map(|_| self.desc(types::obj_tid(oid), None)),
            _ => None,
        };
        if raw_first.is_none() && (recs_in.is_some() || recs_out.is_some()) {
            let (a, handed) = match recs_in {
                Some((slot, moved)) => {
                    let a = self.b.build_load(self.ptr, slot, "recs").s()?.into_pointer_value();
                    // (handed over: the variable left empty)
                    if moved {
                        self.b.build_store(slot, self.ptr.const_null()).s()?;
                    }
                    (a, moved)
                }
                None => {
                    let a = self.expr(base)?;
                    let a = self.own(self.boxed(a)?)?;
                    (self.basic(a).into_pointer_value(), true)
                }
            };
            // (the list's own reference for the call, which lets it go)
            if !handed {
                self.own(V::P(a, false))?;
            }
            let mut own = false;
            if let ExprKind::Path(path) = &stages[0].1.kind {
                let fid = self.resolve_fn(path)?;
                let k = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(stages[0].0)).cloned()).ok_or("internal error: untyped ¨ stage")?;
                if self.consumed(&k) == [true] {
                    let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                    thunks[0] = (self.thunk_with(&k, kind, true)?, true);
                    own = true;
                }
            }
            let comp = self.chain_comp(&thunks, None)?;
            // flat records handed over into flat records of the same kind,
            // each taken over by the stages: changed in place by a loop of
            // our own while the list is held once (fuse.rs recs_chain)
            if let (Some((_, true)), Some(od), true, Ty::Arr(El::Obj(oid), _)) = (recs_in, recs_out, own, ty)
                && let Some(nf) = self.recs_fields(types::obj_tid(oid))
                && self.recs_slots.get(&recs_in.unwrap().0) == Some(&types::obj_tid(oid))
            {
                let i64t = self.ctx.i64_type();
                let hdr = self.val_ty();
                let rc = self.b.build_load(i64t, self.b.build_struct_gep(hdr, a, 0, "").s()?, "rc").s()?;
                inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
                let f = self.cur_fn.ok_or("internal compiler error: outside a function")?;
                let (here, rt_bb, join) = (self.ctx.append_basic_block(f, "recs_here"), self.ctx.append_basic_block(f, "recs_rt"), self.ctx.append_basic_block(f, "recs_join"));
                self.b.build_conditional_branch(once, here, rt_bb).s()?;
                self.b.position_at_end(here);
                let len = self.b.build_load(i64t, self.b.build_struct_gep(hdr, a, 3, "").s()?, "len").s()?.into_int_value();
                let n = self.b.build_int_unsigned_div(len, i64t.const_int(nf, false), "").s()?;
                // (stages that only change number fields from the fields:
                // each given the fields where they are, no record)
                let mut field_stages = Vec::new();
                for (se, sf) in stages.iter() {
                    let ExprKind::Path(_) = &sf.kind else { break };
                    let Some(k) = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(*se)).cloned()) else { break };
                    match self.recs_field_stage(&k, types::obj_tid(oid))? {
                        Some(g) => field_stages.push(g),
                        None => break,
                    }
                }
                if field_stages.len() == stages.len() {
                    self.recs_chain_fields(a, n, nf, &field_stages)?;
                } else {
                    self.recs_chain(a, n, nf, od, comp)?;
                }
                let here_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(join).s()?;
                self.b.position_at_end(rt_bb);
                let ef = self.module.get_function("mim_each_recs").unwrap_or_else(|| {
                    let i32t = self.ctx.i32_type();
                    self.module.add_function("mim_each_recs", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), i32t.into(), i32t.into(), self.ptr.into()], false), Some(Linkage::External))
                });
                let r = self.b.build_call(ef, &[a.into(), self.fn_addr(comp).into(), self.i32c(1), self.i32c(1), od.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                let rt_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(join).s()?;
                self.b.position_at_end(join);
                let phi = self.b.build_phi(self.ptr, "recs").s()?;
                phi.add_incoming(&[(&a, here_end), (&r, rt_end)]);
                self.recs_made = true;
                return Ok(Some(V::P(phi.as_basic_value().into_pointer_value(), true)));
            }
            let od = recs_out.unwrap_or(self.ptr.const_null());
            let f = self.module.get_function("mim_each_recs").unwrap_or_else(|| {
                let i32t = self.ctx.i32_type();
                self.module.add_function("mim_each_recs", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), i32t.into(), i32t.into(), self.ptr.into()], false), Some(Linkage::External))
            });
            let r = self.b.build_call(f, &[a.into(), self.fn_addr(comp).into(), self.i32c(1), self.i32c(own as i32), od.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            if recs_out.is_some() {
                self.recs_made = true;
                return Ok(Some(V::P(r, true)));
            }
            return Ok(Some(self.as_ty(V::P(r, true), ty, "primitive result")?));
        }
        let a = self.expr(base)?;
        let a = self.boxed(a)?;
        // a list of our own into a first stage that consumes: its elements
        // are handed over (mim_each_own), so the first `with` is in place too
        let mut own_first = false;
        if raw_first.is_none()
            && matches!(a, V::P(_, true))
            && let ExprKind::Path(path) = &stages[0].1.kind
        {
            let fid = self.resolve_fn(path)?;
            let k = self.cur_spec.as_ref().and_then(|sp| sp.calls.get(&id(stages[0].0)).cloned()).ok_or("internal error: untyped ¨ stage")?;
            if self.consumed(&k) == [true] {
                let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                thunks[0] = (self.thunk_with(&k, kind, true)?, true);
                own_first = true;
            }
        }
        let first_raw = match raw_first {
            Some((target, et, rt, depth, _)) => Some(self.raw_thunk(target, et, rt, depth)?),
            None => None,
        };
        let comp = self.chain_comp(&thunks, first_raw)?;
        let r = match raw_first {
            Some((_, _, _, _, el)) => {
                let dt = if el == El::F64 { 1 } else { 0 };
                self.call_rt_ptr("mim_each_raw", &[self.basic(a).into(), self.fn_addr(comp).into(), self.i32c(dt), self.i32c(1)])?
            }
            None if own_first => {
                let r = self.call_rt_ptr("mim_each_own", &[self.basic(a).into(), self.fn_addr(comp).into(), self.i32c(1)])?;
                return Ok(Some(self.as_ty(r, ty, "primitive result")?)); // (the list was handed over)
            }
            None => self.call_rt_ptr("mim_each", &[self.basic(a).into(), self.fn_addr(comp).into(), self.i32c(1)])?,
        };
        self.drop_tmp(a)?;
        Ok(Some(self.as_ty(r, ty, "primitive result")?))
    }

    /// The function applying a chain's stages one after another (the first
    /// one `first_raw` when it takes a number's bits).
    fn chain_comp(&mut self, thunks: &[(FunctionValue<'ctx>, bool)], first_raw: Option<FunctionValue<'ctx>>) -> R<FunctionValue<'ctx>> {
        self.lambdas += 1;
        let pt: BasicMetadataTypeEnum = if first_raw.is_some() { self.ctx.i64_type().into() } else { self.ptr.into() };
        let comp = self.module.add_function(&format!("_mimic_chain_{}", self.lambdas), self.ptr.fn_type(&[pt], false), Some(Linkage::Internal));
        let first = first_raw.unwrap_or(thunks[0].0);
        let rest: Vec<(FunctionValue<'ctx>, bool)> = thunks[1..].to_vec();
        self.in_new_fn(comp, |cg| {
            let x = comp.get_nth_param(0).unwrap();
            let mut v = cg.b.build_call(first, &[x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            for (t, takes) in &rest {
                let r = cg.b.build_call(*t, &[v.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                if !takes {
                    cg.release(v)?; // lent to the stage: the last stage's result ends here
                }
                v = r;
            }
            cg.b.build_return(Some(&v)).s()?;
            Ok(())
        })?;
        Ok(comp)
    }

    /// A list of screen parts (`[ui::Node[M]]`): what `xs ¨ row` makes in
    /// a `view`.
    pub(crate) fn screen_rows(&self, t: Ty) -> bool {
        let Ty::Arr(El::Obj(id), _) = t else { return false };
        let td = &self.p.types[types::obj_tid(id)];
        let m = &self.p.mods[td.module];
        td.name == "Node" && m.name == "ui" && m.package == "std"
    }

    /// `ptr thunk(i64 bits)`: call `target` (parameter `pt`, i64 or f64,
    /// from the bits as they are; `depth`: a native body) and box its result.
    fn raw_thunk(&mut self, target: FunctionValue<'ctx>, pt: Ty, rt: Ty, depth: bool) -> R<FunctionValue<'ctx>> {
        let name = format!("{}$raw", target.get_name().to_str().unwrap());
        if let Some(f) = self.module.get_function(&name) {
            return Ok(f);
        }
        let i64t = self.ctx.i64_type();
        let f = self.module.add_function(&name, self.ptr.fn_type(&[i64t.into()], false), Some(Linkage::Internal));
        self.in_new_fn(f, |cg| {
            let bits = f.get_nth_param(0).unwrap().into_int_value();
            let a: BasicMetadataValueEnum = if pt == Ty::F64 { cg.b.build_bit_cast(bits, cg.ctx.f64_type(), "").s()?.into() } else { bits.into() };
            let mut args = vec![a];
            if depth {
                args.push(cg.ctx.i32_type().const_zero().into()); // a fresh native stack
            }
            let r = cg.b.build_call(target, &args, "").s()?.try_as_basic_value().basic().unwrap();
            let b = cg.boxed(cg.val_of(r, rt, true))?;
            let bv = cg.basic(b);
            cg.b.build_return(Some(&bv)).s()?;
            Ok(())
        })?;
        Ok(f)
    }

    fn lambda_thunk(&mut self, e: &Expr) -> R<FunctionValue<'ctx>> {
        let (lf, pts, rt) = self.lambda_fn(e)?;
        let pt = pts.first().copied().unwrap_or(Ty::Dyn);
        self.lambdas += 1;
        let f = self.module.add_function(&format!("_mimic_lambda_{}$box", self.lambdas), self.ptr.fn_type(&[self.ptr.into()], false), Some(Linkage::Internal));
        self.in_new_fn(f, |cg| {
            let p = f.get_nth_param(0).unwrap().into_pointer_value();
            let a = cg.as_ty(V::P(p, false), pt, "lambda argument")?;
            let r = cg.b.build_call(lf, &[cg.basic(a).into()], "").s()?.try_as_basic_value().basic().unwrap();
            let b = cg.boxed(cg.val_of(r, rt, true))?;
            let bv = cg.basic(b);
            cg.b.build_return(Some(&bv)).s()?;
            Ok(())
        })?;
        Ok(f)
    }

    /// The argument of a call to the prelude's intrinsic `name` taking one
    /// `match parse_int(s) { Some(v) => a, None => b }` (base 10; `_` for
    /// either arm's pattern): `if is_int(s) { let v = to_int(s); a } else
    /// { b }`, which is what parse_int does, with no `Some` made to be
    /// taken apart at once (a CSV's fields, a million of them). Anything
    /// else: `None`.
    fn match_parse_int(&mut self, scrut: &Expr, arms: &[Arm], ty: Ty) -> R<Option<V<'ctx>>> {
        let ExprKind::Call { callee, args } = &scrut.kind else { return Ok(None) };
        let ExprKind::Path(path) = &callee.kind else { return Ok(None) };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return Ok(None) };
        let m = &self.p.mods[self.p.fns[fid].module];
        if self.p.fns[fid].name != "parse_int" || m.name != "prelude" || m.package != "std" || !matches!(self.p.fns[fid].kind, FnKind::User(_)) {
            return Ok(None);
        }
        let base10 = match args.len() {
            1 => true,
            2 => matches!(args[1].kind, ExprKind::Int(10)),
            _ => false,
        };
        if !base10 || self.ty_of(&args[0]) != Ty::Arr(El::Char, 0) || arms.len() != 2 || arms.iter().any(|a| a.guard.is_some()) {
            return Ok(None);
        }
        // which arm is `Some(…)` and which `None` (or `_`)
        let variant = |cg: &Self, pat: &Pattern| -> Option<&'static str> {
            let Pattern::Variant { path, .. } = pat else { return None };
            let Some(Resolved::Variant(t, v)) = cg.p.lookup(cg.cur_mod, path) else { return None };
            let td = &cg.p.types[t];
            if td.decl.name != "Option" || cg.p.mods[td.module].name != "prelude" {
                return None;
            }
            match td.variants()[v].name.as_str() {
                "Some" => Some("Some"),
                "None" => Some("None"),
                _ => None,
            }
        };
        let (some, none) = match (variant(self, &arms[0].pat), variant(self, &arms[1].pat), &arms[0].pat, &arms[1].pat) {
            (Some("Some"), Some("None") | None, _, p1) if variant(self, p1).is_some() || matches!(p1, Pattern::Wild(_)) => (&arms[0], &arms[1]),
            (Some("None") | None, Some("Some"), p0, _) if variant(self, p0).is_some() || matches!(p0, Pattern::Wild(_)) => (&arms[1], &arms[0]),
            _ => return Ok(None),
        };
        let Pattern::Variant { args: sargs, .. } = &some.pat else { return Ok(None) };
        let [inner] = &sargs[..] else { return Ok(None) };
        if !matches!(inner, Pattern::Bind(..) | Pattern::Wild(_)) {
            return Ok(None);
        }
        let sv = self.expr(&args[0])?;
        let sv = self.boxed(sv)?;
        let sp = self.basic(sv);
        let i64t = self.ctx.i64_type();
        let ok = self.call_rt("mim_is_int_raw", &[sp.into()])?.unwrap().into_int_value();
        let ok = self.b.build_int_compare(IntPredicate::NE, ok, i64t.const_zero(), "").s()?;
        let f = self.cur_fn.unwrap();
        let (some_bb, none_bb, merge) = (self.ctx.append_basic_block(f, "parsed"), self.ctx.append_basic_block(f, "not_parsed"), self.ctx.append_basic_block(f, "parse_end"));
        self.b.build_conditional_branch(ok, some_bb, none_bb).s()?;
        let rt = if ty == Ty::Never { Ty::Dyn } else { ty };
        let mut incoming = Vec::new();
        for (arm, bb, is_some) in [(some, some_bb, true), (none, none_bb, false)] {
            self.b.position_at_end(bb);
            self.scopes.push(Vec::new());
            if is_some && let Pattern::Bind(n, _) = inner {
                let x = self.call_rt("mim_to_int_raw", &[sp.into()])?.unwrap().into_int_value();
                self.bind_local(n, id(inner), V::I(x))?;
            }
            let v = self.expr(&arm.body)?;
            if !self.terminated() {
                let v = self.as_ty(v, rt, "match value")?;
                let v = self.own(v)?;
                let scope = self.scopes.pop().unwrap();
                self.release_scope(&scope)?;
                incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
                self.b.build_unconditional_branch(merge).s()?;
            } else {
                self.scopes.pop();
            }
        }
        self.b.position_at_end(merge);
        if incoming.is_empty() {
            self.b.build_unreachable().s()?;
            self.dead_block();
            return Ok(Some(self.null()));
        }
        let phi = self.b.build_phi(self.repr(rt), "parsev").s()?;
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        self.drop_tmp(sv)?;
        Ok(Some(self.val_of(phi.as_basic_value(), rt, true)))
    }

    fn prelude_call<'e>(&self, e: &'e Expr, name: &str) -> Option<&'e Expr> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        (decl.intrinsic && decl.name == name && self.p.mods[self.p.fns[fid].module].name == "prelude" && args.len() == 1).then(|| &args[0])
    }

    /// `a + b` on texts, `a` owned: `b`'s bytes copied after `a`'s right
    /// here when `a` is held once, its room is known and `b` is short, else
    /// mim_text_add_own. (A text built one piece at a time, as caesar's 10
    /// million letters, called the runtime for each piece, and the loop
    /// read everything again after each call.)
    fn text_add_inline(&mut self, a: PointerValue<'ctx>, b: PointerValue<'ctx>) -> R<V<'ctx>> {
        let (i64t, i8t, vt) = (self.ctx.i64_type(), self.ctx.i8_type(), self.val_ty());
        let f = self.cur_fn.ok_or("internal compiler error: an append outside a function")?;
        let hdr = |s: &mut Self, p: PointerValue<'ctx>, k: u32, name: &str| -> R<IntValue<'ctx>> {
            let v = s.b.build_load(i64t, s.b.build_struct_gep(vt, p, k, "").s()?, name).s()?;
            s.tbaa(v, "header")?;
            Ok(v.into_int_value())
        };
        let rc = self.b.build_load(i64t, self.b.build_struct_gep(vt, a, 0, "").s()?, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let (ka, la) = (hdr(self, a, 1, "kind")?, hdr(self, a, 3, "len")?);
        let (kb, lb) = (hdr(self, b, 1, "kind")?, hdr(self, b, 3, "len")?);
        let room = self.b.build_load(self.ptr, self.b.build_struct_gep(vt, a, 4, "").s()?, "room").s()?;
        self.tbaa(room, "header")?;
        let room_p = room.into_pointer_value();
        let room = self.b.build_ptr_to_int(room_p, i64t, "").s()?;
        // (none recorded: a text in a pool block, whose size its length
        // gives, as the runtime's text_room reads it: text_pool_room, the
        // NUL counted. pieces' `body + frags[k]` called the runtime for
        // every piece)
        let used = self.b.build_int_add(la, i64t.const_int(1, false), "used").s()?;
        let pool = self.text_pool_room(used)?;
        let none = self.b.build_is_null(room_p, "").s()?;
        let room = self.b.build_select(none, pool, room, "room").s()?.into_int_value();
        // a text: dtype MIM_CHAR (3), rank 1
        let text = i64t.const_int(3 | (1 << 32), false);
        let total = self.b.build_int_add(la, lb, "total").s()?;
        let need = self.b.build_int_add(total, i64t.const_int(1, false), "").s()?;
        let conds = [
            self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?,
            self.b.build_int_compare(IntPredicate::EQ, ka, text, "").s()?,
            self.b.build_int_compare(IntPredicate::EQ, kb, text, "").s()?,
            self.b.build_int_compare(IntPredicate::NE, a, b, "").s()?,
            self.b.build_int_compare(IntPredicate::ULE, lb, i64t.const_int(16, false), "").s()?,
            // (need is at least 1: a room not recorded, 0, never passes)
            self.b.build_int_compare(IntPredicate::ULE, need, room, "").s()?,
        ];
        let mut ok = conds[0];
        for c in &conds[1..] {
            ok = self.b.build_and(ok, *c, "").s()?;
        }
        let (fast, one, many, copy, tail, slow, done) = (
            self.ctx.append_basic_block(f, "add_fast"),
            self.ctx.append_basic_block(f, "add_one"),
            self.ctx.append_basic_block(f, "add_many"),
            self.ctx.append_basic_block(f, "add_copy"),
            self.ctx.append_basic_block(f, "add_end"),
            self.ctx.append_basic_block(f, "add_slow"),
            self.ctx.append_basic_block(f, "add_done"),
        );
        self.b.build_conditional_branch(ok, fast, slow).s()?;
        // in place: one byte (a letter) stored, else at most 16 one at a time
        self.b.position_at_end(fast);
        let da = self.data_of(V::P(a, false))?.into_pointer_value();
        let db = self.data_of(V::P(b, false))?.into_pointer_value();
        let dst = unsafe { self.b.build_in_bounds_gep(i8t, da, &[la], "").s()? };
        let single = self.b.build_int_compare(IntPredicate::EQ, lb, i64t.const_int(1, false), "").s()?;
        self.b.build_conditional_branch(single, one, many).s()?;
        self.b.position_at_end(one);
        let byte = self.b.build_load(i8t, db, "").s()?;
        self.tbaa(byte, "elem")?;
        let st = self.b.build_store(dst, byte).s()?;
        self.tbaa(st, "elem")?;
        self.b.build_unconditional_branch(tail).s()?;
        self.b.position_at_end(many);
        let any = self.b.build_int_compare(IntPredicate::NE, lb, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(any, copy, tail).s()?;
        self.b.position_at_end(copy);
        let j = self.b.build_phi(i64t, "j").s()?;
        let jv = j.as_basic_value().into_int_value();
        let byte = self.b.build_load(i8t, unsafe { self.b.build_in_bounds_gep(i8t, db, &[jv], "").s()? }, "").s()?;
        self.tbaa(byte, "elem")?;
        let st = self.b.build_store(unsafe { self.b.build_in_bounds_gep(i8t, dst, &[jv], "").s()? }, byte).s()?;
        self.tbaa(st, "elem")?;
        let jn = self.b.build_int_add(jv, i64t.const_int(1, false), "").s()?;
        let more = self.b.build_int_compare(IntPredicate::ULT, jn, lb, "").s()?;
        j.add_incoming(&[(&i64t.const_zero(), many), (&jn, copy)]);
        self.b.build_conditional_branch(more, copy, tail).s()?;
        self.b.position_at_end(tail);
        let st = self.b.build_store(self.b.build_struct_gep(vt, a, 3, "").s()?, total).s()?;
        self.tbaa(st, "header")?;
        let st = self.b.build_store(unsafe { self.b.build_in_bounds_gep(i8t, da, &[total], "").s()? }, i8t.const_zero()).s()?;
        self.tbaa(st, "elem")?;
        self.b.build_unconditional_branch(done).s()?;
        // shared, a pooled text whose room is not recorded, or a long piece
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_text_add_own", &[a.into(), b.into()])?;
        let r = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ptr, "added").s()?;
        phi.add_incoming(&[(&a, tail), (&r, slow_end)]);
        Ok(V::P(phi.as_basic_value().into_pointer_value(), true))
    }

    /// `contains(lit, x)`, x text: when x is one ASCII letter (a code
    /// given to `char_of`, a letter of a chars view, any text of one byte),
    /// whether `lit` holds it, from two words of bits made when compiling;
    /// else the runtime's `contains` (any other text, or a code that is not
    /// a character, which stops the program as `char_of` does).
    fn letter_in(&mut self, lit: &str, hay: &Expr, x: &Expr) -> R<IntValue<'ctx>> {
        let (i64t, i8t, i32t) = (self.ctx.i64_type(), self.ctx.i8_type(), self.ctx.i32_type());
        let (mut lo, mut hi) = (0u64, 0u64);
        for b in lit.bytes().filter(|b| *b < 128) {
            if b < 64 { lo |= 1 << b } else { hi |= 1 << (b - 64) }
        }
        let f = self.cur_fn.ok_or("internal compiler error: contains outside a function")?;
        // (the byte, whether it is one ASCII letter, and the text when it
        // was made)
        let (c, one, held): (IntValue<'ctx>, IntValue<'ctx>, Option<V<'ctx>>) = if let Some(code) = self.char_of_arg(x) {
            let v = self.expr(code)?;
            let c = self.to_i64(v)?;
            let one = self.b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(128, false), "").s()?;
            (c, one, None)
        } else if let ExprKind::Index { base, index } = &x.kind
            && self.chars_view(base)
            && self.ty_of(index) == Ty::I64
        {
            let c = self.chars_byte(index)?;
            (c, self.ctx.bool_type().const_int(1, false), None)
        } else {
            let v = self.expr(x)?;
            let v = self.boxed(v)?;
            let p = self.basic(v).into_pointer_value();
            let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
            let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
            let b0 = self.b.build_load(i8t, data, "b0").s()?.into_int_value();
            let c = self.b.build_int_z_extend(b0, i64t, "").s()?;
            let len1 = self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_int(1, false), "").s()?;
            let ascii = self.b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(128, false), "").s()?;
            (c, self.b.build_and(len1, ascii, "").s()?, Some(v))
        };
        let (fast, slow, done) = (self.ctx.append_basic_block(f, "letter_in"), self.ctx.append_basic_block(f, "letter_in_text"), self.ctx.append_basic_block(f, "letter_in_done"));
        self.b.build_conditional_branch(one, fast, slow).s()?;
        self.b.position_at_end(fast);
        let low = self.b.build_int_compare(IntPredicate::ULT, c, i64t.const_int(64, false), "").s()?;
        let word = self.b.build_select(low, i64t.const_int(lo, false), i64t.const_int(hi, false), "").s()?.into_int_value();
        let sh = self.b.build_and(c, i64t.const_int(63, false), "").s()?;
        let bit = self.b.build_right_shift(word, sh, false, "").s()?;
        let bit = self.b.build_and(bit, i64t.const_int(1, false), "").s()?;
        let yes = self.b.build_int_compare(IntPredicate::NE, bit, i64t.const_zero(), "").s()?;
        let fast_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let h = self.expr(hay)?;
        let h = self.boxed(h)?;
        let needle = match held {
            Some(v) => self.basic(v).into_pointer_value(),
            None => self.call_rt_ptr("mim_char_of_i64", &[c.into()]).map(|v| self.basic(v).into_pointer_value())?,
        };
        let cf = self.module.get_function("mim_std_contains").unwrap_or_else(|| self.module.add_function("mim_std_contains", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(Linkage::External)));
        let r = self.b.build_call(cf, &[self.basic(h).into(), needle.into()], "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: contains")?;
        let r = self.as_ty(V::P(r.into_pointer_value(), true), Ty::Bool, "result of `contains`")?;
        let V::B(r) = r else { return Err("internal compiler error: contains gave no truth value".into()) };
        if held.is_none() {
            self.release(needle)?;
        }
        self.drop_tmp(h)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(self.ctx.bool_type(), "letter_in").s()?;
        phi.add_incoming(&[(&yes, fast_end), (&r, slow_end)]);
        if let Some(v) = held {
            self.drop_tmp(v)?;
        }
        Ok(phi.as_basic_value().into_int_value())
    }

    /// The code given to the prelude's `char_of` when `e` is that call
    /// with a number
    fn char_of_arg<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        self.prelude_call(e, "char_of").filter(|a| self.ty_of(a) == Ty::I64)
    }

    fn resolve_fn(&self, path: &[String]) -> R<usize> {
        match self.p.resolve(self.cur_mod, path)? {
            Resolved::Fn(f) => Ok(f),
            r => Err(format!("`{}` is not a function ({r:?})", path.join("::"))),
        }
    }

    // ---- records, variants, strings ---------------------------------------

    /// Where each of the program's own functions is written, for the
    /// runtime's crash report (`in main::down (src/main.mim:3)`): a table
    /// of strings, `symbol\0file:line\0` for each, an empty name ending it,
    /// `mim_fn_places` (mimic_own.c). Data only, read as the program dies:
    /// no function's address is taken, so nothing is kept or changed that
    /// would not be. (The standard library's functions are named without.)
    fn emit_fn_places(&self) {
        let root = &self.p.root_package;
        let by_symbol: HashMap<&str, usize> = self.p.fns.iter().enumerate().filter(|(_, f)| !f.is_extern() && &self.p.mods[f.module].package == root).map(|(i, f)| (f.symbol.as_str(), i)).collect();
        let mut seen = HashSet::new();
        let mut blob = Vec::new();
        for f in self.module.get_functions().filter(|f| f.count_basic_blocks() > 0) {
            let name = f.get_name().to_string_lossy().into_owned();
            let base = name.split('$').next().unwrap_or(&name);
            // (the C `main`: `main::main` is compiled into it)
            let fid = if base == "main" { self.p.entry() } else { by_symbol.get(base).copied() };
            let Some(fid) = fid else { continue };
            if !seen.insert(base.to_string()) {
                continue;
            }
            let func = &self.p.fns[fid];
            let file = &self.p.files[func.file];
            let line = if func.span.line > 0 { func.span.line } else { mimic_syntax::line_col(&file.src, func.span.start).0 };
            blob.extend_from_slice(base.as_bytes());
            blob.push(0);
            blob.extend_from_slice(format!("{}:{line}", file.display).as_bytes());
            blob.push(0);
        }
        blob.push(0);
        let bytes = self.ctx.const_string(&blob, false);
        let g = self.module.add_global(bytes.get_type(), None, "mim_fn_places");
        g.set_initializer(&bytes);
        g.set_constant(true);
        // (exported and strong: the runtime reads it by its name, and its
        // own empty table, weak, is for what links it without a program,
        // such as a net)
        g.set_linkage(Linkage::External);
    }

    /// A NUL-terminated string constant that needs no builder position.
    fn global_cstr(&self, s: &str) -> PointerValue<'ctx> {
        let bytes = self.ctx.const_string(s.as_bytes(), true);
        let g = self.module.add_global(bytes.get_type(), None, "cstr");
        g.set_initializer(&bytes);
        g.set_constant(true);
        g.set_linkage(Linkage::Private);
        self.gaddr(g)
    }

    /// The runtime descriptor (`mim_desc`) of a record type or union variant.
    /// `t == usize::MAX` is the shared tuple descriptor (prints as `(a, b)`).
    fn desc(&self, t: TypeId, variant: Option<usize>) -> PointerValue<'ctx> {
        if let Some(d) = self.descs.borrow().get(&(t, variant)) {
            return *d;
        }
        if t == usize::MAX {
            let i32t = self.ctx.i32_type();
            let i64t = self.ctx.i64_type();
            let st = self.ctx.struct_type(&[self.ptr.into(), self.ptr.into(), i32t.into(), i32t.into(), self.ptr.into(), i64t.into(), i64t.into(), i64t.into()], false);
            let (tn, vn) = (self.global_cstr("tuple"), self.global_cstr(""));
            let z = i64t.const_zero();
            let val = st.const_named_struct(&[tn.into(), vn.into(), i32t.const_zero().into(), i32t.const_zero().into(), self.ptr.const_null().into(), z.into(), z.into(), z.into()]);
            // exported (weak) so the runtime can build tuples: mim_desc_tuple
            let g = self.module.add_global(st, None, "mim_desc_tuple");
            g.set_initializer(&val);
            g.set_constant(true);
            g.set_linkage(Linkage::WeakODR);
            let p = self.gaddr(g);
            self.descs.borrow_mut().insert((t, variant), p);
            return p;
        }
        let td = &self.p.types[t];
        let i32t = self.ctx.i32_type();
        let tname = self.global_cstr(&td.name);
        let (vname, tag, n, fields) = match variant {
            Some(v) => {
                let var = &td.variants()[v];
                (self.global_cstr(&var.name), v as u64, var.fields.len() as u64, self.ptr.const_null())
            }
            None => {
                let names: Vec<String> = match &td.decl.kind {
                    mimic_syntax::ast::TypeKind::Record(fs) => fs.iter().map(|(n, _, _)| n.clone()).collect(),
                    _ => vec![],
                };
                let ptrs: Vec<PointerValue> = names.iter().map(|n| self.global_cstr(n)).collect();
                let arr = self.ptr.const_array(&ptrs);
                let g = self.module.add_global(arr.get_type(), None, "fields");
                g.set_initializer(&arr);
                g.set_constant(true);
                g.set_linkage(Linkage::Private);
                (self.ptr.const_null(), 0, names.len() as u64, self.gaddr(g))
            }
        };
        // numbers stored raw in the object (see raw_field)
        let (mut raw, mut fb, mut bb) = (0u64, 0u64, 0u64);
        for i in 0..n as usize {
            match self.raw_field(t, variant, i) {
                Some(El::F64) => (raw, fb) = (raw | 1 << i, fb | 1 << i),
                // (a u64: both marks, so the runtime reads it unsigned)
                Some(El::Int(types::Ik::U64)) => (raw, fb, bb) = (raw | 1 << i, fb | 1 << i, bb | 1 << i),
                Some(El::Bool) => (raw, bb) = (raw | 1 << i, bb | 1 << i),
                Some(_) => raw |= 1 << i,
                None => {}
            }
        }
        let i64t = self.ctx.i64_type();
        let st = self.ctx.struct_type(&[self.ptr.into(), self.ptr.into(), i32t.into(), i32t.into(), self.ptr.into(), i64t.into(), i64t.into(), i64t.into()], false);
        let val = st.const_named_struct(&[
            tname.into(),
            vname.into(),
            i32t.const_int(tag, false).into(),
            i32t.const_int(n, false).into(),
            fields.into(),
            i64t.const_int(raw, false).into(),
            i64t.const_int(fb, false).into(),
            i64t.const_int(bb, false).into(),
        ]);
        // the standard library's types are known to the runtime by name
        // (`mim_desc_Ok`, `mim_desc_Response`), so intrinsics can build them
        // (`mim_desc_Ok` in the prelude, `mim_desc_json_Text` in a std module)
        let std_name = (self.p.mods[td.module].package == "std").then(|| {
            let m = &self.p.mods[td.module].name;
            let prefix = if m == "prelude" { String::new() } else { format!("{m}_") };
            match variant {
                Some(v) => format!("mim_desc_{prefix}{}", td.variants()[v].name),
                None => format!("mim_desc_{prefix}{}", td.name),
            }
        });
        let g = self.module.add_global(st, None, std_name.as_deref().unwrap_or("desc"));
        g.set_initializer(&val);
        g.set_constant(true);
        g.set_linkage(if std_name.is_some() { Linkage::WeakODR } else { Linkage::Private });
        let p = self.gaddr(g);
        self.descs.borrow_mut().insert((t, variant), p);
        p
    }

    /// A static description of a type for the runtime (`mim_schema` in
    /// runtime/mimic_json.c): kind, item count, record descriptor, items.
    /// Kinds: 0 any, 1 int, 2 float, 3 bool, 4 str, 5 list, 7 record,
    /// 8 Option, 9 tuple, 10 other union, 11 sized whole number (i8 … u64,
    /// `u4`), 12 f32, 13 map. Memoised first, so recursive
    /// records refer to themselves.
    fn schema(&mut self, t: Ty) -> PointerValue<'ctx> {
        if let Some(p) = self.schemas.get(&t) {
            return *p;
        }
        let i32t = self.ctx.i32_type();
        let st = self.ctx.struct_type(&[i32t.into(), i32t.into(), self.ptr.into(), self.ptr.into()], false);
        let g = self.module.add_global(st, None, "schema");
        g.set_constant(true);
        g.set_linkage(Linkage::Private);
        let gp = self.gaddr(g);
        self.schemas.insert(t, gp);
        // (a sized number's count field is what the decoder makes of it:
        // its runtime dtype, its own width and whether it is signed,
        // `dtype | width << 8 | signed << 16`, to give values of that dtype
        // and refuse a number outside its range)
        let mut count: Option<u64> = None;
        let (kind, desc, items): (u64, PointerValue<'ctx>, Vec<Ty>) = match t {
            Ty::I64 => (1, self.ptr.const_null(), vec![]),
            Ty::F64 => (2, self.ptr.const_null(), vec![]),
            Ty::Bool => (3, self.ptr.const_null(), vec![]),
            Ty::Char | Ty::Arr(El::Char, _) => (4, self.ptr.const_null(), vec![]),
            Ty::I32 | Ty::Int(_) => {
                let k = t.int_k().unwrap_or(types::Ik::I32);
                count = Some(k.dtype() as u64 | (k.width() as u64) << 8 | (k.signed() as u64) << 16);
                (11, self.ptr.const_null(), vec![])
            }
            Ty::F32 => (12, self.ptr.const_null(), vec![]),
            // (a list of bytes holds u8s, stored one per byte: its elements
            // read as i64, which is what `Ty::of_el` gives)
            Ty::Arr(El::U8, _) => (5, self.ptr.const_null(), vec![Ty::Int(types::Ik::U8)]),
            Ty::Arr(el, _) => (5, self.ptr.const_null(), vec![Ty::of_el(el)]),
            Ty::Tup(id) => (9, self.desc(usize::MAX, None), types::tuple_elems(id)),
            Ty::Map(id) => {
                let (k, v) = types::map_kv(id);
                (13, self.ptr.const_null(), vec![k, v])
            }
            Ty::Obj(id) => {
                let tid = types::obj_tid(id);
                let td = &self.p.types[tid];
                if td.is_record() {
                    let fts: Vec<Ty> = match &td.decl.kind {
                        mimic_syntax::ast::TypeKind::Record(fs) => fs.iter().map(|(_, ft, _)| types::field_type(self.p, tid, t, ft)).collect(),
                        _ => vec![],
                    };
                    (7, self.desc(tid, None), fts)
                } else if td.name == "Option" && self.p.mods[td.module].package == "std" {
                    let arg = types::obj_args(id).first().copied().filter(|a| *a != Ty::Never).unwrap_or(Ty::Dyn);
                    (8, self.ptr.const_null(), vec![arg])
                } else {
                    (10, self.ptr.const_null(), vec![])
                }
            }
            _ => (0, self.ptr.const_null(), vec![]),
        };
        let ptrs: Vec<PointerValue<'ctx>> = items.iter().map(|it| self.schema(*it)).collect();
        let arr = self.ptr.const_array(&ptrs);
        let ag = self.module.add_global(arr.get_type(), None, "schema_items");
        ag.set_initializer(&arr);
        ag.set_constant(true);
        ag.set_linkage(Linkage::Private);
        let val = st.const_named_struct(&[
            i32t.const_int(kind, false).into(),
            i32t.const_int(count.unwrap_or(items.len() as u64), false).into(),
            desc.into(),
            self.gaddr(ag).into(),
        ]);
        g.set_initializer(&val);
        gp
    }

    /// A variant without fields: one immortal value per variant, a constant
    /// global of the program (no allocation, no counting).
    fn unit_variant(&mut self, t: TypeId, v: usize) -> R<V<'ctx>> {
        if !self.field_tys(t, v).is_empty() {
            return self.construct(t, Some(v), vec![]);
        }
        // a constant in the program, immortal: no load, no making, nothing
        // to count (`Leaf` in a tree built node by node)
        let name = format!("mim.unit.{t}.{v}");
        let g = match self.module.get_global(&name) {
            Some(g) => g,
            None => {
                let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
                let ty = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                let d = self.desc(t, Some(v));
                let val = ty.const_named_struct(&[
                    i64t.const_int(1 << 62, false).into(), // MIM_IMMORTAL
                    i32t.const_int(5, false).into(),       // MIM_OBJ
                    i32t.const_zero().into(),
                    i64t.const_zero().into(),
                    d.into(),
                ]);
                let g = self.module.add_global(ty, None, &name);
                g.set_linkage(Linkage::Internal);
                g.set_initializer(&val);
                g.set_constant(true);
                g.set_alignment(8);
                g
            }
        };
        Ok(V::P(self.gaddr(g), false))
    }

    fn construct(&mut self, t: TypeId, variant: Option<usize>, vals: Vec<V<'ctx>>) -> R<V<'ctx>> {
        self.construct_in(t, variant, vals)
    }

    /// A record, variant or tuple on the heap. (tuples use t = usize::MAX)
    fn construct_in(&self, t: TypeId, variant: Option<usize>, vals: Vec<V<'ctx>>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        // optimised builds: allocate inline and move the fields in (a value
        // owned here becomes the record's; a borrowed one is retained;
        // numbers are stored raw, never boxed first; a tuple's fields are
        // all handles, see raw_field)
        if self.heap_ok() {
            let i32t = self.ctx.i32_type();
            let n = vals.len() as u64;
            let V::P(r, _) = self.alloc_vec(5, i64t.const_int(n, false))? else { unreachable!() }; // MIM_OBJ
            let vt = self.val_ty();
            self.b.build_store(self.b.build_struct_gep(vt, r, 2, "").s()?, i32t.const_zero()).s()?; // rank 0
            let d = self.desc(t, variant);
            self.b.build_store(self.b.build_struct_gep(vt, r, 4, "").s()?, d).s()?;
            let fields = unsafe { self.b.build_in_bounds_gep(vt, r, &[i32t.const_int(1, false)], "fields").s()? };
            for (i, v) in vals.into_iter().enumerate() {
                if let Some(el) = self.raw_field(t, variant, i) {
                    let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(i as u64, false)], "").s()? };
                    self.store_raw(fp, v, el)?;
                    continue;
                }
                let b = self.boxed(v)?;
                let b = self.own(b)?;
                let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(i as u64, false)], "").s()? };
                self.b.build_store(fp, self.basic(b)).s()?;
            }
            return Ok(V::P(r, true));
        }
        let n = vals.len() as u32;
        let arr_ty = self.ptr.array_type(n.max(1));
        let arr = self.entry_array(arr_ty)?;
        let mut boxed = Vec::new();
        for (i, v) in vals.into_iter().enumerate() {
            let b = self.boxed(v)?;
            let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
            self.b.build_store(slot, self.basic(b)).s()?;
            boxed.push(b);
        }
        let d = self.desc(t, variant);
        let r = self.call_rt_ptr("mim_obj", &[d.into(), i64t.const_int(n as u64, false).into(), arr.into()])?;
        for b in boxed {
            self.drop_tmp(b)?;
        }
        Ok(r)
    }

    fn entry_array(&self, ty: inkwell::types::ArrayType<'ctx>) -> R<PointerValue<'ctx>> {
        let f = self.cur_fn.unwrap();
        let entry = f.get_first_basic_block().unwrap();
        let tmp = self.ctx.create_builder();
        match entry.get_first_instruction() {
            Some(i) => tmp.position_before(&i),
            None => tmp.position_at_end(entry),
        }
        let a = tmp.build_alloca(ty, "arr").s()?;
        self.to_generic(&tmp, a)
    }

    fn field_tys(&self, t: TypeId, v: usize) -> Vec<Ty> {
        let td = &self.p.types[t];
        td.variants()[v].fields.iter().map(|f| types::ann_in(self.p, td.module, f).unwrap_or(Ty::Dyn)).collect()
    }

    /// Is field `i` of a record (`variant` None) or variant stored as a raw
    /// number (8 bytes, no box)? Fields declared `i64`, `f64` or `bool` are,
    /// in the program's types and the standard library's private ones (its
    /// public types, which the runtime builds too, keep handles; so do
    /// generic fields).
    fn raw_field(&self, t: TypeId, variant: Option<usize>, i: usize) -> Option<El> {
        // (a slot is pointer-sized: 64-bit targets only)
        if t == usize::MAX || i >= 64 || self.size.get_bit_width() != 64 {
            return None;
        }
        let td = &self.p.types[t];
        if self.p.mods[td.module].package == "std" && td.is_pub {
            return None;
        }
        let ty = match variant {
            Some(v) => *self.field_tys(t, v).get(i)?,
            None => match &td.decl.kind {
                mimic_syntax::ast::TypeKind::Record(fs) => types::ann_in(self.p, td.module, &fs.get(i)?.1)?,
                _ => return None,
            },
        };
        match ty {
            Ty::I64 => Some(El::I64),
            Ty::F64 => Some(El::F64),
            Ty::Bool => Some(El::Bool),
            // sized whole numbers (`u8` … `u64`, `i32`): the slot holds the
            // value widened to 64 bits (the runtime reads it as an i64)
            t => t.int_k().map(El::int),
        }
    }

    /// The address of slot `i` of an object.
    fn slot_ptr(&self, p: PointerValue<'ctx>, i: usize) -> R<PointerValue<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "fields").s()? };
        Ok(unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(i as u64, false)], "").s()? })
    }

    /// A raw number field, read.
    fn load_raw(&self, fp: PointerValue<'ctx>, el: El) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let x = self.b.build_load(if el == El::F64 { BasicTypeEnum::from(self.ctx.f64_type()) } else { BasicTypeEnum::from(i64t) }, fp, "").s()?;
        self.tbaa(x, "slot")?;
        Ok(match el {
            El::F64 => V::F(x.into_float_value()),
            El::Bool => V::B(self.b.build_int_compare(IntPredicate::NE, x.into_int_value(), i64t.const_zero(), "").s()?),
            _ => match el.int_k() {
                // a sized whole number: the slot's low bits
                Some(k) => V::N(self.trunc_int(x.into_int_value(), k)?, k),
                None => V::I(x.into_int_value()),
            },
        })
    }

    /// A value stored as a raw number field.
    fn store_raw(&self, fp: PointerValue<'ctx>, v: V<'ctx>, el: El) -> R<()> {
        let i64t = self.ctx.i64_type();
        match el {
            El::F64 => {
                let x = self.to_f64(v)?;
                self.b.build_store(fp, x).s()?;
            }
            El::Bool => {
                let x = self.truth(v)?;
                self.b.build_store(fp, self.b.build_int_z_extend(x, i64t, "").s()?).s()?;
            }
            _ => {
                // a sized field: the value checked to fit it, then widened
                let v = match el.int_k() {
                    Some(k) => self.as_ty(v, Ty::int(k), "field")?,
                    None => v,
                };
                let x = self.to_i64(v)?;
                self.b.build_store(fp, x).s()?;
            }
        }
        self.drop_tmp(v)
    }

    /// `kinds` and `texts` constant tables of a route pattern.
    fn route_tables(&mut self, parts: &[RoutePart]) -> (u64, PointerValue<'ctx>, PointerValue<'ctx>, usize) {
        let i64t = self.ctx.i64_type();
        let mut kinds = Vec::new();
        let mut texts = Vec::new();
        let mut ncap = 0;
        for p in parts {
            match p {
                RoutePart::Text(t) => {
                    kinds.push(i64t.const_int(0, false));
                    texts.push(self.global_cstr(t));
                }
                RoutePart::Capture { ty, .. } => {
                    let k = match ty.as_deref() {
                        Some("i64") => 2,
                        Some("f64") => 3,
                        _ => 1,
                    };
                    kinds.push(i64t.const_int(k, false));
                    texts.push(self.ptr.const_null());
                    ncap += 1;
                }
            }
        }
        let ka = i64t.const_array(&kinds);
        let kg = self.module.add_global(ka.get_type(), None, "route_kinds");
        kg.set_initializer(&ka);
        kg.set_constant(true);
        kg.set_linkage(Linkage::Private);
        let ta = self.ptr.const_array(&texts);
        let tg = self.module.add_global(ta.get_type(), None, "route_texts");
        tg.set_initializer(&ta);
        tg.set_constant(true);
        tg.set_linkage(Linkage::Private);
        (parts.len() as u64, self.gaddr(kg), self.gaddr(tg), ncap)
    }

    /// Emit the tests of a pattern against `val`; on failure jump to `fail`.
    /// The builder is left in the success path.
    /// The type a pattern reads a part as: patterns test and take apart
    /// values on the heap, so parts kept in registers elsewhere stay there
    /// (a binding converts its value itself).
    fn pat_ty(&self, t: Ty) -> Ty {
        if self.in_regs(t) { Ty::Dyn } else { t }
    }

    fn pattern_test(&mut self, pat: &Pattern, val: V<'ctx>, fail: BasicBlock<'ctx>) -> R<()> {
        let f = self.cur_fn.unwrap();
        match pat {
            Pattern::Wild(_) | Pattern::Bind(..) => Ok(()),
            Pattern::Lit(e) => {
                let cond = if matches!(e.kind, ExprKind::Str(_)) {
                    let lv = self.expr(e)?;
                    let b = self.boxed(val)?;
                    let r = self.call_rt("mim_str_eq", &[self.basic(b).into(), self.basic(lv).into()])?.unwrap().into_int_value();
                    self.b.build_int_compare(IntPredicate::NE, r, self.ctx.i64_type().const_zero(), "").s()?
                } else {
                    self.pat_compare(BinOp::Eq, val, e)?
                };
                let ok = self.ctx.append_basic_block(f, "pat_ok");
                self.b.build_conditional_branch(cond, ok, fail).s()?;
                self.b.position_at_end(ok);
                Ok(())
            }
            Pattern::Range { lo, hi, .. } => {
                let a = self.pat_compare(BinOp::Ge, val, lo)?;
                let mid = self.ctx.append_basic_block(f, "range_lo_ok");
                self.b.build_conditional_branch(a, mid, fail).s()?;
                self.b.position_at_end(mid);
                let b = self.pat_compare(BinOp::Lt, val, hi)?;
                let ok = self.ctx.append_basic_block(f, "range_ok");
                self.b.build_conditional_branch(b, ok, fail).s()?;
                self.b.position_at_end(ok);
                Ok(())
            }
            Pattern::Or(alts, _) => {
                let ok = self.ctx.append_basic_block(f, "or_ok");
                for (i, a) in alts.iter().enumerate() {
                    let next = if i + 1 == alts.len() { fail } else { self.ctx.append_basic_block(f, "or_next") };
                    self.pattern_test(a, val, next)?;
                    self.b.build_unconditional_branch(ok).s()?;
                    if i + 1 < alts.len() {
                        self.b.position_at_end(next);
                    }
                }
                self.b.position_at_end(ok);
                Ok(())
            }
            Pattern::As(inner, _, _) => self.pattern_test(inner, val, fail),
            Pattern::Record { path, fields, .. } => {
                let Some(Resolved::Type(t)) = self.p.lookup(self.cur_mod, path) else { return Err("not a record type".into()) };
                let b = self.boxed(val)?;
                let d = self.desc(t, None);
                let is = self.call_rt("mim_pat_is", &[self.basic(b).into(), d.into()])?.unwrap().into_int_value();
                let c = self.b.build_int_compare(IntPredicate::NE, is, self.ctx.i64_type().const_zero(), "").s()?;
                let ok = self.ctx.append_basic_block(f, "record_ok");
                self.b.build_conditional_branch(c, ok, fail).s()?;
                self.b.position_at_end(ok);
                for (name, a) in fields {
                    if matches!(a, Pattern::Wild(_) | Pattern::Bind(..)) {
                        continue;
                    }
                    let (i, ft) = self.record_field(t, name);
                    let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
                    let fv = self.as_ty(fv, self.pat_ty(ft), "field")?;
                    self.sub_test(a, fv, fail)?;
                }
                Ok(())
            }
            Pattern::Array { elems, rest, .. } => {
                let i64t = self.ctx.i64_type();
                let b = self.boxed(val)?;
                let len = self.call_rt("mim_pat_len", &[self.basic(b).into()])?.unwrap().into_int_value();
                let n = i64t.const_int(elems.len() as u64, false);
                let c = if rest.is_some() {
                    self.b.build_int_compare(IntPredicate::SGE, len, n, "").s()?
                } else {
                    self.b.build_int_compare(IntPredicate::EQ, len, n, "").s()?
                };
                let ok = self.ctx.append_basic_block(f, "array_len_ok");
                self.b.build_conditional_branch(c, ok, fail).s()?;
                self.b.position_at_end(ok);
                for (i, a) in elems.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Bind(..)) {
                        continue;
                    }
                    let ev = self.call_rt_ptr("mim_pat_at", &[self.basic(b).into(), i64t.const_int(i as u64, false).into()])?;
                    self.sub_test(a, ev, fail)?;
                }
                Ok(())
            }
            Pattern::Route(parts, _) => {
                let (n, kinds, texts, _) = self.route_tables(parts);
                let b = self.boxed(val)?;
                let i64t = self.ctx.i64_type();
                let r = self
                    .call_rt("mim_route", &[self.basic(b).into(), i64t.const_int(n, false).into(), kinds.into(), texts.into(), self.ptr.const_null().into()])?
                    .unwrap()
                    .into_int_value();
                let c = self.b.build_int_compare(IntPredicate::NE, r, i64t.const_zero(), "").s()?;
                let ok = self.ctx.append_basic_block(f, "route_ok");
                self.b.build_conditional_branch(c, ok, fail).s()?;
                self.b.position_at_end(ok);
                Ok(())
            }
            Pattern::Tuple(ps, _) => {
                let b = self.boxed(val)?;
                for (i, a) in ps.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Bind(..)) {
                        continue;
                    }
                    let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
                    let fail_k = self.ctx.append_basic_block(f, "pat_fail");
                    self.pattern_test(a, fv, fail_k)?;
                    self.drop_tmp(fv)?;
                    let cont = self.b.get_insert_block().unwrap();
                    self.b.position_at_end(fail_k);
                    self.drop_tmp(fv)?;
                    self.b.build_unconditional_branch(fail).s()?;
                    self.b.position_at_end(cont);
                }
                Ok(())
            }
            Pattern::Variant { path, args, .. } => {
                let Some(Resolved::Variant(t, v)) = self.p.lookup(self.cur_mod, path) else { return Err("not a variant".into()) };
                let b = self.boxed(val)?;
                let tag = self.obj_tag(b)?;
                let eq = self.b.build_int_compare(IntPredicate::EQ, tag, self.ctx.i64_type().const_int(v as u64, false), "").s()?;
                let ok = self.ctx.append_basic_block(f, "variant_ok");
                self.b.build_conditional_branch(eq, ok, fail).s()?;
                self.b.position_at_end(ok);
                let ftys = self.field_tys(t, v);
                for (i, a) in args.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Bind(..)) {
                        continue;
                    }
                    let fv = self.obj_field(b, t, v, i)?;
                    let fv = self.as_ty(fv, self.pat_ty(ftys[i]), "field")?;
                    // release the field on both outcomes
                    let fail_k = self.ctx.append_basic_block(f, "pat_fail");
                    self.pattern_test(a, fv, fail_k)?;
                    self.drop_tmp(fv)?;
                    let cont = self.b.get_insert_block().unwrap();
                    self.b.position_at_end(fail_k);
                    self.drop_tmp(fv)?;
                    self.b.build_unconditional_branch(fail).s()?;
                    self.b.position_at_end(cont);
                }
                Ok(())
            }
        }
    }

    /// The variant tag of `b` (a record or union value), read inline after
    /// one check that it is one (anything else: the runtime reports it).
    fn obj_tag(&mut self, b: V<'ctx>) -> R<IntValue<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let p = self.basic(b).into_pointer_value();
        if let Some((g, q, tag)) = self.match_tag && q == p && Some(g) == self.cur_fn {
            return Ok(tag);
        }
        let vt = self.val_ty();
        // dtype OBJ (5) and rank 0, as one 64-bit word
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want = if little { 5u64 } else { 5u64 << 32 };
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 1, "").s()?, "").s()?.into_int_value();
        let is_obj = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
        let f = self.cur_fn.unwrap();
        let ok = self.ctx.append_basic_block(f, "obj_ok");
        let bad = self.ctx.append_basic_block(f, "obj_bad");
        let join = self.ctx.append_basic_block(f, "obj_tag");
        self.b.build_conditional_branch(is_obj, ok, bad).s()?;
        self.b.position_at_end(bad);
        let slow = self.call_rt("mim_obj_tag", &[p.into()])?.unwrap().into_int_value();
        let bad_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(ok);
        // the descriptor: { type_name, variant, tag (i32), … } (a tuple has
        // none: the runtime path reports it)
        let d = self.b.build_load(self.ptr, self.b.build_struct_gep(vt, p, 4, "").s()?, "desc").s()?.into_pointer_value();
        let has = self.b.build_is_not_null(d, "").s()?;
        let ok2 = self.ctx.append_basic_block(f, "obj_desc");
        self.b.build_conditional_branch(has, ok2, bad).s()?;
        self.b.position_at_end(ok2);
        let dt = self.ctx.struct_type(&[self.ptr.into(), self.ptr.into(), i32t.into()], false);
        let tag = self.b.build_load(i32t, self.b.build_struct_gep(dt, d, 2, "").s()?, "").s()?.into_int_value();
        let tag = self.b.build_int_s_extend(tag, i64t, "").s()?;
        let ok_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(join);
        let phi = self.b.build_phi(i64t, "tag").s()?;
        phi.add_incoming(&[(&tag, ok_end), (&slow, bad_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    /// Field `i` of `b`, a record or variant whose type has been checked:
    /// read in place (fields follow the header), borrowed while `b` lives.
    fn obj_field(&self, b: V<'ctx>, t: TypeId, v: usize, i: usize) -> R<V<'ctx>> {
        let p = self.basic(b).into_pointer_value();
        let fp = self.slot_ptr(p, i)?;
        if let Some(el) = self.raw_field(t, Some(v), i) {
            return self.load_raw(fp, el);
        }
        Ok(V::P(self.b.build_load(self.ptr, fp, "field").s()?.into_pointer_value(), false))
    }

    /// Test a sub-value (owned temporary `v`) against `a`, releasing it on both outcomes.
    fn sub_test(&mut self, a: &Pattern, v: V<'ctx>, fail: BasicBlock<'ctx>) -> R<()> {
        let f = self.cur_fn.unwrap();
        let fail_k = self.ctx.append_basic_block(f, "pat_fail");
        self.pattern_test(a, v, fail_k)?;
        self.drop_tmp(v)?;
        let cont = self.b.get_insert_block().unwrap();
        self.b.position_at_end(fail_k);
        self.drop_tmp(v)?;
        self.b.build_unconditional_branch(fail).s()?;
        self.b.position_at_end(cont);
        Ok(())
    }

    /// `val <op> e` for a literal pattern expression, as an i1.
    fn pat_compare(&mut self, op: BinOp, val: V<'ctx>, e: &Expr) -> R<IntValue<'ctx>> {
        let lv = self.expr(e)?;
        if Self::is_unboxed(&val) {
            let V::B(c) = self.scalar_binary(op, val, lv)? else { unreachable!() };
            return Ok(c);
        }
        let lb = self.boxed(lv)?;
        let r = self.call_rt_ptr("mim_binop", &[self.i32c(op as i32), self.basic(val).into(), self.basic(lb).into()])?;
        self.drop_tmp(lb)?;
        self.truth(r)
    }

    /// Index and static type of record field `name`.
    fn record_field(&self, t: TypeId, name: &str) -> (usize, Ty) {
        let td = &self.p.types[t];
        let i = td.field_index(name).unwrap_or(0);
        let ty = match &td.decl.kind {
            mimic_syntax::ast::TypeKind::Record(fs) => types::ann_in(self.p, td.module, &fs[i].1).unwrap_or(Ty::Dyn),
            _ => Ty::Dyn,
        };
        (i, ty)
    }

    /// A new local `n` holding (a retained copy of) `val`; its type was recorded under `key`.
    /// An arm `Ctor(a, b, …) => Ctor(…)` on a node of our own (owned.rs
    /// reuse_match): when nothing else holds it, its named fields move out
    /// into the arm's names (each slot left null), the new fields are
    /// written into the node itself, and that is the arm's value (sent to
    /// `merge`); else the code after this, the usual way, runs.
    #[allow(clippy::too_many_arguments)]
    fn reuse_node(&mut self, arm: &Arm, node: PointerValue<'ctx>, sslot: PointerValue<'ctx>, t: TypeId, vi: usize, merge: inkwell::basic_block::BasicBlock<'ctx>, incoming: &mut Vec<(BasicValueEnum<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)>) -> R<()> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let f = self.cur_fn.unwrap();
        let rc = self.b.build_load(i64t, node, "rc").s()?;
        inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
        let once = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
        let reuse = self.ctx.append_basic_block(f, "reuse_node");
        let usual = self.ctx.append_basic_block(f, "usual_node");
        self.b.build_conditional_branch(once, reuse, usual).s()?;
        self.b.position_at_end(reuse);
        let saved_scope = self.scopes.last().cloned().unwrap_or_default();
        let saved_moves = self.move_at.clone();
        let vt = self.val_ty();
        let fields = unsafe { self.b.build_in_bounds_gep(vt, node, &[i32t.const_int(1, false)], "fields").s()? };
        let field = |cg: &Self, i: usize| unsafe { cg.b.build_in_bounds_gep(cg.ptr, fields, &[i64t.const_int(i as u64, false)], "").s() };
        let Pattern::Variant { args: pats, .. } = &arm.pat else { unreachable!() };
        for (i, a) in pats.iter().enumerate() {
            let Pattern::Bind(n, _) = a else { continue };
            if self.raw_field(t, Some(vi), i).is_some() {
                continue;
            }
            // (only a name holding the field's handle itself: a generic
            // field read as a number, `v` of a `Tree[i64]`, holds a copy,
            // and the field keeps its own)
            let Some(lt) = self.scopes.last().unwrap().iter().rev().find(|l| l.name == *n).map(|l| l.ty) else { continue };
            if !self.repr(lt).is_pointer_type() || self.flat(lt).is_some() {
                continue;
            }
            // the field now the name's own
            let fp = field(self, i)?;
            self.b.build_store(fp, self.ptr.const_null()).s()?;
            if let Some(l) = self.scopes.last_mut().unwrap().iter_mut().rev().find(|l| l.name == *n) {
                l.owned = true;
                l.moves = true;
            }
            if let Some(site) = owned::move_site(n, &[&arm.body]) {
                self.move_at.insert(site);
            }
        }
        let ExprKind::Call { args: made, .. } = &arm.body.kind else { unreachable!() };
        let ftys = self.field_tys(t, vi);
        let mut vals = Vec::new();
        for (i, e) in made.iter().enumerate() {
            let v = self.expr(e)?;
            let v = if self.raw_field(t, Some(vi), i).is_some() { v } else { self.as_ty(v, ftys.get(i).copied().unwrap_or(Ty::Dyn), "field")? };
            vals.push(v);
        }
        for (i, v) in vals.into_iter().enumerate() {
            let fp = field(self, i)?;
            if let Some(el) = self.raw_field(t, Some(vi), i) {
                self.store_raw(fp, v, el)?;
                continue;
            }
            let b = self.boxed(v)?;
            let b = self.own(b)?;
            let old = self.b.build_load(self.ptr, fp, "old").s()?.into_pointer_value();
            self.b.build_store(fp, self.basic(b)).s()?;
            self.release(old)?;
        }
        // the node is the arm's value now, not the match's to release
        self.b.build_store(sslot, self.ptr.const_null()).s()?;
        let scope = self.scopes.pop().unwrap();
        self.release_scope(&scope)?;
        incoming.push((node.into(), self.b.get_insert_block().unwrap()));
        self.b.build_unconditional_branch(merge).s()?;
        self.move_at = saved_moves;
        self.scopes.push(saved_scope);
        self.b.position_at_end(usual);
        Ok(())
    }

    fn bind_local(&mut self, n: &str, key: usize, val: V<'ctx>) -> R<()> {
        let t = self.cur_spec.as_ref().and_then(|s| s.binds.get(&key).copied()).unwrap_or(Ty::Dyn);
        // part of a scrutinee that outlives the arm: borrowed, like a parameter
        if self.borrow_binds
            && let V::P(_, false) = val
        {
            let v = self.as_ty(val, t, &format!("`{n}`"))?;
            let slot = self.entry_alloca(t, n)?;
            self.b.build_store(slot, self.basic(v)).s()?;
            let owned = matches!(v, V::P(_, true));
            self.scopes.last_mut().unwrap().push(Local { name: n.to_string(), slot, ty: t, owned, mutable: false, moves: false, range: None });
            return Ok(());
        }
        let v = match val {
            V::P(p, _) => {
                self.call_rt("mim_retain", &[p.into()])?;
                V::P(p, true)
            }
            other => other,
        };
        let v = self.as_ty(v, t, &format!("`{n}`"))?;
        let slot = self.entry_alloca(t, n)?;
        self.b.build_store(slot, self.basic(v)).s()?;
        let owned = matches!(v, V::P(..));
        self.scopes.last_mut().unwrap().push(Local { name: n.to_string(), slot, ty: t, owned, mutable: false, moves: false, range: None });
        Ok(())
    }

    /// Bind the variables of a pattern that matched `val`.
    fn pattern_bind(&mut self, pat: &Pattern, val: V<'ctx>) -> R<()> {
        match pat {
            Pattern::Wild(_) | Pattern::Lit(_) | Pattern::Range { .. } => Ok(()),
            // alternatives that bind names were split into separate arms
            Pattern::Or(..) => Ok(()),
            Pattern::Bind(n, _) => self.bind_local(n, id(pat), val),
            Pattern::As(inner, n, _) => {
                self.pattern_bind(inner, val)?;
                self.bind_local(n, id(pat), val)
            }
            Pattern::Record { path, fields, .. } => {
                let Some(Resolved::Type(t)) = self.p.lookup(self.cur_mod, path) else { return Ok(()) };
                let b = self.boxed(val)?;
                for (name, a) in fields {
                    if matches!(a, Pattern::Wild(_) | Pattern::Lit(_) | Pattern::Range { .. }) {
                        continue;
                    }
                    let (i, ft) = self.record_field(t, name);
                    let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
                    let fv = self.as_ty(fv, self.pat_ty(ft), "field")?;
                    self.pattern_bind(a, fv)?;
                    self.drop_tmp(fv)?;
                }
                Ok(())
            }
            Pattern::Array { elems, rest, .. } => {
                let i64t = self.ctx.i64_type();
                let b = self.boxed(val)?;
                for (i, a) in elems.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Lit(_) | Pattern::Range { .. }) {
                        continue;
                    }
                    let ev = self.call_rt_ptr("mim_pat_at", &[self.basic(b).into(), i64t.const_int(i as u64, false).into()])?;
                    self.pattern_bind(a, ev)?;
                    self.drop_tmp(ev)?;
                }
                if let Some(Some(n)) = rest {
                    let rv = self.call_rt_ptr("mim_pat_rest", &[self.basic(b).into(), i64t.const_int(elems.len() as u64, false).into()])?;
                    self.bind_local(n, id(pat) + 1, rv)?;
                    self.drop_tmp(rv)?;
                }
                Ok(())
            }
            Pattern::Tuple(ps, _) => {
                let b = self.boxed(val)?;
                for (i, a) in ps.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Lit(_)) {
                        continue;
                    }
                    let fv = self.call_rt_ptr("mim_obj_get", &[self.basic(b).into(), self.ctx.i64_type().const_int(i as u64, false).into()])?;
                    self.pattern_bind(a, fv)?;
                    self.drop_tmp(fv)?;
                }
                Ok(())
            }
            Pattern::Route(parts, _) => {
                let (n, kinds, texts, ncap) = self.route_tables(parts);
                let i64t = self.ctx.i64_type();
                let arr_ty = self.ptr.array_type(ncap.max(1) as u32);
                let out = self.entry_array(arr_ty)?;
                let b = self.boxed(val)?;
                self.call_rt("mim_route", &[self.basic(b).into(), i64t.const_int(n, false).into(), kinds.into(), texts.into(), out.into()])?;
                let mut k = 0;
                for part in parts {
                    if let RoutePart::Capture { name, .. } = part {
                        let t = self.cur_spec.as_ref().and_then(|s| s.route_binds.get(&(id(pat), k)).copied()).unwrap_or(Ty::Dyn);
                        let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, out, &[i64t.const_zero(), i64t.const_int(k as u64, false)], "").s()? };
                        let cv = self.b.build_load(self.ptr, slot, "").s()?.into_pointer_value();
                        let v = self.as_ty(V::P(cv, true), t, &format!("`{name}`"))?;
                        let lslot = self.entry_alloca(t, name)?;
                        self.b.build_store(lslot, self.basic(v)).s()?;
                        let owned = matches!(v, V::P(..));
                        self.scopes.last_mut().unwrap().push(Local { name: name.clone(), slot: lslot, ty: t, owned, mutable: false, moves: false, range: None });
                        k += 1;
                    }
                }
                Ok(())
            }
            Pattern::Variant { path, args, .. } => {
                let Some(Resolved::Variant(t, v)) = self.p.lookup(self.cur_mod, path) else { return Ok(()) };
                let ftys = self.field_tys(t, v);
                let b = self.boxed(val)?;
                for (i, a) in args.iter().enumerate() {
                    if matches!(a, Pattern::Wild(_) | Pattern::Lit(_)) {
                        continue;
                    }
                    let fv = self.obj_field(b, t, v, i)?;
                    let fv = self.as_ty(fv, self.pat_ty(ftys[i]), "field")?;
                    self.pattern_bind(a, fv)?;
                    self.drop_tmp(fv)?;
                }
                Ok(())
            }
        }
    }

    /// A float `+ - ×` that may fuse with its neighbours into a multiply-add
    /// (unless --strict-math): what C compilers do within an expression.
    pub(crate) fn contracted(&self, v: FloatValue<'ctx>) -> FloatValue<'ctx> {
        use inkwell::values::FastMathFlags as F;
        if self.contract
            && let Some(i) = inkwell::values::BasicValue::as_instruction_value(&v)
        {
            let flags = if self.fast { F::AllowContract | F::AllowReassoc | F::NoSignedZeros | F::AllowReciprocal | F::ApproxFunc } else { F::AllowContract };
            let _ = i.set_fast_math_flags(flags);
        }
        v
    }

    fn scalar_binary(&self, op: BinOp, a: V<'ctx>, b: V<'ctx>) -> R<V<'ctx>> {
        self.scalar_binary_known(op, a, b, None)
    }

    /// `known`, for `div` and `%`: a truth value that, when true, says the
    /// dividend is not negative and the divisor positive (range.rs): a
    /// constant (no test, no check for zero) or one the same at every step
    /// of a loop (made once, before it, instead of a test at each step).
    pub(crate) fn scalar_binary_known(&self, op: BinOp, a: V<'ctx>, b: V<'ctx>, known: Option<IntValue<'ctx>>) -> R<V<'ctx>> {
        use BinOp::*;
        // (a u64 meeting a float is its unsigned value: kept for to_f64,
        // which widening to an i64 would lose)
        let (a0, b0) = (a, b);
        let (a, b) = (self.widen(a)?, self.widen(b)?);
        let bld = &self.b;
        if matches!(op, And | Or) {
            let x = self.truth(a)?;
            let y = self.truth(b)?;
            return Ok(V::B(if op == And { bld.build_and(x, y, "").s()? } else { bld.build_or(x, y, "").s()? }));
        }
        if op.is_bitwise() {
            return self.bitwise(op, a, b);
        }
        let float = matches!(a, V::F(_)) || matches!(b, V::F(_)) || op == Div;
        if float {
            let x = self.to_f64(a0)?;
            let y = self.to_f64(b0)?;
            let cmp = |p: FloatPredicate| -> R<V<'ctx>> { Ok(V::B(bld.build_float_compare(p, x, y, "").s()?)) };
            return match op {
                Add => Ok(V::F(self.contracted(bld.build_float_add(x, y, "").s()?))),
                Sub => Ok(V::F(self.contracted(bld.build_float_sub(x, y, "").s()?))),
                Mul => Ok(V::F(self.contracted(bld.build_float_mul(x, y, "").s()?))),
                Div => Ok(V::F(self.contracted(bld.build_float_div(x, y, "").s()?))),
                Mod => Ok(V::F(bld.build_float_rem(x, y, "").s()?)),
                IntDiv => {
                    let q = bld.build_float_div(x, y, "").s()?;
                    let floor = self.intrinsic("llvm.floor")?;
                    Ok(V::F(bld.build_call(floor, &[q.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value()))
                }
                Max | Min => {
                    let c = bld.build_float_compare(if op == Max { FloatPredicate::OGT } else { FloatPredicate::OLT }, x, y, "").s()?;
                    Ok(V::F(bld.build_select(c, x, y, "").s()?.into_float_value()))
                }
                Eq => cmp(FloatPredicate::OEQ),
                Ne => cmp(FloatPredicate::UNE),
                Lt => cmp(FloatPredicate::OLT),
                Le => cmp(FloatPredicate::OLE),
                Gt => cmp(FloatPredicate::OGT),
                Ge => cmp(FloatPredicate::OGE),
                And | Or | BitAnd | BitOr | BitXor | Shl | Shr | UShr => unreachable!(),
            };
        }
        let x = self.to_i64(a)?;
        let y = self.to_i64(b)?;
        let zero = self.ctx.i64_type().const_zero();
        let cmp = |p: IntPredicate| -> R<V<'ctx>> { Ok(V::B(bld.build_int_compare(p, x, y, "").s()?)) };
        // Floored division / modulo by a constant power of two are exactly an
        // arithmetic shift and a mask (two's complement), for negative x too.
        if matches!(op, IntDiv | Mod)
            && let Some(c) = y.get_sign_extended_constant()
            && c > 0
            && (c as u64).is_power_of_two()
        {
            let k = (c as u64).trailing_zeros() as u64;
            let i64t = self.ctx.i64_type();
            return Ok(V::I(if op == IntDiv {
                bld.build_right_shift(x, i64t.const_int(k, false), true, "").s()?
            } else {
                bld.build_and(x, i64t.const_int((c - 1) as u64, false), "").s()?
            }));
        }
        match op {
            Add => Ok(V::I(bld.build_int_add(x, y, "").s()?)),
            Sub => Ok(V::I(bld.build_int_sub(x, y, "").s()?)),
            Mul => Ok(V::I(bld.build_int_mul(x, y, "").s()?)),
            IntDiv | Mod if known.and_then(|k| k.get_zero_extended_constant()) == Some(1) => {
                Ok(V::I(if op == IntDiv { bld.build_int_unsigned_div(x, y, "").s()? } else { bld.build_int_unsigned_rem(x, y, "").s()? }))
            }
            IntDiv | Mod => {
                let mut z = bld.build_int_compare(IntPredicate::EQ, y, zero, "").s()?;
                if let Some(k) = known {
                    let not_k = bld.build_not(k, "").s()?;
                    z = bld.build_and(z, not_k, "").s()?;
                }
                self.panic_if(z, if op == IntDiv { "integer division by zero" } else { "integer modulo by zero" })?;
                // x >= 0 and y > 0 (indices, sizes: nearly always): floored
                // and truncated division agree, and an unsigned divide needs
                // no correction. LLVM drops the test where it can prove it
                // (an index of a fused loop) or hoists it (a divisor the same
                // for every element); else it is one well-predicted branch.
                let bld = &self.b;
                let f = self.cur_fn.unwrap();
                let pos = match known {
                    Some(k) => k,
                    None => {
                        let xp = bld.build_int_compare(IntPredicate::SGE, x, zero, "").s()?;
                        let yp = bld.build_int_compare(IntPredicate::SGT, y, zero, "").s()?;
                        bld.build_and(xp, yp, "").s()?
                    }
                };
                let (fast, slow, done) = (self.ctx.append_basic_block(f, "div_pos"), self.ctx.append_basic_block(f, "div_floor"), self.ctx.append_basic_block(f, "div_done"));
                bld.build_conditional_branch(pos, fast, slow).s()?;
                bld.position_at_end(fast);
                let a = if op == IntDiv { bld.build_int_unsigned_div(x, y, "").s()? } else { bld.build_int_unsigned_rem(x, y, "").s()? };
                bld.build_unconditional_branch(done).s()?;
                bld.position_at_end(slow);
                let r = bld.build_int_signed_rem(x, y, "").s()?;
                // floor: when the remainder is non-zero and its sign differs
                // from y's, the quotient steps down and the remainder adds y
                let nz = bld.build_int_compare(IntPredicate::NE, r, zero, "").s()?;
                let sx = bld.build_xor(r, y, "").s()?;
                let neg = bld.build_int_compare(IntPredicate::SLT, sx, zero, "").s()?;
                let adj = bld.build_and(nz, neg, "").s()?;
                let b = if op == IntDiv {
                    let q = bld.build_int_signed_div(x, y, "").s()?;
                    let adj = bld.build_int_z_extend(adj, self.ctx.i64_type(), "").s()?;
                    bld.build_int_sub(q, adj, "").s()?
                } else {
                    let ry = bld.build_int_add(r, y, "").s()?;
                    bld.build_select(adj, ry, r, "").s()?.into_int_value()
                };
                bld.build_unconditional_branch(done).s()?;
                bld.position_at_end(done);
                let phi = bld.build_phi(self.ctx.i64_type(), "").s()?;
                phi.add_incoming(&[(&a, fast), (&b, slow)]);
                Ok(V::I(phi.as_basic_value().into_int_value()))
            }
            Max | Min => {
                let c = bld.build_int_compare(if op == Max { IntPredicate::SGT } else { IntPredicate::SLT }, x, y, "").s()?;
                Ok(V::I(bld.build_select(c, x, y, "").s()?.into_int_value()))
            }
            Eq => cmp(IntPredicate::EQ),
            Ne => cmp(IntPredicate::NE),
            Lt => cmp(IntPredicate::SLT),
            Le => cmp(IntPredicate::SLE),
            Gt => cmp(IntPredicate::SGT),
            Ge => cmp(IntPredicate::SGE),
            Div | And | Or | BitAnd | BitOr | BitXor | Shl | Shr | UShr => unreachable!(),
        }
    }

    /// `let (a, b) = (x, y)`, or `= if c { (x, y) } else { (z, w) }`, whose
    /// parts are numbers or truth values: each name gets its value in a
    /// register, and no tuple is made (in a loop over pixels that was an
    /// allocation, a check and a release per pixel). False: not this shape;
    /// nothing was compiled.
    fn let_tuple_in_regs(&mut self, s: &Stmt, names: &[String], value: &Expr) -> R<bool> {
        let tys: Vec<Ty> = (0..names.len()).map(|i| self.cur_spec.as_ref().and_then(|sp| sp.tuple_lets.get(&(id(s), i)).copied()).unwrap_or(Ty::Dyn)).collect();
        if !tys.iter().all(|t| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool)) {
            return Ok(false);
        }
        let parts = |e: &Expr| -> Option<Vec<Expr>> {
            let tail = match &e.kind {
                ExprKind::Tuple(xs) => return Some(xs.clone()),
                ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref()?,
                _ => return None,
            };
            match &tail.kind {
                ExprKind::Tuple(xs) => Some(xs.clone()),
                _ => None,
            }
        };
        let eval = |cg: &mut Self, xs: &[Expr]| -> R<Vec<BasicValueEnum<'ctx>>> {
            let mut out = Vec::new();
            for (x, t) in xs.iter().zip(&tys) {
                let v = cg.expr(x)?;
                let v = cg.as_ty(v, *t, "tuple element")?;
                out.push(cg.basic(v));
            }
            Ok(out)
        };
        let vals: Vec<BasicValueEnum<'ctx>> = match &value.kind {
            ExprKind::Tuple(xs) if xs.len() == names.len() => eval(self, xs)?,
            ExprKind::If { cond, then, els: Some(els) } => {
                let then_e = Expr { kind: ExprKind::Block(then.clone()), span: value.span };
                let (Some(xs), Some(ys)) = (parts(&then_e), parts(els)) else { return Ok(false) };
                if xs.len() != names.len() || ys.len() != names.len() {
                    return Ok(false);
                }
                let c = self.expr(cond)?;
                let c = self.truth(c)?;
                let f = self.cur_fn.unwrap();
                let (tb, eb, done) = (self.ctx.append_basic_block(f, "tup_then"), self.ctx.append_basic_block(f, "tup_else"), self.ctx.append_basic_block(f, "tup_done"));
                self.b.build_conditional_branch(c, tb, eb).s()?;
                self.b.position_at_end(tb);
                let a = eval(self, &xs)?;
                let a_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(eb);
                let b = eval(self, &ys)?;
                let b_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let mut out = Vec::new();
                for (x, y) in a.iter().zip(&b) {
                    let phi = self.b.build_phi(x.get_type(), "").s()?;
                    phi.add_incoming(&[(x, a_end), (y, b_end)]);
                    out.push(phi.as_basic_value());
                }
                out
            }
            _ => return Ok(false),
        };
        let whole = match &value.kind {
            ExprKind::Tuple(xs) => Some(xs),
            _ => None,
        };
        for (i, ((n, t), v)) in names.iter().zip(&tys).zip(vals).enumerate() {
            if n == "_" {
                continue;
            }
            let slot = self.entry_alloca(*t, n)?;
            self.b.build_store(slot, v).s()?;
            if let Some(xs) = whole
                && *t == Ty::I64
            {
                self.keep_let_expr(slot, &xs[i]);
            }
            self.scopes.last_mut().unwrap().push(Local { name: n.clone(), slot, ty: *t, owned: false, mutable: false, moves: false, range: None });
        }
        Ok(true)
    }

    /// `& | ^ << >> >>>`. Shift amounts use their low 6 bits (`x << 64` is
    /// `x << 0`), which is what the hardware does, so a shift is one instruction.
    fn bitwise(&self, op: BinOp, a: V<'ctx>, b: V<'ctx>) -> R<V<'ctx>> {
        use BinOp::*;
        let bld = &self.b;
        if matches!(a, V::F(_)) || matches!(b, V::F(_)) {
            return Err(format!("`{}` needs integers, not floats", op.symbol()));
        }
        if let (V::B(x), V::B(y)) = (a, b)
            && matches!(op, BitAnd | BitOr | BitXor)
        {
            return Ok(V::B(match op {
                BitAnd => bld.build_and(x, y, "").s()?,
                BitOr => bld.build_or(x, y, "").s()?,
                _ => bld.build_xor(x, y, "").s()?,
            }));
        }
        let x = self.to_i64(a)?;
        let y = self.to_i64(b)?;
        let i64t = self.ctx.i64_type();
        Ok(V::I(match op {
            BitAnd => bld.build_and(x, y, "").s()?,
            BitOr => bld.build_or(x, y, "").s()?,
            BitXor => bld.build_xor(x, y, "").s()?,
            _ => {
                let k = bld.build_and(y, i64t.const_int(63, false), "").s()?;
                match op {
                    Shl => bld.build_left_shift(x, k, "").s()?,
                    Shr => bld.build_right_shift(x, k, true, "").s()?,
                    _ => bld.build_right_shift(x, k, false, "").s()?,
                }
            }
        }))
    }

    /// A call of user function `fid` with its arguments already computed,
    /// from the call at `site` (its syntax node: the callee's
    /// specialisation and the version to run are keyed by it).
    /// Which arguments of the call at `site` (of `fid`) may be made in a
    /// stack block of this function instead of on the heap: the callee is a
    /// pure user function giving a number, a truth value or nothing, or one
    /// that only borrows that parameter (borrow.rs), so nothing it is lent
    /// can outlive the call; it runs here, not forked or
    /// on the net; the argument is lent (not taken over, not converted).
    /// None in a function of a cycle of the call graph (each frame would
    /// hold the blocks), nor where there is no stack to spare.
    fn lend_on_stack(&mut self, site: usize, fid: FnId) -> Vec<bool> {
        let none = Vec::new();
        if self.stack_budget_bytes() == 0 || !matches!(self.p.fns[fid].kind, FnKind::User(_)) || self.fj.kinds.contains_key(&site) {
            return none;
        }
        if self.cur_fid.is_none_or(|f| mimic_ir::Hints::in_cycle(self, f)) {
            return none;
        }
        let pure = self.purity.fns.get(fid).copied().unwrap_or(false) && !self.purity.fn_params.get(fid).is_some_and(|ps| ps.iter().any(|x| *x));
        if !matches!(self.kind_for(fid), Kind::Plain | Kind::Native | Kind::Seq | Kind::NativeSeq) {
            return none;
        }
        let Some(cur) = self.cur_spec.clone() else { return none };
        let Some(k) = cur.calls.get(&site).cloned() else { return none };
        let Ok(spec) = self.spec(&k) else { return none };
        // (a pure callee giving a number, a truth value or nothing keeps
        // nothing it is lent; else a parameter it only borrows, borrow.rs)
        let plain = pure && matches!(spec.ret, Ty::I64 | Ty::F64 | Ty::Bool | Ty::Unit);
        let consumed = self.consumed(&k);
        (0..spec.params.len())
            .map(|i| {
                matches!(spec.params[i], Ty::Arr(El::I64 | El::F64 | El::Bool, _))
                    && fixed(spec.params[i]).is_none()
                    && !consumed.get(i).copied().unwrap_or(false)
                    && !cur.converts.contains(&(site, i))
                    && (plain || self.lends_at(&cur, site, i))
            })
            .collect()
    }

    /// A list of numbers in registers written in the stack block `buf` (a
    /// list's header, its count immortal: never counted, never freed), in
    /// runs of 4, 2 and 1 as [`Cg::boxed_in_runs`] writes them.
    fn stacked(&self, a: inkwell::values::ArrayValue<'ctx>, el: El, buf: PointerValue<'ctx>) -> R<V<'ctx>> {
        let n = a.get_type().len();
        let i64t = self.ctx.i64_type();
        self.stack_header(&self.b, buf, fuse::dtype_of(el), i64t.const_int(n as u64, false))?;
        self.store_runs(a, el, buf)?;
        Ok(V::P(buf, true))
    }

    pub(crate) fn call_user(&mut self, site: usize, fid: FnId, vals: Vec<V<'ctx>>) -> R<V<'ctx>> {
        let chars_alt = self.chars_alt.take();
        let regs_alt = self.regs_alt.take();
        let into_alt = self.into_alt.take();
        let join_alt = self.join_site.filter(|j| j.0 == site);
        if join_alt.is_some() {
            self.join_site = None;
        }
        let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&site).cloned()) else {
            // the call's argument types never became known (it cannot be reached)
            let m = self.cstring("internal error: unreachable call")?;
            self.call_rt("mim_panic", &[m.into()])?;
            return Ok(self.null());
        };
        let (kind, fork_depth) = match self.fj.kinds.remove(&site) {
            Some((kd, d)) => (kd, d),
            None => (self.kind_for(fid), None),
        };
        let spec = self.spec(&k)?;
        // (asked for its parts: the version returning them, where there is one)
        let parts = self.want_parts_site == Some(site)
            && fork_depth.is_none()
            && matches!(kind, Kind::Plain | Kind::Native | Kind::Seq | Kind::NativeSeq)
            && self.parts_tys(spec.ret).is_some();
        if self.want_parts_site == Some(site) {
            self.want_parts_site = None;
        }
        let f = if parts { self.request_parts(&k, kind)? } else { self.request(&k, kind)? };
        let path_s = self.p.fn_path(fid).join("::");
        let pnames: Vec<String> = match &self.p.fns[fid].kind {
            FnKind::User(d) => d.params.iter().map(|p| p.name.clone()).collect(),
            _ => vec![],
        };
        let mut argv = Vec::new();
        let mut conv = Vec::new();
        let consumed = self.consumed(&k);
        let converts: Vec<bool> = (0..vals.len()).map(|i| self.cur_spec.as_ref().is_some_and(|s| s.converts.contains(&(site, i)))).collect();
        // (converted copies of lent lists, released after the call)
        let mut copies = Vec::new();
        // a variable at its last use, also read by another argument, handed
        // to a parameter the callee takes: its own reference handed over
        // (its slot emptied below), not a new one taken for the callee and
        // the variable's dropped (brackets' `check(…, grown, max(d, ≢ grown))`:
        // two runtime calls at every push)
        let mut handed: Vec<(usize, PointerValue<'ctx>)> = Vec::new();
        // (a short list in registers lent to a callee that cannot keep it:
        // written in a stack block, not on the heap)
        let lend = self.lend_on_stack(site, fid);
        for (i, v) in vals.into_iter().enumerate() {
            if lend.get(i).copied().unwrap_or(false)
                && let V::A(a, el) = v
                && matches!(spec.params[i], Ty::Arr(pe, _) if pe == el)
            {
                let buf = self.stack_block(a.get_type().len() as u64)?;
                let c = self.stacked(a, el, buf)?;
                argv.push(self.basic(c).into());
                continue;
            }
            // a list of unknown type for a parameter declared a typed list:
            // converted here (the callee is compiled for the declared type)
            let what = format!("argument `{}` of `{path_s}`", pnames[i]);
            let takes = consumed.get(i).copied().unwrap_or(false);
            let c = if converts[i] && !takes {
                let (c, copy) = self.convert_arg(v, spec.params[i], &what)?;
                copies.extend(copy);
                c
            } else if converts[i] {
                self.convert_slot(v, Ty::Dyn, spec.params[i], &what)?
            } else if let Some(&at) = k.1.get(i)
                && list_conv(at, spec.params[i]).is_some_and(|(_, d)| d >= 2 || dynish(at))
            {
                // (lists of lists of other numbers for a parameter declared
                // `[[u8]]`, a value of unknown type for a list of numbers)
                self.convert_slot(v, at, spec.params[i], &what)?
            } else {
                self.as_ty(v, spec.params[i], &what)?
            };
            if takes
                && !converts[i]
                && let (V::P(p, false), V::P(q, false)) = (v, c)
                && p == q
                && self.after_args.iter().any(|(j, name)| *j == i && self.lookup(name).is_some_and(|l| l.owned))
            {
                handed.push((i, p));
                argv.push(p.into());
                continue;
            }
            if takes {
                let c = self.hand_over(c)?; // the callee takes it
                argv.push(self.basic(c).into());
                continue;
            }
            argv.push(self.basic(c).into());
            conv.push(c);
        }
        if matches!(kind, Kind::Native | Kind::NativeSeq)
            && let Some(me) = self.lazy_deep.clone()
        {
            // too deep: this whole call starts over on the net
            let d = self.cur_depth.ok_or("internal compiler error: native call outside a native frame")?;
            let wasm = self.module.get_triple().as_str().to_string_lossy().starts_with("wasm");
            let limit = self.ctx.i32_type().const_int(if wasm { NATIVE_LIMIT_WASM } else { NATIVE_LIMIT }, false);
            let is_deep = self.b.build_int_compare(IntPredicate::UGT, d, limit, "deep").s()?;
            let fun = self.cur_fn.unwrap();
            let deep_bb = self.ctx.append_basic_block(fun, "restart_deep");
            let go = self.ctx.append_basic_block(fun, "call");
            self.b.build_conditional_branch(is_deep, deep_bb, go).s()?;
            self.b.position_at_end(deep_bb);
            let wrap = self.request(&me, Kind::NetWrap)?;
            let n = fun.count_params() - 1;
            let own: Vec<BasicMetadataValueEnum> = (0..n).map(|i| fun.get_nth_param(i).unwrap().into()).collect();
            self.call_rt("mim_deep_enter", &[])?;
            let r = self.b.build_call(wrap, &own, "").s()?.try_as_basic_value().basic().unwrap();
            self.call_rt("mim_deep_leave", &[])?;
            self.b.build_return(Some(&r)).s()?;
            self.b.position_at_end(go);
        }
        if kind.has_depth() {
            let d1 = match fork_depth {
                Some(d) => d,
                None => {
                    let d = self.cur_depth.ok_or("internal compiler error: native call outside a native frame")?;
                    self.b.build_int_add(d, self.ctx.i32_type().const_int(1, false), "").s()?
                }
            };
            argv.push(d1.into());
        }
        // a variable handed to a parameter the callee takes, at its last
        // use: the callee holds its own reference now (hand_over), so the
        // variable's goes before the call, not after it, and the callee holds
        // the only one (`compressed[i] = root` further down changes the list
        // in place instead of copying it at every level of a `find`)
        for (j, name) in std::mem::take(&mut self.after_args) {
            if consumed.get(j).copied().unwrap_or(false)
                && let Some((slot, lty)) = self.lookup(&name).filter(|l| l.owned).map(|l| (l.slot, l.ty))
            {
                if let Some(&(_, p)) = handed.iter().find(|(i, _)| *i == j) {
                    // (its reference is the callee's now; should the slot
                    // hold another value, the callee is given one of its own
                    // and the slot's goes, as before)
                    let cur = self.b.build_load(self.ptr, slot, "").s()?.into_pointer_value();
                    self.b.build_store(slot, self.ptr.const_null()).s()?;
                    let fun = self.cur_fn.ok_or("internal compiler error: a call outside a function")?;
                    let (fix, done) = (self.ctx.append_basic_block(fun, "handed_other"), self.ctx.append_basic_block(fun, "handed"));
                    let same = self.b.build_int_compare(IntPredicate::EQ, cur, p, "").s()?;
                    self.b.build_conditional_branch(same, done, fix).s()?;
                    self.b.position_at_end(fix);
                    self.call_rt("mim_retain", &[p.into()])?;
                    self.release_typed(cur, lty)?;
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(done);
                    continue;
                }
                // (checked for null: a variable that moved into the call
                // left one, and the release then folds away)
                let cur = self.b.build_load(self.ptr, slot, "").s()?;
                self.release_typed(cur.into_pointer_value(), lty)?;
                self.b.build_store(slot, self.ptr.const_null()).s()?;
            }
        }
        // a call to itself that is the function's result: every local its
        // arguments do not use is released first (and its slot emptied, so
        // the release at the end of its scope folds away), leaving the call
        // the last thing done: the recursion runs as a loop, deep or not
        if Some(fid) == self.cur_fid
            && self.body_exit.is_none()
            && self.futures.iter().all(|f| f.is_empty())
            && let Some(per_arg) = self.tail_calls.get(&site).cloned()
        {
            // (a variable passed as it is to a parameter the callee takes
            // has been handed its own reference: the variable's goes too,
            // and the callee holds the only one, changing it in place)
            let keep: std::collections::HashSet<String> = per_arg
                .iter()
                .enumerate()
                .filter(|(j, a)| !(a.direct.is_some() && consumed.get(*j).copied().unwrap_or(false)))
                .flat_map(|(_, a)| a.roots.iter().cloned())
                .collect();
            // a kept name that borrows from another local (a `match`
            // binding points into the value matched, which a local of its
            // own holds): what it borrows from is not known here, so
            // nothing is released early (a parameter is the caller's)
            let params: Vec<String> = match &self.p.fns[fid].kind {
                FnKind::User(d) => d.params.iter().map(|p| p.name.clone()).collect(),
                _ => Vec::new(),
            };
            // (a number held in a register borrows nothing)
            let borrows = keep.iter().any(|n| !params.contains(n) && self.lookup(n).is_some_and(|l| !l.owned && self.repr(l.ty).is_pointer_type()));
            let early: Vec<(PointerValue<'ctx>, bool, Ty)> =
                if borrows { Vec::new() } else { self.scopes.iter().flatten().filter(|l| l.owned && !keep.contains(&l.name)).map(|l| (l.slot, l.moves, l.ty)).collect() };
            for (slot, moves, lty) in early {
                let cur = self.b.build_load(self.ptr, slot, "").s()?;
                if moves {
                    self.release(cur.into_pointer_value())?;
                } else {
                    self.release_typed(cur.into_pointer_value(), lty)?;
                }
                self.b.build_store(slot, self.ptr.const_null()).s()?;
            }
        }
        let r = match chars_alt {
            // (a function keeping a list in registers calling itself: its
            // version handed the list's length and room, regs.rs)
            None if let Some((len, room)) = regs_alt => {
                if fork_depth.is_some() || parts {
                    return Err("internal compiler error: a call with a list in registers of the wrong kind".into());
                }
                let fv = self.request_regs(&k, kind, self.regs_param.ok_or("internal compiler error: no list in registers")?)?;
                let mut av = argv.clone();
                av.push(len.into());
                av.push(room.into());
                self.b.build_call(fv, &av, "").s()?.try_as_basic_value().basic().unwrap()
            }
            // (the text it gives appended to a join's text: its `.join`
            // version, which gives that text back)
            None if let Some((_, acc, sep, first)) = join_alt.filter(|_| kind == Kind::Plain && fork_depth.is_none() && !parts && into_alt.is_none() && self.join_fn_ok(&k)) => {
                let fv = self.request_join(&k)?;
                let mut av = argv.clone();
                av.extend::<[BasicMetadataValueEnum; 3]>([acc.into(), sep.into(), first.into()]);
                self.join_done = true;
                self.b.build_call(fv, &av, "").s()?.try_as_basic_value().basic().unwrap()
            }
            // (the list it gives made in a block of the caller's: into.rs)
            None if let Some(buf) = into_alt.filter(|_| kind == Kind::Plain && fork_depth.is_none() && !parts) => {
                let fv = self.request_into(&k)?;
                let mut av = argv.clone();
                av.push(buf.into());
                self.b.build_call(fv, &av, "").s()?.try_as_basic_value().basic().unwrap()
            }
            None => self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap(),
            // (a function reading the view so too: its version over it)
            Some(chars::CharsAlt::View(j)) => {
                if fork_depth.is_some() {
                    return Err("internal compiler error: a chars view call of the wrong kind".into());
                }
                let fv = self.request_chars(&k, kind, j, parts)?;
                self.b.build_call(fv, &argv, "").s()?.try_as_basic_value().basic().unwrap()
            }
            Some(chars::CharsAlt::Branch(j, ascii)) => {
                if fork_depth.is_some() {
                    return Err("internal compiler error: a chars view call of the wrong kind".into());
                }
                let fv = self.request_chars(&k, kind, j, parts)?;
                let fun = self.cur_fn.unwrap();
                let (vb, lb, done) = (self.ctx.append_basic_block(fun, "call_view"), self.ctx.append_basic_block(fun, "call_list"), self.ctx.append_basic_block(fun, "called"));
                self.b.build_conditional_branch(ascii, vb, lb).s()?;
                self.b.position_at_end(vb);
                let rv = self.b.build_call(fv, &argv, "").s()?.try_as_basic_value().basic().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(lb);
                let rl = self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let ph = self.b.build_phi(rv.get_type(), "").s()?;
                ph.add_incoming(&[(&rv, vb), (&rl, lb)]);
                ph.as_basic_value()
            }
        };
        if parts {
            self.parts_result = Some(r.into_struct_value());
        }
        for c in conv {
            self.drop_tmp(c)?;
        }
        for (p, copied) in copies {
            let fun = self.cur_fn.unwrap();
            let free = self.ctx.append_basic_block(fun, "conv_free");
            let after = self.ctx.append_basic_block(fun, "conv_after");
            self.b.build_conditional_branch(copied, free, after).s()?;
            self.b.position_at_end(free);
            self.release(p)?;
            self.b.build_unconditional_branch(after).s()?;
            self.b.position_at_end(after);
        }
        if parts {
            return Ok(self.null());
        }
        Ok(self.val_of(r, spec.ret, true))
    }

    pub(crate) fn scalar_unary(&self, op: UnOp, a: V<'ctx>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let a = self.widen(a)?;
        Ok(match (op, a) {
            (UnOp::Not, _) => V::B(self.b.build_not(self.truth(a)?, "").s()?),
            (UnOp::BitNot, V::B(x)) => V::B(self.b.build_not(x, "").s()?),
            (UnOp::BitNot, V::F(_)) => return Err("`~` needs an integer, not a float".into()),
            (UnOp::BitNot, _) => V::I(self.b.build_not(self.to_i64(a)?, "").s()?),
            (UnOp::Neg, V::F(f)) => V::F(self.b.build_float_neg(f, "").s()?),
            (UnOp::Neg, _) => V::I(self.b.build_int_neg(self.to_i64(a)?, "").s()?),
            (UnOp::Abs, V::F(f)) => {
                let fabs = self.intrinsic("llvm.fabs")?;
                V::F(self.b.build_call(fabs, &[f.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value())
            }
            (UnOp::Abs, _) => {
                let x = self.to_i64(a)?;
                let neg = self.b.build_int_compare(IntPredicate::SLT, x, i64t.const_zero(), "").s()?;
                let nx = self.b.build_int_neg(x, "").s()?;
                V::I(self.b.build_select(neg, nx, x, "").s()?.into_int_value())
            }
        })
    }

    fn is_unboxed(v: &V) -> bool {
        !matches!(v, V::P(..))
    }

    // ---- complex numbers ----------------------------------------------

    /// `{ double, double }`: a complex number in registers
    fn cplx_ty(&self) -> inkwell::types::StructType<'ctx> {
        let f = self.ctx.f64_type();
        self.ctx.struct_type(&[f.into(), f.into()], false)
    }

    /// A standard function on complex numbers, given its arguments in
    /// registers (`__complex`, the literal's; math::re, im, conj, abs, arg,
    /// complex; math::exp and sqrt of a complex number). None for any
    /// other call, or arguments on the heap (the runtime's then).
    fn cplx_call(&self, fid: FnId, name: &str, vals: &[V<'ctx>], ty: Ty) -> R<Option<V<'ctx>>> {
        let m = &self.p.mods[self.p.fns[fid].module];
        if m.package != "std" || vals.iter().any(|v| matches!(v, V::P(..) | V::A(..) | V::R(..))) {
            return Ok(None);
        }
        let complex = matches!(vals.first(), Some(V::C(..)));
        let f64t = self.ctx.f64_type();
        let r = match (m.name.as_str(), name, vals) {
            ("prelude", "__complex", [a, b]) | ("math", "complex", [a, b]) => {
                let (re, im) = (self.to_f64(*a)?, self.to_f64(*b)?);
                self.cplx_make(re, im, false)?
            }
            ("math", "re", [z]) => V::F(self.cplx_parts(*z)?.0),
            ("math", "im", [z]) => V::F(self.cplx_parts(*z)?.1),
            ("math", "arg", [z]) => {
                let (re, im) = self.cplx_parts(*z)?;
                V::F(self.libm2("atan2", im, re)?)
            }
            ("math", "conj", [V::C(z, c64)]) => {
                let (re, im) = self.cplx_parts(V::C(*z, *c64))?;
                self.cplx_make(re, self.b.build_float_neg(im, "").s()?, *c64)?
            }
            ("math", "conj", [x]) => *x,
            ("math", "abs", [z @ V::C(..)]) => {
                let (re, im) = self.cplx_parts(*z)?;
                V::F(self.libm2("hypot", re, im)?)
            }
            ("math", "abs", [x @ (V::F(_) | V::F32(_))]) => {
                let fabs = self.intrinsic("llvm.fabs")?;
                let a = self.b.build_call(fabs, &[self.to_f64(*x)?.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value();
                if matches!(x, V::F32(_)) { V::F32(self.b.build_float_trunc(a, self.ctx.f32_type(), "").s()?) } else { V::F(a) }
            }
            ("math", "abs", [x @ V::N(_, k)]) if !k.signed() => *x,
            ("math", "abs", [x @ (V::I(_) | V::N(..) | V::B(_))]) => {
                let n = self.to_i64(*x)?;
                let neg = self.b.build_int_compare(IntPredicate::SLT, n, n.get_type().const_zero(), "").s()?;
                let m = self.b.build_int_neg(n, "").s()?;
                let a = V::I(self.b.build_select(neg, m, n, "").s()?.into_int_value());
                if let V::N(_, k) = x { V::N(self.trunc_int(self.to_i64(a)?, *k)?, *k) } else { a }
            }
            ("math", "exp", [z @ V::C(_, c64)]) if complex => {
                // e^(a + bi) = eᵃ (cos b + i sin b)
                let (re, im) = self.cplx_parts(*z)?;
                let call1 = |i: &str, x: FloatValue<'ctx>| -> R<FloatValue<'ctx>> {
                    let f = self.intrinsic(i)?;
                    Ok(self.b.build_call(f, &[x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value())
                };
                let m = call1("llvm.exp", re)?;
                let (c, s) = (call1("llvm.cos", im)?, call1("llvm.sin", im)?);
                self.cplx_make(self.b.build_float_mul(m, c, "").s()?, self.b.build_float_mul(m, s, "").s()?, *c64)?
            }
            ("math", "sqrt", [z @ V::C(_, c64)]) if complex => {
                // the principal root, by the runtime (mimic_std.c)
                let (re, im) = self.cplx_parts(*z)?;
                let r = self.entry_alloca_ty(f64t.into(), "sqrt_re")?;
                let i = self.entry_alloca_ty(f64t.into(), "sqrt_im")?;
                self.call_rt("mim_cplx_sqrt", &[re.into(), im.into(), r.into(), i.into()])?;
                let re = self.b.build_load(f64t, r, "").s()?.into_float_value();
                let im = self.b.build_load(f64t, i, "").s()?.into_float_value();
                self.cplx_make(re, im, *c64)?
            }
            _ => return Ok(None),
        };
        Ok(Some(self.as_ty(r, ty, &format!("result of `{name}`"))?))
    }

    /// A call of a C library function of two doubles (`hypot`, `atan2`).
    fn libm2(&self, name: &str, x: FloatValue<'ctx>, y: FloatValue<'ctx>) -> R<FloatValue<'ctx>> {
        let f64t = self.ctx.f64_type();
        let f = self.module.get_function(name).unwrap_or_else(|| self.module.add_function(name, f64t.fn_type(&[f64t.into(), f64t.into()], false), Some(Linkage::External)));
        Ok(self.b.build_call(f, &[x.into(), y.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value())
    }

    /// A complex number from its parts (a c64's rounded to f32).
    fn cplx_make(&self, re: FloatValue<'ctx>, im: FloatValue<'ctx>, c64: bool) -> R<V<'ctx>> {
        let round = |x: FloatValue<'ctx>| -> R<FloatValue<'ctx>> {
            let n = self.b.build_float_trunc(x, self.ctx.f32_type(), "").s()?;
            self.b.build_float_ext(n, self.ctx.f64_type(), "").s()
        };
        let (re, im) = if c64 { (round(re)?, round(im)?) } else { (re, im) };
        let z = self.cplx_ty().get_undef();
        let z = self.b.build_insert_value(z, re, 0, "").s()?;
        let z = self.b.build_insert_value(z, im, 1, "").s()?;
        Ok(V::C(z.into_struct_value(), c64))
    }

    /// The two parts of a number (a real one's imaginary part is 0; a value
    /// on the heap is read by the runtime, which stops the program when it
    /// is not a number). Borrows `v`.
    fn cplx_parts(&self, v: V<'ctx>) -> R<(FloatValue<'ctx>, FloatValue<'ctx>)> {
        Ok(match v {
            V::C(z, _) => (self.b.build_extract_value(z, 0, "").s()?.into_float_value(), self.b.build_extract_value(z, 1, "").s()?.into_float_value()),
            V::P(p, _) => {
                let re = self.call_rt("mim_cplx_re", &[p.into()])?.unwrap().into_float_value();
                let im = self.call_rt("mim_cplx_im", &[p.into()])?.unwrap().into_float_value();
                (re, im)
            }
            _ => (self.to_f64(v)?, self.ctx.f64_type().const_zero()),
        })
    }

    /// `a op b` with a complex number on either side, in registers: + - × ÷
    /// give a complex number (a c64 when the types say so), == and ≠ a
    /// truth value.
    fn cplx_binary(&self, op: BinOp, a: V<'ctx>, b: V<'ctx>, ty: Ty) -> R<V<'ctx>> {
        let (p, q) = self.cplx_parts(a)?;
        let (x, y) = self.cplx_parts(b)?;
        let bld = &self.b;
        let c64 = ty == Ty::C64;
        match op {
            BinOp::Eq | BinOp::Ne => {
                let (pr, l) = if op == BinOp::Eq { (FloatPredicate::OEQ, true) } else { (FloatPredicate::UNE, false) };
                let r1 = bld.build_float_compare(pr, p, x, "").s()?;
                let r2 = bld.build_float_compare(pr, q, y, "").s()?;
                Ok(V::B(if l { bld.build_and(r1, r2, "").s()? } else { bld.build_or(r1, r2, "").s()? }))
            }
            BinOp::Add => self.cplx_make(bld.build_float_add(p, x, "").s()?, bld.build_float_add(q, y, "").s()?, c64),
            BinOp::Sub => self.cplx_make(bld.build_float_sub(p, x, "").s()?, bld.build_float_sub(q, y, "").s()?, c64),
            BinOp::Mul => {
                let re = bld.build_float_sub(bld.build_float_mul(p, x, "").s()?, bld.build_float_mul(q, y, "").s()?, "").s()?;
                let im = bld.build_float_add(bld.build_float_mul(p, y, "").s()?, bld.build_float_mul(q, x, "").s()?, "").s()?;
                self.cplx_make(re, im, c64)
            }
            BinOp::Div => {
                // (p + qi) / (x + yi) = ((px + qy) + (qx − py)i) / (x² + y²),
                // by Smith's method (no overflow on the way): with |x| ≥ |y|,
                // r = y/x, d = x + yr: ((p + qr) + (q − pr)i) / d; else the
                // same with the roles of x and y swapped
                let fabs = self.intrinsic("llvm.fabs")?;
                let ax = bld.build_call(fabs, &[x.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value();
                let ay = bld.build_call(fabs, &[y.into()], "").s()?.try_as_basic_value().basic().unwrap().into_float_value();
                let wide = bld.build_float_compare(FloatPredicate::OGE, ax, ay, "").s()?;
                // |x| ≥ |y|
                let r1 = bld.build_float_div(y, x, "").s()?;
                let d1 = bld.build_float_add(x, bld.build_float_mul(y, r1, "").s()?, "").s()?;
                let re1 = bld.build_float_div(bld.build_float_add(p, bld.build_float_mul(q, r1, "").s()?, "").s()?, d1, "").s()?;
                let im1 = bld.build_float_div(bld.build_float_sub(q, bld.build_float_mul(p, r1, "").s()?, "").s()?, d1, "").s()?;
                // |x| < |y|
                let r2 = bld.build_float_div(x, y, "").s()?;
                let d2 = bld.build_float_add(bld.build_float_mul(x, r2, "").s()?, y, "").s()?;
                let re2 = bld.build_float_div(bld.build_float_add(bld.build_float_mul(p, r2, "").s()?, q, "").s()?, d2, "").s()?;
                let im2 = bld.build_float_div(bld.build_float_sub(bld.build_float_mul(q, r2, "").s()?, p, "").s()?, d2, "").s()?;
                // (division by 0: as the runtime, each part over x)
                let zero = self.ctx.f64_type().const_zero();
                let both0 = bld.build_and(bld.build_float_compare(FloatPredicate::OEQ, x, zero, "").s()?, bld.build_float_compare(FloatPredicate::OEQ, y, zero, "").s()?, "").s()?;
                let re0 = bld.build_float_div(p, x, "").s()?;
                let im0 = bld.build_float_div(q, x, "").s()?;
                let sel = |c, t: FloatValue<'ctx>, e: FloatValue<'ctx>| -> R<FloatValue<'ctx>> { Ok(bld.build_select(c, t, e, "").s()?.into_float_value()) };
                let re = sel(both0, re0, sel(wide, re1, re2)?)?;
                let im = sel(both0, im0, sel(wide, im1, im2)?)?;
                self.cplx_make(re, im, c64)
            }
            _ => Err(format!("operator `{}` is not defined for complex numbers", op.symbol())),
        }
    }

    /// An f32 or a sized whole number as an f64 or i64 (exactly; a u64 as
    /// its bit pattern); anything else as it is.
    pub(crate) fn widen(&self, v: V<'ctx>) -> R<V<'ctx>> {
        Ok(match v {
            V::F32(_) => V::F(self.to_f64(v)?),
            V::N(..) => V::I(self.to_i64(v)?),
            _ => v,
        })
    }

    /// `op` on scalars where f32 or a sized whole number is involved: the
    /// operands made the type the two make together (types::num_join), the
    /// operation done wide, the result narrowed to `ty` (a comparison stays
    /// a truth value). For + - × ÷ that is exactly f32 arithmetic, and for
    /// whole numbers the type's wrapping arithmetic (see [`Self::int_binary`]).
    fn narrow_binary(&self, op: BinOp, a: V<'ctx>, ta: Ty, b: V<'ctx>, tb: Ty, ty: Ty) -> R<V<'ctx>> {
        let joint = types::num_join(ta, false, tb, false);
        if let Some(k) = joint.int_k()
            && !matches!(op, BinOp::And | BinOp::Or)
            && !(op.is_bitwise() && ta == Ty::Bool && tb == Ty::Bool)
        {
            let r = self.int_binary(op, a, b, k)?;
            return if ty.int_k().is_some() { self.wrap_to(r, ty) } else { self.as_ty(r, ty, "operator result") };
        }
        let (a, b) = if joint == Ty::F32 { (self.narrow_to(a, joint, "operand")?, self.narrow_to(b, joint, "operand")?) } else { (a, b) };
        let r = self.scalar_binary(op, a, b)?;
        if ty == Ty::F32 || ty.int_k().is_some() { self.wrap_to(r, ty) } else { self.as_ty(r, ty, "operator result") }
    }

    /// `op` on two whole numbers made values of the sized type `k` (each
    /// wrapped into it, as C converts them): computed on 64 bits, which the
    /// caller wraps to `k` again. The values of a type narrower than 64
    /// bits are exact in an i64, so only u64 needs operations of its own:
    /// `div`, `%`, the order, `⌈ ⌊` and `>>` unsigned, `/` of its unsigned
    /// value; and `>>>` of a signed one shifts its own bits only.
    pub(crate) fn int_binary(&self, op: BinOp, a: V<'ctx>, b: V<'ctx>, k: types::Ik) -> R<V<'ctx>> {
        use BinOp::*;
        use types::Ik;
        let as_k = |v: V<'ctx>| -> R<IntValue<'ctx>> {
            let x = match v {
                V::F(_) | V::F32(_) | V::P(..) => return Err("internal compiler error: a whole-number operation on a value that is not one".into()),
                _ => self.to_i64(v)?,
            };
            self.ext_int(self.trunc_int(x, k)?, k)
        };
        let (x, y) = (as_k(a)?, as_k(b)?);
        let bld = &self.b;
        let i64t = self.ctx.i64_type();
        if op == Div {
            let f = |v: IntValue<'ctx>| -> R<FloatValue<'ctx>> {
                Ok(if k == Ik::U64 { bld.build_unsigned_int_to_float(v, self.ctx.f64_type(), "").s()? } else { bld.build_signed_int_to_float(v, self.ctx.f64_type(), "").s()? })
            };
            return Ok(V::F(bld.build_float_div(f(x)?, f(y)?, "").s()?));
        }
        if k == Ik::U64 {
            let cmp = |p: IntPredicate| -> R<V<'ctx>> { Ok(V::B(bld.build_int_compare(p, x, y, "").s()?)) };
            match op {
                IntDiv | Mod => {
                    let z = bld.build_int_compare(IntPredicate::EQ, y, i64t.const_zero(), "").s()?;
                    self.panic_if(z, if op == IntDiv { "integer division by zero" } else { "integer modulo by zero" })?;
                    let bld = &self.b;
                    return Ok(V::I(if op == IntDiv { bld.build_int_unsigned_div(x, y, "").s()? } else { bld.build_int_unsigned_rem(x, y, "").s()? }));
                }
                Lt => return cmp(IntPredicate::ULT),
                Le => return cmp(IntPredicate::ULE),
                Gt => return cmp(IntPredicate::UGT),
                Ge => return cmp(IntPredicate::UGE),
                Max | Min => {
                    let c = bld.build_int_compare(if op == Max { IntPredicate::UGT } else { IntPredicate::ULT }, x, y, "").s()?;
                    return Ok(V::I(bld.build_select(c, x, y, "").s()?.into_int_value()));
                }
                Shr => return self.scalar_binary(UShr, V::I(x), V::I(y)),
                _ => {}
            }
        }
        if op == UShr && k.signed() {
            let mask = i64t.const_int((1u64 << k.bits()) - 1, false);
            let xm = bld.build_and(x, mask, "").s()?;
            return self.scalar_binary(UShr, V::I(xm), V::I(y));
        }
        self.scalar_binary(op, V::I(x), V::I(y))
    }

    /// An arithmetic result as an f32 (rounded) or a sized whole number
    /// (wrapped).
    /// A reduction's result `r` as its type `ty`: `+/` and `×/` of sized
    /// whole numbers wrap within it, as their arithmetic does (computed on
    /// 64 bits, the low bits are the type's own)
    pub(crate) fn reduced_as(&self, prim: Prim, r: V<'ctx>, ty: Ty) -> R<V<'ctx>> {
        if matches!(prim, Prim::Sum | Prim::Product) && ty.int_k().is_some() { self.wrap_to(r, ty) } else { self.as_ty(r, ty, "reduction") }
    }

    fn wrap_to(&self, v: V<'ctx>, ty: Ty) -> R<V<'ctx>> {
        match (ty.int_k(), v) {
            (Some(k), V::I(x)) => Ok(V::N(self.trunc_int(x, k)?, k)),
            (Some(k), V::N(..) | V::B(_)) => Ok(V::N(self.trunc_int(self.to_i64(v)?, k)?, k)),
            _ => self.narrow_to(v, ty, "operator result"),
        }
    }

    /// `v` (of type `from`) moving into a slot of type `to`. A value's type
    /// says how it is stored, so a list of integers (or booleans) going where
    /// a list of floats (or integers) is declared is converted here, once;
    /// a list whose type is not known statically is checked.
    /// A list of unknown type passed for a parameter declared `[i64]` or
    /// `[f64]` (a lent one): passed as it is when it is already that kind
    /// of list, which one load and compare shows (the common case: a call
    /// in a loop pays nothing more); else converted by the runtime. The
    /// second part, when given, is the value passed and whether it is a
    /// converted copy, to release after the call.
    #[allow(clippy::type_complexity)]
    fn convert_arg(&mut self, v: V<'ctx>, to: Ty, what: &str) -> R<(V<'ctx>, Option<(PointerValue<'ctx>, IntValue<'ctx>)>)> {
        let el = match to {
            Ty::Arr(el, _) => el,
            Ty::Shaped(id) => types::shape_el(id),
            _ => El::Dyn,
        };
        let dt: u64 = match el {
            El::I64 => 0,
            El::F64 => 1,
            El::Bool => 2,
            El::U8 => 8,
            _ => return Ok((self.as_ty(v, to, what)?, None)),
        };
        // (an array of rank 2 or more: of its rank)
        let rank: u64 = match to {
            Ty::Shaped(d) => types::shape_dims(d).len() as u64,
            _ => 1,
        };
        // (a list in registers, or one this call owns: the simple way)
        let V::P(p, false) = v else { return Ok((self.convert_slot(v, Ty::Dyn, to, what)?, None)) };
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let f = self.cur_fn.ok_or("internal compiler error: an argument outside a function")?;
        let check = self.ctx.append_basic_block(f, "conv_check");
        let slow = self.ctx.append_basic_block(f, "conv_slow");
        let done = self.ctx.append_basic_block(f, "conv_done");
        let null = self.b.build_is_null(p, "").s()?;
        self.b.build_conditional_branch(null, slow, check).s()?;
        // dtype and rank side by side: one 64-bit load and compare
        self.b.position_at_end(check);
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let kind_p = self.b.build_struct_gep(hdr, p, 1, "").s()?;
        let kind = self.b.build_load(i64t, kind_p, "kind").s()?.into_int_value();
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want = if little { (rank << 32) | dt } else { (dt << 32) | rank };
        let ok = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
        self.b.build_conditional_branch(ok, done, slow).s()?;
        self.b.position_at_end(slow);
        self.check_shape(p, to, what, true)?;
        // (the same list handed again: its converted copy again, not a new
        // one each call, mim_vec_as_memo)
        let r = self.call_rt_ptr("mim_vec_as_memo", &[p.into(), self.i32c(dt as i32)])?;
        let r = self.basic(r).into_pointer_value();
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let ptr = self.b.build_phi(self.ptr, "conv").s()?;
        ptr.add_incoming(&[(&p, check), (&r, slow_end)]);
        let flag = self.b.build_phi(self.ctx.bool_type(), "conv_owned").s()?;
        let (no, yes) = (self.ctx.bool_type().const_zero(), self.ctx.bool_type().const_int(1, false));
        flag.add_incoming(&[(&no, check), (&yes, slow_end)]);
        let ptr = ptr.as_basic_value().into_pointer_value();
        let c = self.as_ty(V::P(ptr, false), to, what)?;
        Ok((c, Some((ptr, flag.as_basic_value().into_int_value()))))
    }

    fn convert_slot(&mut self, v: V<'ctx>, from: Ty, to: Ty, what: &str) -> R<V<'ctx>> {
        // a list in registers made another in registers: element by element
        if let (Some((el, n)), V::A(..)) = (fixed(to), v) {
            return self.as_fixed(v, el, n, what);
        }
        // a list of lists of numbers from lists of other numbers, or a list
        // of numbers from a value of unknown type: converted row by row and
        // checked here, at the binding (mim_list_as), so a typed list's
        // reads can rely on its kind
        if let Some((dt, depth)) = list_conv(from, to)
            && (depth >= 2 || dynish(from))
        {
            let b = self.boxed(v)?;
            let w = self.cstring(what)?;
            let r = self.call_rt_ptr("mim_list_as", &[self.basic(b).into(), self.i32c(dt), self.i32c(depth as i32), w.into()])?;
            self.drop_tmp(b)?;
            return self.as_ty(r, to, what);
        }
        // (an array of rank 2 or more: as a list of its elements)
        let (from, to_el) = match (from, to) {
            (Ty::Shaped(a), Ty::Shaped(b)) => (Ty::Arr(types::shape_el(a), 0), Ty::Arr(types::shape_el(b), 0)),
            (f, Ty::Shaped(b)) => (f, Ty::Arr(types::shape_el(b), 0)),
            (f, t) => (f, t),
        };
        let want = match to_el {
            Ty::Arr(El::F64, _) => Some(1),
            Ty::Arr(El::I64, _) => Some(0),
            Ty::Arr(El::Bool, _) => Some(2),
            // (bytes from other whole numbers: each checked)
            Ty::Arr(El::U8, _) => Some(8),
            _ => None,
        };
        let differs = matches!(
            (from, to_el),
            (Ty::Arr(El::I64 | El::Bool, _), Ty::Arr(El::F64, _)) | (Ty::Arr(El::Bool, _), Ty::Arr(El::I64, _)) | (Ty::Dyn | Ty::Arr(El::Dyn, _), Ty::Arr(El::F64 | El::I64 | El::Bool, _))
            // sized whole numbers and bytes widened; whole numbers made bytes
            | (Ty::Arr(El::U8 | El::I32 | El::Int(_), _), Ty::Arr(El::F64 | El::I64, _))
            | (Ty::Arr(El::I64 | El::Bool | El::I32 | El::Int(_), _) | Ty::Dyn | Ty::Arr(El::Dyn, _), Ty::Arr(El::U8, _))
        );
        let v = match (want, differs, v) {
            // a list in registers: convert its elements, then store it
            (Some(w), true, V::A(a, _)) if w != 8 => {
                let el = match w {
                    1 => El::F64,
                    2 => El::Bool,
                    8 => El::U8,
                    _ => El::I64,
                };
                let c = self.as_fixed(v, el, a.get_type().len(), what)?;
                self.boxed(c)?
            }
            (Some(w), true, V::P(..) | V::A(..)) => {
                let b = self.boxed(v)?;
                if let V::P(p, _) = b {
                    self.check_shape(p, to, what, true)?;
                }
                let r = self.call_rt_ptr("mim_vec_as", &[self.basic(b).into(), self.i32c(w)])?;
                self.drop_tmp(b)?;
                r
            }
            (_, _, v) => v,
        };
        self.as_ty(v, to, what)
    }

    /// At the top of a function: tell LLVM, with `llvm.assume` bundles, that
    /// a parameter's vector (or a record parameter and its vector fields) can
    /// be read. A borrowed value lives through the whole call, and unlike
    /// parameter attributes these facts survive inlining: header checks in
    /// loops, also in functions inlined into them, can then be hoisted.
    fn assume_params_live(&self, v: BasicValueEnum<'ctx>, t: Ty) -> R<()> {
        let BasicValueEnum::PointerValue(p) = v else { return Ok(()) };
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        let assume = |p: PointerValue<'ctx>, bytes: u64| -> R<()> {
            let f = Intrinsic::find("llvm.assume").ok_or("no llvm.assume")?.get_declaration(&self.module, &[]).ok_or("no llvm.assume")?;
            let bundles = [
                inkwell::values::OperandBundle::create("dereferenceable", &[p.into(), i64t.const_int(bytes, false).into()]),
                inkwell::values::OperandBundle::create("align", &[p.into(), i64t.const_int(8, false).into()]),
            ];
            self.b.build_direct_call_with_operand_bundles(f, &[self.ctx.bool_type().const_int(1, false).into()], &bundles, "").s()?;
            Ok(())
        };
        match t {
            Ty::Arr(El::F64 | El::I64 | El::Bool | El::U8 | El::I32 | El::F32, 0) => assume(p, self.live_bytes(t))?,
            Ty::Obj(_) if self.flat(t).is_some() => {}
            Ty::Obj(id) => {
                assume(p, self.live_bytes(t))?;
                let td = &self.p.types[types::obj_tid(id)];
                let mimic_syntax::ast::TypeKind::Record(fs) = &td.decl.kind else { return Ok(()) };
                let fields = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "fields").s()? };
                for (i, (_, ft, _)) in fs.iter().enumerate() {
                    let fty = types::ann_in(self.p, td.module, ft).unwrap_or(Ty::Dyn);
                    if !matches!(fty, Ty::Arr(El::F64 | El::I64 | El::Bool | El::U8 | El::I32 | El::F32, 0)) {
                        continue;
                    }
                    let fp = unsafe { self.b.build_in_bounds_gep(self.ptr, fields, &[i64t.const_int(i as u64, false)], "").s()? };
                    let fv = self.b.build_load(self.ptr, fp, "field").s()?;
                    self.tbaa(fv, "slot")?;
                    // (the bundle alone says it: with the same fact on the
                    // load too, LLVM drops the bundle as said twice, then
                    // the load as unused, and the field's reads in a loop,
                    // hoisted, lose it: their header checks stayed inside)
                    assume(fv.into_pointer_value(), self.live_bytes(fty))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// How many bytes at a live value of type `t` can always be read: the
    /// header, and for a record also its fields, which follow the header.
    fn live_bytes(&self, t: Ty) -> u64 {
        let pb = self.size.get_bit_width() as u64 / 8;
        let header = (24 + pb).div_ceil(8) * 8;
        match t {
            Ty::Obj(id) => match &self.p.types[types::obj_tid(id)].decl.kind {
                mimic_syntax::ast::TypeKind::Record(fs) => header + pb * fs.len() as u64,
                _ => header,
            },
            _ => header,
        }
    }

    /// A loaded value of type `t` that is always a live vector or record:
    /// tell LLVM its header can be read anywhere, so checks on it may leave
    /// loops.
    fn assume_live(&self, load: BasicValueEnum<'ctx>, t: Ty) -> R<()> {
        if !matches!(t, Ty::Arr(El::F64 | El::I64 | El::Bool | El::U8 | El::I32 | El::F32, 0) | Ty::Obj(_)) {
            return Ok(());
        }
        let i = inkwell::values::BasicValue::as_instruction_value(&load).ok_or("not an instruction")?;
        let empty = self.ctx.metadata_node(&[]);
        i.set_metadata(empty, self.ctx.get_kind_id("nonnull")).map_err(|e| e.to_string())?;
        let n = self.ctx.metadata_node(&[self.ctx.i64_type().const_int(self.live_bytes(t), false).into()]);
        i.set_metadata(n, self.ctx.get_kind_id("dereferenceable")).map_err(|e| e.to_string())?;
        // values are 8-byte aligned: with that, header loads may be hoisted
        let a = self.ctx.metadata_node(&[self.ctx.i64_type().const_int(8, false).into()]);
        i.set_metadata(a, self.ctx.get_kind_id("align")).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// `xs[i]` on a vector `q` known to hold exactly `n` elements of `el`:
    /// one check against the constant length, one load.
    fn index_known(&mut self, q: PointerValue<'ctx>, el: El, n: u32, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
        if i.get_zero_extended_constant().is_none_or(|k| k >= n as u64) {
            let ok = self.b.build_int_compare(IntPredicate::ULT, i, i64t.const_int(n as u64, false), "").s()?;
            let f = self.cur_fn.unwrap();
            let good = self.ctx.append_basic_block(f, "fk_ok");
            let bad = self.ctx.append_basic_block(f, "fk_bad");
            self.b.build_conditional_branch(ok, good, bad).s()?;
            self.b.position_at_end(bad);
            self.call_rt("mim_index_fail", &[q.into(), i.into()])?;
            self.b.build_unreachable().s()?;
            self.b.position_at_end(good);
        }
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), q, &[i32t.const_int(1, false)], "data").s()? };
        let et = self.el_mem_ty(el);
        let ep = unsafe { self.b.build_in_bounds_gep(et, data, &[i], "").s()? };
        let x = self.b.build_load(et, ep, "").s()?;
        self.el_from_mem(x, el)
    }

    /// `xs[i]` on a local list kept in registers (its stack slot `slot`):
    /// checked against the known length, read in place.
    fn index_slot(&mut self, slot: PointerValue<'ctx>, t: Ty, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let (el, n) = fixed(t).ok_or("internal compiler error: not a list in registers")?;
        let i64t = self.ctx.i64_type();
        let at = self.repr(t);
        if i.get_zero_extended_constant().is_none_or(|k| k >= n as u64) {
            let ok = self.b.build_int_compare(IntPredicate::ULT, i, i64t.const_int(n as u64, false), "").s()?;
            let f = self.cur_fn.unwrap();
            let good = self.ctx.append_basic_block(f, "fx_ok");
            let bad = self.ctx.append_basic_block(f, "fx_bad");
            self.b.build_conditional_branch(ok, good, bad).s()?;
            self.b.position_at_end(bad);
            let cur = self.b.build_load(at, slot, "").s()?;
            let bx = self.boxed(self.val_of(cur, t, false))?;
            self.call_rt("mim_index_fail", &[self.basic(bx).into(), i.into()])?;
            self.b.build_unreachable().s()?;
            self.b.position_at_end(good);
        }
        // the whole value, then a select: no indexed access to the slot, so
        // LLVM keeps the local in registers
        let whole = self.b.build_load(at, slot, "").s()?.into_array_value();
        self.select_elem(whole, el, i)
    }

    /// `xs[i]` on a list in registers: a constant index is checked when
    /// compiling (and reads the register); any other is checked against the
    /// known length and reads a stack copy (LLVM keeps it in registers when
    /// it can).
    fn index_fixed(&mut self, a: V<'ctx>, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let V::A(arr, el) = a else { return Err("internal compiler error: not a list in registers".into()) };
        let n = arr.get_type().len();
        let i64t = self.ctx.i64_type();
        if let Some(k) = i.get_zero_extended_constant().filter(|k| *k < n as u64) {
            return self.elem_at(arr, el, k as u32);
        }
        let ok = self.b.build_int_compare(IntPredicate::ULT, i, i64t.const_int(n as u64, false), "").s()?;
        let f = self.cur_fn.unwrap();
        let good = self.ctx.append_basic_block(f, "fx_ok");
        let bad = self.ctx.append_basic_block(f, "fx_bad");
        self.b.build_conditional_branch(ok, good, bad).s()?;
        self.b.position_at_end(bad);
        let bx = self.boxed(a)?;
        self.call_rt("mim_index_fail", &[self.basic(bx).into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(good);
        self.select_elem(arr, el, i)
    }

    /// `put(xs, i, x)` on a list in registers: `i` checked against the known
    /// length (as `index_fixed`), then each element `x` where its index is
    /// `i`, else what it was (selects: no memory).
    fn set_fixed(&mut self, a: V<'ctx>, i: IntValue<'ctx>, x: V<'ctx>) -> R<V<'ctx>> {
        let V::A(arr, el) = a else { return Err("internal compiler error: not a list in registers".into()) };
        let n = arr.get_type().len();
        let i64t = self.ctx.i64_type();
        let x = self.el_basic(x, el)?;
        if let Some(k) = i.get_zero_extended_constant().filter(|k| *k < n as u64) {
            return Ok(V::A(self.b.build_insert_value(arr, x, k as u32, "").s()?.into_array_value(), el));
        }
        let ok = self.b.build_int_compare(IntPredicate::ULT, i, i64t.const_int(n as u64, false), "").s()?;
        let f = self.cur_fn.unwrap();
        let good = self.ctx.append_basic_block(f, "fx_ok");
        let bad = self.ctx.append_basic_block(f, "fx_bad");
        self.b.build_conditional_branch(ok, good, bad).s()?;
        self.b.position_at_end(bad);
        let bx = self.boxed(a)?;
        self.call_rt("mim_index_fail", &[self.basic(bx).into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(good);
        if n >= DYN_IN_MEMORY && self.tapes_on() {
            return Ok(V::A(self.tape_put(arr, i, x)?, el));
        }
        let mut out = arr;
        for k in 0..n {
            let is_k = self.b.build_int_compare(IntPredicate::EQ, i, i64t.const_int(k as u64, false), "").s()?;
            let old = self.b.build_extract_value(arr, k, "").s()?;
            let y = self.b.build_select(is_k, x, old, "").s()?;
            out = self.b.build_insert_value(out, y, k, "").s()?.into_array_value();
        }
        Ok(V::A(out, el))
    }

    /// Element `i` (in bounds) of a list in registers, chosen with compares
    /// and selects: no memory, and it folds to one register once `i` is
    /// known (after inlining and unrolling).
    /// Compiling for 64-bit ARM (Apple's cores, Linux and Windows on arm64).
    fn arm64(&self) -> bool {
        let triple = self.module.get_triple().as_str().to_string_lossy().into_owned();
        triple.starts_with("aarch64") || triple.starts_with("arm64")
    }

    fn select_elem(&mut self, arr: inkwell::values::ArrayValue<'ctx>, el: El, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let n = arr.get_type().len();
        if n >= DYN_IN_MEMORY && self.tapes_on() {
            let x = self.tape_get(arr, i)?;
            return Ok(self.el_val(x, el));
        }
        if n >= DYN_IN_MEMORY && self.arm64() {
            let slot = self.entry_alloca_ty(arr.get_type().into(), "dyn_list")?;
            self.b.build_store(slot, arr).s()?;
            let at = unsafe { self.b.build_in_bounds_gep(arr.get_type(), slot, &[i64t.const_zero(), i], "").s()? };
            let x = self.b.build_load(arr.get_type().get_element_type(), at, "").s()?;
            return Ok(self.el_val(x, el));
        }
        let mut x = self.b.build_extract_value(arr, 0, "").s()?;
        for k in 1..n {
            let is_k = self.b.build_int_compare(IntPredicate::EQ, i, i64t.const_int(k as u64, false), "").s()?;
            let y = self.b.build_extract_value(arr, k, "").s()?;
            x = self.b.build_select(is_k, y, x, "").s()?;
        }
        Ok(self.el_val(x, el))
    }

    /// `xs[i]` on a numeric vector known by type: read the element straight
    /// from the array. A value's type says how it is stored (see
    /// `convert_slot`), so one check covers it all: a vector (not a matrix) of
    /// that element type, with `i` in bounds. Anything else stops the
    /// program with `mim_index_fail`, which never returns, so code after the
    /// check may assume it held.
    /// In `{ s with f: op(s.f, rest…) }` (op: push, concat or put; s the
    /// base variable; f a list field): (op, rest), when the list can be taken
    /// out of the record. Not when `rest` reads another field taken this way
    /// (it would read a list already changed), nor a field kept in registers.
    /// A chain `op2(op1(s.f, a…), b…)` of such updates: each (op, rest),
    /// innermost first.
    fn steal_chain<'e>(&self, base: &Expr, tid: TypeId, n: &str, x: &'e Expr, fields: &[(String, Expr, mimic_syntax::Span)]) -> Option<Vec<(&'static str, &'e [Expr])>> {
        let mut chain = Vec::new();
        let mut cur = x;
        loop {
            let (op, rest, inner) = self.steal_step(cur)?;
            chain.push((op, rest));
            match &inner.kind {
                ExprKind::Field { .. } => break,
                _ => cur = inner,
            }
        }
        chain.reverse();
        // the innermost reads s.f itself: the usual checks
        let (_, _) = self.steal_of(base, tid, n, self.innermost(x)?, fields)?;
        // and no level reads another field taken out this way (fields that
        // are only assigned are fine: every value is computed first)
        let ExprKind::Path(bp) = &base.kind else { return None };
        let stolen: Vec<&str> = fields
            .iter()
            .filter(|(m, y, _)| m != n && self.innermost(y).is_some_and(|i| matches!(&i.kind, ExprKind::Call { args, .. } if matches!(&args[0].kind, ExprKind::Field { base: b2, name: f2 } if f2 == m && matches!(&b2.kind, ExprKind::Path(p) if p == bp)))))
            .map(|(m, _, _)| m.as_str())
            .collect();
        for (_, rest) in &chain {
            for a in rest.iter() {
                let mut bad = false;
                a.walk(&mut |y| {
                    if let ExprKind::Field { base: b2, name: f2 } = &y.kind
                        && matches!(&b2.kind, ExprKind::Path(p) if p == bp)
                        && stolen.contains(&f2.as_str())
                    {
                        bad = true;
                    }
                });
                if bad {
                    return None;
                }
            }
        }
        Some(chain)
    }

    /// One level of a chain: (op, rest, the list argument).
    fn steal_step<'e>(&self, x: &'e Expr) -> Option<(&'static str, &'e [Expr], &'e Expr)> {
        let ExprKind::Call { callee, args } = &x.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || self.p.mods[self.p.fns[fid].module].name != "prelude" {
            return None;
        }
        let op: &'static str = match (decl.name.as_str(), args.len()) {
            ("push", 2) => "push",
            ("concat", 2) => "concat",
            ("put", 3) => "put",
            _ => return None,
        };
        Some((op, &args[1..], &args[0]))
    }

    /// The innermost update of a chain (whose list argument is a field).
    fn innermost<'e>(&self, x: &'e Expr) -> Option<&'e Expr> {
        let mut cur = x;
        loop {
            let (_, _, inner) = self.steal_step(cur)?;
            if matches!(inner.kind, ExprKind::Field { .. }) {
                return Some(cur);
            }
            cur = inner;
        }
    }

    fn steal_of<'e>(&self, base: &Expr, tid: TypeId, n: &str, x: &'e Expr, fields: &[(String, Expr, mimic_syntax::Span)]) -> Option<(&'static str, &'e [Expr])> {
        let ExprKind::Path(bp) = &base.kind else { return None };
        let ExprKind::Call { callee, args } = &x.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || self.p.mods[self.p.fns[fid].module].name != "prelude" {
            return None;
        }
        let op: &'static str = match (decl.name.as_str(), args.len()) {
            ("push", 2) => "push",
            ("concat", 2) => "concat",
            ("put", 3) => "put",
            _ => return None,
        };
        let ExprKind::Field { base: fb, name: fname } = &args[0].kind else { return None };
        if fname != n || !matches!(&fb.kind, ExprKind::Path(p) if p == bp) {
            return None;
        }
        let i = self.p.types[tid].field_index(n)?;
        if self.raw_field(tid, None, i).is_some() {
            return None;
        }
        let (_, ft) = self.record_field(tid, n);
        if fixed(ft).is_some() || !matches!(ft, Ty::Arr(..)) {
            return None;
        }
        // the fields other steals take
        let others: Vec<&str> = fields
            .iter()
            .filter(|(m, y, _)| m != n && matches!(&y.kind, ExprKind::Call { args, .. } if matches!(args.first().map(|a| &a.kind), Some(ExprKind::Field { base: b2, name: f2 }) if f2 == m && matches!(&b2.kind, ExprKind::Path(p) if p == bp))))
            .map(|(m, _, _)| m.as_str())
            .collect();
        let rest = &args[1..];
        let mut clash = false;
        for a in rest {
            a.walk(&mut |y| {
                if let ExprKind::Field { base: b2, name: f2 } = &y.kind
                    && matches!(&b2.kind, ExprKind::Path(p) if p == bp)
                    && others.contains(&f2.as_str())
                {
                    clash = true;
                }
            });
        }
        (!clash).then_some((op, rest))
    }

    /// `sort(e)` where e is a fusible list of numbers of a small length the
    /// program states (`⍳ 9 ¨ f`, up to 64): (e, element type, length).
    /// `sort(xs)` of numbers: `xs`.
    /// `sort(xs) == ⍳ n + c` (either side, `+ c` either side of `⍳ n` or
    /// none), `xs` a list of integers, `n` known not negative: inside
    /// `all(…)`, whether xs holds c … c + n - 1 once each (that is what its
    /// sorted copy equalling the range means), checked in one pass with
    /// no sort (sudokucheck's groups). Lengths that differ stop the program
    /// as the comparison would. Anything else: `None`.
    fn perm_range_all(&mut self, e: &Expr) -> R<Option<V<'ctx>>> {
        let ExprKind::Binary { op: BinOp::Eq, lhs, rhs } = &e.kind else { return Ok(None) };
        let int_list = |cg: &Self, x: &Expr| -> Option<Expr> {
            let a = cg.sort_call_arg(x)?;
            (fuse::num_el(cg.ty_of(a)) == Some(El::I64)).then(|| a.clone())
        };
        // `⍳ n`, `⍳ n + c`, `c + ⍳ n`: (n, c)
        let range = |cg: &Self, x: &Expr| -> Option<(Expr, Option<Expr>)> {
            let iota = |y: &Expr| match &y.kind {
                ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1 && cg.ty_of(&ia[0]) == Ty::I64 && cg.range_of(&ia[0]).is_some_and(|(lo, _)| lo >= 0) => Some(ia[0].clone()),
                _ => None,
            };
            if let Some(n) = iota(x) {
                return Some((n, None));
            }
            let ExprKind::Binary { op: BinOp::Add, lhs: a, rhs: b } = &x.kind else { return None };
            if let Some(n) = iota(a)
                && cg.ty_of(b) == Ty::I64
            {
                return Some((n, Some(b.as_ref().clone())));
            }
            if let Some(n) = iota(b)
                && cg.ty_of(a) == Ty::I64
            {
                return Some((n, Some(a.as_ref().clone())));
            }
            None
        };
        let (xs_e, (n_e, c_e), xs_first) = match (int_list(self, lhs), range(self, rhs), int_list(self, rhs), range(self, lhs)) {
            (Some(x), Some(r), _, _) => (x, r, true),
            (_, _, Some(x), Some(r)) => (x, r, false),
            _ => return Ok(None),
        };
        let i64t = self.ctx.i64_type();
        // (in the order written)
        let eval_range = |cg: &mut Self| -> R<(IntValue<'ctx>, IntValue<'ctx>)> {
            let n = cg.expr(&n_e)?;
            let n = cg.as_ty(n, Ty::I64, "length")?;
            let c = match &c_e {
                Some(c) => {
                    let v = cg.expr(c)?;
                    cg.as_ty(v, Ty::I64, "number")?
                }
                None => V::I(i64t.const_zero()),
            };
            Ok((cg.basic(n).into_int_value(), cg.basic(c).into_int_value()))
        };
        let (xs, (n, c)) = if xs_first {
            let xs = self.expr(&xs_e)?;
            let xs = self.boxed(xs)?;
            (xs, eval_range(self)?)
        } else {
            let r = eval_range(self)?;
            let xs = self.expr(&xs_e)?;
            (self.boxed(xs)?, r)
        };
        let p = self.basic(xs).into_pointer_value();
        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?.into_int_value();
        let ne = self.b.build_int_compare(IntPredicate::NE, len, n, "").s()?;
        self.panic_if(ne, "length mismatch between arrays in an elementwise operation")?;
        // a list of i64 (rank 1) of at most 64: the runtime's bit loop here
        // (a sudoku's 27 groups per grid: the call was a sixth of the time)
        let f = self.cur_fn.ok_or("internal compiler error: a check outside a function")?;
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 1, "").s()?, "kind").s()?.into_int_value();
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let ik = if little { 1u64 << 32 } else { 1 }; // dtype MIM_I64 (0), rank 1
        let is_i = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(ik, false), "").s()?;
        let small = self.b.build_int_compare(IntPredicate::ULE, n, i64t.const_int(64, false), "").s()?;
        let fast = self.b.build_and(is_i, small, "").s()?;
        let (fast_bb, head, step, tail, slow_bb, join) = (
            self.ctx.append_basic_block(f, "perm_fast"),
            self.ctx.append_basic_block(f, "perm_head"),
            self.ctx.append_basic_block(f, "perm_step"),
            self.ctx.append_basic_block(f, "perm_tail"),
            self.ctx.append_basic_block(f, "perm_slow"),
            self.ctx.append_basic_block(f, "perm_done"),
        );
        self.b.build_conditional_branch(fast, fast_bb, slow_bb).s()?;
        self.b.position_at_end(fast_bb);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i64t.const_int(1, false)], "elems").s()? };
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let (ip, sp, op) = (self.b.build_phi(i64t, "i").s()?, self.b.build_phi(i64t, "seen").s()?, self.b.build_phi(i64t, "out").s()?);
        let (i, seen, out) = (ip.as_basic_value().into_int_value(), sp.as_basic_value().into_int_value(), op.as_basic_value().into_int_value());
        let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
        self.b.build_conditional_branch(more, step, tail).s()?;
        self.b.position_at_end(step);
        let ep = unsafe { self.b.build_in_bounds_gep(i64t, data, &[i], "").s()? };
        let x = self.b.build_load(i64t, ep, "x").s()?.into_int_value();
        let k = self.b.build_int_sub(x, c, "").s()?;
        let outside = self.b.build_int_compare(IntPredicate::UGE, k, n, "").s()?;
        let out1 = self.b.build_or(out, self.b.build_int_z_extend(outside, i64t, "").s()?, "").s()?;
        let bit = self.b.build_left_shift(i64t.const_int(1, false), self.b.build_and(k, i64t.const_int(63, false), "").s()?, "").s()?;
        let seen1 = self.b.build_or(seen, bit, "").s()?;
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        self.b.build_unconditional_branch(head).s()?;
        ip.add_incoming(&[(&i64t.const_zero(), fast_bb), (&i1, step)]);
        sp.add_incoming(&[(&i64t.const_zero(), fast_bb), (&seen1, step)]);
        op.add_incoming(&[(&i64t.const_zero(), fast_bb), (&out1, step)]);
        self.b.position_at_end(tail);
        // all n bits: (1 << n) - 1, all ones at 64 (the shift by 64 avoided)
        let is64 = self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_int(64, false), "").s()?;
        let sh = self.b.build_and(n, i64t.const_int(63, false), "").s()?;
        let want = self.b.build_int_sub(self.b.build_left_shift(i64t.const_int(1, false), sh, "").s()?, i64t.const_int(1, false), "").s()?;
        let want = self.b.build_select(is64, i64t.const_all_ones(), want, "").s()?.into_int_value();
        let none_out = self.b.build_int_compare(IntPredicate::EQ, out, i64t.const_zero(), "").s()?;
        let all_seen = self.b.build_int_compare(IntPredicate::EQ, seen, want, "").s()?;
        let ok_fast = self.b.build_and(none_out, all_seen, "").s()?;
        let tail_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(slow_bb);
        let r = self.call_rt("mim_perm_range", &[p.into(), n.into(), c.into()])?.unwrap().into_int_value();
        let ok_slow = self.b.build_int_compare(IntPredicate::NE, r, i64t.const_zero(), "").s()?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(join).s()?;
        self.b.position_at_end(join);
        let okp = self.b.build_phi(self.ctx.bool_type(), "perm_ok").s()?;
        okp.add_incoming(&[(&ok_fast, tail_end), (&ok_slow, slow_end)]);
        self.drop_tmp(xs)?;
        Ok(Some(V::B(okp.as_basic_value().into_int_value())))
    }

    pub(crate) fn sort_call_arg<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        let ExprKind::Call { callee, args } = &e.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || decl.name != "sort" || self.p.mods[self.p.fns[fid].module].name != "prelude" || args.len() != 1 {
            return None;
        }
        matches!(fuse::num_el(self.ty_of(&args[0])), Some(El::I64 | El::F64)).then_some(&args[0])
    }

    fn small_sort_arg<'e>(&self, base: &'e Expr) -> Option<(&'e Expr, El, u32)> {
        let ExprKind::Call { callee, args } = &base.kind else { return None };
        let ExprKind::Path(path) = &callee.kind else { return None };
        let Some(Resolved::Fn(fid)) = self.p.lookup(self.cur_mod, path) else { return None };
        let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind else { return None };
        if !decl.intrinsic || decl.name != "sort" || self.p.mods[self.p.fns[fid].module].name != "prelude" || args.len() != 1 {
            return None;
        }
        let a = &args[0];
        let el = match fuse::num_el(self.ty_of(a)) {
            Some(e @ (El::I64 | El::F64)) => e,
            _ => return None,
        };
        // ⍳ N, or ⍳ N ¨ f, with N written in the program
        let iota = match &a.kind {
            ExprKind::Prim { prim: Prim::Each, args } => &args[0],
            _ => a,
        };
        let ExprKind::Prim { prim: Prim::Iota, args: ia } = &iota.kind else { return None };
        let ExprKind::Int(n) = ia[0].kind else { return None };
        ((1..=64).contains(&n) && self.is_fae(a)).then_some((a, el, n as u32))
    }

    /// `char_code(s)`: the first byte when `s` is text whose first character
    /// is ASCII; else (empty, other characters) `mim_std_char_code`.
    fn char_code_inline(&mut self, s: V<'ctx>) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let i8t = self.ctx.i8_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let p = self.basic(s).into_pointer_value();
        let kind_p = self.b.build_struct_gep(hdr, p, 1, "").s()?;
        let kind = self.b.build_load(i64t, kind_p, "").s()?.into_int_value();
        let len_p = self.b.build_struct_gep(hdr, p, 3, "").s()?;
        let len = self.b.build_load(i64t, len_p, "").s()?.into_int_value();
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want: u64 = if little { (1u64 << 32) | 3 } else { (3u64 << 32) | 1 };
        let ok_k = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
        let ok_n = self.b.build_int_compare(IntPredicate::SGT, len, i64t.const_zero(), "").s()?;
        let go = self.b.build_and(ok_k, ok_n, "").s()?;
        let f = self.cur_fn.unwrap();
        let read = self.ctx.append_basic_block(f, "cc_read");
        let fast = self.ctx.append_basic_block(f, "cc_fast");
        let slow = self.ctx.append_basic_block(f, "cc_slow");
        let done = self.ctx.append_basic_block(f, "cc_done");
        self.b.build_conditional_branch(go, read, slow).s()?;
        self.b.position_at_end(read);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        let byte = self.b.build_load(i8t, data, "").s()?.into_int_value();
        let ascii = self.b.build_int_compare(IntPredicate::SGE, byte, i8t.const_zero(), "").s()?;
        self.b.build_conditional_branch(ascii, fast, slow).s()?;
        self.b.position_at_end(fast);
        let quick = self.b.build_int_z_extend(byte, i64t, "").s()?;
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(slow);
        let r = self.call_rt_ptr("mim_std_char_code", &[p.into()])?;
        let full = self.to_i64(r)?;
        self.drop_tmp(r)?;
        let slow_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done).s()?;
        self.b.position_at_end(done);
        let phi = self.b.build_phi(i64t, "").s()?;
        phi.add_incoming(&[(&quick, fast), (&full, slow_end)]);
        Ok(phi.as_basic_value().into_int_value())
    }

    /// A vector of `el`'s dtype and rank 1, as the 64-bit word they make
    /// side by side in a value's header.
    fn kind_want(&self, el: El) -> u64 {
        let want: u64 = match el {
            El::F64 => 1,
            El::Bool => 2,
            El::U8 => 8,
            El::F32 => 9,
            El::I32 => 10,
            El::Int(k) => k.dtype() as u64,
            _ => 0,
        };
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        if little { (1u64 << 32) | want } else { (want << 32) | 1 }
    }

    /// Whether the kind word `kind` (dtype and rank, as one i64) is that
    /// of a vector of `el`, for a typed read: true, not tested, where reads
    /// trust their types (`kind_checks`).
    pub(crate) fn kind_is(&self, kind: IntValue<'ctx>, el: El) -> R<IntValue<'ctx>> {
        if !kind_checks() && self.opt_level > 0 {
            return Ok(self.ctx.bool_type().const_int(1, false));
        }
        self.b.build_int_compare(IntPredicate::EQ, kind, self.ctx.i64_type().const_int(self.kind_want(el), false), "").s()
    }

    /// The list `p`, read by a kernel's every element (`⍳ (≢ xs) ¨ (c =>
    /// … xs[c] …)`), checked once before it to be a vector of `el`: else
    /// the program stops as its first read would (an empty one is never
    /// read).
    /// A list's kind is `el`'s vector, or it is empty (an index of an
    /// empty list is out of bounds whatever its kind).
    pub(crate) fn kind_ok(&self, p: PointerValue<'ctx>, el: El) -> R<IntValue<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let kp = self.b.build_struct_gep(hdr, p, 1, "").s()?;
        let kind = self.b.build_load(i64t, kp, "kind").s()?;
        self.tbaa(kind, "header")?;
        let lp = self.b.build_struct_gep(hdr, p, 3, "").s()?;
        let len = self.b.build_load(i64t, lp, "len").s()?;
        self.tbaa(len, "header")?;
        let ok_k = self.kind_is(kind.into_int_value(), el)?;
        let empty = self.b.build_int_compare(IntPredicate::EQ, len.into_int_value(), i64t.const_zero(), "").s()?;
        self.b.build_or(ok_k, empty, "").s()
    }

    pub(crate) fn kind_check_once(&mut self, p: PointerValue<'ctx>, el: El) -> R<()> {
        let i64t = self.ctx.i64_type();
        let ok = self.kind_ok(p, el)?;
        let f = self.cur_fn.ok_or("internal compiler error: a kernel outside a function")?;
        let go = self.ctx.append_basic_block(f, "kind_ok");
        let bad = self.ctx.append_basic_block(f, "kind_bad");
        self.b.build_conditional_branch(ok, go, bad).s()?;
        self.b.position_at_end(bad);
        self.call_rt("mim_index_fail", &[p.into(), i64t.const_zero().into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(go);
        Ok(())
    }

    fn index_fast(&mut self, arr: V<'ctx>, i: IntValue<'ctx>, mut bound: range::Bound<'ctx>, el: El, ty: Ty) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let i32t = self.ctx.i32_type();
        let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
        let p = self.basic(arr).into_pointer_value();
        // a value's elements always follow its header (alloc in mimic_rt.c)
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
        // checked before the loop: that check's result tested, the header
        // read (and the exact check made) only when it failed
        let mut pre_ok = None;
        if let range::Bound::Pre(ok) = bound {
            let f = self.cur_fn.ok_or("internal compiler error: index outside a function")?;
            let (skip, exact) = (self.ctx.append_basic_block(f, "idx_pre"), self.ctx.append_basic_block(f, "idx_exact"));
            let expect = self.module.get_function("llvm.expect.i1").unwrap_or_else(|| {
                let bt = self.ctx.bool_type();
                self.module.add_function("llvm.expect.i1", bt.fn_type(&[bt.into(), bt.into()], false), None)
            });
            let ok = self.b.build_call(expect, &[ok.into(), self.ctx.bool_type().const_int(1, false).into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value();
            self.b.build_conditional_branch(ok, skip, exact).s()?;
            self.b.position_at_end(exact);
            pre_ok = Some(skip);
            bound = range::Bound::Unknown;
        }
        // (the header's loads are plain: a list's length changes when it
        // grows in place, and a list's memory is used again once it is
        // freed; marked invariant, a length read was moved past the release
        // of its list, onto the next list made there)
        let field = |cg: &Self, k: u32, t: BasicTypeEnum<'ctx>| -> R<BasicValueEnum<'ctx>> {
            let fp = cg.b.build_struct_gep(hdr, p, k, "").s()?;
            let v = cg.b.build_load(t, fp, "").s()?;
            cg.tbaa(v, "header")?;
            Ok(v)
        };
        // dtype and rank sit side by side: one 64-bit load and compare checks
        // both (little-endian: dtype in the low half)
        let (kind, len) = match self.hdr_use.take() {
            Some(kl) => kl,
            None => {
                let kind_p = self.b.build_struct_gep(hdr, p, 1, "").s()?;
                let kind = self.b.build_load(i64t, kind_p, "").s()?;
                self.tbaa(kind, "header")?;
                (kind.into_int_value(), field(self, 3, i64t.into())?.into_int_value())
            }
        };
        let ok_k = self.kind_is(kind, el)?;
        let b = &self.b;
        // one unsigned compare checks 0 <= i < len
        let ok_i = b.build_int_compare(IntPredicate::ULT, i, len, "").s()?;
        let go = b.build_and(ok_k, ok_i, "").s()?;
        let f = self.cur_fn.unwrap();
        let fast = self.ctx.append_basic_block(f, "idx_fast");
        let bad = self.ctx.append_basic_block(f, "idx_bad");
        // the fast path is almost always taken
        let expect = self.module.get_function("llvm.expect.i1").unwrap_or_else(|| {
            let bt = self.ctx.bool_type();
            self.module.add_function("llvm.expect.i1", bt.fn_type(&[bt.into(), bt.into()], false), None)
        });
        let likely = |cg: &Self, c: IntValue<'ctx>| -> R<IntValue<'ctx>> { Ok(cg.b.build_call(expect, &[c.into(), cg.ctx.bool_type().const_int(1, false).into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value()) };
        match bound {
            // proven below the length (range.rs): only the kind, the same
            // at every step
            // and its kind checked before the kernel: nothing
            range::Bound::Proven { kinded: true } => {
                self.b.build_unconditional_branch(fast).s()?;
            }
            range::Bound::Proven { kinded: false } => {
                let ok = likely(self, ok_k)?;
                self.b.build_conditional_branch(ok, fast, bad).s()?;
            }
            // the index's range known (range.rs): checked by its largest
            // value, the same at every step of a loop, so made once before
            // it; the exact check only when that fails
            range::Bound::Max(_) | range::Bound::Rt(_) => {
                let ok_h = match bound {
                    range::Bound::Max(h) => self.b.build_int_compare(IntPredicate::ULT, i64t.const_int(h as u64, false), len, "").s()?,
                    range::Bound::Rt(r) => {
                        // both ends in 0 … len - 1 (unsigned: a negative
                        // end is too large)
                        let lo = self.b.build_int_compare(IntPredicate::ULT, r.lo, len, "").s()?;
                        let hi = self.b.build_int_compare(IntPredicate::ULT, r.hi, len, "").s()?;
                        let both = self.b.build_and(lo, hi, "").s()?;
                        self.b.build_and(both, r.ok, "").s()?
                    }
                    _ => unreachable!(),
                };
                let go_h = self.b.build_and(ok_k, ok_h, "").s()?;
                let go_h = likely(self, go_h)?;
                let exact = self.ctx.append_basic_block(f, "idx_exact");
                self.b.build_conditional_branch(go_h, fast, exact).s()?;
                self.b.position_at_end(exact);
                // the index passed through an empty piece of assembly keeps
                // the two checks apart: merged into `h < len or i < len`,
                // the first is dropped (it implies the second) and the exact
                // check is back in the loop. (Not a volatile read: that is a
                // write to LLVM, and keeps the list's header loads in the
                // loop; it stays for targets other than x86-64 and arm64.)
                let triple = self.module.get_triple();
                let arch = triple.as_str().to_string_lossy();
                let go = if arch.starts_with("x86_64") || arch.starts_with("aarch64") || arch.starts_with("arm64") {
                    let fty = i64t.fn_type(&[i64t.into()], false);
                    let asm = self.ctx.create_inline_asm(fty, String::new(), "=r,0".into(), false, false, None, false);
                    let call = self.b.build_indirect_call(fty, asm, &[i.into()], "").s()?;
                    // it reads and writes no memory (memory(none)), and frees
                    // none: the kernel around it stays `nofree`, so headers
                    // read in its loop may be read once before it
                    for (name, v) in [("memory", 0), ("nounwind", 0), ("willreturn", 0), ("nofree", 0), ("nosync", 0)] {
                        call.add_attribute(inkwell::attributes::AttributeLoc::Function, self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(name), v));
                    }
                    let i2 = call.try_as_basic_value().basic().unwrap().into_int_value();
                    let ok_i = self.b.build_int_compare(IntPredicate::ULT, i2, len, "").s()?;
                    self.b.build_and(ok_k, ok_i, "").s()?
                } else {
                    let gate = self.module.get_global("mim.index.gate").unwrap_or_else(|| {
                        let g = self.module.add_global(self.ctx.i8_type(), None, "mim.index.gate");
                        g.set_linkage(Linkage::Private);
                        g.set_initializer(&self.ctx.i8_type().const_zero());
                        g
                    });
                    let v = self.b.build_load(self.ctx.i8_type(), gate.as_pointer_value(), "").s()?;
                    use inkwell::values::AnyValue;
                    v.as_any_value_enum().into_int_value().as_instruction().unwrap().set_volatile(true).s()?;
                    go
                };
                self.b.build_conditional_branch(go, fast, bad).s()?;
            }
            range::Bound::Unknown | range::Bound::Pre(_) => {
                let go = likely(self, go)?;
                self.b.build_conditional_branch(go, fast, bad).s()?;
            }
        }
        // anything else stops the program (out of bounds, or a matrix): a
        // value's type says how it is stored, so a [f64] always holds f64s
        // (or, read ahead of an `if`'s choice, the `if` made the usual way)
        self.b.position_at_end(bad);
        if let Some(slow) = self.spec_slow {
            self.b.build_unconditional_branch(slow).s()?;
        } else {
            self.call_rt("mim_index_fail", &[p.into(), i.into()])?;
            self.b.build_unreachable().s()?;
        }
        if let Some(skip) = pre_ok {
            self.b.position_at_end(skip);
            self.b.build_unconditional_branch(fast).s()?;
        }
        // fast: the element itself
        self.b.position_at_end(fast);
        let fv: V<'ctx> = match el {
            El::F64 => {
                let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.f64_type(), data, &[i], "").s()? };
                let x = self.b.build_load(self.ctx.f64_type(), ep, "").s()?;
                self.tbaa(x, "elem")?;
                V::F(x.into_float_value())
            }
            El::Bool => {
                let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[i], "").s()? };
                let x = self.b.build_load(self.ctx.i8_type(), ep, "").s()?;
                self.tbaa(x, "elem")?;
                let x = x.into_int_value();
                V::B(self.b.build_int_compare(IntPredicate::NE, x, self.ctx.i8_type().const_zero(), "").s()?)
            }
            // a byte: 0 … 255 as an i64
            El::U8 => {
                let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[i], "").s()? };
                let x = self.b.build_load(self.ctx.i8_type(), ep, "").s()?;
                self.tbaa(x, "elem")?;
                let x = x.into_int_value();
                V::I(self.b.build_int_z_extend(x, i64t, "").s()?)
            }
            El::F32 => {
                let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.f32_type(), data, &[i], "").s()? };
                let x = self.b.build_load(self.ctx.f32_type(), ep, "").s()?;
                self.tbaa(x, "elem")?;
                let x = x.into_float_value();
                V::F(self.b.build_float_ext(x, self.ctx.f64_type(), "").s()?)
            }
            El::I32 | El::Int(_) => {
                let k = el.int_k().unwrap();
                let t = self.int_ty(k);
                let ep = unsafe { self.b.build_in_bounds_gep(t, data, &[i], "").s()? };
                let x = self.b.build_load(t, ep, "").s()?;
                self.tbaa(x, "elem")?;
                V::N(x.into_int_value(), k)
            }
            _ => {
                let ep = unsafe { self.b.build_in_bounds_gep(i64t, data, &[i], "").s()? };
                let x = self.b.build_load(i64t, ep, "").s()?;
                self.tbaa(x, "elem")?;
                // the numbers the list holds (elems.rs): known to LLVM too
                if let Some(r) = self.elem_hint.take() {
                    self.range_md(x, r)?;
                }
                V::I(x.into_int_value())
            }
        };
        self.elem_hint = None;
        self.as_ty(fv, ty, "element")
    }

    /// Element `i` of a list of handles (lent): checked to be such a list
    /// and in bounds, else the runtime stops the program with the reason.
    fn index_handle(&mut self, arr: V<'ctx>, i: IntValue<'ctx>) -> R<V<'ctx>> {
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let vt = self.val_ty();
        let p = self.basic(arr).into_pointer_value();
        let kind = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 1, "").s()?, "kind").s()?;
        self.tbaa(kind, "header")?;
        let len = self.b.build_load(i64t, self.b.build_struct_gep(vt, p, 3, "").s()?, "len").s()?;
        self.tbaa(len, "header")?;
        let (kind, len) = (kind.into_int_value(), len.into_int_value());
        let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
        let want = if little { (1u64 << 32) | 4 } else { (4u64 << 32) | 1 }; // MIM_BOXED, rank 1
        let ok_k = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
        let ok_i = self.b.build_int_compare(IntPredicate::ULT, i, len, "").s()?;
        let go = self.b.build_and(ok_k, ok_i, "").s()?;
        let f = self.cur_fn.unwrap();
        let fast = self.ctx.append_basic_block(f, "idx_fast");
        let bad = self.ctx.append_basic_block(f, "idx_bad");
        self.b.build_conditional_branch(go, fast, bad).s()?;
        self.b.position_at_end(bad);
        self.call_rt("mim_index_fail", &[p.into(), i.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(fast);
        let data = unsafe { self.b.build_in_bounds_gep(vt, p, &[i32t.const_int(1, false)], "data").s()? };
        let ep = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[i], "").s()? };
        let x = self.b.build_load(self.ptr, ep, "elem").s()?;
        self.tbaa(x, "handle")?;
        Ok(V::P(x.into_pointer_value(), false))
    }

    /// An expression's value, in the form its type asks for: a list of known
    /// length in registers (V::A), any other list as a pointer.
    fn expr(&mut self, e: &Expr) -> R<V<'ctx>> {
        let v = self.expr_go(e)?;
        // (`--verify-opt`: a number proven a byte where it is written into
        // a list, checked to be one)
        if !self.vo_bytes.is_empty() && self.vo_bytes.contains(&id(e)) && self.cur_fn.is_some() {
            self.vo_at.set(e.span);
            if let V::I(n) = v
                && n.get_type().get_bit_width() == 64
            {
                let bad = self.b.build_int_compare(IntPredicate::UGT, n, self.ctx.i64_type().const_int(255, false), "").s()?;
                self.verify_fail_if(bad, "byte narrowing: a number the compiler proved a byte (0 … 255), written into a list, is not one")?;
            }
        }
        Ok(v)
    }

    fn expr_go(&mut self, e: &Expr) -> R<V<'ctx>> {
        // (reading a chars variable not known to be text or list: made for
        // each, chars.rs)
        if self.dual_mentions(e) {
            return self.dual_expr(e);
        }
        // elementwise operations on matrices, and reductions of their
        // rows: one loop (fuse.rs)
        if (matches!(e.kind, ExprKind::Binary { .. } | ExprKind::Unary { .. }) && matches!(self.ty_of(e), Ty::Shaped(_))
            || matches!(&e.kind, ExprKind::Prim { prim: Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum, args } if args.len() == 1 && matches!(self.ty_of(&args[0]), Ty::Shaped(_))))
            && let Some(v) = self.fused_matrix(e)?
        {
            return Ok(v);
        }
        self.dbg_at(e.span);
        // `m[k]` where `m[k] = …` keeps its place (map_cells)
        if let Some((_, c, vk)) = self.map_cells.iter().rev().find(|c| c.0.contains(&id(e))) {
            let (c, vk) = (*c, *vk);
            let w = match c {
                Cell::At(p) => self.b.build_load(self.ctx.i64_type(), p, "").s()?.into_int_value(),
                Cell::Word(w) => w,
            };
            return self.of_word(w, vk);
        }
        // computed ahead, in parallel with its siblings (forkjoin.rs)
        if let Some(v) = self.fj.pre.remove(&id(e)) {
            return Ok(v);
        }
        if let Some(calls) = self.fj_site_at(e) {
            self.fork_site(&calls)?;
            let v = self.expr_plain(e);
            self.fj_drop_unused(&calls)?;
            return v;
        }
        self.expr_plain(e)
    }

    fn expr_plain(&mut self, e: &Expr) -> R<V<'ctx>> {
        // a chars variable that is its text, mapped or taken from: over its
        // bytes (chars.rs)
        if matches!(&self.dual, Some((_, chars::Dual::View)))
            && let Some(v) = self.chars_view_prim(e, self.ty_of(e))?
        {
            return Ok(v);
        }
        // a variable holding records stored flat (fuse.rs), read other than
        // by a fused loop: a list of records made from them
        if let ExprKind::Path(p) = &e.kind
            && p.len() == 1
            && let Some(l) = self.lookup(&p[0])
            && self.recs_slots.contains_key(&l.slot)
        {
            let (slot, owned) = (l.slot, l.owned);
            let v = self.b.build_load(self.ptr, slot, &p[0]).s()?.into_pointer_value();
            let f = self.module.get_function("mim_recs_box").unwrap_or_else(|| self.module.add_function("mim_recs_box", self.ptr.fn_type(&[self.ptr.into()], false), Some(inkwell::module::Linkage::External)));
            let r = self.b.build_call(f, &[v.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            // (its last use, moving it: the flat ones let go here)
            if owned && self.move_at.contains(&id(e)) {
                self.release(v)?;
                self.b.build_store(slot, self.ptr.const_null()).s()?;
            }
            return Ok(V::P(r, true));
        }
        // a `let` computed where it is read (see sink_candidate)
        if let ExprKind::Path(p) = &e.kind
            && p.len() == 1
            && let Some(k) = self.sunk.iter().rposition(|(n, _)| *n == p[0])
        {
            let (_, value) = self.sunk.remove(k);
            // SAFETY: sunk expressions point into the Program's AST, which outlives codegen
            return self.expr(unsafe { &*value });
        }
        if !self.view_lens.is_empty()
            && let Some(v) = self.view_local_expr(e)?
        {
            return Ok(v);
        }
        let v = self.expr_raw(e)?;
        let ty = self.ty_of(e);
        match (self.in_regs(ty), v) {
            (true, V::P(..)) => self.as_ty(v, ty, "value"),
            // (a number written in the program, typed f32 or i32)
            (true, V::F(_) | V::I(_)) if ty == Ty::F32 || ty.int_k().is_some() => self.narrow_to(v, ty, "value"),
            (false, V::A(..) | V::R(..)) => self.boxed(v),
            _ => Ok(v),
        }
    }

    fn expr_raw(&mut self, e: &Expr) -> R<V<'ctx>> {
        let i64t = self.ctx.i64_type();
        let ty = self.ty_of(e);
        // kernel fusion: whole array expressions become one loop
        match &e.kind {
            // `xs ↑ k` / `xs ↓ k` at xs's last use (it moves here): a list
            // held once shrinks in place instead of being copied (a heap's
            // pop, `h ↑ (n - 1)`, copied the whole heap every time)
            ExprKind::Prim { prim: p @ (Prim::Take | Prim::Drop), args }
                if args.len() == 2
                    && self.move_at.contains(&id(&args[0]))
                    && matches!(&args[0].kind, ExprKind::Path(q) if q.len() == 1 && self.lookup(&q[0]).is_some_and(|l| l.owned))
                    && matches!(self.ty_of(&args[0]), Ty::Arr(..))
                    && self.ty_of(&args[1]) == Ty::I64 =>
            {
                let l = self.expr(&args[0])?;
                let l = self.own(self.boxed(l)?)?;
                let k = self.expr(&args[1])?;
                let k = self.to_i64(k)?;
                // (its last element left off, a stack's pop: in place here, stack.rs)
                let pops = match (&args[1].kind, *p) {
                    (ExprKind::Int(-1), Prim::Drop) => true,
                    (ExprKind::Unary { op: UnOp::Neg, expr }, Prim::Drop) => matches!(expr.kind, ExprKind::Int(1)),
                    (ExprKind::Binary { op: BinOp::Sub, lhs, rhs }, Prim::Take) => {
                        matches!(rhs.kind, ExprKind::Int(1)) && matches!(&lhs.kind, ExprKind::Prim { prim: Prim::Len, args: la } if la.len() == 1 && matches!((&la[0].kind, &args[0].kind), (ExprKind::Path(a), ExprKind::Path(b)) if a == b))
                    }
                    _ => false,
                };
                if pops && self.heap_ok() && self.size.get_bit_width() == 64 {
                    let r = self.pop_inline(self.basic(l).into_pointer_value(), k, *p == Prim::Drop)?;
                    return self.as_ty(r, ty, "take/drop");
                }
                let drop = self.i32c((*p == Prim::Drop) as i32);
                let r = self.call_rt_ptr("mim_shrink_own", &[self.basic(l).into(), k.into(), drop])?;
                return self.as_ty(r, ty, "take/drop");
            }
            // `xs ↑ k` / `xs ↓ k` of a list not made element by element
            // here (a list lent, `xs ↑ mid`): the runtime's, its count an
            // integer, not boxed first
            ExprKind::Prim { prim: p @ (Prim::Take | Prim::Drop), args }
                if args.len() == 2 && matches!(self.ty_of(&args[0]), Ty::Arr(..)) && self.ty_of(&args[1]) == Ty::I64 && !self.fusible_root(e) =>
            {
                let l = self.expr(&args[0])?;
                let l = self.boxed(l)?;
                let k = self.expr(&args[1])?;
                let k = self.to_i64(k)?;
                let drop = self.i32c((*p == Prim::Drop) as i32);
                let r = self.call_rt_ptr("mim_take_drop_i", &[self.basic(l).into(), k.into(), drop])?;
                self.drop_tmp(l)?;
                return self.as_ty(r, ty, "take/drop");
            }
            // `≢ cs` of a chars view (chars.rs): its text's length
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && self.chars_view(&args[0]) => {
                let n = self.chars_len()?;
                return self.as_ty(V::I(n), ty, "length");
            }
            // `≢ words(s)`: the words counted, none made
            ExprKind::Prim { prim: Prim::Len, args } if args.len() == 1 && self.prelude_call(&args[0], "words").is_some() => {
                let s = self.prelude_call(&args[0], "words").unwrap();
                let v = self.expr(s)?;
                let v = self.boxed(v)?;
                let n = self.call_rt("mim_word_count", &[self.basic(v).into()])?.ok_or("internal compiler error: word count")?.into_int_value();
                self.drop_tmp(v)?;
                return self.as_ty(V::I(n), ty, "length");
            }
            // `≢ xs` of a list: its length, from the header (or known)
            ExprKind::Prim { prim: Prim::Len, args } if matches!(self.ty_of(&args[0]), Ty::Arr(..)) && !self.is_fae(&args[0]) && !self.keep_fusible(Prim::Len, &args[0]) => {
                let v = self.expr(&args[0])?;
                if let V::A(a, _) = v {
                    return self.as_ty(V::I(i64t.const_int(a.get_type().len() as u64, false)), ty, "length");
                }
                let v = self.boxed(v)?;
                let p = self.basic(v).into_pointer_value();
                let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?;
                self.tbaa(n, "header")?;
                self.drop_tmp(v)?;
                return self.as_ty(V::I(n.into_int_value()), ty, "length");
            }
            // `(xs × 2) ⌿ (xs > 0)`: counted, then filled; nothing else built
            ExprKind::Prim { prim: Prim::Keep, .. } if self.keep_list_fusible(e) => {
                let r = self.fused_keep_list(e)?;
                return self.as_ty(r, ty, "keep");
            }
            // `+/ (xs ⌿ mask)`: filtered and summed in one pass
            ExprKind::Prim { prim: p @ (Prim::Sum | Prim::Product | Prim::Len), args } if self.keep_fusible(*p, &args[0]) => {
                let r = self.fused_reduce_keep(*p, &args[0])?;
                return self.reduced_as(*p, r, ty);
            }
            ExprKind::Prim { prim: p @ (Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum | Prim::Len), args }
                if self.is_fae(&args[0]) && (*p == Prim::Len || !matches!(fuse::num_el(self.ty_of(&args[0])), Some(El::F32 | El::I32))) =>
            {
                let r = self.fused_reduce(*p, &args[0])?;
                return self.reduced_as(*p, r, ty);
            }
            // `xs ▷ gather((a, b) => a | b)` over a fusible expression of
            // integers: combined as computed, no list made
            ExprKind::Prim { prim: Prim::Gather, args }
                if args.len() == 2
                    && fuse::num_el(self.ty_of(&args[0])) == Some(El::I64)
                    && self.is_fae(&args[0])
                    && let Some(op) = fuse::int_operator(&args[1]) =>
            {
                let r = self.fused_gather(op, &args[0])?;
                return self.as_ty(r, ty, "gather");
            }
            // `xs ▷ trail(+ × max min)` over a fusible expression of numbers
            ExprKind::Prim { prim: Prim::Trail, args }
                if args.len() == 2
                    && self.is_fae(&args[0])
                    && matches!(fuse::num_el(self.ty_of(&args[0])), Some(El::I64 | El::F64))
                    && matches!(&args[1].kind, ExprKind::OpRef(BinOp::Add | BinOp::Mul | BinOp::Max | BinOp::Min)) =>
            {
                let ExprKind::OpRef(op) = &args[1].kind else { unreachable!() };
                let prim = match op {
                    BinOp::Add => Prim::Sum,
                    BinOp::Mul => Prim::Product,
                    BinOp::Max => Prim::Maximum,
                    _ => Prim::Minimum,
                };
                return self.fused_trail(prim, &args[0]);
            }
            ExprKind::Path(p) if p.len() == 1 && self.lazies.iter().any(|(n, _)| *n == p[0]) => return self.fused_map(e),
            // `⍳ k ¨ (b => +/ (xs == b))`: counted in one pass
            ExprKind::Prim { prim: Prim::Each, .. } if self.count_each_of(e).is_some() => {
                let r = self.count_each(e)?.ok_or("internal compiler error: counts")?;
                return self.as_ty(r, self.ty_of(e), "counts");
            }
            _ if self.fusible_root(e) || self.cplx_map(e) => return self.fused_map(e),
            // numbers into records: one fused pass
            ExprKind::Prim { prim: Prim::Each, .. } if self.each_obj_fusible(e) && !self.heavy_text_each(e) => return self.fused_each_obj(e),
            _ => {}
        }
        match &e.kind {
            // `User` in `json::decode[User](…)`: the type's schema (not a value to release)
            ExprKind::TypeArg(t) => {
                let ty = types::ann_in(self.p, self.cur_mod, t).unwrap_or(Ty::Dyn);
                Ok(V::P(self.schema(ty), false))
            }
            ExprKind::Int(i) => Ok(V::I(i64t.const_int(*i as u64, true))),
            ExprKind::Float(f) => Ok(V::F(self.ctx.f64_type().const_float(*f))),
            ExprKind::Bool(b) => Ok(V::B(self.ctx.bool_type().const_int(*b as u64, false))),
            ExprKind::Str(s) if ty == Ty::Char && s.len() == 1 => Ok(V::P(self.lit_char(s.as_bytes()[0]), false)),
            ExprKind::Str(s) => {
                // an immortal value in the program itself
                Ok(V::P(self.lit_text(s), false))
            }
            // a list of literals (a table of names, of constants): built the
            // first time, then the same immortal list every time after (a
            // change to it copies, as to any list held more than once)
            ExprKind::Array(xs)
                if xs.len() >= 2
                    && !self.building_literal
                    && fixed(ty).is_none()
                    && self.cur_fn.is_some()
                    && xs.iter().all(|x| matches!(x.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) | ExprKind::Str(_))) =>
            {
                let g = self.module.add_global(self.ptr, None, "litlist");
                g.set_linkage(Linkage::Internal);
                g.set_initializer(&self.ptr.const_null());
                let slot = self.gaddr(g);
                let cached = self.b.build_load(self.ptr, slot, "lit").s()?;
                inkwell::values::BasicValue::as_instruction_value(&cached)
                    .unwrap()
                    .set_atomic_ordering(inkwell::AtomicOrdering::Acquire)
                    .map_err(|e| e.to_string())?;
                let cached = cached.into_pointer_value();
                let f = self.cur_fn.unwrap();
                let pre = self.b.get_insert_block().unwrap();
                let build_bb = self.ctx.append_basic_block(f, "lit_build");
                let done_bb = self.ctx.append_basic_block(f, "lit_done");
                let have = self.b.build_is_not_null(cached, "").s()?;
                self.b.build_conditional_branch(have, done_bb, build_bb).s()?;
                self.b.position_at_end(build_bb);
                self.building_literal = true;
                let built = self.expr_raw(e);
                self.building_literal = false;
                let built = self.boxed(built?)?;
                let built = self.own(built)?;
                let published = self.call_rt_ptr("mim_lit_list", &[slot.into(), self.basic(built).into()])?;
                let V::P(published, _) = published else { unreachable!() };
                let build_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done_bb).s()?;
                self.b.position_at_end(done_bb);
                let phi = self.b.build_phi(self.ptr, "list").s()?;
                phi.add_incoming(&[(&cached, pre), (&published, build_end)]);
                let v = V::P(phi.as_basic_value().into_pointer_value(), false);
                self.as_ty(v, ty, "list")
            }
            // `[]` typed by the branch next to it: an empty list of its
            // numbers (mim_array_lit's is always of i64)
            ExprKind::Array(xs) if xs.is_empty() && matches!(ty, Ty::Arr(El::I64 | El::F64 | El::U8, 0)) => {
                let Ty::Arr(el, _) = ty else { unreachable!() };
                if self.cur_fn.is_none() || self.building_literal {
                    return self.alloc_vec(fuse::dtype_of(el), i64t.const_zero());
                }
                // one immortal empty list, made the first time (as a list of
                // literals is): `if c { [x] } else { [] }` taken at every
                // step allocated and freed one each time; a change to it
                // copies, as to any list held more than once
                let g = self.module.add_global(self.ptr, None, "empty");
                g.set_linkage(Linkage::Internal);
                g.set_initializer(&self.ptr.const_null());
                let slot = self.gaddr(g);
                let cached = self.b.build_load(self.ptr, slot, "empty").s()?;
                inkwell::values::BasicValue::as_instruction_value(&cached).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                let cached = cached.into_pointer_value();
                let f = self.cur_fn.unwrap();
                let pre = self.b.get_insert_block().unwrap();
                let build_bb = self.ctx.append_basic_block(f, "empty_build");
                let done_bb = self.ctx.append_basic_block(f, "empty_done");
                let have = self.b.build_is_not_null(cached, "").s()?;
                self.b.build_conditional_branch(have, done_bb, build_bb).s()?;
                self.b.position_at_end(build_bb);
                let built = self.alloc_vec(fuse::dtype_of(el), i64t.const_zero())?;
                let V::P(published, _) = self.call_rt_ptr("mim_lit_list", &[slot.into(), self.basic(built).into()])? else { unreachable!() };
                let build_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done_bb).s()?;
                self.b.position_at_end(done_bb);
                let phi = self.b.build_phi(self.ptr, "empty").s()?;
                phi.add_incoming(&[(&cached, pre), (&published, build_end)]);
                Ok(V::P(phi.as_basic_value().into_pointer_value(), false))
            }
            ExprKind::Array(xs) if fixed(ty).is_some() => {
                let (el, _) = fixed(ty).unwrap();
                let mut elems = Vec::new();
                for x in xs {
                    elems.push(self.expr(x)?);
                }
                self.fixed_from(el, &elems)
            }
            // a list of records, strings or tuples: built here, each element
            // moved in (a temporary) or retained (one held elsewhere)
            ExprKind::Array(xs) if !xs.is_empty() && matches!(ty, Ty::Arr(El::Obj(_) | El::Str | El::Tup(_), _)) && self.heap_ok() => {
                let i32t = self.ctx.i32_type();
                let V::P(r, _) = self.alloc_vec(4, i64t.const_int(xs.len() as u64, false))? else { unreachable!() }; // MIM_BOXED
                let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), r, &[i32t.const_int(1, false)], "data").s()? };
                for (i, x) in xs.iter().enumerate() {
                    let v = self.expr(x)?;
                    let v = self.own(self.boxed(v)?)?;
                    let slot = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[i64t.const_int(i as u64, false)], "").s()? };
                    self.b.build_store(slot, self.basic(v)).s()?;
                }
                Ok(V::P(r, true))
            }
            ExprKind::Array(xs) => {
                let n = xs.len() as u32;
                let arr_ty = self.ptr.array_type(n.max(1));
                let f = self.cur_fn.unwrap();
                let entry = f.get_first_basic_block().unwrap();
                let tmp = self.ctx.create_builder();
                match entry.get_first_instruction() {
                    Some(i) => tmp.position_before(&i),
                    None => tmp.position_at_end(entry),
                }
                let arr = tmp.build_alloca(arr_ty, "elems").s()?;
                let arr = self.to_generic(&tmp, arr)?;
                let mut vals = Vec::new();
                for (i, x) in xs.iter().enumerate() {
                    let v = self.expr(x)?;
                    let v = self.boxed(v)?;
                    let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                    self.b.build_store(slot, self.basic(v)).s()?;
                    vals.push(v);
                }
                let r = self.call_rt_ptr("mim_array_lit", &[i64t.const_int(n as u64, false).into(), arr.into()])?;
                for v in vals {
                    self.drop_tmp(v)?;
                }
                // (numbers typed bytes by the code generator, a byte slot's
                // `ByteSlots::literals`: made a list of bytes, each checked)
                if let (Ty::Arr(El::U8, _), V::P(p, _)) = (ty, r) {
                    return Ok(V::P(self.rt_list_fn("mim_own_u8", &[p.into()])?, true));
                }
                Ok(r)
            }
            ExprKind::Path(path) if !(path.len() == 1 && self.lookup(&path[0]).is_some()) => match self.p.resolve(self.cur_mod, path)? {
                Resolved::Variant(t, v) => self.unit_variant(t, v),
                Resolved::Fn(f) => {
                    let v = self.fn_value(f)?;
                    self.as_ty(v, ty, "function value")
                }
                _ => Err(format!("unknown variable `{}`", path.join("::"))),
            },
            ExprKind::OpRef(op) => {
                let v = self.op_value(*op)?;
                self.as_ty(v, ty, "function value")
            }
            ExprKind::Path(path) => {
                if path.len() == 1
                    && let Some(v) = self.dual_path(&path[0])?
                {
                    return self.as_ty(v, ty, "value");
                }
                let l = self.lookup(&path[0]).ok_or_else(|| format!("unknown variable `{}`", path.join("::")))?;
                let (slot, lt, mutable, moves) = (l.slot, l.ty, l.mutable, l.owned && l.moves && self.move_at.contains(&id(e)));
                // a list kept in registers whose numbers are written in the
                // program (`let sx = [¯1 0 1 …]`, captured by a map's
                // function too): those numbers, not a load, so a product
                // with them folds (a weight of 0 or 1 costs nothing, as with
                // C's `static const`)
                if !mutable
                    && let Some(xs) = self.const_slots.get(&slot)
                    && fixed(lt) == Some((El::I64, xs.len() as u32))
                {
                    let i64t = self.ctx.i64_type();
                    let vals: Vec<_> = xs.iter().map(|&x| i64t.const_int(x as u64, true)).collect();
                    return Ok(self.val_of(i64t.const_array(&vals).into(), lt, false));
                }
                let bv = self.b.build_load(self.repr(lt), slot, &path[0]).s()?;
                let v = self.val_of(bv, lt, false);
                // its one use: the value moves out (the slot keeps a null)
                if moves && let V::P(p, _) = v {
                    self.b.build_store(slot, self.ptr.const_null()).s()?;
                    return Ok(V::P(p, true));
                }
                if mutable { self.own(v) } else { Ok(v) }
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Lambda { params, body } = &callee.kind {
                    // a lambda called on the spot: a direct typed call unless it captures
                    if self.captures(params, body).is_empty() {
                        let mut vals = Vec::new();
                        for a in args {
                            vals.push(self.expr(a)?);
                        }
                        let (lf, pts, rt) = self.lambda_fn(callee)?;
                        let mut av = Vec::new();
                        for (v, pt) in vals.iter().zip(&pts) {
                            av.push(self.as_ty(*v, *pt, "lambda argument")?);
                        }
                        let argv: Vec<BasicMetadataValueEnum> = av.iter().map(|a| self.basic(*a).into()).collect();
                        let r = self.b.build_call(lf, &argv, "").s()?.try_as_basic_value().basic().unwrap();
                        for a in av {
                            self.drop_tmp(a)?;
                        }
                        let v = self.val_of(r, rt, true);
                        return self.as_ty(v, ty, "lambda result");
                    }
                    let f = self.closure_value(callee)?;
                    return self.call_value(f, args, ty);
                }
                // anything that is not a named function or variant is a function value
                let named = match &callee.kind {
                    ExprKind::Path(path) if !(path.len() == 1 && self.lookup(&path[0]).is_some()) => {
                        matches!(self.p.lookup(self.cur_mod, path), Some(Resolved::Fn(_) | Resolved::Variant(..)))
                    }
                    _ => false,
                };
                if !named {
                    let f = self.expr(callee)?;
                    return self.call_value(f, args, ty);
                }
                let ExprKind::Path(path) = &callee.kind else { return Err("unsupported callee".into()) };
                if let Some(Resolved::Variant(t, v)) = self.p.lookup(self.cur_mod, path) {
                    let ftys = self.field_tys(t, v);
                    let mut vals = Vec::new();
                    for (i, a) in args.iter().enumerate() {
                        let x = self.expr(a)?;
                        vals.push(self.convert_slot(x, self.ty_of(a), ftys[i], "field")?);
                    }
                    return self.construct(t, Some(v), vals);
                }
                let fid = self.resolve_fn(path)?;
                // a function that only looks into its texts: over views
                // (view.rs), its result made a text once
                if let FnKind::User(_) = &self.p.fns[fid].kind
                    && let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned())
                    && args.len() == k.1.len()
                    && self.view_ok(&k)
                {
                    let r = self.view_call(&k, args)?;
                    return self.as_ty(r, ty, "result");
                }
                // join(chars(t) ¨ (c => …), sep): one pass over t's bytes
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "join"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 2
                    && let Some(v) = self.chars_map_join(&args[0], &args[1])?
                {
                    return self.as_ty(v, ty, "result of `join`");
                }
                // all(sort(xs) == ⍳ n + c): whether xs holds c … c + n - 1
                // once each, without sorting it
                if let FnKind::User(_) = &self.p.fns[fid].kind
                    && self.p.fns[fid].name == "all"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && self.p.mods[self.p.fns[fid].module].package == "std"
                    && args.len() == 1
                    && let Some(v) = self.perm_range_all(&args[0])?
                {
                    return self.as_ty(v, ty, "result of `all`");
                }
                // all(rows ¨ ok), any(…): a pure test of each row, stopping
                // at the first that decides (rows made as they are tested)
                if let FnKind::User(_) = &self.p.fns[fid].kind
                    && matches!(self.p.fns[fid].name.as_str(), "all" | "any")
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && self.p.mods[self.p.fns[fid].module].package == "std"
                    && args.len() == 1
                    && let Some(v) = self.rows_all_any(self.p.fns[fid].name == "all", &args[0])?
                {
                    return self.as_ty(v, ty, "result of `all`");
                }
                // all(e), any(e) over truth values worked out element by
                // element: counted as they are computed, no list of them
                if let FnKind::User(_) = &self.p.fns[fid].kind
                    && matches!(self.p.fns[fid].name.as_str(), "all" | "any")
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && self.p.mods[self.p.fns[fid].module].package == "std"
                    && args.len() == 1
                    && matches!(self.ty_of(&args[0]), Ty::Arr(El::Bool, _))
                    && self.is_fae(&args[0])
                {
                    let v = self.fused_all_any(self.p.fns[fid].name == "all", &args[0])?;
                    return self.as_ty(v, ty, "result of `all`");
                }
                // flatten(⍳ n ¨ (k => …list…)): the lists appended as they
                // are made, no list of them
                if let FnKind::User(_) = &self.p.fns[fid].kind
                    && self.p.fns[fid].name == "flatten"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && self.p.mods[self.p.fns[fid].module].package == "std"
                    && args.len() == 1
                    && let Some(v) = self.flatten_iota_map(&args[0])?
                {
                    return self.as_ty(v, ty, "result of `flatten`");
                }
                // join(⍳ n ¨ (k => …text…), sep): the texts appended as they
                // are made, no list of them (translit's input: 8 million).
                // With a pure function that may be much work per element
                // (mimic_ir::heavy_body: it loops or recurses, the shared
                // light/heavy test) and several workers, the parallel map
                // and a join after: chosen when running. Pieces made by a
                // few operations are faster in the one loop on any number
                // of cores, as making, keeping and freeing the list of them
                // costs more than making them (aho's and kmp's 2 million
                // pieces, each a call of a short function, on GitHub's Linux
                // runner: 27 ms in one loop, 47 ms mapped on 4 threads)
                if !self.no_iota_join
                    && let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "join"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 2
                    && self.iota_join_shape(&args[0], &args[1])
                {
                    let pure = matches!(&args[0].kind, ExprKind::Prim { args: ea, .. } if self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &ea[1]));
                    let heavy = matches!(&args[0].kind, ExprKind::Prim { args: ea, .. }
                        if matches!(&ea[1].kind, ExprKind::Lambda { body, .. } if mimic_ir::heavy_body(self.p, self.cur_mod, body)));
                    // (a call of the program's own functions may make a
                    // costly piece: timed as the loop goes, the rest shared
                    // out when worth it, wordfreq's words)
                    let calls = matches!(&args[0].kind, ExprKind::Prim { args: ea, .. } if {
                        let mut calls = false;
                        ea[1].walk(&mut |y| {
                            if let ExprKind::Call { callee, .. } = &y.kind
                                && let ExprKind::Path(cp) = &callee.kind
                                && let Some(Resolved::Fn(g)) = self.p.lookup(self.cur_mod, cp)
                                && matches!(self.p.fns[g].kind, FnKind::User(_))
                            {
                                calls = true;
                            }
                        });
                        calls
                    });
                    let fun = self.cur_fn.unwrap();
                    if !pure || !heavy {
                        let v = self.iota_map_join(&args[0], &args[1], pure && calls)?.ok_or("internal compiler error: join shape")?;
                        return self.as_ty(v, ty, "result of `join`");
                    }
                    let th = self.call_rt("mim_thread_count", &[])?.unwrap().into_int_value();
                    let one = self.b.build_int_compare(IntPredicate::SLE, th, self.ctx.i64_type().const_int(1, false), "").s()?;
                    let (seq_bb, par_bb, done_bb) = (self.ctx.append_basic_block(fun, "join_seq"), self.ctx.append_basic_block(fun, "join_par"), self.ctx.append_basic_block(fun, "join_done"));
                    self.b.build_conditional_branch(one, seq_bb, par_bb).s()?;
                    self.b.position_at_end(seq_bb);
                    let v1 = self.iota_map_join(&args[0], &args[1], false)?.ok_or("internal compiler error: join shape")?;
                    let v1 = self.boxed(self.as_ty(v1, ty, "result of `join`")?)?;
                    let seq_end = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(done_bb).s()?;
                    self.b.position_at_end(par_bb);
                    self.no_iota_join = true;
                    let v2 = self.expr(e);
                    self.no_iota_join = false;
                    let v2 = self.boxed(self.as_ty(v2?, ty, "result of `join`")?)?;
                    let par_end = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(done_bb).s()?;
                    self.b.position_at_end(done_bb);
                    let phi = self.b.build_phi(self.ptr, "joined").s()?;
                    phi.add_incoming(&[(&self.basic(v1), seq_end), (&self.basic(v2), par_end)]);
                    return Ok(V::P(phi.as_basic_value().into_pointer_value(), true));
                }
                // is_int / to_int of text (parse_int: one, then the other):
                // the answer as a number, not a boxed truth value or number
                // made and checked per call
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && (decl.name == "is_int" || decl.name == "to_int")
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 1
                    && self.ty_of(&args[0]) == Ty::Arr(El::Char, 0)
                {
                    let is = decl.name == "is_int";
                    let v = self.expr(&args[0])?;
                    let b = self.boxed(v)?;
                    let r = self.call_rt(if is { "mim_is_int_raw" } else { "mim_to_int_raw" }, &[self.basic(b).into()])?.ok_or("internal compiler error: no integer parsed")?.into_int_value();
                    self.drop_tmp(b)?;
                    let r = if is { V::B(self.b.build_int_compare(IntPredicate::NE, r, self.ctx.i64_type().const_zero(), "").s()?) } else { V::I(r) };
                    return self.as_ty(r, ty, if is { "result of `is_int`" } else { "result of `to_int`" });
                }
                // contains("aeiou", c) with c one letter: a test of its byte
                // against the literal's letters, two words of bits (a
                // letter's text made, a call and a search per test
                // otherwise: `soundex`'s classes); any other text, the
                // runtime's
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "contains"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 2
                    && let ExprKind::Str(lit) = &args[0].kind
                    && self.ty_of(&args[1]) == Ty::Arr(El::Char, 0)
                    && matches!(ty, Ty::Bool | Ty::Dyn)
                {
                    let r = self.letter_in(lit, &args[0], &args[1])?;
                    return self.as_ty(V::B(r), ty, "result of `contains`");
                }
                // char_of of a number: the runtime's with it as it is (a
                // boxed number made and checked per character otherwise)
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "char_of"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 1
                    && self.ty_of(&args[0]) == Ty::I64
                {
                    let v = self.expr(&args[0])?;
                    let n = self.to_i64(v)?;
                    let r = self.call_rt_ptr("mim_char_of_i64", &[n.into()])?;
                    return self.as_ty(r, ty, "result of `char_of`");
                }
                // char_code of text starting with an ASCII character: its
                // first byte, read in place (a call, a type check and a boxed
                // result per character otherwise); other text: the runtime's
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "char_code"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 1
                    && self.ty_of(&args[0]) == Ty::Arr(El::Char, 0)
                {
                    // (of a literal, `char_code("a")`: known now)
                    if let ExprKind::Str(t) = &args[0].kind
                        && let Some(c) = t.chars().next()
                    {
                        return self.as_ty(V::I(self.ctx.i64_type().const_int(c as u64, false)), ty, "result of `char_code`");
                    }
                    let v = self.expr(&args[0])?;
                    let b = self.boxed(v)?;
                    let r = self.char_code_inline(b)?;
                    self.drop_tmp(b)?;
                    return self.as_ty(V::I(r), ty, "result of `char_code`");
                }
                // has(m, k) of a map with whole-number keys: the key as a
                // number, nothing boxed
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "has"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 2
                    && map_key_class(self.ty_of(&args[0])).is_some_and(|c| key_fits(c, self.ty_of(&args[1])))
                {
                    let class = map_key_class(self.ty_of(&args[0])).unwrap();
                    let (m, k, held) = self.map_and_key(&args[0], class, &args[1])?;
                    let r = self.call_rt(&format!("mim_map_has_{class}"), &[self.basic(m).into(), k])?.ok_or("internal compiler error: mim_map_has gave nothing")?.into_int_value();
                    if let Some(h) = held {
                        self.drop_tmp(h)?;
                    }
                    self.drop_tmp(m)?;
                    let b = self.b.build_int_compare(IntPredicate::NE, r, self.ctx.i64_type().const_zero(), "").s()?;
                    return self.as_ty(V::B(b), ty, "result of `has`");
                }
                // sort of a list kept in registers (a 3×3 neighbourhood):
                // sorted on the stack, back in registers, no heap list
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "sort"
                    && self.p.mods[self.p.fns[fid].module].name == "prelude"
                    && args.len() == 1
                    && let Some((el @ (El::I64 | El::F64), n)) = fixed(self.ty_of(&args[0]))
                {
                    let v = self.expr(&args[0])?;
                    let v = self.as_ty(v, self.ty_of(&args[0]), "sort")?;
                    if let V::A(a, _) = v {
                        let at = a.get_type();
                        let buf = self.entry_alloca_ty(at.into(), "sort_buf")?;
                        self.b.build_store(buf, a).s()?;
                        let f = self.rt(if el == El::F64 { "mim_sort_f64_small" } else { "mim_sort_i64_small" });
                        self.b.build_call(f, &[buf.into(), self.ctx.i64_type().const_int(n as u64, false).into()], "").s()?;
                        let sorted = self.b.build_load(at, buf, "").s()?.into_array_value();
                        return self.as_ty(V::A(sorted, el), ty, "sort");
                    }
                    let b = self.boxed(v)?;
                    let r = self.call_rt_ptr("mim_std_sort", &[self.basic(b).into()])?;
                    self.drop_tmp(b)?;
                    return self.as_ty(r, ty, "sort");
                }
                // bytes::from over a fused integer expression: written
                // straight into bytes, in one pass
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "from"
                    && self.p.mods[self.p.fns[fid].module].name == "bytes"
                    && args.len() == 1
                    && fuse::num_el(self.ty_of(&args[0])) == Some(El::I64)
                    && self.is_fae(&args[0])
                {
                    return self.fused_bytes(&args[0]);
                }
                // bytes::from(flatten(xs ¨ (x => …))), the function giving
                // lists of i64: each list written as bytes in turn, where
                // the lists were joined into one list of i64 first
                // (chacha20's 64 MB, for 8 MB of bytes)
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && decl.name == "from"
                    && self.p.mods[self.p.fns[fid].module].name == "bytes"
                    && args.len() == 1
                    && self.ty_of(&args[0]) == Ty::Arr(El::I64, 0)
                    && let ExprKind::Call { callee: fc, args: fargs } = &args[0].kind
                    && fargs.len() == 1
                    && matches!(&fargs[0].kind, ExprKind::Prim { prim: Prim::Each, .. })
                    && let ExprKind::Path(fp) = &fc.kind
                    && let Some(Resolved::Fn(ff)) = self.p.lookup(self.cur_mod, fp)
                    && let FnKind::User(_) = &self.p.fns[ff].kind
                    && self.p.fns[ff].name == "flatten"
                    && self.p.mods[self.p.fns[ff].module].name == "prelude"
                    && self.p.mods[self.p.fns[ff].module].package == "std"
                {
                    // the map's function a value (a lambda capturing, as
                    // `b => block(key, nonce, 1 + b)`): each range of the
                    // map writes its lists as bytes and releases them as it
                    // goes, where every list was kept until the last
                    if let ExprKind::Prim { args: each, .. } = &fargs[0].kind
                        && each.len() == 2
                        && matches!(&each[1].kind, ExprKind::Lambda { params, body } if !self.captures(params, body).is_empty())
                        && self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &each[1])
                    {
                        let a = self.expr(&each[0])?;
                        let a = self.boxed(a)?;
                        let f = self.closure_value(&each[1])?;
                        let f = self.boxed(f)?;
                        let r = self.call_rt_ptr("mim_std_bytes_from_each", &[self.basic(a).into(), self.basic(f).into()])?;
                        self.drop_tmp(f)?;
                        self.drop_tmp(a)?;
                        return self.as_ty(r, ty, "result of `bytes::from`");
                    }
                    let xs = self.expr(&fargs[0])?;
                    let b = self.boxed(xs)?;
                    let r = self.call_rt_ptr("mim_std_bytes_from_lists", &[self.basic(b).into()])?;
                    self.drop_tmp(b)?;
                    return self.as_ty(r, ty, "result of `bytes::from`");
                }
                // (`f(chars(s), …)`: the text itself, when f reads it as a
                // view; a view version handing its view on to itself)
                let chars_at = self.chars_site(e, fid, args);
                let passed = if chars_at.is_none() { self.chars_passed(id(e), fid, args) } else { None };
                let mut chars_alt = passed.map(chars::CharsAlt::View);
                let mut vals = Vec::new();
                // (a map of numbers lent to a callee that cannot keep it:
                // made in a stack block, a longer one on the heap)
                let lend = self.lend_on_stack(id(e), fid);
                for (i, a) in args.iter().enumerate() {
                    if chars_at == Some(i) {
                        let (v, ascii) = self.chars_arg(a)?;
                        chars_alt = Some(chars::CharsAlt::Branch(i, ascii));
                        vals.push(v);
                    } else if passed == Some(i) && self.chars_mode.is_none() {
                        // (a chars variable that is its text: handed on as it is)
                        let ExprKind::Path(p) = &a.kind else { return Err("internal compiler error: chars view argument".into()) };
                        let slot = self.lookup(&p[0]).ok_or("internal compiler error: chars variable")?.slot;
                        vals.push(V::P(self.b.build_load(self.ptr, slot, &p[0]).s()?.into_pointer_value(), false));
                    } else if lend.get(i).copied().unwrap_or(false)
                        && matches!(a.kind, ExprKind::Prim { prim: Prim::Each, .. })
                        && matches!(self.ty_of(a), Ty::Arr(El::I64 | El::F64, _))
                        && fixed(self.ty_of(a)).is_none()
                    {
                        let cap = mimic_ir::escape::expr_len(a).unwrap_or(LEND_SHORT).min(LEND_SHORT);
                        let buf = self.stack_block(cap)?;
                        self.stack_out = Some((buf, cap));
                        let v = self.expr(a);
                        self.stack_out = None;
                        vals.push(v?);
                    } else {
                        vals.push(self.expr(a)?);
                    }
                }
                // complex numbers (0.4.6): `3j4` (`__complex`), and math::re,
                // im, conj, abs, arg, complex, and exp and sqrt of one, in
                // registers
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && let Some(r) = self.cplx_call(fid, &decl.name, &vals, ty)?
                {
                    return Ok(r);
                }
                // math:: on numbers: an LLVM intrinsic or a libm call, no boxing
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                    && self.p.mods[self.p.fns[fid].module].name == "math"
                    && self.p.mods[self.p.fns[fid].module].package == "std"
                    && decl.name != "mulmod" && decl.name != "powmod" // whole numbers: the runtime's 128-bit products
                    && decl.name != "to_bits32" && decl.name != "from_bits32" // f32 values: the runtime's
                    && vals.iter().all(|v| matches!(v, V::I(_) | V::F(_)))
                {
                    let name = decl.name.clone();
                    // a float's 64 bits as an integer, and back: the same bits
                    if name == "to_bits" {
                        let x = self.to_f64(vals[0])?;
                        let n = self.b.build_bit_cast(x, self.ctx.i64_type(), "").s()?.into_int_value();
                        return self.as_ty(V::I(n), ty, "result of `math::to_bits`");
                    }
                    if name == "from_bits" {
                        let n = self.to_i64(vals[0])?;
                        let x = self.b.build_bit_cast(n, self.ctx.f64_type(), "").s()?.into_float_value();
                        return self.as_ty(V::F(x), ty, "result of `math::from_bits`");
                    }
                    if name == "to_int" {
                        // towards zero, as C's cast; NaN and numbers out of
                        // range stop the program instead of wrapping
                        let x = self.to_f64(vals[0])?;
                        let f64t = self.ctx.f64_type();
                        let lo = self.b.build_float_compare(inkwell::FloatPredicate::OGE, x, f64t.const_float(-9223372036854775808.0), "").s()?;
                        let hi = self.b.build_float_compare(inkwell::FloatPredicate::OLT, x, f64t.const_float(9223372036854775808.0), "").s()?;
                        let fits = self.b.build_and(lo, hi, "").s()?;
                        let bad = self.b.build_not(fits, "").s()?;
                        self.panic_if(bad, "math::to_int: the number is NaN or too large for an i64")?;
                        let n = self.b.build_float_to_signed_int(x, self.ctx.i64_type(), "").s()?;
                        return self.as_ty(V::I(n), ty, "result of `math::to_int`");
                    }
                    let mut fargs: Vec<BasicMetadataValueEnum> = Vec::new();
                    for v in &vals {
                        fargs.push(self.to_f64(*v)?.into());
                    }
                    let llvm = match name.as_str() {
                        "sqrt" => Some("llvm.sqrt"),
                        "sin" => Some("llvm.sin"),
                        "cos" => Some("llvm.cos"),
                        "exp" => Some("llvm.exp"),
                        "ln" => Some("llvm.log"),
                        "log2" => Some("llvm.log2"),
                        "log10" => Some("llvm.log10"),
                        "pow" => Some("llvm.pow"),
                        "floor" => Some("llvm.floor"),
                        "ceil" => Some("llvm.ceil"),
                        "round" => Some("llvm.round"),
                        _ => None,
                    };
                    let f = match llvm {
                        Some(i) => self.intrinsic(i)?,
                        None => {
                            let f64t = self.ctx.f64_type();
                            let ps: Vec<BasicMetadataTypeEnum> = fargs.iter().map(|_| f64t.into()).collect();
                            self.module.get_function(&name).unwrap_or_else(|| self.module.add_function(&name, f64t.fn_type(&ps, false), Some(Linkage::External)))
                        }
                    };
                    let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().unwrap();
                    return self.as_ty(V::F(r.into_float_value()), ty, &format!("result of `math::{name}`"));
                }
                // a runtime intrinsic: Mimic values in, a Mimic value out
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind
                    && decl.intrinsic
                {
                    // `tcp::send` → mim_std_tcp_send; prelude functions → mim_std_<name>
                    let m = &self.p.mods[self.p.fns[fid].module];
                    // `push`, `put` or `concat` of a list this code owns here
                    // (a variable at its last use): handed over to
                    // the runtime's owning version, which changes it in
                    // place when nothing else holds it (else copies it and
                    // releases it, as lending it would)
                    // (a variable at its last use: `push(acc, x)` handed down a
                    // recursion. Not a temporary, `put(put(t, i, x), j, y)`:
                    // changing one in place left it where an earlier step made
                    // it, which measured slower on some machines than the copy)
                    let own_first = m.name == "prelude"
                        && matches!(decl.name.as_str(), "push" | "put" | "concat")
                        && matches!(vals.first(), Some(V::P(_, true)))
                        && (matches!(args.first().map(|a| &a.kind), Some(ExprKind::Path(_)))
                            // (or a field taken out of a loop step's state)
                            || args.first().is_some_and(|a| self.take_fields.contains(&id(a)))
                            // (or a list another `push` just gave back:
                            // `push(push(pieces, word), sep)` held nowhere else;
                            // copied, a text built by such a recursion took
                            // time growing with the square of its length)
                            || (decl.name == "push"
                                && matches!(args.first().map(|a| &a.kind), Some(ExprKind::Call { callee, .. })
                                    if matches!(&callee.kind, ExprKind::Path(p) if p.last().is_some_and(|l| l == "push")))));
                    // `push(acc, x)` of a raw float onto a list of f64 taken
                    // here: the number appended as it is, not boxed first
                    if own_first
                        && decl.name == "push"
                        && let [V::P(list, true), V::F(x)] = vals.as_slice()
                        && matches!(args.first().map(|a| self.ty_of(a)), Some(Ty::Arr(El::F64, 0)))
                    {
                        // (in place here when it has room: stack.rs)
                        let r = if self.heap_ok() && self.size.get_bit_width() == 64 {
                            self.push_f64_inline(*list, *x)?
                        } else {
                            let f = self.module.get_function("mim_push_f64_own").unwrap_or_else(|| {
                                self.module.add_function("mim_push_f64_own", self.ptr.fn_type(&[self.ptr.into(), self.ctx.f64_type().into()], false), Some(Linkage::External))
                            });
                            V::P(self.b.build_call(f, &[(*list).into(), (*x).into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value(), true)
                        };
                        return self.as_ty(r, ty, "result of `push`");
                    }
                    // `push(stack, x)` of a reference onto a list of them: in
                    // place here when it is held once and has room (stack.rs)
                    if own_first
                        && decl.name == "push"
                        && self.heap_ok()
                        && self.size.get_bit_width() == 64
                        && let [V::P(list, true), V::P(x, x_owned)] = vals.as_slice()
                        && matches!(args.first().map(|a| self.ty_of(a)), Some(Ty::Arr(El::Str | El::Obj(_) | El::Rows(_), 0)))
                        && matches!(args.get(1).map(|a| self.ty_of(a)), Some(Ty::Arr(El::Char, 0) | Ty::Obj(_) | Ty::Arr(_, 0)))
                    {
                        let r = self.push_handle_inline(*list, *x, *x_owned)?;
                        return self.as_ty(r, ty, "result of `push`");
                    }
                    // the same for a whole number onto a list of i64 (it
                    // was boxed, then pushed as a value of any kind)
                    if own_first
                        && decl.name == "push"
                        && let [V::P(list, true), V::I(x)] = vals.as_slice()
                        && x.get_type().get_bit_width() == 64
                        && matches!(args.first().map(|a| self.ty_of(a)), Some(Ty::Arr(El::I64, 0)))
                        && matches!(args.get(1).map(|a| self.ty_of(a)), Some(Ty::I64))
                    {
                        let i64t = self.ctx.i64_type();
                        let f = self.module.get_function("mim_push_i64_own").unwrap_or_else(|| {
                            self.module.add_function("mim_push_i64_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false), Some(Linkage::External))
                        });
                        let r = self.b.build_call(f, &[(*list).into(), (*x).into()], "").s()?.try_as_basic_value().basic().unwrap();
                        return self.as_ty(V::P(r.into_pointer_value(), true), ty, "result of `push`");
                    }
                    // `concat` of a list of i64 and one of bytes typed bytes
                    // (the code generator's proven bytes, ByteSlots::concats):
                    // made bytes, each number checked
                    if m.name == "prelude"
                        && decl.name == "concat"
                        && matches!(ty, Ty::Arr(El::U8, _))
                        && vals.len() == 2
                        && args.iter().any(|a| matches!(self.ty_of(a), Ty::Arr(El::I64, _)))
                    {
                        let xb = self.own(self.boxed(vals[0])?)?;
                        let yb = self.boxed(vals[1])?;
                        let f = self.module.get_function("mim_concat_bytes_own").unwrap_or_else(|| {
                            self.module.add_function("mim_concat_bytes_own", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(Linkage::External))
                        });
                        let r = self.b.build_call(f, &[self.basic(xb).into(), self.basic(yb).into()], "").s()?.try_as_basic_value().basic().unwrap();
                        self.drop_tmp(yb)?;
                        return self.as_ty(V::P(r.into_pointer_value(), true), ty, "result of `concat`");
                    }
                    // `concat(xs, ys)` with ys a list of numbers of our own
                    // (a temporary): handed over, xs put in front of it in
                    // place when it is held once (mim_std_concat_onto)
                    if !own_first
                        && m.name == "prelude"
                        && decl.name == "concat"
                        && let [xs, V::P(ys, true)] = vals.as_slice()
                        && matches!(args.get(1).map(|a| self.ty_of(a)), Some(Ty::Arr(El::I64 | El::F64, 0)))
                    {
                        let xb = self.boxed(*xs)?;
                        let f = self.module.get_function("mim_std_concat_onto").unwrap_or_else(|| {
                            self.module.add_function("mim_std_concat_onto", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false), Some(Linkage::External))
                        });
                        let r = self.b.build_call(f, &[self.basic(xb).into(), (*ys).into()], "").s()?.try_as_basic_value().basic().unwrap();
                        self.drop_tmp(xb)?;
                        return self.as_ty(V::P(r.into_pointer_value(), true), ty, "result of `concat`");
                    }
                    let name = if own_first {
                        format!("mim_take_{}", decl.name)
                    } else if m.name == "prelude" {
                        format!("mim_std_{}", decl.name)
                    } else {
                        format!("mim_std_{}_{}", m.name, decl.name)
                    };
                    let f = match self.module.get_function(&name) {
                        Some(f) => f,
                        None => {
                            let ps: Vec<BasicMetadataTypeEnum> = vals.iter().map(|_| self.ptr.into()).collect();
                            self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::External))
                        }
                    };
                    let mut boxed = Vec::new();
                    for v in &vals {
                        boxed.push(self.boxed(*v)?);
                    }
                    let argv: Vec<BasicMetadataValueEnum> = boxed.iter().map(|b| self.basic(*b).into()).collect();
                    if name == "mim_std_panic" {
                        let at = self.fail_site();
                        self.call_rt("mim_at_fail", &[at.into()])?;
                    }
                    let r = self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap();
                    // (the list handed over is the runtime's now)
                    for b in boxed.into_iter().skip(usize::from(own_first)) {
                        self.drop_tmp(b)?;
                    }
                    return self.as_ty(V::P(r.into_pointer_value(), true), ty, &format!("result of `{}`", decl.name));
                }
                if let FnKind::Extern { decl, .. } = &self.p.fns[fid].kind {
                    let decl = decl.clone();
                    let f = self.extern_fn(&decl);
                    // a C call that can replace or end the process (execl,
                    // fork, _exit, …): what the program printed goes out
                    // first. Output not to a terminal is buffered, and was
                    // lost before an exec (reported by a user)
                    let symbol = decl.link_name.as_deref().unwrap_or(&decl.name);
                    if symbol.starts_with("exec") || symbol.starts_with("posix_spawn") || matches!(symbol, "fork" | "vfork" | "_exit" | "_Exit" | "abort" | "system" | "popen") {
                        self.call_rt("mim_std_io_flush", &[])?;
                    }
                    // C reads lists through a pointer: lists in registers go
                    // to the heap first (released below with the others).
                    // C may fill such a buffer: a local list passed this way
                    // is read back after the call
                    let mut write_back = Vec::new();
                    let mut boxed_vals = Vec::new();
                    for (i, v) in vals.into_iter().enumerate() {
                        if let V::A(a, el) = v {
                            let b = self.boxed(v)?;
                            if let Some(ExprKind::Path(path)) = args.get(i).map(|a| &a.kind)
                                && path.len() == 1
                                && let Some(l) = self.lookup(&path[0])
                            {
                                write_back.push((l.slot, b, el, a.get_type().len()));
                            }
                            boxed_vals.push(b);
                        } else {
                            boxed_vals.push(v);
                        }
                    }
                    let vals = boxed_vals;
                    let mut argv = Vec::new();
                    for (v, (_, t)) in vals.iter().zip(&decl.params) {
                        argv.push(self.mimic_to_c(*v, t)?);
                    }
                    // varargs: C's default argument promotions
                    for (i, v) in vals.iter().enumerate().skip(decl.params.len()) {
                        let ty = self.ty_of(&args[i]);
                        argv.push(match (ty, v) {
                            (Ty::F64, _) | (_, V::F(_)) => self.to_f64(*v)?.into(),
                            (Ty::Bool, _) | (_, V::B(_)) => {
                                let b = self.truth(*v)?;
                                self.b.build_int_z_extend(b, self.ctx.i32_type(), "").s()?.into()
                            }
                            (Ty::Arr(mimic_check::types::El::Char, _), V::P(p, _)) => self.call_rt("mim_cstr", &[(*p).into()])?.unwrap().into(),
                            (Ty::Arr(_, _), V::P(p, _)) => self.call_rt("mim_dataptr", &[(*p).into()])?.unwrap().into(),
                            _ => self.to_i64(*v)?.into(),
                        });
                    }
                    let r = self.b.build_call(f, &argv, "").s()?;
                    for (slot, b, el, n) in write_back {
                        let V::P(q, _) = b else { continue };
                        let back = self.load_fixed(q, el, n)?;
                        self.b.build_store(slot, self.basic(back)).s()?;
                    }
                    let out = match (&decl.ret, r.try_as_basic_value().basic()) {
                        (Some(t), Some(rv)) => self.c_to_mimic(rv, t)?,
                        _ => self.null(),
                    };
                    for v in vals {
                        self.drop_tmp(v)?;
                    }
                    return Ok(out);
                }
                // (a variable whose last use is this call, also read by
                // another argument: `find(parent, parent[i])`)
                let mut after = Vec::new();
                if let Some(body) = self.cur_fid.and_then(|f| match &self.p.fns[f].kind {
                    FnKind::User(d) => Some(&d.body),
                    _ => None,
                }) {
                    for (j, a) in args.iter().enumerate() {
                        if let ExprKind::Path(p) = &a.kind
                            && p.len() == 1
                            // (not one that moves into this argument itself:
                            // its slot is empty already)
                            && !self.move_at.contains(&id(a))
                            && self.lookup(&p[0]).is_some_and(|l| l.owned)
                            && !self.view_pins.contains(&p[0])
                            && !self.is_dual(&p[0])
                            && owned::last_in_call(&p[0], body, id(e), id(a))
                        {
                            after.push((j, p[0].clone()));
                        }
                    }
                }
                self.after_args = after;
                self.chars_alt = chars_alt;
                self.call_user(id(e), fid, vals)
            }
            // `(⍴ m)[k]` of an array of rank 2 or more, k a number written
            // in the program below its rank: dimension k read from the
            // array, no list of its dimensions made (a function naming its
            // dimensions, `[f64 × n × k]`, reads them so as it starts)
            ExprKind::Index { base, index }
                if let (ExprKind::Prim { prim: mimic_syntax::glyphs::Prim::Shape, args }, ExprKind::Int(k)) = (&base.kind, &index.kind)
                    && args.len() == 1
                    && let Ty::Shaped(sid) = self.ty_of(&args[0])
                    && *k >= 0
                    && (*k as usize) < types::shape_dims(sid).len()
                    && ty.is_unboxed() =>
            {
                let k = *k as u64;
                let b = self.expr(&args[0])?;
                let b = self.boxed(b)?;
                let V::P(p, _) = b else { return Err("internal compiler error: a matrix not on the heap".into()) };
                let (i32t, i64t) = (self.ctx.i32_type(), i64t);
                let known = types::known_dims(sid)[k as usize];
                let d = if known > 0 {
                    i64t.const_int(known as u64, false)
                } else {
                    let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                    let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, p, 4, "").s()?, "dims").s()?.into_pointer_value();
                    let dp = unsafe { self.b.build_in_bounds_gep(i64t, desc, &[i64t.const_int(k, false)], "").s()? };
                    self.b.build_load(i64t, dp, "dim").s()?.into_int_value()
                };
                self.drop_tmp(b)?;
                self.as_ty(V::I(d), ty, "dimension")
            }
            // `cs[i]` of a chars view (chars.rs): the letter of its byte i
            // m[i, j] of an array of rank 2 or more, one index per
            // dimension: each checked against its dimension (one written in
            // its type is a constant), the element read in place
            ExprKind::Index { base, index }
                if let (Ty::Shaped(sid), ExprKind::Tuple(ix)) = (self.ty_of(base), &index.kind)
                    && ix.len() == types::shape_dims(sid).len()
                    && ix.iter().all(|x| self.ty_of(x) == Ty::I64)
                    && ty.is_unboxed() =>
            {
                let (el, dims) = (types::shape_el(sid), types::known_dims(sid));
                let b = self.expr(base)?;
                let b = self.boxed(b)?;
                let V::P(p, _) = b else { return Err("internal compiler error: a matrix not on the heap".into()) };
                let mut is = Vec::new();
                for x in ix {
                    let v = self.expr(x)?;
                    is.push(self.to_i64(v)?);
                }
                let (i32t, i64t) = (self.ctx.i32_type(), i64t);
                let hdr = self.ctx.struct_type(&[i64t.into(), i32t.into(), i32t.into(), i64t.into(), self.ptr.into()], false);
                let desc = self.b.build_load(self.ptr, self.b.build_struct_gep(hdr, p, 4, "").s()?, "dims").s()?.into_pointer_value();
                let f = self.cur_fn.unwrap();
                let mut off = i64t.const_zero();
                for (k, (i, d)) in is.iter().zip(&dims).enumerate() {
                    let d = if *d > 0 {
                        i64t.const_int(*d as u64, false)
                    } else {
                        let dp = unsafe { self.b.build_in_bounds_gep(i64t, desc, &[i64t.const_int(k as u64, false)], "").s()? };
                        self.b.build_load(i64t, dp, "dim").s()?.into_int_value()
                    };
                    let bad = self.b.build_int_compare(IntPredicate::UGE, *i, d, "").s()?;
                    let (fail, ok) = (self.ctx.append_basic_block(f, "dim_fail"), self.ctx.append_basic_block(f, "dim_ok"));
                    self.b.build_conditional_branch(bad, fail, ok).s()?;
                    self.b.position_at_end(fail);
                    self.call_rt("mim_dim_fail", &[(*i).into(), i64t.const_int(k as u64, false).into(), d.into()])?;
                    self.b.build_unreachable().s()?;
                    self.b.position_at_end(ok);
                    off = self.b.build_int_add(self.b.build_int_mul(off, d, "").s()?, *i, "").s()?;
                }
                let data = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), p, &[i64t.const_int(32, false)], "data").s()? };
                let v = match el {
                    El::F64 => {
                        let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.f64_type(), data, &[off], "").s()? };
                        V::F(self.b.build_load(self.ctx.f64_type(), ep, "").s()?.into_float_value())
                    }
                    El::Bool => {
                        let ep = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[off], "").s()? };
                        let byte = self.b.build_load(self.ctx.i8_type(), ep, "").s()?.into_int_value();
                        V::B(self.b.build_int_compare(IntPredicate::NE, byte, self.ctx.i8_type().const_zero(), "").s()?)
                    }
                    _ => {
                        let ep = unsafe { self.b.build_in_bounds_gep(i64t, data, &[off], "").s()? };
                        V::I(self.b.build_load(i64t, ep, "").s()?.into_int_value())
                    }
                };
                self.drop_tmp(b)?;
                self.as_ty(v, ty, "element")
            }
            ExprKind::Index { base, index } if self.chars_view(base) && self.ty_of(index) == Ty::I64 => {
                let r = self.chars_at(index)?;
                self.as_ty(r, ty, "element")
            }
            // an element of a list in registers
            ExprKind::Index { base, index } if fixed(self.ty_of(base)).is_some() && self.ty_of(index) == Ty::I64 && (ty.is_unboxed() || matches!(ty, Ty::F32 | Ty::I32 | Ty::Int(_))) => {
                // a local (or parameter): read its stack slot, no copy
                if let ExprKind::Path(path) = &base.kind
                    && let Some((slot, lt)) = (path.len() == 1).then(|| self.lookup(&path[0]).map(|l| (l.slot, l.ty))).flatten()
                        && lt == self.ty_of(base) {
                            let i = self.expr(index)?;
                            let i = self.to_i64(i)?;
                            let r = self.index_slot(slot, lt, i)?;
                            return self.as_ty(r, ty, "element");
                        }
                // a list field of a shaped record: index the record's vector
                // in place (its length is known: one check, one load)
                if let ExprKind::Field { base: rec, name } = &base.kind
                    && let Ty::Obj(t) = self.ty_of(rec)
                {
                    let (el, n) = fixed(self.ty_of(base)).unwrap();
                    let rb = self.expr(rec)?;
                    if let V::R(..) = rb {
                        // a flat record: the field is in registers already
                        let fv = self.expr(base)?;
                        let i = self.expr(index)?;
                        let i = self.to_i64(i)?;
                        let r = self.index_fixed(fv, i)?;
                        return self.as_ty(r, ty, "element");
                    }
                    let rb = self.boxed(rb)?;
                    let fv = self.field_ptr(rb, t, name, self.ty_of(base))?;
                    let i = self.expr(index)?;
                    let i = self.to_i64(i)?;
                    let r = self.index_known(fv, el, n, i)?;
                    self.drop_tmp(rb)?;
                    return self.as_ty(r, ty, "element");
                }
                let b = self.expr(base)?;
                let i = self.expr(index)?;
                let i = self.to_i64(i)?;
                let r = self.index_fixed(b, i)?;
                self.as_ty(r, ty, "element")
            }
            // `(⍳ n ⌿ (xs == m))[0]` (where the first is): the k-th kept
            // element found by one scan that stops there; the filtered list
            // is not built
            ExprKind::Index { base, index } if self.ty_of(index) == Ty::I64 && ty.is_unboxed() && self.keep_nth_fusible(base) => {
                let r = self.fused_keep_nth(base, index)?;
                self.as_ty(r, ty, "element")
            }
            // `sort(⍳ 9 ¨ f)[4]` (a median): the few elements on the stack,
            // sorted there, one read: no list is allocated
            ExprKind::Index { base, index }
                if self.ty_of(index) == Ty::I64
                    && ty.is_unboxed()
                    && let Some((arg, el, len)) = self.small_sort_arg(base) =>
            {
                let buf = self.fused_to_stack(arg, el, len)?;
                let f = self.rt(if el == El::F64 { "mim_sort_f64_small" } else { "mim_sort_i64_small" });
                let i64t = self.ctx.i64_type();
                self.b.build_call(f, &[buf.into(), i64t.const_int(len as u64, false).into()], "").s()?;
                let i = self.expr(index)?;
                let i = self.to_i64(i)?;
                let bad = self.b.build_int_compare(IntPredicate::UGE, i, i64t.const_int(len as u64, false), "").s()?;
                self.panic_if(bad, "index out of bounds of a sorted list")?;
                let et = self.el_ty(el);
                let ep = unsafe { self.b.build_in_bounds_gep(et, buf, &[i], "").s()? };
                let x = self.b.build_load(et, ep, "").s()?;
                let v = if el == El::F64 { V::F(x.into_float_value()) } else { V::I(x.into_int_value()) };
                self.as_ty(v, ty, "element")
            }
            // (bytes too: an element of a [u8] reads as an i64)
            ExprKind::Index { base, index }
                if fuse::index_el(self.ty_of(base)).is_some() && self.ty_of(index) == Ty::I64 && ty.is_unboxed() =>
            {
                // a `let mut` list read for a number: lent as it is, not
                // retained for the read (`c[bin] + 1` in a loop: a retain and
                // a release each step), when the index cannot change it
                let lent = match &base.kind {
                    ExprKind::Path(p) if p.len() == 1 => {
                        let mut block = false;
                        index.walk(&mut |x| block |= matches!(x.kind, ExprKind::Block(_) | ExprKind::Unsafe(_) | ExprKind::Lambda { .. }));
                        self.lookup(&p[0]).filter(|l| l.mutable && !block && matches!(l.ty, Ty::Arr(_, 0))).map(|l| (l.slot, l.ty))
                    }
                    _ => None,
                };
                let b = match lent {
                    Some((slot, lt)) => {
                        let bv = self.b.build_load(self.repr(lt), slot, "").s()?;
                        self.val_of(bv, lt, false)
                    }
                    None => self.expr(base)?,
                };
                let b = self.boxed(b)?;
                let i = self.expr(index)?;
                let i = self.to_i64(i)?;
                let bound = self.bound_of(base, index)?;
                self.elem_hint = self.elems_of(base);
                self.hdr_use = match &base.kind {
                    ExprKind::Path(p) if p.len() == 1 && lent.is_none() => self.lookup(&p[0]).and_then(|l| self.hdr_pre.get(&l.slot).copied()),
                    _ => None,
                };
                let r = self.index_fast(b, i, bound, fuse::index_el(self.ty_of(base)).unwrap(), ty);
                self.hdr_use = None;
                self.elem_hint = None;
                let r = r?;
                self.drop_tmp(b)?;
                Ok(r)
            }
            // an element of a list of records, strings or tuples: one bounds
            // check and a load (lent while the list is; else a reference)
            // `["" "-a.{k}" "-b.{k}"][i]`: a list of strings written out,
            // each pure, indexed at once: only element i is made (a switch),
            // not the list and every string in it; any other index the
            // general way (the list made, its error the same)
            ExprKind::Index { base, index }
                if matches!(&base.kind, ExprKind::Array(xs) if xs.len() >= 2 && xs.iter().all(pure_simple))
                    && matches!(self.ty_of(base), Ty::Arr(El::Str, _))
                    && self.ty_of(index) == Ty::I64 =>
            {
                let ExprKind::Array(xs) = &base.kind else { unreachable!() };
                let i = self.expr(index)?;
                let i = self.to_i64(i)?;
                let rt = if ty == Ty::Never { Ty::Dyn } else { ty };
                let f = self.cur_fn.unwrap();
                let i64t = self.ctx.i64_type();
                let inside = self.b.build_int_compare(IntPredicate::ULT, i, i64t.const_int(xs.len() as u64, false), "").s()?;
                let pick = self.ctx.append_basic_block(f, "pick");
                let general = self.ctx.append_basic_block(f, "pick_general");
                let merge = self.ctx.append_basic_block(f, "picked");
                self.b.build_conditional_branch(inside, pick, general).s()?;
                let arms: Vec<_> = (0..xs.len()).map(|k| self.ctx.append_basic_block(f, &format!("pick{k}"))).collect();
                self.b.position_at_end(pick);
                let cases: Vec<_> = arms.iter().enumerate().skip(1).map(|(k, bb)| (i64t.const_int(k as u64, false), *bb)).collect();
                self.b.build_switch(i, arms[0], &cases).s()?;
                let mut incoming = Vec::new();
                for (x, bb) in xs.iter().zip(&arms) {
                    self.b.position_at_end(*bb);
                    let v = self.expr(x)?;
                    let v = self.as_ty(v, rt, "element")?;
                    let v = self.own(v)?;
                    incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(merge).s()?;
                }
                self.b.position_at_end(general);
                let b = self.expr(base)?;
                let b = self.boxed(b)?;
                let ib = self.boxed(V::I(i))?;
                let r = self.call_rt_ptr("mim_index", &[self.basic(b).into(), self.basic(ib).into()])?;
                self.drop_tmp(b)?;
                self.drop_tmp(ib)?;
                let r = self.as_ty(r, rt, "element")?;
                let r = self.own(r)?;
                incoming.push((self.basic(r), self.b.get_insert_block().unwrap()));
                self.b.build_unconditional_branch(merge).s()?;
                self.b.position_at_end(merge);
                let phi = self.b.build_phi(self.repr(rt), "picked").s()?;
                for (v, bb) in &incoming {
                    phi.add_incoming(&[(v, *bb)]);
                }
                Ok(self.val_of(phi.as_basic_value(), rt, true))
            }
            ExprKind::Index { base, index }
                if matches!(self.ty_of(base), Ty::Arr(El::Obj(_) | El::Str | El::Tup(_) | El::Rows(_), _)) && self.ty_of(index) == Ty::I64 && self.heap_ok() =>
            {
                let b = self.expr(base)?;
                let b = self.boxed(b)?;
                let i = self.expr(index)?;
                let i = self.to_i64(i)?;
                let e = self.index_handle(b, i)?;
                let e = if matches!(b, V::P(_, true)) { self.own(e)? } else { e };
                self.drop_tmp(b)?;
                self.as_ty(e, ty, "element")
            }
            // m[k] of a map of whole numbers to whole numbers: numbers in
            // and out
            ExprKind::Index { base, index } if map_key_class(self.ty_of(base)).is_some_and(|c| key_fits(c, self.ty_of(index))) && map_val_word(self.ty_of(base)).is_some_and(|(vt, _)| vt == ty) => {
                let class = map_key_class(self.ty_of(base)).unwrap();
                let (_, vk) = map_val_word(self.ty_of(base)).unwrap();
                let (b, k, held) = self.map_and_key(base, class, index)?;
                let r = self.call_rt(&format!("mim_map_get_{class}w"), &[self.basic(b).into(), k, self.ctx.i64_type().const_int(vk, false).into()])?.ok_or("internal compiler error: mim_map_get gave nothing")?.into_int_value();
                if let Some(h) = held {
                    self.drop_tmp(h)?;
                }
                self.drop_tmp(b)?;
                self.of_word(r, vk)
            }
            ExprKind::Index { base, index } => {
                let b = self.expr(base)?;
                let b = self.boxed(b)?;
                let i = self.expr(index)?;
                let i = self.boxed(i)?;
                let r = self.call_rt_ptr("mim_index", &[self.basic(b).into(), self.basic(i).into()])?;
                self.drop_tmp(b)?;
                self.drop_tmp(i)?;
                self.as_ty(r, ty, "element")
            }
            ExprKind::Unary { op, expr } => {
                let a = self.expr(expr)?;
                // -z and ∣ z (the magnitude) of a complex number: in registers
                if self.ty_of(expr).is_complex() && matches!(op, UnOp::Neg | UnOp::Abs) {
                    let (re, im) = self.cplx_parts(a)?;
                    self.drop_tmp(a)?;
                    if *op == UnOp::Abs {
                        let h = self.libm2("hypot", re, im)?;
                        return self.as_ty(V::F(h), ty, "operator result");
                    }
                    let r = self.cplx_make(self.b.build_float_neg(re, "").s()?, self.b.build_float_neg(im, "").s()?, self.ty_of(expr) == Ty::C64)?;
                    return self.as_ty(r, ty, "operator result");
                }
                if Self::is_unboxed(&a) && (ty == Ty::F32 || ty.int_k().is_some()) {
                    // (∣ of an unsigned number: itself)
                    if *op == UnOp::Abs && ty.int_k().is_some_and(|k| !k.signed()) {
                        return self.wrap_to(a, ty);
                    }
                    let r = self.scalar_unary(*op, a)?;
                    return self.wrap_to(r, ty);
                }
                if Self::is_unboxed(&a) && ty.is_unboxed() {
                    return self.scalar_unary(*op, a);
                }
                let a = self.boxed(a)?;
                let r = self.call_rt_ptr("mim_unop", &[self.i32c(*op as i32), self.basic(a).into()])?;
                self.drop_tmp(a)?;
                self.as_ty(r, ty, "operator result")
            }
            // a byte of a text and a one-letter literal (`w[i] == "("`):
            // the byte compared, no value made
            ExprKind::Binary { op, lhs, rhs }
                if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
                    && self.ty_of(lhs) == Ty::Char
                    && self.ty_of(rhs) == Ty::Char
                    && (char_lit(lhs).is_some() || char_lit(rhs).is_some()) =>
            {
                Ok(V::B(self.char_cmp_lit(*op, lhs, rhs)?))
            }
            ExprKind::Binary { op, lhs, rhs }
                if matches!(op, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge)
                    && self.ty_of(lhs) == Ty::Arr(El::Char, 0)
                    && self.ty_of(rhs) == Ty::Arr(El::Char, 0) =>
            {
                if let Some(r) = self.text_cmp_char(*op, lhs, rhs)? {
                    return Ok(V::B(r));
                }
                // two letters of a chars view (chars.rs): their bytes
                if let (ExprKind::Index { base: lb, index: li }, ExprKind::Index { base: rb, index: ri }) = (&lhs.kind, &rhs.kind)
                    && self.chars_view(lb)
                    && self.chars_view(rb)
                    && self.ty_of(li) == Ty::I64
                    && self.ty_of(ri) == Ty::I64
                {
                    let a = self.chars_byte(li)?;
                    let b = self.chars_byte(ri)?;
                    let pred = match op {
                        BinOp::Eq => IntPredicate::EQ,
                        BinOp::Ne => IntPredicate::NE,
                        BinOp::Lt => IntPredicate::ULT,
                        BinOp::Le => IntPredicate::ULE,
                        BinOp::Gt => IntPredicate::UGT,
                        _ => IntPredicate::UGE,
                    };
                    return Ok(V::B(self.b.build_int_compare(pred, a, b, "").s()?));
                }
                let a = self.expr(lhs)?;
                let b = self.expr(rhs)?;
                if matches!(op, BinOp::Eq | BinOp::Ne) {
                    let pa = self.basic(a).into_pointer_value();
                    let pb = self.basic(b).into_pointer_value();
                    let eq = self.text_eq_inline(pa, pb)?;
                    self.drop_tmp(a)?;
                    self.drop_tmp(b)?;
                    let r = if *op == BinOp::Eq { eq } else { self.b.build_not(eq, "").s()? };
                    return Ok(V::B(r));
                }
                let (f, pred) = match op {
                    BinOp::Eq => ("mim_str_eq", IntPredicate::NE),
                    BinOp::Ne => ("mim_str_eq", IntPredicate::EQ),
                    BinOp::Lt => ("mim_str_cmp", IntPredicate::SLT),
                    BinOp::Le => ("mim_str_cmp", IntPredicate::SLE),
                    BinOp::Gt => ("mim_str_cmp", IntPredicate::SGT),
                    _ => ("mim_str_cmp", IntPredicate::SGE),
                };
                let r = self.call_rt(f, &[self.basic(a).into(), self.basic(b).into()])?.unwrap().into_int_value();
                self.drop_tmp(a)?;
                self.drop_tmp(b)?;
                Ok(V::B(self.b.build_int_compare(pred, r, i64t.const_zero(), "").s()?))
            }
            // records, variants and tuples: structural equality
            ExprKind::Binary { op, lhs, rhs }
                if matches!(op, BinOp::Eq | BinOp::Ne)
                    && ty == Ty::Bool
                    && (matches!(self.ty_of(lhs), Ty::Obj(_) | Ty::Tup(_)) || matches!(self.ty_of(rhs), Ty::Obj(_) | Ty::Tup(_))) =>
            {
                let a = self.expr(lhs)?;
                let a = self.boxed(a)?;
                let b = self.expr(rhs)?;
                let b = self.boxed(b)?;
                let r = self.call_rt("mim_equal", &[self.basic(a).into(), self.basic(b).into()])?.unwrap().into_int_value();
                self.drop_tmp(a)?;
                self.drop_tmp(b)?;
                let pred = if *op == BinOp::Eq { IntPredicate::NE } else { IntPredicate::EQ };
                Ok(V::B(self.b.build_int_compare(pred, r, i64t.const_zero(), "").s()?))
            }
            // `a and b`, `a or b` on truth values: b only when it decides
            // (`n > 0 and xs[0] == "x"` never reads xs[0] when n is 0)
            ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs } if self.ty_of(lhs) == Ty::Bool && self.ty_of(rhs) == Ty::Bool => {
                let a = self.expr(lhs)?;
                let a = self.truth(a)?;
                let f = self.cur_fn.ok_or("internal compiler error: `and` outside a function")?;
                let pre = self.b.get_insert_block().unwrap();
                let more = self.ctx.append_basic_block(f, if *op == BinOp::And { "and_rhs" } else { "or_rhs" });
                let done = self.ctx.append_basic_block(f, "logic_done");
                if *op == BinOp::And {
                    self.b.build_conditional_branch(a, more, done).s()?;
                } else {
                    self.b.build_conditional_branch(a, done, more).s()?;
                }
                self.b.position_at_end(more);
                let b = self.expr(rhs)?;
                let b = self.truth(b)?;
                let more_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                // (from the left side alone its value decides: false for
                // `and`, true for `or`)
                let phi = self.b.build_phi(self.ctx.bool_type(), "logic").s()?;
                phi.add_incoming(&[(&a, pre), (&b, more_end)]);
                self.as_ty(V::B(phi.as_basic_value().into_int_value()), ty, "operator result")
            }
            // the same when a side's type is known only when it runs: the
            // right side runs unless the left is a single truth value that
            // decides; otherwise both go to the generic operator (lists:
            // element by element)
            ExprKind::Binary { op: op @ (BinOp::And | BinOp::Or), lhs, rhs }
                if matches!(self.ty_of(lhs), Ty::Bool | Ty::Dyn) && matches!(self.ty_of(rhs), Ty::Bool | Ty::Dyn) =>
            {
                let is_or = *op == BinOp::Or;
                let a = self.expr(lhs)?;
                let decides = match a {
                    V::B(b) if is_or => b,
                    V::B(b) => self.b.build_not(b, "").s()?,
                    _ => {
                        let a = self.boxed(a)?;
                        let d = self.call_rt("mim_decides", &[self.basic(a).into(), self.ctx.i64_type().const_int(is_or as u64, false).into()])?.unwrap().into_int_value();
                        self.b.build_int_compare(IntPredicate::NE, d, self.ctx.i64_type().const_zero(), "").s()?
                    }
                };
                let f = self.cur_fn.ok_or("internal compiler error: `and` outside a function")?;
                let short = self.ctx.append_basic_block(f, "logic_short");
                let more = self.ctx.append_basic_block(f, if is_or { "or_rhs" } else { "and_rhs" });
                let done = self.ctx.append_basic_block(f, "logic_done");
                self.b.build_conditional_branch(decides, short, more).s()?;
                self.b.position_at_end(short);
                let sv = self.own(self.boxed(V::B(self.ctx.bool_type().const_int(is_or as u64, false)))?)?;
                self.drop_tmp(a)?;
                let short_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(more);
                let b = self.expr(rhs)?;
                let ab = self.boxed(a)?;
                let bb = self.boxed(b)?;
                let r = self.call_rt_ptr("mim_binop", &[self.i32c(*op as i32), self.basic(ab).into(), self.basic(bb).into()])?;
                self.drop_tmp(ab)?;
                self.drop_tmp(bb)?;
                let r = self.own(r)?;
                let more_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(done).s()?;
                self.b.position_at_end(done);
                let phi = self.b.build_phi(self.ptr, "logic").s()?;
                phi.add_incoming(&[(&self.basic(sv), short_end), (&self.basic(r), more_end)]);
                self.as_ty(V::P(phi.as_basic_value().into_pointer_value(), true), ty, "operator result")
            }
            // `p div w`, `p % w` where the kernel gives the row and column
            ExprKind::Binary { op: op @ (BinOp::IntDiv | BinOp::Mod), lhs, rhs }
                if let Some((ps, ws, si, sj)) = self.split
                    && self.fixed_slot(lhs) == Some(ps)
                    && self.fixed_slot(rhs) == Some(ws) =>
            {
                Ok(V::I(if *op == BinOp::IntDiv { si } else { sj }))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let a = self.expr(lhs)?;
                // `acc + char_of(code)` on texts, `acc` handed over as below:
                // the character's bytes appended as they are, no
                // one-character text made and let go per character
                if *op == BinOp::Add
                    && matches!(self.ty_of(lhs), Ty::Arr(El::Char, _))
                    && matches!(a, V::P(_, true))
                    && matches!(&lhs.kind, ExprKind::Path(_) | ExprKind::Binary { op: BinOp::Add, .. })
                    && let Some(code) = self.char_of_arg(rhs)
                {
                    let n = self.expr(code)?;
                    let n = self.to_i64(n)?;
                    let r = if self.heap_ok() {
                        self.text_add_char_inline(self.basic(a).into_pointer_value(), n)?
                    } else {
                        self.call_rt_ptr("mim_text_add_char_own", &[self.basic(a).into(), n.into()])?
                    };
                    return self.as_ty(r, ty, "operator result");
                }
                // `acc + cs[i]`, cs a chars view (an ASCII text): the letter
                // is byte i, appended as `acc + char_of(byte)` is
                if *op == BinOp::Add
                    && matches!(self.ty_of(lhs), Ty::Arr(El::Char, _))
                    && matches!(a, V::P(_, true))
                    && matches!(&lhs.kind, ExprKind::Path(_) | ExprKind::Binary { op: BinOp::Add, .. })
                    && self.heap_ok()
                    && let ExprKind::Index { base, index } = &rhs.kind
                    && self.chars_view(base)
                    && self.ty_of(index) == Ty::I64
                {
                    let n = self.chars_byte(index)?;
                    let r = self.text_add_char_inline(self.basic(a).into_pointer_value(), n)?;
                    return self.as_ty(r, ty, "operator result");
                }
                let b = self.expr(rhs)?;
                let (ta, tb) = (self.ty_of(lhs), self.ty_of(rhs));
                // a complex number and a number: in registers
                if (ta.is_complex() || tb.is_complex()) && ta.is_scalar() && tb.is_scalar() && (ty.is_complex() || ty == Ty::Bool) {
                    let r = self.cplx_binary(*op, a, b, ty)?;
                    self.drop_tmp(a)?;
                    self.drop_tmp(b)?;
                    return Ok(r);
                }
                let small = |t: Ty| matches!(t, Ty::F32 | Ty::I32 | Ty::Int(_));
                if (small(ta) || small(tb) || small(ty)) && Self::is_unboxed(&a) && Self::is_unboxed(&b) && (ty.is_unboxed() || small(ty)) {
                    return self.narrow_binary(*op, a, ta, b, tb, ty);
                }
                if Self::is_unboxed(&a) && Self::is_unboxed(&b) && ty.is_unboxed() {
                    // (both in 32 bits by their ranges, range.rs `fits32`: a
                    // 32-bit division, whose high multiply by a constant
                    // vector units have; one of 64 bits in each lane is
                    // emulated: `traffic`'s `% road()` +12–13% on x86 so)
                    if matches!(op, BinOp::IntDiv | BinOp::Mod)
                        && ta == Ty::I64
                        && tb == Ty::I64
                        && let (Some(x), Some(y)) = (self.range_of(lhs), self.range_of(rhs))
                        && range::fits32(x, y)
                    {
                        let (x, y) = (self.to_i64(a)?, self.to_i64(b)?);
                        let i32t = self.ctx.i32_type();
                        let (x, y) = (self.b.build_int_truncate(x, i32t, "").s()?, self.b.build_int_truncate(y, i32t, "").s()?);
                        let r = if *op == BinOp::IntDiv { self.b.build_int_unsigned_div(x, y, "").s()? } else { self.b.build_int_unsigned_rem(x, y, "").s()? };
                        let r = self.b.build_int_z_extend(r, self.ctx.i64_type(), "").s()?;
                        return self.as_ty(V::I(r), ty, "operator result");
                    }
                    let known = if matches!(op, BinOp::IntDiv | BinOp::Mod) && ta == Ty::I64 && tb == Ty::I64 { self.div_known(lhs, rhs)? } else { None };
                    return self.scalar_binary_known(*op, a, b, known);
                }
                // `acc + part` on texts with `acc` a variable at its last use
                // (handed down a recursion), a text another `+` just made or
                // one a call just gave (`repeat("(", k) + body`):
                // handed over to the runtime, which appends in place when
                // nothing else holds it, where each step copied the whole text
                if *op == BinOp::Add
                    && matches!(ta, Ty::Arr(El::Char, _))
                    && matches!(tb, Ty::Arr(El::Char, _))
                    && matches!(a, V::P(_, true))
                    && matches!(&lhs.kind, ExprKind::Path(_) | ExprKind::Binary { op: BinOp::Add, .. } | ExprKind::Call { .. })
                {
                    let b = self.boxed(b)?;
                    let r = self.text_add_inline(self.basic(a).into_pointer_value(), self.basic(b).into_pointer_value())?;
                    self.drop_tmp(b)?;
                    return self.as_ty(r, ty, "operator result");
                }
                let a = self.boxed(a)?;
                let b = self.boxed(b)?;
                let r = self.call_rt_ptr("mim_binop", &[self.i32c(*op as i32), self.basic(a).into(), self.basic(b).into()])?;
                self.drop_tmp(a)?;
                self.drop_tmp(b)?;
                self.as_ty(r, ty, "operator result")
            }
            // x ▷ evolve(n, s => …) whose step keeps the state's type: a loop
            // here, calling the step as a typed function (the state stays in
            // registers when its type allows; no boxing per step)
            ExprKind::Prim { prim: Prim::Evolve, args }
                if matches!(&args[2].kind, ExprKind::Lambda { params, .. } if params.len() == 1)
                    && let Some(st) = self.state_type(&args[0], &args[2]) =>
            {
                let r = self.evolve_loop(&args[0], &args[1], &args[2], st)?;
                self.as_ty(r, ty, "evolve result")
            }
            // (the step's own types decide: the state's type in and out; the
            // expression may still be typed loosely while inference settled)
            ExprKind::Prim { prim: Prim::Settle, args }
                if matches!(&args[1].kind, ExprKind::Lambda { params, .. } if params.len() == 1)
                    && matches!(&args[2].kind, ExprKind::Lambda { params, .. } if params.len() == 1)
                    && let Some(st) = self.state_type(&args[0], &args[1]) =>
            {
                let r = self.settle_loop(&args[0], &args[1], &args[2], st)?;
                self.as_ty(r, ty, "settle result")
            }
            // xs ▷ gather((a, b) => …) / trail(…) over a list of numbers, the
            // lambda typed (number, number) → number: a loop here, left to
            // right, calling the lambda as a typed function (nothing boxed)
            ExprKind::Prim { prim: prim @ (Prim::Gather | Prim::Trail), args }
                if let ExprKind::Lambda { params, .. } = &args[1].kind
                    && params.len() == 2
                    && let Ty::Arr(el @ (El::I64 | El::F64), 0) = self.ty_of(&args[0])
                    && self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1]))).is_some_and(|(pts, rt)| *pts == [Ty::of_el(el), Ty::of_el(el)] && *rt == Ty::of_el(el)) =>
            {
                let r = self.typed_fold(*prim == Prim::Trail, &args[0], &args[1], el)?;
                self.as_ty(r, ty, "fold result")
            }
            // loop words: runtime loops over function values
            ExprKind::Prim { prim: prim @ (Prim::Gather | Prim::Trail | Prim::Evolve | Prim::Settle), args } => {
                let mut vals = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let v = self.expr(a)?;
                    // evolve's count is a plain integer
                    vals.push(if *prim == Prim::Evolve && i == 1 { v } else { self.boxed(v)? });
                }
                let r = match prim {
                    Prim::Gather => self.call_rt_ptr("mim_gather", &[self.basic(vals[0]).into(), self.basic(vals[1]).into()])?,
                    // (a list of our own handed over: scanned in place when
                    // held once; the runtime releases it)
                    Prim::Trail if matches!(vals[0], V::P(_, true)) => {
                        let r = self.call_rt_ptr("mim_trail_own", &[self.basic(vals[0]).into(), self.basic(vals[1]).into()])?;
                        vals[0] = V::P(self.ptr.const_null(), false);
                        r
                    }
                    Prim::Trail => self.call_rt_ptr("mim_trail", &[self.basic(vals[0]).into(), self.basic(vals[1]).into()])?,
                    Prim::Evolve => {
                        let n = self.to_i64(vals[1])?;
                        self.call_rt_ptr("mim_evolve", &[self.basic(vals[0]).into(), n.into(), self.basic(vals[2]).into()])?
                    }
                    _ => self.call_rt_ptr("mim_settle", &[self.basic(vals[0]).into(), self.basic(vals[1]).into(), self.basic(vals[2]).into()])?,
                };
                for v in vals {
                    self.drop_tmp(v)?;
                }
                self.as_ty(r, ty, "loop result")
            }
            ExprKind::Arms { .. } => Err("internal error: `arms` reached codegen".into()),
            ExprKind::Map(kvs) => {
                let i64t = self.ctx.i64_type();
                let n = kvs.len();
                let (karr, varr) = if n == 0 {
                    (self.ptr.const_null(), self.ptr.const_null())
                } else {
                    let arr_ty = self.ptr.array_type(n as u32);
                    (self.entry_alloca_ty(arr_ty.into(), "keys")?, self.entry_alloca_ty(arr_ty.into(), "vals")?)
                };
                let mut held = Vec::new();
                for (i, (k, v)) in kvs.iter().enumerate() {
                    let arr_ty = self.ptr.array_type(n as u32);
                    for (x, arr) in [(k, karr), (v, varr)] {
                        let xv = self.expr(x)?;
                        let xv = self.boxed(xv)?;
                        let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                        self.b.build_store(slot, self.basic(xv)).s()?;
                        held.push(xv);
                    }
                }
                // (a map whose key or value type is a number or a truth
                // value keeps them unboxed)
                let r = match map_kinds(ty) {
                    Some(kinds) if n == 0 => self.call_rt_ptr("mim_map_new_k", &[i64t.const_int(kinds, false).into()])?,
                    kinds => {
                        let r = self.call_rt_ptr("mim_map_lit", &[i64t.const_int(n as u64, false).into(), karr.into(), varr.into()])?;
                        match kinds {
                            Some(kinds) => self.call_rt_ptr("mim_map_typed", &[self.basic(r).into(), i64t.const_int(kinds, false).into()])?,
                            None => r,
                        }
                    }
                };
                for x in held {
                    self.drop_tmp(x)?;
                }
                self.as_ty(r, ty, "map")
            }
            ExprKind::Prim { prim, args } => {
                // `xs ¨ f ¨ g ¨ …`: one pass, each element through every stage
                if *prim == Prim::Each
                    && let Some(r) = self.each_chain(e, ty)?
                {
                    return Ok(r);
                }
                // `x ⥊ [n]`, x a number or a truth value: n copies of it,
                // stored in one pass (`mim_fill`), not the general reshape's
                // copy of a boxed x element by element
                if *prim == Prim::Reshape
                    && let ExprKind::Array(dims) = &args[1].kind
                    && dims.len() == 1
                    && let Some(dt) = match self.ty_of(&args[0]) {
                        Ty::I64 => Some(0),
                        Ty::F64 => Some(1),
                        Ty::Bool => Some(2),
                        _ => None,
                    }
                    && matches!(self.ty_of(&dims[0]), Ty::I64)
                {
                    let x = self.expr(&args[0])?;
                    let bits = if dt == 1 {
                        let f = self.to_f64(x)?;
                        self.b.build_bit_cast(f, self.ctx.i64_type(), "").s()?.into_int_value()
                    } else {
                        self.to_i64(x)?
                    };
                    self.drop_tmp(x)?;
                    let n = self.expr(&dims[0])?;
                    let n = self.to_i64(n)?;
                    let r = self.call_rt_ptr("mim_fill", &[self.i32c(dt), n.into(), bits.into()])?;
                    return self.as_ty(r, ty, "primitive result");
                }
                // `⍉ a ⊠ b`, `a ⊠ ⍉ b`: the product reads the matrix
                // transposed in place (the kernel's and BLAS's transpose
                // flags), never copying it
                if *prim == Prim::MatMul
                    && args.len() == 2
                    && let (l, r) = (transposed(&args[0]), transposed(&args[1]))
                    && (l.is_some() || r.is_some())
                {
                    self.note(
                        e.span,
                        "parallel",
                        "a matrix product of a transposed matrix: read in place, through the same kernel or BLAS as `⊠` (their transpose flags), the transposed copy never made".into(),
                    );
                    let a = self.expr(l.unwrap_or(&args[0]))?;
                    let a = self.boxed(a)?;
                    let b = self.expr(r.unwrap_or(&args[1]))?;
                    let b = self.boxed(b)?;
                    let t = i32::from(l.is_some()) | (i32::from(r.is_some()) << 1);
                    let res = self.call_rt_ptr("mim_matmul_t", &[self.basic(a).into(), self.basic(b).into(), self.i32c(t)])?;
                    self.drop_tmp(b)?;
                    self.drop_tmp(a)?;
                    return self.as_ty(res, ty, "primitive result");
                }
                let a = self.expr(&args[0])?;
                // +/ ×/ ⌈/ ⌊/ of a short list kept in registers: folded there,
                // in the runtime's order (left to right, wrapping), not put
                // on the heap for the runtime's reduction
                if args.len() == 1
                    && matches!(prim, Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum)
                    && let V::A(arr, el) = a
                    && !arr.get_type().is_empty()
                    && let Some(r) = self.fold_regs(*prim, arr, el, ty)?
                {
                    return Ok(r);
                }
                let a = self.boxed(a)?;
                // `a ⥊ dims` of a list or array this code owns (made here,
                // or a variable at its last use): handed over, its storage
                // given the new shape where it is held once and the sizes
                // agree, nothing copied (mim_take_reshape)
                if *prim == Prim::Reshape && args.len() == 2 && matches!(a, V::P(_, true)) && reshape_in_place() {
                    let b = self.expr(&args[1])?;
                    let b = self.boxed(b)?;
                    let r = self.call_rt_ptr("mim_take_reshape", &[self.basic(a).into(), self.basic(b).into()])?;
                    self.drop_tmp(b)?;
                    return self.as_ty(r, ty, "primitive result");
                }
                // +/ ×/ ⌈/ ⌊/ of a list of integers or truth values to an
                // integer: in a register, not boxed (`all(mask)` of a few)
                if matches!(prim, Prim::Sum | Prim::Product | Prim::Maximum | Prim::Minimum)
                    && args.len() == 1
                    && ty == Ty::I64
                    && matches!(self.ty_of(&args[0]), Ty::Arr(El::I64 | El::Bool | El::U8, _))
                {
                    let r = self.call_rt("mim_reduce_i64", &[self.i32c(*prim as i32), self.basic(a).into()])?.unwrap().into_int_value();
                    self.drop_tmp(a)?;
                    return Ok(V::I(r));
                }
                let r = if *prim == Prim::Each {
                    // a function value (variable, capturing lambda, any expression): mim_each_fn
                    let value_fn = match &args[1].kind {
                        ExprKind::Lambda { params, body } => !self.captures(params, body).is_empty(),
                        ExprKind::Path(path) => path.len() == 1 && self.lookup(&path[0]).is_some(),
                        _ => true,
                    };
                    if value_fn {
                        let f = match &args[1].kind {
                            ExprKind::Lambda { .. } => self.closure_value(&args[1])?,
                            _ => self.expr(&args[1])?,
                        };
                        let f = self.boxed(f)?;
                        // rows of a screen from a lambda that captures: kept
                        // while the captures stay the same (mim_each_fn_memo)
                        if self.screen_rows(ty) && self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]) {
                            let g = self.module.add_global(self.ptr, None, "screen_rows");
                            g.set_linkage(Linkage::Internal);
                            g.set_initializer(&self.ptr.const_null());
                            let r = self.call_rt_ptr("mim_each_fn_memo", &[self.basic(a).into(), self.basic(f).into(), self.gaddr(g).into()])?;
                            self.drop_tmp(f)?;
                            self.drop_tmp(a)?;
                            return self.as_ty(r, ty, "primitive result");
                        }
                        let r = self.call_rt_ptr("mim_each_fn", &[self.basic(a).into(), self.basic(f).into()])?;
                        self.drop_tmp(f)?;
                        self.drop_tmp(a)?;
                        return self.as_ty(r, ty, "primitive result");
                    }
                    // numbers in, the function on a number: no box per element
                    if let Some(el @ (El::I64 | El::F64)) = fuse::num_el(self.ty_of(&args[0])) {
                        let et = if el == El::F64 { Ty::F64 } else { Ty::I64 };
                        let typed = match &args[1].kind {
                            ExprKind::Lambda { .. } => {
                                let (lf, pts, rt) = self.lambda_fn(&args[1])?;
                                (pts.len() == 1 && pts[0] == et).then_some((lf, rt, false))
                            }
                            ExprKind::Path(path) => {
                                let fid = self.resolve_fn(path)?;
                                match self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()) {
                                    Some(k) if matches!(self.p.fns[fid].kind, FnKind::User(_)) && self.spec(&k)?.params == [et] => {
                                        let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                                        let f = self.request(&k, kind)?;
                                        Some((f, self.spec(&k)?.ret, kind == Kind::Native))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        };
                        if let Some((target, rt, depth)) = typed {
                            let t = self.raw_thunk(target, et, rt, depth)?;
                            let pure = self.each_mode(&args[1]);
                            let dt = if el == El::F64 { 1 } else { 0 };
                            let r = self.call_rt_ptr("mim_each_raw", &[self.basic(a).into(), self.fn_addr(t).into(), self.i32c(dt), self.i32c(pure)])?;
                            self.drop_tmp(a)?;
                            return self.as_ty(r, ty, "primitive result");
                        }
                    }
                    // rows of a screen: kept from the last run (mim_each_memo)
                    let memo = self.screen_rows(ty) && self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]);
                    let f = match &args[1].kind {
                        ExprKind::Lambda { .. } => self.lambda_thunk(&args[1])?,
                        _ => {
                            let ExprKind::Path(path) = &args[1].kind else { return Err("expected a function".into()) };
                            let fid = self.resolve_fn(path)?;
                            let k = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(e)).cloned()).ok_or("internal error: untyped ¨ callback")?;
                            // ¨ is already parallel across elements: use the native body
                            let kind = if self.plan.entered.contains(&fid) { Kind::Native } else { Kind::Plain };
                            // a list of our own to a function that consumes its
                            // element: the elements are handed over (in place)
                            if matches!(a, V::P(_, true)) && self.consumed(&k) == [true] {
                                let f = self.thunk_with(&k, kind, true)?;
                                let pure = self.each_mode(&args[1]);
                                let r = self.call_rt_ptr("mim_each_own", &[self.basic(a).into(), self.fn_addr(f).into(), self.i32c(pure)])?;
                                return self.as_ty(r, ty, "primitive result");
                            }
                            self.thunk(&k, kind)?
                        }
                    };
                    let pure = self.each_mode(&args[1]);
                    if memo {
                        // this call site's kept rows (released at exit)
                        let g = self.module.add_global(self.ptr, None, "screen_rows");
                        g.set_linkage(Linkage::Internal);
                        g.set_initializer(&self.ptr.const_null());
                        let r = self.call_rt_ptr("mim_each_memo", &[self.basic(a).into(), self.fn_addr(f).into(), self.i32c(pure), self.gaddr(g).into()])?;
                        self.drop_tmp(a)?;
                        return self.as_ty(r, ty, "primitive result");
                    }
                    self.call_rt_ptr("mim_each", &[self.basic(a).into(), self.fn_addr(f).into(), self.i32c(pure)])?
                } else if prim.arity() == 2 {
                    if *prim == Prim::MatMul {
                        self.note(
                            e.span,
                            "parallel",
                            "a matrix product: of floats, with 32,768 multiply-adds or more, through the platform's BLAS (Accelerate on Apple, on its matrix units; OpenBLAS on Linux when installed), else Mimic's own kernel, its columns (and, when they are few, its rows) split over the cores".into(),
                        );
                    }
                    let b = self.expr(&args[1])?;
                    let b = self.boxed(b)?;
                    let r = self.call_rt_ptr("mim_prim2", &[self.i32c(*prim as i32), self.basic(a).into(), self.basic(b).into()])?;
                    self.drop_tmp(b)?;
                    r
                } else {
                    self.call_rt_ptr("mim_prim1", &[self.i32c(*prim as i32), self.basic(a).into()])?
                };
                self.drop_tmp(a)?;
                self.as_ty(r, ty, "primitive result")
            }
            ExprKind::Lambda { .. } => {
                let v = self.closure_value(e)?;
                self.as_ty(v, ty, "function value")
            }
            ExprKind::Named { .. } => Err("named arguments are only allowed in calls to functions".into()),
            ExprKind::Tuple(xs) => {
                let mut vals = Vec::new();
                for x in xs {
                    vals.push(self.expr(x)?);
                }
                // numbers and truth values: in registers
                if let Some(fs) = self.flat(ty)
                    && fs.len() == vals.len()
                {
                    let mut out = self.repr(ty).into_struct_type().get_undef();
                    for (k, (v, ft)) in vals.into_iter().zip(&fs).enumerate() {
                        let v = self.as_ty(v, *ft, "tuple element")?;
                        out = self.b.build_insert_value(out, self.basic(v), k as u32, "").s()?.into_struct_value();
                    }
                    return Ok(V::R(out, ty));
                }
                self.construct(usize::MAX, None, vals)
            }
            ExprKind::Record { path, fields } => {
                let Some(Resolved::Type(t)) = self.p.lookup(self.cur_mod, path) else { return Err("not a record type".into()) };
                let order: Vec<String> = match &self.p.types[t].decl.kind {
                    mimic_syntax::ast::TypeKind::Record(fs) => fs.iter().map(|(n, _, _)| n.clone()).collect(),
                    _ => vec![],
                };
                let ftys: Vec<Ty> = match &self.p.types[t].decl.kind {
                    mimic_syntax::ast::TypeKind::Record(fs) => fs.iter().map(|(_, ft, _)| types::ann_in(self.p, self.p.types[t].module, ft).unwrap_or(Ty::Dyn)).collect(),
                    _ => vec![],
                };
                // a flat record's fields have their own (known-length) types
                let ftys = self.flat(ty).unwrap_or(ftys);
                // evaluate in source order, store in declaration order
                let mut slots: Vec<Option<V>> = vec![None; order.len()];
                for (n, x, _) in fields {
                    let i = order.iter().position(|o| o == n).ok_or("unknown field")?;
                    let v = self.expr(x)?;
                    slots[i] = Some(self.convert_slot(v, self.ty_of(x), ftys[i], &format!("field `{n}`"))?);
                }
                let vals: Vec<V> = slots.into_iter().map(|s| s.ok_or("missing field")).collect::<Result<_, _>>()?;
                // written into its place among records stored flat (see
                // `lambda_into`): each field there, numbers raw, handles ours
                if let Some((rid, dst)) = self.record_into
                    && rid == id(e)
                {
                    for (k, v) in vals.into_iter().enumerate() {
                        let fp = self.slot_ptr(dst, k)?;
                        match self.raw_field(t, None, k) {
                            Some(el) => self.store_raw(fp, v, el)?,
                            None => {
                                let v = self.own(self.boxed(v)?)?;
                                self.b.build_store(fp, self.basic(v)).s()?;
                            }
                        }
                    }
                    return Ok(V::I(self.ctx.i64_type().const_zero()));
                }
                // a flat record: built in registers
                if let Some(fs) = self.flat(ty) {
                    let st = self.repr(ty).into_struct_type();
                    let mut out = st.get_undef();
                    for (k, (v, ft)) in vals.into_iter().zip(&fs).enumerate() {
                        let x = self.as_ty(v, *ft, "field")?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                    }
                    return Ok(V::R(out, ty));
                }
                self.construct(t, None, vals)
            }
            ExprKind::Field { base, name } => {
                let b = self.expr(base)?;
                if let V::R(r, rt) = b {
                    let k = match rt {
                        Ty::Obj(id) => self.p.types[types::obj_tid(id)].field_index(name).ok_or_else(|| format!("no field {name}"))?,
                        _ => name.parse().map_err(|_| "bad tuple index")?,
                    };
                    let fs = self.flat(rt).unwrap();
                    let x = self.b.build_extract_value(r, k as u32, name).s()?;
                    return self.as_ty(self.val_of(x, fs[k], false), ty, &format!("field `{name}`"));
                }
                let b = self.boxed(b)?;
                // a number or truth value of a tuple on the heap (its fields
                // are always handles): read through its handle here when it
                // holds that kind, else the runtime as below (`count(results,
                // r => r.0)` over brackets' 200,000 results: 9% on Linux in
                // the runtime's checks, boxing and counts)
                if let Ty::Tup(_) = self.ty_of(base)
                    && matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool)
                    && !self.take_fields.contains(&id(e))
                    && let Some(f) = self.cur_fn
                    && let Ok(i) = name.parse::<u64>()
                {
                    let p = self.basic(b).into_pointer_value();
                    let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i64t.const_int(1, false)], "fields").s()? };
                    let hp = unsafe { self.b.build_in_bounds_gep(self.ptr, data, &[i64t.const_int(i, false)], "").s()? };
                    let h = self.b.build_load(self.ptr, hp, "field").s()?.into_pointer_value();
                    let kind = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), h, 1, "").s()?, "kind").s()?.into_int_value();
                    let little = self.module.get_data_layout().as_str().to_string_lossy().starts_with('e');
                    // (dtype, rank 0): MIM_I64 0, MIM_F64 1, MIM_BOOL 2
                    let dt: u64 = match ty {
                        Ty::I64 => 0,
                        Ty::F64 => 1,
                        _ => 2,
                    };
                    let want = if little { dt } else { dt << 32 };
                    let is = self.b.build_int_compare(IntPredicate::EQ, kind, i64t.const_int(want, false), "").s()?;
                    let (fast_bb, slow_bb, join) = (self.ctx.append_basic_block(f, "tup_fast"), self.ctx.append_basic_block(f, "tup_slow"), self.ctx.append_basic_block(f, "tup_done"));
                    self.b.build_conditional_branch(is, fast_bb, slow_bb).s()?;
                    self.b.position_at_end(fast_bb);
                    let vp = unsafe { self.b.build_in_bounds_gep(self.val_ty(), h, &[i64t.const_int(1, false)], "").s()? };
                    let fast: BasicValueEnum<'ctx> = match ty {
                        Ty::I64 => self.b.build_load(i64t, vp, "").s()?,
                        Ty::F64 => self.b.build_load(self.ctx.f64_type(), vp, "").s()?,
                        _ => {
                            let x = self.b.build_load(self.ctx.i8_type(), vp, "").s()?.into_int_value();
                            self.b.build_int_compare(IntPredicate::NE, x, self.ctx.i8_type().const_zero(), "").s()?.into()
                        }
                    };
                    let fast_end = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(join).s()?;
                    self.b.position_at_end(slow_bb);
                    let x = self.call_rt_ptr("mim_obj_get", &[p.into(), i64t.const_int(i, false).into()])?;
                    let sv = self.as_ty(x, ty, &format!("field `{name}`"))?;
                    let slow = self.basic(sv);
                    let slow_end = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(join).s()?;
                    self.b.position_at_end(join);
                    let phi = self.b.build_phi(fast.get_type(), "tup_field").s()?;
                    phi.add_incoming(&[(&fast, fast_end), (&slow, slow_end)]);
                    self.drop_tmp(b)?;
                    let r = phi.as_basic_value();
                    return Ok(match ty {
                        Ty::I64 => V::I(r.into_int_value()),
                        Ty::F64 => V::F(r.into_float_value()),
                        _ => V::B(r.into_int_value()),
                    });
                }
                let r = match self.ty_of(base) {
                    Ty::Tup(_) => {
                        let i: u64 = name.parse().map_err(|_| "bad tuple index")?;
                        let f = if self.take_fields.contains(&id(e)) { "mim_obj_take" } else { "mim_obj_get" };
                        self.call_rt_ptr(f, &[self.basic(b).into(), i64t.const_int(i, false).into()])?
                    }
                    Ty::Obj(t) => {
                        let tid = types::obj_tid(t);
                        let k = self.p.types[tid].field_index(name).ok_or_else(|| format!("no field {name}"))?;
                        if let Some(el) = self.raw_field(tid, None, k) {
                            // a number stored in the record itself
                            let fp = self.slot_ptr(self.basic(b).into_pointer_value(), k)?;
                            let x = self.load_raw(fp, el)?;
                            self.drop_tmp(b)?;
                            return self.as_ty(x, ty, &format!("field `{name}`"));
                        }
                        // (borrowed while the record is; an owned record passes it on)
                        let fv = self.field_ptr(b, t, name, ty)?;
                        if let Some((el, n)) = fixed(ty) {
                            // a list field of known length (a shaped record):
                            // it holds exactly n elements of `el`, read them
                            let r = self.load_fixed(fv, el, n)?;
                            self.drop_tmp(b)?;
                            return Ok(r);
                        }
                        if let V::P(_, true) = b {
                            self.call_rt("mim_retain", &[fv.into()])?;
                            V::P(fv, true)
                        } else {
                            V::P(fv, false)
                        }
                    }
                    _ => {
                        let n = self.global_cstr(name);
                        self.call_rt_ptr("mim_obj_get_named", &[self.basic(b).into(), n.into()])?
                    }
                };
                self.drop_tmp(b)?;
                self.as_ty(r, ty, &format!("field `{name}`"))
            }
            ExprKind::With { base, fields } if self.flat(ty).is_some() && fields.iter().all(|(n, _, _)| !n.contains(['.', '['])) => {
                // a variable as the base: the new values first, as they may
                // read it and the base may move (owned.rs: reads inside the
                // `with` come before its move); reading a variable has no
                // effects, so the order is not observable
                let path_base = matches!(base.kind, ExprKind::Path(_));
                let mut early = Vec::new();
                if path_base {
                    for (_, x, _) in fields {
                        early.push(self.expr(x)?);
                    }
                }
                let b = self.expr(base)?;
                let fs = self.flat(ty).unwrap();
                let Ty::Obj(id) = ty else { unreachable!() };
                let tid = types::obj_tid(id);
                let bt = self.ty_of(base);
                let r = if bt != ty
                    && let Some(bs) = self.flat(bt)
                {
                    // the base has another shape (a list field of another
                    // length, which this `with` replaces): the fields kept are
                    // converted one by one, the replaced ones written below
                    let V::R(br, _) = self.as_ty(b, bt, "record")? else { return Err("internal compiler error: flat record".into()) };
                    let mut out = self.repr(ty).into_struct_type().get_undef();
                    for (k, ft) in fs.iter().enumerate() {
                        if fields.iter().any(|(n, _, _)| self.p.types[tid].field_index(n) == Some(k)) {
                            continue;
                        }
                        let x = self.b.build_extract_value(br, k as u32, "").s()?;
                        let x = self.as_ty(self.val_of(x, bs[k], false), *ft, "record")?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                    }
                    out
                } else if bt != ty && !matches!(b, V::R(..)) {
                    // a record on the heap of another shape (a list field of
                    // unknown length, which this `with` replaces): the fields
                    // kept read one by one and converted, as above
                    let hb = self.boxed(b)?;
                    let i64t = self.ctx.i64_type();
                    let mut out = self.repr(ty).into_struct_type().get_undef();
                    for (k, ft) in fs.iter().enumerate() {
                        if fields.iter().any(|(n, _, _)| self.p.types[tid].field_index(n) == Some(k)) {
                            continue;
                        }
                        let x = self.call_rt_ptr("mim_obj_get", &[self.basic(hb).into(), i64t.const_int(k as u64, false).into()])?;
                        let x = self.as_ty(x, *ft, "record")?;
                        out = self.b.build_insert_value(out, self.basic(x), k as u32, "").s()?.into_struct_value();
                    }
                    self.drop_tmp(hb)?;
                    out
                } else {
                    let V::R(r, _) = self.as_ty(b, ty, "record")? else { return Err("internal compiler error: flat record".into()) };
                    r
                };
                let mut r = r;
                for (j, (n, x, _)) in fields.iter().enumerate() {
                    let k = self.p.types[tid].field_index(n).ok_or("unknown field")?;
                    let v = if path_base { early[j] } else { self.expr(x)? };
                    let v = self.convert_slot(v, self.ty_of(x), fs[k], &format!("field `{n}`"))?;
                    r = self.b.build_insert_value(r, self.basic(v), k as u32, "").s()?.into_struct_value();
                }
                Ok(V::R(r, ty))
            }
            // a record on the heap: updated in place when nothing else holds
            // it (else copied once), its fields written directly
            ExprKind::With { base, fields }
                if matches!(self.ty_of(base), Ty::Obj(_)) && self.in_place_ok() && fields.iter().all(|(n, _, _)| !n.contains(['.', '['])) =>
            {
                let Ty::Obj(t) = self.ty_of(base) else { unreachable!() };
                let tid = types::obj_tid(t);
                // a variable as the base: the new values first (they may read
                // it), then the record (which may move: owned.rs); reading a
                // variable has no effects, so the order is not observable
                let path_base = matches!(base.kind, ExprKind::Path(_));
                // `f: push|concat|put(s.f, …)`: the list is taken out of the
                // record (held once by then) and changed in place, not copied
                let steals: Vec<Option<Vec<(&str, &[Expr])>>> = fields.iter().map(|(n, x, _)| if path_base { self.steal_chain(base, tid, n, x, fields) } else { None }).collect();
                let mut early = Vec::new();
                let mut early_rest: Vec<Vec<Vec<V<'ctx>>>> = Vec::new();
                // `concat(s.f, v ⥊ [n])` on a list of i64: v and n kept as
                // numbers, the copies written into the list (no list made)
                let mut fills: Vec<Vec<Option<(IntValue<'ctx>, IntValue<'ctx>)>>> = Vec::new();
                if path_base {
                    for ((fname, x, _), st) in fields.iter().zip(&steals) {
                        match st {
                            Some(chain) => {
                                // numbers stay raw, short lists in registers
                                // (typed calls below); anything else boxed
                                let mut levels = Vec::new();
                                let mut fl = Vec::new();
                                let i64_field = matches!(self.record_field(tid, fname).1, Ty::Arr(El::I64, 0));
                                for (op, rest) in chain {
                                    if let (true, "concat", [Expr { kind: ExprKind::Prim { prim: Prim::Reshape, args }, .. }]) = (i64_field, *op, *rest)
                                        && let [v, Expr { kind: ExprKind::Array(dims), .. }] = args.as_slice()
                                        && let [d] = dims.as_slice()
                                        && self.ty_of(v) == Ty::I64
                                        && self.ty_of(d) == Ty::I64
                                    {
                                        let vv = self.expr(v)?;
                                        let vv = self.to_i64(vv)?;
                                        let dv = self.expr(d)?;
                                        let dv = self.to_i64(dv)?;
                                        levels.push(vec![V::I(vv), V::I(dv)]);
                                        fl.push(Some((vv, dv)));
                                        continue;
                                    }
                                    fl.push(None);
                                    let mut vs = Vec::new();
                                    for a in rest.iter() {
                                        let v = self.expr(a)?;
                                        vs.push(match v {
                                            V::I(_) | V::A(_, El::I64) => v,
                                            _ => self.boxed(v)?,
                                        });
                                    }
                                    levels.push(vs);
                                }
                                early_rest.push(levels);
                                fills.push(fl);
                                early.push(V::I(self.ctx.i64_type().const_zero()));
                            }
                            None => {
                                early_rest.push(Vec::new());
                                fills.push(Vec::new());
                                early.push(self.expr(x)?);
                            }
                        }
                    }
                }
                let cur = match &base.kind {
                    ExprKind::Path(p) if p.len() == 1 && self.take_var.as_deref() == Some(p[0].as_str()) => {
                        let slot = self.lookup(&p[0]).ok_or("unknown variable")?.slot;
                        self.took_var = true;
                        V::P(self.b.build_load(self.ptr, slot, "taken").s()?.into_pointer_value(), true)
                    }
                    _ => {
                        let b = self.expr(base)?;
                        self.own(self.boxed(b)?)?
                    }
                };
                // the only reference (the common case after a move): used as
                // it is, no call; else the runtime copies it
                let V::P(p0, _) = cur else { unreachable!() };
                let i64t = self.ctx.i64_type();
                let rc = self.b.build_load(i64t, p0, "rc").s()?;
                inkwell::values::BasicValue::as_instruction_value(&rc).unwrap().set_atomic_ordering(inkwell::AtomicOrdering::Acquire).map_err(|e| e.to_string())?;
                let one = self.b.build_int_compare(IntPredicate::EQ, rc.into_int_value(), i64t.const_int(1, false), "").s()?;
                let fun = self.cur_fn.unwrap();
                let pre = self.b.get_insert_block().unwrap();
                let copy_bb = self.ctx.append_basic_block(fun, "with_copy");
                let go_bb = self.ctx.append_basic_block(fun, "with_go");
                self.b.build_conditional_branch(one, go_bb, copy_bb).s()?;
                self.b.position_at_end(copy_bb);
                let V::P(copied, _) = self.call_rt_ptr("mim_obj_unique", &[p0.into()])? else { unreachable!() };
                let copy_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(go_bb).s()?;
                self.b.position_at_end(go_bb);
                let phi = self.b.build_phi(self.ptr, "rec").s()?;
                phi.add_incoming(&[(&p0, pre), (&copied, copy_end)]);
                let cur = phi.as_basic_value().into_pointer_value();
                for (k, (n, x, _)) in fields.iter().enumerate() {
                    if steals[k].is_some() {
                        continue; // after every other field (below)
                    }
                    let i = self.p.types[tid].field_index(n).ok_or("unknown field")?;
                    let v = if path_base { early[k] } else { self.expr(x)? };
                    let fp = self.slot_ptr(cur, i)?;
                    if let Some(el) = self.raw_field(tid, None, i) {
                        self.store_raw(fp, v, el)?;
                        continue;
                    }
                    let (_, ft) = self.record_field(tid, n);
                    let v = if matches!(ft, Ty::Arr(El::F64 | El::I64 | El::U8, _)) || list_conv(self.ty_of(x), ft).is_some() { self.convert_slot(v, self.ty_of(x), ft, &format!("field `{n}`"))? } else { v };
                    let v = self.own(self.boxed(v)?)?;
                    let old = self.b.build_load(self.ptr, fp, "old").s()?.into_pointer_value();
                    self.b.build_store(fp, self.basic(v)).s()?;
                    self.release(old)?;
                }
                // the steals, last: every other field already holds what it
                // keeps, so a list still shared is seen as shared (and copied)
                for (k, (n, _, _)) in fields.iter().enumerate() {
                    let Some(chain) = steals[k].clone() else { continue };
                    let i = self.p.types[tid].field_index(n).ok_or("unknown field")?;
                    let fp = self.slot_ptr(cur, i)?;
                    let first = self.b.build_load(self.ptr, fp, "steal").s()?.into_pointer_value();
                    self.b.build_store(fp, self.ptr.const_null()).s()?;
                    let mut list = first;
                    for (lvl, (op, _)) in chain.iter().enumerate() {
                    let op = *op;
                    let rest = early_rest[k][lvl].clone();
                    if let Some((v, m)) = fills[k][lvl] {
                        let i64t = self.ctx.i64_type();
                        let f = self.module.get_function("mim_fill_i64_own").unwrap_or_else(|| {
                            self.module.add_function("mim_fill_i64_own", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), i64t.into()], false), Some(Linkage::External))
                        });
                        list = self.b.build_call(f, &[list.into(), v.into(), m.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                        continue;
                    }
                    let i64_list = matches!(self.record_field(tid, n).1, Ty::Arr(El::I64, 0));
                    let u8_list = matches!(self.record_field(tid, n).1, Ty::Arr(El::U8, 0));
                    let i64t = self.ctx.i64_type();
                    // a list of i64 and raw numbers: the typed versions
                    let typed: Option<(&str, Vec<BasicMetadataValueEnum>)> = match (op, rest.as_slice()) {
                        ("push", [V::I(x)]) if i64_list => Some(("mim_push_i64_own", vec![list.into(), (*x).into()])),
                        ("push", [V::I(x)]) if u8_list => Some(("mim_push_u8_own", vec![list.into(), (*x).into()])),
                        ("put", [V::I(i), V::I(x)]) if i64_list => Some(("mim_put_i64_own", vec![list.into(), (*i).into(), (*x).into()])),
                        ("put", [V::I(i), V::I(x)]) if u8_list => Some(("mim_put_u8_own", vec![list.into(), (*i).into(), (*x).into()])),
                        ("concat", [V::A(a, El::I64)]) if i64_list => {
                            let at = a.get_type();
                            let buf = self.entry_alloca_ty(at.into(), "concat_buf")?;
                            self.b.build_store(buf, *a).s()?;
                            Some(("mim_concat_i64_own", vec![list.into(), buf.into(), i64t.const_int(at.len() as u64, false).into()]))
                        }
                        _ => None,
                    };
                    if let Some((name, argv)) = typed {
                        let call = move |cg: &mut Self| -> R<PointerValue<'ctx>> {
                            let f = cg.module.get_function(name).unwrap_or_else(|| {
                                let ps: Vec<BasicMetadataTypeEnum> = argv.iter().enumerate().map(|(j, _)| if j == 0 || (name == "mim_concat_i64_own" && j == 1) { cg.ptr.into() } else { i64t.into() }).collect();
                                cg.module.add_function(name, cg.ptr.fn_type(&ps, false), Some(Linkage::External))
                            });
                            Ok(cg.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
                        };
                        // the common case, a list held once with room (or an
                        // index in range), done here; the runtime otherwise
                        list = match (op, rest.as_slice()) {
                            ("push", [V::I(x)]) if i64_list && self.opt_level >= 2 => self.append_i64_inline(list, &[*x], &mut { call })?,
                            ("put", [V::I(i), V::I(x)]) if i64_list && self.opt_level >= 2 => self.put_i64_inline_or(list, *i, *x, &mut { call })?,
                            ("concat", [V::A(a, El::I64)]) if i64_list && self.opt_level >= 2 && a.get_type().len() <= 8 => {
                                let mut xs = Vec::new();
                                for j in 0..a.get_type().len() {
                                    xs.push(self.b.build_extract_value(*a, j, "").s()?.into_int_value());
                                }
                                self.append_i64_inline(list, &xs, &mut { call })?
                            }
                            _ => call(self)?,
                        };
                        continue;
                    }
                    let mut boxed_rest = Vec::new();
                    for v in rest {
                        boxed_rest.push(self.boxed(v)?);
                    }
                    let mut argv: Vec<BasicMetadataValueEnum> = vec![list.into()];
                    for v in &boxed_rest {
                        argv.push(self.basic(*v).into());
                    }
                    let name = format!("mim_std_{op}_own");
                    let f = self.module.get_function(&name).unwrap_or_else(|| {
                        let ps: Vec<BasicMetadataTypeEnum> = argv.iter().map(|_| self.ptr.into()).collect();
                        self.module.add_function(&name, self.ptr.fn_type(&ps, false), Some(Linkage::External))
                    });
                    // `concat(s.out, flush)` with `flush` an empty list (one
                    // dimension, no elements): the list as it is, no call
                    let empty_bb = match (op, boxed_rest.as_slice()) {
                        ("concat", [V::P(ys, _)]) if self.opt_level >= 2 => {
                            let (i32t, i64t) = (self.ctx.i32_type(), self.ctx.i64_type());
                            let hdr = self.val_ty();
                            let rank = self.b.build_load(i32t, self.b.build_struct_gep(hdr, *ys, 2, "").s()?, "rank").s()?.into_int_value();
                            let n = self.b.build_load(i64t, self.b.build_struct_gep(hdr, *ys, 3, "").s()?, "len").s()?.into_int_value();
                            let none = self.b.build_and(
                                self.b.build_int_compare(IntPredicate::EQ, rank, i32t.const_int(1, false), "").s()?,
                                self.b.build_int_compare(IntPredicate::EQ, n, i64t.const_zero(), "").s()?,
                                "",
                            ).s()?;
                            let fun = self.cur_fn.unwrap();
                            let skip = self.ctx.append_basic_block(fun, "concat_none");
                            let call = self.ctx.append_basic_block(fun, "concat_call");
                            let join = self.ctx.append_basic_block(fun, "concat_join");
                            self.b.build_conditional_branch(none, skip, call).s()?;
                            self.b.position_at_end(skip);
                            self.b.build_unconditional_branch(join).s()?;
                            self.b.position_at_end(call);
                            Some((skip, join))
                        }
                        _ => None,
                    };
                    let before = list;
                    list = self.b.build_call(f, &argv, "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                    if let Some((skip, join)) = empty_bb {
                        let call_end = self.b.get_insert_block().unwrap();
                        self.b.build_unconditional_branch(join).s()?;
                        self.b.position_at_end(join);
                        let phi = self.b.build_phi(self.ptr, "list").s()?;
                        phi.add_incoming(&[(&before, skip), (&list, call_end)]);
                        list = phi.as_basic_value().into_pointer_value();
                    }
                    for v in boxed_rest {
                        self.drop_tmp(v)?;
                    }
                    }
                    self.b.build_store(fp, list).s()?;
                }
                Ok(V::P(cur, true))
            }
            ExprKind::With { base, fields } => {
                let Ty::Obj(t) = self.ty_of(base) else { return Err("`with` needs a record".into()) };
                // a variable as the base: the new values first (they may read
                // it, and it may move: see the flat case above)
                let path_base = matches!(base.kind, ExprKind::Path(_));
                let mut early = Vec::new();
                if path_base {
                    for (_, x, _) in fields {
                        early.push(self.expr(x)?);
                    }
                }
                let b = self.expr(base)?;
                // mim_obj_with consumes its record: hand it an owned reference
                let mut cur = self.own(self.boxed(b)?)?;
                for (j, (n, x, _)) in fields.iter().enumerate() {
                    let tid = types::obj_tid(t);
                    let i = self.p.types[tid].field_index(n).ok_or("unknown field")?;
                    let ft = match &self.p.types[tid].decl.kind {
                        mimic_syntax::ast::TypeKind::Record(fs) => fs.get(i).and_then(|(_, ft, _)| types::ann_in(self.p, self.p.types[tid].module, ft)).unwrap_or(Ty::Dyn),
                        _ => Ty::Dyn,
                    };
                    let v = if path_base { early[j] } else { self.expr(x)? };
                    let v = if matches!(ft, Ty::Arr(El::F64 | El::I64 | El::U8, _)) || list_conv(self.ty_of(x), ft).is_some() { self.convert_slot(v, self.ty_of(x), ft, &format!("field `{n}`"))? } else { v };
                    let v = self.boxed(v)?;
                    cur = self.call_rt_ptr("mim_obj_with", &[self.basic(cur).into(), i64t.const_int(i as u64, false).into(), self.basic(v).into()])?;
                    self.drop_tmp(v)?;
                }
                Ok(cur)
            }
            ExprKind::Interp(parts) => {
                let n = parts.len() as u32;
                let arr_ty = self.ptr.array_type(n.max(1));
                let arr = self.entry_array(arr_ty)?;
                let mut temps = Vec::new();
                for (i, part) in parts.iter().enumerate() {
                    let s = match part {
                        InterpPart::Text(t) => {
                            V::P(self.lit_text(t), false)
                        }
                        InterpPart::Expr(x) => match self.expr(x)? {
                            // an integer: straight to text
                            V::I(i) => self.call_rt_ptr("mim_format_i64", &[i.into()])?,
                            v => {
                                let v = self.boxed(v)?;
                                let s = self.call_rt_ptr("mim_format", &[self.basic(v).into()])?;
                                self.drop_tmp(v)?;
                                s
                            }
                        },
                    };
                    let slot = unsafe { self.b.build_in_bounds_gep(arr_ty, arr, &[i64t.const_zero(), i64t.const_int(i as u64, false)], "").s()? };
                    self.b.build_store(slot, self.basic(s)).s()?;
                    temps.push(s);
                }
                let r = self.call_rt_ptr("mim_concat", &[i64t.const_int(n as u64, false).into(), arr.into()])?;
                for t in temps {
                    self.drop_tmp(t)?;
                }
                Ok(r)
            }
            ExprKind::Match { scrut, arms } => {
                if let Some(v) = self.match_parse_int(scrut, arms, ty)? {
                    return Ok(v);
                }
                let sv = self.expr(scrut)?;
                // patterns read lists through the runtime: a list in registers
                // is boxed once (and released with the match)
                let sv = if let V::A(..) | V::R(..) = sv { self.boxed(sv)? } else { sv };
                let scrut_lives = match sv {
                    V::P(_, true) => true,
                    V::P(_, false) => matches!(&scrut.kind, ExprKind::Path(path) if path.len() == 1 && self.lookup(&path[0]).is_some_and(|l| !l.mutable)),
                    _ => false,
                };
                let rt = if ty == Ty::Never { Ty::Dyn } else { ty };
                let f = self.cur_fn.unwrap();
                // keep an owned scrutinee in a scope so early `return`s release it
                self.scopes.push(Vec::new());
                let mut scrut_slot = None;
                if let V::P(p, true) = sv {
                    let slot = self.entry_alloca(Ty::Dyn, "scrutinee")?;
                    self.b.build_store(slot, p).s()?;
                    // (`moves`: a node reused or given up leaves a null, and
                    // the release at the end folds away there)
                    self.scopes.last_mut().unwrap().push(Local { name: "\u{0}scrutinee".into(), slot, ty: Ty::Dyn, owned: true, mutable: false, moves: true, range: None });
                    scrut_slot = Some(slot);
                }
                // a variant parameter taken over to be reused (owned.rs
                // reuse_match): its name, which moved into the scrutinee
                let taken_name = match (&scrut.kind, sv) {
                    (ExprKind::Path(q), V::P(_, true)) if q.len() == 1 => Some(q[0].clone()),
                    _ => None,
                };
                let merge = self.ctx.append_basic_block(f, "match_end");
                let mut incoming = Vec::new();
                // the first arm tests the variant: its tag read here, once,
                // in a block every later arm's test follows
                let outer_tag = self.match_tag;
                if let (Some(first), V::P(p, _)) = (arms.first(), sv)
                    && matches!(first.pat, Pattern::Variant { .. })
                {
                    let tag = self.obj_tag(sv)?;
                    self.match_tag = Some((f, p, tag));
                }
                for arm in arms {
                    let next = self.ctx.append_basic_block(f, "next_arm");
                    self.pattern_test(&arm.pat, sv, next)?;
                    self.scopes.push(Vec::new());
                    // the scrutinee lives until the match ends (owned here, or
                    // an immutable variable): what it holds can be borrowed
                    self.borrow_binds = scrut_lives;
                    let r = self.pattern_bind(&arm.pat, sv);
                    self.borrow_binds = false;
                    r?;
                    if let Some(g) = &arm.guard {
                        let gv = self.expr(g)?;
                        let bit = self.truth(gv)?;
                        let pass = self.ctx.append_basic_block(f, "guard_ok");
                        let reject = self.ctx.append_basic_block(f, "guard_fail");
                        self.b.build_conditional_branch(bit, pass, reject).s()?;
                        self.b.position_at_end(reject);
                        // the arm's bindings die before trying the next arm
                        let scope = self.scopes.pop().unwrap();
                        self.release_scope(&scope)?;
                        self.scopes.push(scope);
                        self.b.build_unconditional_branch(next).s()?;
                        self.b.position_at_end(pass);
                    }
                    // the node held once: the arm's new fields written into it
                    if let (V::P(node, true), Some(sslot)) = (sv, scrut_slot)
                        && taken_name.is_some()
                        && self.heap_ok()
                        && let Some((t, vi)) = owned::reuse_arm(self.p, self.cur_mod, arm)
                    {
                        self.reuse_node(arm, node, sslot, t, vi, merge, &mut incoming)?;
                    }
                    // the scrutinee itself as the arm's value (`_ => t`): it
                    // moved into the match, which now gives it up
                    let whole = taken_name.as_ref().is_some_and(|n| matches!(&arm.body.kind, ExprKind::Path(q) if q.len() == 1 && q[0] == *n));
                    let v = match (whole, sv, scrut_slot) {
                        (true, V::P(node, true), Some(sslot)) => {
                            self.b.build_store(sslot, self.ptr.const_null()).s()?;
                            V::P(node, true)
                        }
                        _ => self.expr(&arm.body)?,
                    };
                    if !self.terminated() {
                        let v = self.as_ty(v, rt, "match value")?;
                        let v = self.own(v)?;
                        let scope = self.scopes.pop().unwrap();
                        self.release_scope(&scope)?;
                        incoming.push((self.basic(v), self.b.get_insert_block().unwrap()));
                        self.b.build_unconditional_branch(merge).s()?;
                    } else {
                        self.scopes.pop();
                    }
                    self.b.position_at_end(next);
                }
                self.match_tag = outer_tag;
                let m = self.cstring("no `match` arm matched")?;
                self.call_rt("mim_panic", &[m.into()])?;
                self.b.build_unreachable().s()?;
                self.b.position_at_end(merge);
                let scope = self.scopes.pop().unwrap();
                if incoming.is_empty() {
                    self.b.build_unreachable().s()?;
                    self.dead_block();
                    return Ok(self.null());
                }
                let phi = self.b.build_phi(self.repr(rt), "matchv").s()?;
                for (v, bb) in &incoming {
                    phi.add_incoming(&[(v, *bb)]);
                }
                self.release_scope(&scope)?;
                Ok(self.val_of(phi.as_basic_value(), rt, true))
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b),
            // `if has(m, k) { m[k] } else { d }` on a typed map: one probe
            ExprKind::If { cond, then, els: Some(els) } if self.map_get_or(cond, then, els, ty).is_some() => {
                let (m, k, d, class, vk) = self.map_get_or(cond, then, els, ty).unwrap();
                let (mv, kv, held) = self.map_and_key(m, class, k)?;
                let d = self.expr(d)?;
                let dw = self.to_word(d, vk)?;
                let i64t = self.ctx.i64_type();
                let r = self
                    .call_rt(&format!("mim_map_get_or_{class}w"), &[self.basic(mv).into(), kv, i64t.const_int(vk, false).into(), dw.into()])?
                    .ok_or("internal compiler error: mim_map_get_or gave nothing")?
                    .into_int_value();
                if let Some(h) = held {
                    self.drop_tmp(h)?;
                }
                self.drop_tmp(mv)?;
                self.of_word(r, vk)
            }
            ExprKind::If { cond, then, els: Some(els) } if matches!(ty, Ty::I64 | Ty::F64 | Ty::Bool) && self.spec_slow.is_none() && cond_reads_elem(cond) && self.spec_arms(then, els) => self.spec_if(cond, then, els, ty),
            ExprKind::If { cond, then, els } => {
                // `if has(m, k) { … m[k] … }`: k looked up once, the branch
                // reading its value where it was found
                // (the entry's index, then its value read once in the
                // branch: no slot whose address the runtime is given, which
                // kept LLVM from making a call after it a tail call)
                let (bit, cell) = match self.has_then_reads(cond, then) {
                    Some((m, k, class, vk, cells)) => {
                        let (mv, kv, held) = self.map_and_key(m, class, k)?;
                        let e = self.call_rt(&format!("mim_map_entry_{class}"), &[self.basic(mv).into(), kv])?.ok_or("internal compiler error: mim_map_entry gave nothing")?.into_int_value();
                        if let Some(h) = held {
                            self.drop_tmp(h)?;
                        }
                        let found = self.b.build_int_compare(IntPredicate::SGE, e, self.ctx.i64_type().const_zero(), "").s()?;
                        (found, Some((cells, mv, e, vk)))
                    }
                    None => {
                        let c = self.expr(cond)?;
                        (self.truth(c)?, None)
                    }
                };
                let f = self.cur_fn.unwrap();
                let then_bb = self.ctx.append_basic_block(f, "then");
                let else_bb = self.ctx.append_basic_block(f, "else");
                let merge_bb = self.ctx.append_basic_block(f, "merge");
                self.b.build_conditional_branch(bit, then_bb, else_bb).s()?;
                // values of a type that is not statically a single scalar are boxed
                let rt = if ty == Ty::Never { Ty::Dyn } else { ty };
                let mut incoming = Vec::new();
                self.b.position_at_end(then_bb);
                let fact = self.ge_fact(cond);
                self.ge.extend(fact);
                let cells = cell.is_some();
                if let Some((ids, mv, e, vk)) = cell {
                    let vkc = self.ctx.i64_type().const_int(vk, false);
                    let w = self.call_rt("mim_map_word_at", &[self.basic(mv).into(), e.into(), vkc.into()])?.ok_or("internal compiler error: mim_map_word_at gave nothing")?.into_int_value();
                    self.drop_tmp(mv)?;
                    self.map_cells.push((ids, Cell::Word(w), vk));
                }
                let tv = self.block(then);
                if cells {
                    self.map_cells.pop();
                }
                if fact.is_some() {
                    self.ge.pop();
                }
                let tv = tv?;
                if !self.terminated() {
                    let tv = self.as_ty(tv, rt, "branch value")?;
                    let tv = self.own(tv)?;
                    incoming.push((self.basic(tv), self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(merge_bb).s()?;
                }
                self.b.position_at_end(else_bb);
                let ev = match els {
                    Some(x) => self.expr(x)?,
                    None => self.null(),
                };
                if !self.terminated() {
                    let ev = self.as_ty(ev, rt, "branch value")?;
                    let ev = self.own(ev)?;
                    incoming.push((self.basic(ev), self.b.get_insert_block().unwrap()));
                    self.b.build_unconditional_branch(merge_bb).s()?;
                }
                self.b.position_at_end(merge_bb);
                if incoming.is_empty() {
                    self.b.build_unreachable().s()?;
                    self.dead_block();
                    return Ok(self.null());
                }
                let phi = self.b.build_phi(self.repr(rt), "ifv").s()?;
                for (v, bb) in &incoming {
                    phi.add_incoming(&[(v, *bb)]);
                }
                Ok(self.val_of(phi.as_basic_value(), rt, true))
            }
        }
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// Whether both arms of an `if` giving a number are cheap enough to
    /// make both and pick one (a select, no branch): numbers, variables,
    /// arithmetic that cannot stop the program, and at most a few elements
    /// of lists of numbers, one arm at least reading one (without one,
    /// LLVM makes the select itself). A branch on data it cannot guess
    /// (`if a[i] == b[j - 1] { prev[j - 1] + 1 } else { prev[j] }` over
    /// random letters) costs more than both arms.
    fn spec_arms(&self, then: &Block, els: &Expr) -> bool {
        let (mut ops, mut loads) = (0u32, 0u32);
        let arm = |cg: &Self, b: &Block, ops: &mut u32, loads: &mut u32| b.stmts.is_empty() && b.tail.as_ref().is_some_and(|t| cg.spec_expr(t, ops, loads));
        arm(self, then, &mut ops, &mut loads)
            && match &els.kind {
                ExprKind::Block(b) => arm(self, b, &mut ops, &mut loads),
                _ => self.spec_expr(els, &mut ops, &mut loads),
            }
            && loads > 0
    }

    /// `ops`: the operators both arms compute; `loads`: the elements they read.
    fn spec_expr(&self, e: &Expr, ops: &mut u32, loads: &mut u32) -> bool {
        let scalar = |t: Ty| matches!(t, Ty::I64 | Ty::F64 | Ty::Bool);
        if !scalar(self.ty_of(e)) {
            return false;
        }
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Bool(_) => true,
            ExprKind::Path(p) => p.len() == 1 && !self.move_at.contains(&id(e)),
            ExprKind::Unary { op, expr } => {
                *ops += 1;
                *ops <= SPEC_OPS && matches!(op, UnOp::Neg | UnOp::Not | UnOp::Abs | UnOp::BitNot) && self.spec_expr(expr, ops, loads)
            }
            ExprKind::Binary { op, lhs, rhs } => {
                use BinOp::*;
                *ops += 1;
                *ops <= SPEC_OPS && matches!(op, Add | Sub | Mul | Eq | Ne | Lt | Le | Gt | Ge | Max | Min | BitAnd | BitOr | BitXor | Shl | Shr | UShr) && self.spec_expr(lhs, ops, loads) && self.spec_expr(rhs, ops, loads)
            }
            // an element of a list variable lent here (one moved at its
            // last use is not read twice)
            ExprKind::Index { base, index } => {
                let bt = self.ty_of(base);
                *loads += 1;
                *loads <= SPEC_LOADS
                    && matches!(&base.kind, ExprKind::Path(p) if p.len() == 1 && self.lookup(&p[0]).is_some())
                    && !self.move_at.contains(&id(base))
                    && fuse::index_el(bt).is_some()
                    && fixed(bt).is_none()
                    && !self.chars_view(base)
                    && self.ty_of(index) == Ty::I64
                    && self.spec_expr(index, ops, loads)
            }
            _ => false,
        }
    }

    /// `if c { a } else { b }` with both arms cheap (spec_arms): both made,
    /// then one picked. An element read out of bounds in either goes to the
    /// `if` made the usual way (where only the arm taken reads, and stops
    /// the program if it must); that check is the kind LLVM takes out of a
    /// loop (IRCE), so a loop's body is left without a branch.
    fn spec_if(&mut self, cond: &Expr, then: &Block, els: &Expr, ty: Ty) -> R<V<'ctx>> {
        let c = self.expr(cond)?;
        let bit = self.truth(c)?;
        let f = self.cur_fn.unwrap();
        let slow = self.ctx.append_basic_block(f, "spec_slow");
        let merge = self.ctx.append_basic_block(f, "spec_merge");
        // (no fact from the condition: each arm is made whichever holds)
        self.spec_slow = Some(slow);
        let both = (|| -> R<(V<'ctx>, V<'ctx>)> {
            let tv = self.block(then)?;
            let tv = self.as_ty(tv, ty, "branch value")?;
            let ev = self.expr(els)?;
            let ev = self.as_ty(ev, ty, "branch value")?;
            Ok((tv, ev))
        })();
        self.spec_slow = None;
        let (tv, ev) = both?;
        let picked = self.b.build_select(bit, self.basic(tv), self.basic(ev), "spec").s()?;
        let mut incoming = vec![(picked, self.b.get_insert_block().unwrap())];
        self.b.build_unconditional_branch(merge).s()?;
        // the usual way
        self.b.position_at_end(slow);
        let then_bb = self.ctx.append_basic_block(f, "then");
        let else_bb = self.ctx.append_basic_block(f, "else");
        self.b.build_conditional_branch(bit, then_bb, else_bb).s()?;
        self.b.position_at_end(then_bb);
        let fact = self.ge_fact(cond);
        self.ge.extend(fact);
        let tv = self.block(then);
        if fact.is_some() {
            self.ge.pop();
        }
        let tv = self.as_ty(tv?, ty, "branch value")?;
        incoming.push((self.basic(tv), self.b.get_insert_block().unwrap()));
        self.b.build_unconditional_branch(merge).s()?;
        self.b.position_at_end(else_bb);
        let ev = self.expr(els)?;
        let ev = self.as_ty(ev, ty, "branch value")?;
        incoming.push((self.basic(ev), self.b.get_insert_block().unwrap()));
        self.b.build_unconditional_branch(merge).s()?;
        self.b.position_at_end(merge);
        let phi = self.b.build_phi(self.repr(ty), "ifv").s()?;
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        Ok(self.val_of(phi.as_basic_value(), ty, true))
    }
}

/// Whether an `if`'s condition reads a list's element (directly, or
/// through arithmetic on one): data a branch on it may not guess (`x ==
/// b[j - 1]` over random letters), unlike indices, lengths and values the
/// same at every step (`c >= w`), which it guesses right. Only then are both
/// arms made ahead of the choice (spec_if).
fn cond_reads_elem(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Index { .. } => true,
        ExprKind::Binary { lhs, rhs, .. } => cond_reads_elem(lhs) || cond_reads_elem(rhs),
        ExprKind::Unary { expr, .. } => cond_reads_elem(expr),
        ExprKind::Block(b) => b.stmts.is_empty() && b.tail.as_ref().is_some_and(|t| cond_reads_elem(t)),
        _ => false,
    }
}

/// The most elements and operators both arms of an `if` may read and
/// compute together to be made ahead of its choice (spec_if): about what
/// a branch guessed wrong costs, so a branch guessed right (a condition
/// the same at every step) is not made much slower.
pub(crate) const SPEC_LOADS: u32 = 3;
pub(crate) const SPEC_OPS: u32 = 4;

/// An expression with no effects and no calls, cheap to make where it is
/// needed: a literal, a variable, a field of one, arithmetic of such, or
/// text formatted from them (`"-alpha.{k}"`).
/// The byte of a one-letter text literal (`"("`).
fn char_lit(e: &Expr) -> Option<u8> {
    match &e.kind {
        ExprKind::Str(s) if s.len() == 1 => Some(s.as_bytes()[0]),
        _ => None,
    }
}

fn pure_simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
        ExprKind::Path(p) => p.len() == 1,
        ExprKind::Field { base, .. } => pure_simple(base),
        ExprKind::Unary { expr, .. } => pure_simple(expr),
        ExprKind::Binary { lhs, rhs, .. } => pure_simple(lhs) && pure_simple(rhs),
        ExprKind::Interp(parts) => parts.iter().all(|p| match p {
            InterpPart::Expr(x) => pure_simple(x),
            _ => true,
        }),
        _ => false,
    }
}

impl<'ctx> Cg<'ctx, '_> {
    /// In a counting build (`MIMIC_COUNT_RC=1`): a loop's step begins
    /// (`enter`) or ends, so the runtime counts the values made in steps.
    /// Before a loop (counting builds): a flag, set, that its first step
    /// clears.
    pub(crate) fn count_loop(&mut self) -> R<Option<PointerValue<'ctx>>> {
        if !counting_rc() {
            return Ok(None);
        }
        let slot = self.entry_alloca(Ty::Bool, "first_step")?;
        self.b.build_store(slot, self.ctx.bool_type().const_int(1, false)).s()?;
        Ok(Some(slot))
    }

    /// A step begins (given the loop's flag): what [`Self::count_step_end`]
    /// needs.
    /// A loop over a state holding lists begins (`on`) or ends: big lists
    /// freed in it are kept for the lists it makes next (mim_loop_open in
    /// mimic_rt.c), so a step making its row from the last one reuses the
    /// row the step before let go.
    pub(crate) fn loop_spares(&mut self, on: bool) -> R<()> {
        let name = if on { "mim_loop_open" } else { "mim_loop_close" };
        let f = self.module.get_function(name).unwrap_or_else(|| {
            let f = self.module.add_function(name, self.ctx.void_type().fn_type(&[], false), Some(Linkage::External));
            let attr = |n: &str, v: u64| self.ctx.create_enum_attribute(inkwell::attributes::Attribute::get_named_enum_kind_id(n), v);
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nounwind", 0));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("willreturn", 0));
            // it touches only the runtime's own memory (a count) and frees
            // nothing: memory(inaccessiblemem: readwrite), nofree, nosync,
            // so values stay in registers around it and a kernel calling it
            // stays nofree (its header reads leave its loops)
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("memory", 3 << 2));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nofree", 0));
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, attr("nosync", 0));
            f
        });
        self.b.build_call(f, &[], "").s()?;
        Ok(())
    }

    pub(crate) fn count_step(&mut self, flag: Option<PointerValue<'ctx>>) -> R<Option<IntValue<'ctx>>> {
        let Some(slot) = flag else { return Ok(None) };
        let i32t = self.ctx.i32_type();
        let first = self.b.build_load(self.ctx.bool_type(), slot, "first").s()?.into_int_value();
        self.b.build_store(slot, self.ctx.bool_type().const_zero()).s()?;
        let first = self.b.build_int_z_extend(first, i32t, "").s()?;
        let f = self.module.get_function("mim_step_enter").unwrap_or_else(|| self.module.add_function("mim_step_enter", i32t.fn_type(&[i32t.into()], false), Some(Linkage::External)));
        Ok(Some(self.b.build_call(f, &[first.into()], "").s()?.try_as_basic_value().basic().unwrap().into_int_value()))
    }

    pub(crate) fn count_step_end(&mut self, old: Option<IntValue<'ctx>>) -> R<()> {
        let Some(old) = old else { return Ok(()) };
        let i32t = self.ctx.i32_type();
        let f = self.module.get_function("mim_step_exit").unwrap_or_else(|| self.module.add_function("mim_step_exit", self.ctx.void_type().fn_type(&[i32t.into()], false), Some(Linkage::External)));
        self.b.build_call(f, &[old.into()], "").s()?;
        Ok(())
    }

    /// `w[i] == "("` (the checker typed the literal `char`): the byte of
    /// the other side compared with the literal's. A text indexed by a
    /// number is read in place (checked against its length, the error of
    /// any index past it); any other `char` is a value holding its byte.
    fn char_cmp_lit(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr) -> R<IntValue<'ctx>> {
        let (other, c, op) = match (char_lit(lhs), char_lit(rhs)) {
            (_, Some(c)) => (lhs, c, op),
            (Some(c), None) => (
                rhs,
                c,
                match op {
                    BinOp::Lt => BinOp::Gt,
                    BinOp::Le => BinOp::Ge,
                    BinOp::Gt => BinOp::Lt,
                    BinOp::Ge => BinOp::Le,
                    o => o,
                },
            ),
            _ => return Err("internal compiler error: no one-letter literal".into()),
        };
        let pred = match op {
            BinOp::Eq => IntPredicate::EQ,
            BinOp::Ne => IntPredicate::NE,
            BinOp::Lt => IntPredicate::ULT,
            BinOp::Le => IntPredicate::ULE,
            BinOp::Gt => IntPredicate::UGT,
            _ => IntPredicate::UGE,
        };
        let (i64t, i32t, i8t) = (self.ctx.i64_type(), self.ctx.i32_type(), self.ctx.i8_type());
        let byte = if let ExprKind::Index { base, index } = &other.kind
            && matches!(self.ty_of(base), Ty::Arr(El::Char, _))
            && self.ty_of(index) == Ty::I64
        {
            let t = self.expr(base)?;
            let t = self.boxed(t)?;
            let i = self.expr(index)?;
            let i = self.to_i64(i)?;
            let p = self.basic(t).into_pointer_value();
            let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), p, 3, "").s()?, "len").s()?;
            self.tbaa(n, "header")?;
            let ok = self.b.build_int_compare(IntPredicate::ULT, i, n.into_int_value(), "").s()?;
            let f = self.cur_fn.unwrap();
            let fast = self.ctx.append_basic_block(f, "byte_at");
            let bad = self.ctx.append_basic_block(f, "byte_bad");
            self.b.build_conditional_branch(ok, fast, bad).s()?;
            self.b.position_at_end(bad);
            self.call_rt("mim_text_index_fail", &[p.into(), i.into()])?;
            self.b.build_unreachable().s()?;
            self.b.position_at_end(fast);
            let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
            let bp = unsafe { self.b.build_in_bounds_gep(i8t, data, &[i], "").s()? };
            let c = self.b.build_load(i8t, bp, "byte").s()?.into_int_value();
            self.drop_tmp(t)?;
            c
        } else {
            let v = self.expr(other)?;
            let v = self.boxed(v)?;
            let p = self.basic(v).into_pointer_value();
            let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), p, &[i32t.const_int(1, false)], "data").s()? };
            let c = self.b.build_load(i8t, data, "byte").s()?.into_int_value();
            self.drop_tmp(v)?;
            c
        };
        self.b.build_int_compare(pred, byte, i8t.const_int(c as u64, false), "").s()
    }

    /// Whether two texts are equal, mostly without a call: the same text
    /// (a shared one-letter text, `cs[l] == cs[r]` over `chars`), or a
    /// length or a first byte that differ, decide at once (a text always
    /// ends in a 0 byte, so the first byte of an empty one can be read);
    /// one byte long and the same: equal; longer ones the runtime compares.
    /// Text compared with a one-letter literal (`c >= "0"`, `c == " "`):
    /// its length and first byte read in place, no literal made and no
    /// call (each character of a tokenizer checked this way). Anything
    /// else: `None`, the usual way.
    fn text_cmp_char(&mut self, op: BinOp, lhs: &Expr, rhs: &Expr) -> R<Option<IntValue<'ctx>>> {
        let one_byte = |e: &Expr| match &e.kind {
            ExprKind::Str(s) if s.len() == 1 => Some(s.as_bytes()[0]),
            _ => None,
        };
        // (the literal on the left: the order turned around)
        let (other, c, op) = match (one_byte(lhs), one_byte(rhs)) {
            (_, Some(c)) => (lhs, c, op),
            (Some(c), None) => (
                rhs,
                c,
                match op {
                    BinOp::Lt => BinOp::Gt,
                    BinOp::Le => BinOp::Ge,
                    BinOp::Gt => BinOp::Lt,
                    BinOp::Ge => BinOp::Le,
                    o => o,
                },
            ),
            _ => return Ok(None),
        };
        let pred = match op {
            BinOp::Eq => IntPredicate::EQ,
            BinOp::Ne => IntPredicate::NE,
            BinOp::Lt => IntPredicate::SLT,
            BinOp::Le => IntPredicate::SLE,
            BinOp::Gt => IntPredicate::SGT,
            _ => IntPredicate::SGE,
        };
        let (i64t, i8t) = (self.ctx.i64_type(), self.ctx.i8_type());
        // (a letter of a chars view: its byte, compared as it is)
        if let ExprKind::Index { base, index } = &other.kind
            && self.chars_view(base)
            && self.ty_of(index) == Ty::I64
        {
            let b = self.chars_byte(index)?;
            return Ok(Some(self.b.build_int_compare(pred, b, i64t.const_int(c as u64, false), "").s()?));
        }
        let fun = self.cur_fn.ok_or("internal compiler error: text comparison outside a function")?;
        let a = self.expr(other)?;
        let pa = self.basic(a).into_pointer_value();
        // -1, 0 or 1: the text against the letter
        let start = self.b.get_insert_block().unwrap();
        let byte_bb = self.ctx.append_basic_block(fun, "text_ch_byte");
        let done_bb = self.ctx.append_basic_block(fun, "text_ch_done");
        let len = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), pa, 3, "").s()?, "").s()?.into_int_value();
        let empty = self.b.build_int_compare(IntPredicate::EQ, len, i64t.const_zero(), "").s()?;
        self.b.build_conditional_branch(empty, done_bb, byte_bb).s()?;
        self.b.position_at_end(byte_bb);
        let one = self.ctx.i32_type().const_int(1, false);
        let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), pa, &[one], "").s()? };
        let b0 = self.b.build_load(i8t, data, "").s()?.into_int_value();
        let ch = i8t.const_int(c as u64, false);
        let lt = self.b.build_int_compare(IntPredicate::ULT, b0, ch, "").s()?;
        let gt = self.b.build_int_compare(IntPredicate::UGT, b0, ch, "").s()?;
        let longer = self.b.build_int_compare(IntPredicate::SGT, len, i64t.const_int(1, false), "").s()?;
        let after = self.b.build_or(gt, longer, "").s()?;
        let pos = self.b.build_select(after, i64t.const_int(1, false), i64t.const_zero(), "").s()?.into_int_value();
        let byte_r = self.b.build_select(lt, i64t.const_all_ones(), pos, "").s()?.into_int_value();
        self.b.build_unconditional_branch(done_bb).s()?;
        self.b.position_at_end(done_bb);
        let ph = self.b.build_phi(i64t, "text_ch").s()?;
        ph.add_incoming(&[(&i64t.const_all_ones(), start), (&byte_r, byte_bb)]);
        let r = self.b.build_int_compare(pred, ph.as_basic_value().into_int_value(), i64t.const_zero(), "").s()?;
        self.drop_tmp(a)?;
        Ok(Some(r))
    }

    fn text_eq_inline(&mut self, pa: PointerValue<'ctx>, pb: PointerValue<'ctx>) -> R<IntValue<'ctx>> {
        let (i64t, i8t) = (self.ctx.i64_type(), self.ctx.i8_type());
        let bool_t = self.ctx.bool_type();
        let fun = self.cur_fn.ok_or("internal compiler error: text comparison outside a function")?;
        let start = self.b.get_insert_block().unwrap();
        let lens_bb = self.ctx.append_basic_block(fun, "text_eq_len");
        let bytes_bb = self.ctx.append_basic_block(fun, "text_eq_byte");
        let more_bb = self.ctx.append_basic_block(fun, "text_eq_more");
        let call_bb = self.ctx.append_basic_block(fun, "text_eq_call");
        let done_bb = self.ctx.append_basic_block(fun, "text_eq_done");
        let same = self.b.build_int_compare(IntPredicate::EQ, pa, pb, "").s()?;
        self.b.build_conditional_branch(same, done_bb, lens_bb).s()?;
        self.b.position_at_end(lens_bb);
        let la = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), pa, 3, "").s()?, "").s()?.into_int_value();
        let lb = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), pb, 3, "").s()?, "").s()?.into_int_value();
        let same_len = self.b.build_int_compare(IntPredicate::EQ, la, lb, "").s()?;
        self.b.build_conditional_branch(same_len, bytes_bb, done_bb).s()?;
        self.b.position_at_end(bytes_bb);
        let one = self.ctx.i32_type().const_int(1, false);
        let da = unsafe { self.b.build_in_bounds_gep(self.val_ty(), pa, &[one], "").s()? };
        let db = unsafe { self.b.build_in_bounds_gep(self.val_ty(), pb, &[one], "").s()? };
        let ca = self.b.build_load(i8t, da, "").s()?.into_int_value();
        let cb = self.b.build_load(i8t, db, "").s()?.into_int_value();
        let same_first = self.b.build_int_compare(IntPredicate::EQ, ca, cb, "").s()?;
        self.b.build_conditional_branch(same_first, more_bb, done_bb).s()?;
        self.b.position_at_end(more_bb);
        let short = self.b.build_int_compare(IntPredicate::SLE, la, i64t.const_int(1, false), "").s()?;
        self.b.build_conditional_branch(short, done_bb, call_bb).s()?;
        self.b.position_at_end(call_bb);
        let r = self.call_rt("mim_str_eq", &[pa.into(), pb.into()])?.unwrap().into_int_value();
        let called = self.b.build_int_compare(IntPredicate::NE, r, i64t.const_zero(), "").s()?;
        let call_end = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(done_bb).s()?;
        self.b.position_at_end(done_bb);
        let ph = self.b.build_phi(bool_t, "text_eq").s()?;
        let (t, f) = (bool_t.const_int(1, false), bool_t.const_zero());
        ph.add_incoming(&[(&t, start), (&f, lens_bb), (&f, bytes_bb), (&t, more_bb), (&called, call_end)]);
        Ok(ph.as_basic_value().into_int_value())
    }

    /// `join(chars(t) ¨ (c => …), sep)` with a function giving text: one
    /// pass over t's bytes, each character (a shared one-letter string for
    /// ASCII) given to the function and its text appended at once; no list
    /// of characters made, none of results joined (text worked on character
    /// by character: 10 million of each in the held-out `caesar`). Anything
    /// else: `None`, the usual way.
    fn chars_map_join(&mut self, xs: &Expr, sep: &Expr) -> R<Option<V<'ctx>>> {
        let text = Ty::Arr(El::Char, 0);
        let ExprKind::Prim { prim: Prim::Each, args } = &xs.kind else { return Ok(None) };
        if args.len() != 2 || self.ty_of(sep) != text || self.ty_of(xs) != Ty::Arr(El::Str, 0) {
            return Ok(None);
        }
        let Some(fun) = self.cur_fn else { return Ok(None) };
        let ExprKind::Lambda { params, body } = &args[1].kind else { return Ok(None) };
        let ExprKind::Call { callee, args: cargs } = &args[0].kind else { return Ok(None) };
        let ExprKind::Path(cp) = &callee.kind else { return Ok(None) };
        if params.len() != 1 || cargs.len() != 1 || self.ty_of(&cargs[0]) != text {
            return Ok(None);
        }
        let Some(Resolved::Fn(cf)) = self.p.lookup(self.cur_mod, cp) else { return Ok(None) };
        let FnKind::Extern { decl, .. } = &self.p.fns[cf].kind else { return Ok(None) };
        if !(decl.intrinsic && decl.name == "chars" && self.p.mods[self.p.fns[cf].module].name == "prelude") {
            return Ok(None);
        }
        let caps = self.captures(params, body);
        let (f, pts, rt) = self.lambda_fn_with(&args[1], &caps)?;
        if pts.first() != Some(&text) || rt != text {
            return Ok(None);
        }
        let t = self.expr(&cargs[0])?;
        let t = self.boxed(t)?;
        let s = self.expr(sep)?;
        let s = self.boxed(s)?;
        let mut capv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        for (name, _) in &caps {
            let l = self.lookup(name).ok_or("internal compiler error: captured variable")?;
            let (slot, lt) = (l.slot, l.ty);
            capv.push(self.b.build_load(self.repr(lt), slot, name).s()?.into());
        }
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let decl = |cg: &Self, name: &str, ft: inkwell::types::FunctionType<'ctx>| cg.module.get_function(name).unwrap_or_else(|| cg.module.add_function(name, ft, Some(Linkage::External)));
        let at = decl(self, "mim_char_at_byte", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into()], false));
        let add = decl(self, "mim_text_join_add", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), self.ptr.into(), i32t.into()], false));
        let mk = decl(self, "mim_str", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false));
        let tp = self.basic(t).into_pointer_value();
        let n = self.b.build_load(i64t, self.b.build_struct_gep(self.val_ty(), tp, 3, "").s()?, "len").s()?.into_int_value();
        let empty = self.global_cstr("");
        let acc0 = self.b.build_call(mk, &[empty.into(), i64t.const_zero().into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let next = self.entry_alloca_ty(i64t.into(), "next_char")?;
        // (a pure function: the texts it gives the ASCII characters, asked
        // once each; 10 million calls in `caesar` become a few dozen)
        let table = if self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]) {
            let tt = self.ptr.array_type(128);
            let tab = self.entry_alloca_ty(tt.into(), "char_texts")?;
            self.b.build_store(tab, tt.const_zero()).s()?;
            Some(tab)
        } else {
            None
        };
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "chars_join");
        let body_bb = self.ctx.append_basic_block(fun, "chars_join_step");
        let done = self.ctx.append_basic_block(fun, "chars_join_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let accp = self.b.build_phi(self.ptr, "acc").s()?;
        let i = ip.as_basic_value().into_int_value();
        let acc = accp.as_basic_value().into_pointer_value();
        let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
        self.b.build_conditional_branch(more, body_bb, done).s()?;
        self.b.position_at_end(body_bb);
        let first = self.b.build_int_compare(IntPredicate::EQ, i, i64t.const_zero(), "").s()?;
        let first = self.b.build_int_z_extend(first, i32t, "").s()?;
        let (acc1, latch) = match table {
            // a pure function: its text for each ASCII character asked once,
            // kept in the table; others (and any character, else) as below
            Some(tab) => {
                let data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), tp, &[i32t.const_int(1, false)], "data").s()? };
                let bp = unsafe { self.b.build_in_bounds_gep(self.ctx.i8_type(), data, &[i], "").s()? };
                let byte = self.b.build_load(self.ctx.i8_type(), bp, "byte").s()?.into_int_value();
                let ascii = self.b.build_int_compare(IntPredicate::SGE, byte, self.ctx.i8_type().const_zero(), "").s()?;
                let ascii_bb = self.ctx.append_basic_block(fun, "chars_join_ascii");
                let ask_bb = self.ctx.append_basic_block(fun, "chars_join_ask");
                let have_bb = self.ctx.append_basic_block(fun, "chars_join_have");
                let other_bb = self.ctx.append_basic_block(fun, "chars_join_other");
                let join_bb = self.ctx.append_basic_block(fun, "chars_join_next");
                self.b.build_conditional_branch(ascii, ascii_bb, other_bb).s()?;
                self.b.position_at_end(ascii_bb);
                let k = self.b.build_int_z_extend(byte, i64t, "").s()?;
                let ep = unsafe { self.b.build_in_bounds_gep(self.ptr, tab, &[k], "").s()? };
                let known = self.b.build_load(self.ptr, ep, "known").s()?.into_pointer_value();
                let is_known = self.b.build_is_not_null(known, "").s()?;
                self.b.build_conditional_branch(is_known, have_bb, ask_bb).s()?;
                self.b.position_at_end(ask_bb);
                let c = self.b.build_call(at, &[tp.into(), i.into(), next.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                let mut fargs: Vec<BasicMetadataValueEnum<'ctx>> = vec![c.into()];
                fargs.extend(capv.iter().copied());
                let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: a character's function gave nothing")?.into_pointer_value();
                self.release(c)?;
                self.b.build_store(ep, r).s()?;
                let ask_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(have_bb).s()?;
                self.b.position_at_end(have_bb);
                let piece = self.b.build_phi(self.ptr, "piece").s()?;
                piece.add_incoming(&[(&known, ascii_bb), (&r, ask_end)]);
                // (this piece, then the run of ASCII characters after it
                // whose texts the table holds, in one call)
                let run = decl(self, "mim_text_join_run", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), self.ptr.into(), i64t.into(), self.ptr.into(), self.ptr.into(), i32t.into(), self.ptr.into()], false));
                let a1 = self.b.build_call(run, &[acc.into(), piece.as_basic_value().into(), tp.into(), i.into(), tab.into(), self.basic(s).into(), first.into(), next.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                let i_ascii = self.b.build_load(i64t, next, "after_run").s()?.into_int_value();
                let have_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(join_bb).s()?;
                self.b.position_at_end(other_bb);
                let (a2, i2) = self.chars_join_call(at, add, f, &capv, tp, i, next, acc, self.basic(s).into_pointer_value(), first)?;
                let other_end = self.b.get_insert_block().unwrap();
                self.b.build_unconditional_branch(join_bb).s()?;
                self.b.position_at_end(join_bb);
                let ap = self.b.build_phi(self.ptr, "acc").s()?;
                ap.add_incoming(&[(&a1, have_end), (&a2, other_end)]);
                let inp = self.b.build_phi(i64t, "i").s()?;
                inp.add_incoming(&[(&i_ascii, have_end), (&i2, other_end)]);
                let i1 = inp.as_basic_value().into_int_value();
                (ap.as_basic_value().into_pointer_value(), (i1, self.b.get_insert_block().unwrap()))
            }
            None => {
                let (a1, i1) = self.chars_join_call(at, add, f, &capv, tp, i, next, acc, self.basic(s).into_pointer_value(), first)?;
                (a1, (i1, self.b.get_insert_block().unwrap()))
            }
        };
        let (i1, latch) = latch;
        self.b.build_unconditional_branch(head).s()?;
        ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        accp.add_incoming(&[(&acc0, pre), (&acc1, latch)]);
        self.b.position_at_end(done);
        if let Some(tab) = table {
            let rel = decl(self, "mim_release_all_of", self.ctx.void_type().fn_type(&[self.ptr.into(), i64t.into()], false));
            self.b.build_call(rel, &[tab.into(), i64t.const_int(128, false).into()], "").s()?;
        }
        self.drop_tmp(t)?;
        self.drop_tmp(s)?;
        Ok(Some(V::P(acc, true)))
    }

    /// `join(⍳ n ¨ (k => …), sep)` with a function from an integer to text:
    /// a loop over 0 … n-1, each text appended to the result as it is made
    /// and released, instead of a list of n texts joined after.
    /// Whether `join(xs, sep)` has the shape iota_map_join compiles: ⍳ of an
    /// integer mapped by a one-argument lambda from an integer to text.
    fn iota_join_shape(&self, xs: &Expr, sep: &Expr) -> bool {
        let text = Ty::Arr(El::Char, 0);
        let ExprKind::Prim { prim: Prim::Each, args } = &xs.kind else { return false };
        args.len() == 2
            && self.cur_fn.is_some()
            && self.ty_of(sep) == text
            && self.ty_of(xs) == Ty::Arr(El::Str, 0)
            && matches!(&args[0].kind, ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1 && self.ty_of(&ia[0]) == Ty::I64)
            && matches!(&args[1].kind, ExprKind::Lambda { params, .. } if params.len() == 1)
            && self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1]))).is_some_and(|(pts, rt)| pts.first() == Some(&Ty::I64) && *rt == text)
    }

    /// A body of `join(⍳ n ¨ (k => body), sep)` worked out in the loop
    /// itself, as the pieces it appends: `char_of(code)` (its code), a
    /// text of a list the function holds (`letters[i]`), a literal, or
    /// several of these added (`cons[a] + vowels[b]`, `words[i] + " "`),
    /// where each code or index is plain arithmetic, reads and calls
    /// (nothing that could return from or capture in the function it is
    /// put in).
    fn letter_body<'e>(&self, param: &str, body: &'e Expr) -> Option<Vec<LetterBody<'e>>> {
        let mut n = 0;
        let r = self.letter_pieces(param, body, &mut n)?;
        (n <= 16).then_some(r)
    }

    fn letter_pieces<'e>(&self, param: &str, body: &'e Expr, n: &mut usize) -> Option<Vec<LetterBody<'e>>> {
        let text = Ty::Arr(El::Char, 0);
        let plain = |x: &Expr| {
            let mut ok = true;
            x.walk(&mut |y| {
                ok &= matches!(
                    y.kind,
                    ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Path(_) | ExprKind::Call { .. } | ExprKind::Index { .. } | ExprKind::Unary { .. } | ExprKind::Binary { .. } | ExprKind::Field { .. } | ExprKind::Prim { .. }
                )
            });
            ok
        };
        if self.ty_of(body) != text {
            return None;
        }
        *n += 1;
        // (a block of its value alone)
        let tail = |e: &'e Expr| -> Option<&'e Expr> {
            match &e.kind {
                ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref(),
                _ => Some(e),
            }
        };
        match &body.kind {
            ExprKind::Binary { op: BinOp::Add, lhs, rhs } => {
                let mut a = self.letter_pieces(param, lhs, n)?;
                a.extend(self.letter_pieces(param, rhs, n)?);
                Some(a)
            }
            ExprKind::Str(_) => Some(vec![LetterBody::Text(body)]),
            ExprKind::Block(b) if b.stmts.is_empty() => self.letter_pieces(param, b.tail.as_deref()?, n),
            ExprKind::If { cond, then, els: Some(els) } if then.stmts.is_empty() && self.ty_of(cond) == Ty::Bool && plain(cond) => {
                let a = self.letter_pieces(param, then.tail.as_deref()?, n)?;
                let b = self.letter_pieces(param, tail(els)?, n)?;
                Some(vec![LetterBody::If(cond, a, b)])
            }
            ExprKind::Interp(parts) => {
                let mut out = Vec::new();
                for p in parts {
                    *n += 1;
                    match p {
                        InterpPart::Text(t) => out.push(LetterBody::Lit(t)),
                        InterpPart::Expr(x) if self.ty_of(x) == text => out.extend(self.letter_pieces(param, x, n)?),
                        InterpPart::Expr(x) if self.ty_of(x) == Ty::I64 && plain(x) => out.push(LetterBody::Num(x)),
                        InterpPart::Expr(x) if matches!(self.ty_of(x), Ty::F64 | Ty::Bool) && plain(x) => out.push(LetterBody::Fmt(x)),
                        _ => return None,
                    }
                }
                (!out.is_empty()).then_some(out)
            }
            _ => {
                if let Some(c) = self.char_of_arg(body) {
                    return plain(c).then(|| vec![LetterBody::Code(c)]);
                }
                let _ = param;
                plain(body).then(|| vec![LetterBody::Text(body)])
            }
        }
    }

    /// The pieces of a join's body (letter_body) appended to `acc`, the
    /// first after the separator unless `first`: the text it gives.
    #[allow(clippy::too_many_arguments)]
    fn join_pieces(&mut self, pieces: &[LetterBody<'_>], mut acc: PointerValue<'ctx>, first: IntValue<'ctx>, s: V<'ctx>, add: FunctionValue<'ctx>, add_char: FunctionValue<'ctx>, add_int: FunctionValue<'ctx>) -> R<PointerValue<'ctx>> {
        let i32t = self.ctx.i32_type();
        for (k, piece) in pieces.iter().enumerate() {
            let fst = if k == 0 { first } else { i32t.const_int(1, false) };
            let call = |cg: &Self, f: FunctionValue<'ctx>, x: BasicMetadataValueEnum<'ctx>| -> R<PointerValue<'ctx>> {
                Ok(cg.b.build_call(f, &[acc.into(), x, cg.basic(s).into(), fst.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value())
            };
            acc = match piece {
                LetterBody::Code(c) => {
                    let c = self.expr(c)?;
                    let c = self.to_i64(c)?;
                    call(self, add_char, c.into())?
                }
                LetterBody::Num(x) => {
                    let v = self.expr(x)?;
                    let v = self.to_i64(v)?;
                    call(self, add_int, v.into())?
                }
                LetterBody::Lit(t) => {
                    let p = self.lit_text(t);
                    call(self, add, p.into())?
                }
                // a call of a function giving a text: its `.join` version
                // where it has one, appending its pieces itself
                LetterBody::Text(t) if matches!(t.kind, ExprKind::Call { .. }) => {
                    self.join_site = Some((id(*t), acc, self.basic(s).into_pointer_value(), fst));
                    self.join_done = false;
                    let v = self.expr(t);
                    self.join_site = None;
                    let v = v?;
                    if std::mem::take(&mut self.join_done) {
                        self.basic(v).into_pointer_value()
                    } else {
                        let v = self.boxed(v)?;
                        let r = call(self, add, self.basic(v).into())?;
                        self.drop_tmp(v)?;
                        r
                    }
                }
                LetterBody::Text(t) => {
                    let v = self.expr(t)?;
                    let v = self.boxed(v)?;
                    let r = call(self, add, self.basic(v).into())?;
                    self.drop_tmp(v)?;
                    r
                }
                LetterBody::Fmt(x) => {
                    let v = self.expr(x)?;
                    let v = self.boxed(v)?;
                    let t = self.call_rt_ptr("mim_format", &[self.basic(v).into()])?;
                    self.drop_tmp(v)?;
                    let r = call(self, add, self.basic(t).into())?;
                    self.drop_tmp(t)?;
                    r
                }
                LetterBody::If(cond, a, b) => {
                    let c = self.expr(cond)?;
                    let bit = self.truth(c)?;
                    let fun = self.cur_fn.ok_or("internal compiler error: no function")?;
                    let (tb, eb, done) = (self.ctx.append_basic_block(fun, "piece_then"), self.ctx.append_basic_block(fun, "piece_else"), self.ctx.append_basic_block(fun, "piece_done"));
                    self.b.build_conditional_branch(bit, tb, eb).s()?;
                    self.b.position_at_end(tb);
                    let x = self.join_pieces(a, acc, fst, s, add, add_char, add_int)?;
                    let xb = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(eb);
                    let y = self.join_pieces(b, acc, fst, s, add, add_char, add_int)?;
                    let yb = self.b.get_insert_block().unwrap();
                    self.b.build_unconditional_branch(done).s()?;
                    self.b.position_at_end(done);
                    let phi = self.b.build_phi(self.ptr, "acc").s()?;
                    phi.add_incoming(&[(&x, xb), (&y, yb)]);
                    phi.as_basic_value().into_pointer_value()
                }
            };
        }
        Ok(acc)
    }

    /// `share`: a pure function of the program's own, maybe costly enough
    /// per piece to share out: the loop is timed from element 16, checked
    /// at elements 32, 64, …,
    /// and once the pieces left would take long enough at the pace so far
    /// (mim_join_share), they are made on the thread pool and appended in
    /// order (mim_text_join_rest).
    fn iota_map_join(&mut self, xs: &Expr, sep: &Expr, share: bool) -> R<Option<V<'ctx>>> {
        let text = Ty::Arr(El::Char, 0);
        let ExprKind::Prim { prim: Prim::Each, args } = &xs.kind else { return Ok(None) };
        if args.len() != 2 || self.ty_of(sep) != text || self.ty_of(xs) != Ty::Arr(El::Str, 0) {
            return Ok(None);
        }
        let ExprKind::Prim { prim: Prim::Iota, args: ia } = &args[0].kind else { return Ok(None) };
        if ia.len() != 1 || self.ty_of(&ia[0]) != Ty::I64 {
            return Ok(None);
        }
        let Some(fun) = self.cur_fn else { return Ok(None) };
        let ExprKind::Lambda { params, body } = &args[1].kind else { return Ok(None) };
        if params.len() != 1 {
            return Ok(None);
        }
        let Some((pts, rt)) = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1])).cloned()) else { return Ok(None) };
        if pts.first() != Some(&Ty::I64) || rt != text {
            return Ok(None);
        }
        // a letter at a time (`j => char_of(…)`, `k => letters[…]`): the
        // body worked out in the loop itself, a code's character written as
        // its byte and a list's text appended as it is lent, with no call,
        // one-letter text or count of it per element
        let inline = self.letter_body(&params[0], body);
        let caps = self.captures(params, body);
        let f = if inline.is_some() { None } else { Some(self.lambda_fn_with(&args[1], &caps)?.0) };
        let nv = self.expr(&ia[0])?;
        let n = self.to_i64(nv)?;
        // (as ⍳ itself: a negative count stops the program)
        let neg = self.b.build_int_compare(IntPredicate::SLT, n, self.ctx.i64_type().const_zero(), "").s()?;
        let bad_bb = self.ctx.append_basic_block(fun, "iota_join_negative");
        let ok_bb = self.ctx.append_basic_block(fun, "iota_join_count");
        self.b.build_conditional_branch(neg, bad_bb, ok_bb).s()?;
        self.b.position_at_end(bad_bb);
        let m = self.global_cstr("⍳ (iota) of a negative number");
        self.call_rt("mim_panic", &[m.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok_bb);
        let s = self.expr(sep)?;
        let s = self.boxed(s)?;
        let mut capv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        if f.is_some() {
            for (name, _) in &caps {
                let l = self.lookup(name).ok_or("internal compiler error: captured variable")?;
                let (slot, lt) = (l.slot, l.ty);
                capv.push(self.b.build_load(self.repr(lt), slot, name).s()?.into());
            }
        }
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let decl = |cg: &Self, name: &str, ft: inkwell::types::FunctionType<'ctx>| cg.module.get_function(name).unwrap_or_else(|| cg.module.add_function(name, ft, Some(Linkage::External)));
        let add = decl(self, "mim_text_join_add", self.ptr.fn_type(&[self.ptr.into(), self.ptr.into(), self.ptr.into(), i32t.into()], false));
        let add_char = decl(self, "mim_text_join_char", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into(), i32t.into()], false));
        let add_int = decl(self, "mim_text_join_i64", self.ptr.fn_type(&[self.ptr.into(), i64t.into(), self.ptr.into(), i32t.into()], false));
        let mk = decl(self, "mim_str", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false));
        let empty = self.global_cstr("");
        let acc0 = self.b.build_call(mk, &[empty.into(), i64t.const_zero().into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        // (the inline body's parameter)
        let kslot = if inline.is_some() { Some(self.entry_alloca(Ty::I64, &params[0])?) } else { None };
        // (shared out: the loop runs in stretches, to element 16, then 32,
        // 64, … up to n, its only test per element the stretch's end; at
        // each end mim_join_share reads the clock (at 16, where the timing
        // starts) and says whether the rest goes to the pool. A short join
        // reads no clock and makes nothing more.)
        let shared = if share { Some(self.entry_alloca(Ty::I64, "join_clock")?) } else { None };
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "iota_join");
        let body_bb = self.ctx.append_basic_block(fun, "iota_join_step");
        let done = self.ctx.append_basic_block(fun, "iota_join_done");
        let lim0 = if shared.is_some() {
            let sixteen = i64t.const_int(16, false);
            let lt = self.b.build_int_compare(IntPredicate::SLT, n, sixteen, "").s()?;
            Some(self.b.build_select(lt, n, sixteen, "").s()?.into_int_value())
        } else {
            None
        };
        // (shared out: an outer loop over the stretches, its end fixed for
        // the inner loop over the pieces, so the inner one is the plain loop)
        let outer = if shared.is_some() {
            let o = self.ctx.append_basic_block(fun, "iota_join_stretches");
            self.b.build_unconditional_branch(o).s()?;
            self.b.position_at_end(o);
            let io = self.b.build_phi(i64t, "from").s()?;
            let acco = self.b.build_phi(self.ptr, "acc_from").s()?;
            let limp = self.b.build_phi(i64t, "stretch_end").s()?;
            self.b.build_unconditional_branch(head).s()?;
            Some((o, io, acco, limp))
        } else {
            self.b.build_unconditional_branch(head).s()?;
            None
        };
        let limp = outer.map(|o| o.3);
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let accp = self.b.build_phi(self.ptr, "acc").s()?;
        let i = ip.as_basic_value().into_int_value();
        let acc = accp.as_basic_value().into_pointer_value();
        let end = limp.map(|l| l.as_basic_value().into_int_value()).unwrap_or(n);
        let more = self.b.build_int_compare(IntPredicate::SLT, i, end, "").s()?;
        // the blocks that reach `done`, with the text each gives
        let mut exits: Vec<(PointerValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        // the stretch's end: (the block going on, the next end)
        let mut cont: Option<(inkwell::basic_block::BasicBlock<'ctx>, IntValue<'ctx>)> = None;
        if let Some(t0) = shared {
            let (seg_bb, ask_bb, rest_bb, on_bb) = (
                self.ctx.append_basic_block(fun, "iota_join_stretch"),
                self.ctx.append_basic_block(fun, "iota_join_ask"),
                self.ctx.append_basic_block(fun, "iota_join_rest"),
                self.ctx.append_basic_block(fun, "iota_join_on"),
            );
            self.b.build_conditional_branch(more, body_bb, seg_bb).s()?;
            self.b.position_at_end(seg_bb);
            let fin = self.b.build_int_compare(IntPredicate::SGE, i, n, "").s()?;
            self.b.build_conditional_branch(fin, done, ask_bb).s()?;
            exits.push((acc, seg_bb));
            self.b.position_at_end(ask_bb);
            let go = self.call_rt("mim_join_share", &[t0.into(), i.into(), n.into()])?.ok_or("internal compiler error: no answer")?.into_int_value();
            let go = self.b.build_int_compare(IntPredicate::NE, go, go.get_type().const_zero(), "").s()?;
            self.b.build_conditional_branch(go, rest_bb, on_bb).s()?;
            self.b.position_at_end(rest_bb);
            // (the function as a value, for the pool's calls: made only here)
            let fv = self.closure_value(&args[1])?;
            let fv = self.boxed(fv)?;
            let r = self.call_rt("mim_text_join_rest", &[acc.into(), self.basic(fv).into(), self.basic(s).into(), i.into(), n.into()])?.ok_or("internal compiler error: no text")?.into_pointer_value();
            self.drop_tmp(fv)?;
            exits.push((r, self.b.get_insert_block().unwrap()));
            self.b.build_unconditional_branch(done).s()?;
            self.b.position_at_end(on_bb);
            let twice = self.b.build_int_add(i, i, "").s()?;
            let lt = self.b.build_int_compare(IntPredicate::SLT, twice, n, "").s()?;
            let lim1 = self.b.build_select(lt, twice, n, "").s()?.into_int_value();
            self.b.build_unconditional_branch(outer.map(|o| o.0).unwrap_or(head)).s()?;
            cont = Some((on_bb, lim1));
        } else {
            self.b.build_conditional_branch(more, body_bb, done).s()?;
            exits.push((acc, head));
        }
        self.b.position_at_end(body_bb);
        let first = self.b.build_int_compare(IntPredicate::EQ, i, i64t.const_zero(), "").s()?;
        let first = self.b.build_int_z_extend(first, i32t, "").s()?;
        let a1 = if let (Some(lb), Some(kslot)) = (&inline, kslot) {
            self.b.build_store(kslot, i).s()?;
            self.scopes.push(vec![Local { name: params[0].clone(), slot: kslot, ty: Ty::I64, owned: false, mutable: false, moves: false, range: None }]);
            let r = self.join_pieces(lb, acc, first, s, add, add_char, add_int);
            self.scopes.pop();
            r?
        } else {
            let f = f.ok_or("internal compiler error: no join function")?;
            let mut fargs: Vec<BasicMetadataValueEnum<'ctx>> = vec![i.into()];
            fargs.extend(capv.iter().copied());
            let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: the function gave nothing")?.into_pointer_value();
            let a1 = self.b.build_call(add, &[acc.into(), r.into(), self.basic(s).into(), first.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
            self.release(r)?;
            a1
        };
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(head).s()?;
        match (outer, lim0, cont) {
            (Some((o, io, acco, limp)), Some(lim0), Some((on_bb, lim1))) => {
                ip.add_incoming(&[(&io.as_basic_value(), o), (&i1, latch)]);
                accp.add_incoming(&[(&acco.as_basic_value(), o), (&a1, latch)]);
                io.add_incoming(&[(&i64t.const_zero(), pre), (&i, on_bb)]);
                acco.add_incoming(&[(&acc0, pre), (&acc, on_bb)]);
                limp.add_incoming(&[(&lim0, pre), (&lim1, on_bb)]);
            }
            _ => {
                ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
                accp.add_incoming(&[(&acc0, pre), (&a1, latch)]);
            }
        }
        self.b.position_at_end(done);
        let acc = if exits.len() == 1 {
            exits[0].0
        } else {
            let phi = self.b.build_phi(self.ptr, "joined").s()?;
            for (v, bb) in &exits {
                phi.add_incoming(&[(v, *bb)]);
            }
            phi.as_basic_value().into_pointer_value()
        };
        self.drop_tmp(s)?;
        Ok(Some(V::P(acc, true)))
    }

    /// `flatten(⍳ n ¨ (k => …))` with the prelude's `flatten` and a
    /// function from an integer to a list of numbers: a loop over 0 … n-1,
    /// each list appended to the result as it is made and released, where
    /// the runtime's map made a list of n lists and `flatten` copied them
    /// out again (`rle`'s pairs, a million runs: 16× C). A function that
    /// may be a lot of work per element (mimic_ir::heavy_body: chacha20's
    /// blocks, ten double rounds each) keeps the parallel map.
    /// Anything else: `None`, the usual way, with nothing emitted.
    fn flatten_iota_map(&mut self, xs: &Expr) -> R<Option<V<'ctx>>> {
        let ExprKind::Prim { prim: Prim::Each, args } = &xs.kind else { return Ok(None) };
        if args.len() != 2 {
            return Ok(None);
        }
        let ExprKind::Prim { prim: Prim::Iota, args: ia } = &args[0].kind else { return Ok(None) };
        if ia.len() != 1 || self.ty_of(&ia[0]) != Ty::I64 {
            return Ok(None);
        }
        let Some(fun) = self.cur_fn else { return Ok(None) };
        let ExprKind::Lambda { params, body } = &args[1].kind else { return Ok(None) };
        if params.len() != 1 {
            return Ok(None);
        }
        let Some((pts, rt)) = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1])).cloned()) else { return Ok(None) };
        // (the runtime's MIM_I64, MIM_F64 and MIM_BOXED, for lists of
        // texts, records and lists, their references appended; a short list
        // of i64 of a length known when compiling, `[a, b]`, comes back as
        // its numbers)
        let (dt, short): (u64, Option<u32>) = match rt {
            Ty::Arr(El::I64, 0) => (0, None),
            Ty::Arr(El::F64, 0) => (1, None),
            // (of bytes: the code generator's, pieces of bytes appended)
            Ty::Arr(El::U8, 0) => (crate::fuse::dtype_of(El::U8) as u64, None),
            Ty::Arr(El::Str | El::Obj(_) | El::Rows(_), 0) => (4, None),
            _ => match fixed(rt) {
                Some((El::I64, k)) => (0, Some(k)),
                _ => return Ok(None),
            },
        };
        let in_regs = matches!(self.repr(rt), BasicTypeEnum::ArrayType(_));
        if pts.first() != Some(&Ty::I64) || in_regs != short.is_some() {
            return Ok(None);
        }
        if mimic_ir::heavy_body(self.p, self.cur_mod, body) {
            return Ok(None);
        }
        let caps = self.captures(params, body);
        let (f, _, _) = self.lambda_fn_with(&args[1], &caps)?;
        let nv = self.expr(&ia[0])?;
        let n = self.to_i64(nv)?;
        // (as ⍳ itself: a negative count stops the program)
        let (i64t, i32t) = (self.ctx.i64_type(), self.ctx.i32_type());
        let neg = self.b.build_int_compare(IntPredicate::SLT, n, i64t.const_zero(), "").s()?;
        let bad_bb = self.ctx.append_basic_block(fun, "iota_flat_negative");
        let ok_bb = self.ctx.append_basic_block(fun, "iota_flat_count");
        self.b.build_conditional_branch(neg, bad_bb, ok_bb).s()?;
        self.b.position_at_end(bad_bb);
        let m = self.global_cstr("⍳ (iota) of a negative number");
        self.call_rt("mim_panic", &[m.into()])?;
        self.b.build_unreachable().s()?;
        self.b.position_at_end(ok_bb);
        let mut capv: Vec<BasicMetadataValueEnum<'ctx>> = Vec::new();
        for (name, _) in &caps {
            let l = self.lookup(name).ok_or("internal compiler error: captured variable")?;
            let (slot, lt) = (l.slot, l.ty);
            capv.push(self.b.build_load(self.repr(lt), slot, name).s()?.into());
        }
        let decl = |cg: &Self, name: &str, ft: inkwell::types::FunctionType<'ctx>| cg.module.get_function(name).unwrap_or_else(|| cg.module.add_function(name, ft, Some(Linkage::External)));
        let mk = decl(self, "mim_alloc_vec", self.ptr.fn_type(&[i32t.into(), i64t.into()], false));
        let add = decl(self, if dt == 4 { "mim_take_concat" } else { "mim_std_concat_own" }, self.ptr.fn_type(&[self.ptr.into(), self.ptr.into()], false));
        // pieces of k numbers each: the whole list made at once, n × k
        // long, each piece's numbers stored at their place (no list grown
        // piece by piece)
        let total = match short {
            Some(k) => {
                let big = self.b.build_int_compare(IntPredicate::SGT, n, i64t.const_int((i64::MAX / k as i64) as u64, false), "").s()?;
                self.panic_if(big, "flatten: too many elements")?;
                self.b.build_int_mul(n, i64t.const_int(k as u64, false), "").s()?
            }
            None => i64t.const_zero(),
        };
        let acc0 = self.b.build_call(mk, &[i32t.const_int(dt, false).into(), total.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let acc_data = unsafe { self.b.build_in_bounds_gep(self.val_ty(), acc0, &[i32t.const_int(1, false)], "data").s()? };
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "iota_flat");
        let body_bb = self.ctx.append_basic_block(fun, "iota_flat_step");
        let done = self.ctx.append_basic_block(fun, "iota_flat_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let accp = self.b.build_phi(self.ptr, "acc").s()?;
        let i = ip.as_basic_value().into_int_value();
        let acc = accp.as_basic_value().into_pointer_value();
        let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
        self.b.build_conditional_branch(more, body_bb, done).s()?;
        self.b.position_at_end(body_bb);
        let mut fargs: Vec<BasicMetadataValueEnum<'ctx>> = vec![i.into()];
        fargs.extend(capv.iter().copied());
        let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: the function gave nothing")?;
        let a1 = match short {
            Some(k) => {
                let r = r.into_array_value();
                let at = self.b.build_int_mul(i, i64t.const_int(k as u64, false), "").s()?;
                for j in 0..k {
                    let x = self.b.build_extract_value(r, j, "").s()?;
                    let ix = self.b.build_int_add(at, i64t.const_int(j as u64, false), "").s()?;
                    let ep = unsafe { self.b.build_in_bounds_gep(i64t, acc_data, &[ix], "").s()? };
                    let st = self.b.build_store(ep, x).s()?;
                    self.tbaa(st, "elem")?;
                }
                acc
            }
            None => {
                let r = r.into_pointer_value();
                let a1 = self.b.build_call(add, &[acc.into(), r.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
                self.release(r)?;
                a1
            }
        };
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_unconditional_branch(head).s()?;
        ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        accp.add_incoming(&[(&acc0, pre), (&a1, latch)]);
        self.b.position_at_end(done);
        Ok(Some(V::P(acc, true)))
    }

    /// `⍳ k ¨ (b => +/ (xs == b))` (or `b == xs`), `xs` a variable's list
    /// of integers: how many times each of 0 … k - 1 is in it, counted in
    /// one pass over it (mim_count_values) where the map made k passes.
    /// Anything else: `None`, nothing emitted.
    pub(crate) fn count_each(&mut self, e: &Expr) -> R<Option<V<'ctx>>> {
        let Some((k, xs)) = self.count_each_of(e) else { return Ok(None) };
        let kv = self.expr(k)?;
        let k = self.to_i64(kv)?;
        let x = self.expr(xs)?;
        let x = self.boxed(x)?;
        let i64t = self.ctx.i64_type();
        let f = self.module.get_function("mim_count_values").unwrap_or_else(|| self.module.add_function("mim_count_values", self.ptr.fn_type(&[self.ptr.into(), i64t.into()], false), Some(Linkage::External)));
        let r = self.b.build_call(f, &[self.basic(x).into(), k.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        self.drop_tmp(x)?;
        Ok(Some(V::P(r, true)))
    }

    /// count_each's shape: its `k` and `xs`.
    fn count_each_of<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, &'e Expr)> {
        let ExprKind::Prim { prim: Prim::Each, args } = &e.kind else { return None };
        if args.len() != 2 || !matches!(self.ty_of(e), Ty::Arr(El::I64, _)) {
            return None;
        }
        let ExprKind::Prim { prim: Prim::Iota, args: ia } = &args[0].kind else { return None };
        let ExprKind::Lambda { params, body } = &args[1].kind else { return None };
        if ia.len() != 1 || self.ty_of(&ia[0]) != Ty::I64 || params.len() != 1 {
            return None;
        }
        let ExprKind::Prim { prim: Prim::Sum, args: sa } = &body.kind else { return None };
        let Some(ExprKind::Binary { op: BinOp::Eq, lhs, rhs }) = sa.first().map(|x| &x.kind) else { return None };
        let is_b = |x: &Expr| matches!(&x.kind, ExprKind::Path(p) if p.len() == 1 && p[0] == params[0]);
        let xs: &Expr = if is_b(rhs) {
            lhs
        } else if is_b(lhs) {
            rhs
        } else {
            return None;
        };
        let ExprKind::Path(xp) = &xs.kind else { return None };
        (sa.len() == 1 && xp.len() == 1 && xp[0] != params[0] && self.lookup(&xp[0]).is_some() && matches!(self.ty_of(xs), Ty::Arr(El::I64 | El::U8 | El::I32, _))).then_some((&ia[0], xs))
    }

    /// `all(xs ¨ f)` / `any(xs ¨ f)`, `xs` a list of lists of numbers and
    /// `f` a pure test of one: a loop stopping at the first row that
    /// decides, as C's `for … if (!ok(row)) return 0` does, with no list of
    /// truth values. `xs` written (or sunk, see sink_candidate) as
    /// `⍳ n ¨ (k => …row…)`: each row made, tested and released in turn,
    /// no list of rows either (sudokucheck's columns and boxes: one box
    /// made of nine when the first is wrong). `f` pure, so not running it
    /// on the rows after changes nothing but the time (and a row's own
    /// failure, as a lazy `let`'s). Anything else: `None`, nothing emitted.
    fn rows_all_any(&mut self, all: bool, arg: &Expr) -> R<Option<V<'ctx>>> {
        let ExprKind::Prim { prim: Prim::Each, args } = &arg.kind else { return Ok(None) };
        if args.len() != 2 || !matches!(self.ty_of(arg), Ty::Arr(El::Bool, _)) || !self.rows_in(self.ty_of(&args[0])) {
            return Ok(None);
        }
        let Some(fun) = self.cur_fn else { return Ok(None) };
        if !self.purity.operand_is_pure(self.p, self.cur_mod, self.cur_fid, &args[1]) {
            return Ok(None);
        }
        let Ty::Arr(El::Rows(rid), _) = self.ty_of(&args[0]) else { return Ok(None) };
        let row_t = types::rows_of(rid);
        // rows of a stated length (`⍳ 9 ¨ …`) made one at a time too, and a
        // list of rows held released inline: not on x86, where gridcheck
        // measured 3-13% slower on Zen 3 (the rows stored just before the
        // test's wide loads read them); arm64 7-17% faster
        let sized_ok = !self.is_x86();
        // (each row lent to the test alone, which is pure and gives a truth
        // value: made in a stack block, not on the heap)
        let on_stack = self.stack_budget_bytes() > 0 && !self.cur_fid.is_none_or(|f| mimic_ir::Hints::in_cycle(self, f));
        // the test: its function, what it captures, and an i32 0 when it is
        // the native kind (a fresh native stack)
        let (test, tcaps, native): (FunctionValue<'ctx>, Vec<(String, Ty)>, bool) = match &args[1].kind {
            ExprKind::Lambda { params, body } if params.len() == 1 => {
                let Some((pts, rt)) = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&args[1])).cloned()) else { return Ok(None) };
                if pts.first() != Some(&row_t) || rt != Ty::Bool {
                    return Ok(None);
                }
                let caps = self.captures(params, body);
                let (f, _, _) = self.lambda_fn_with(&args[1], &caps)?;
                (f, caps, false)
            }
            ExprKind::Path(path) => {
                let Ok(tfid) = self.resolve_fn(path) else { return Ok(None) };
                if !matches!(self.p.fns[tfid].kind, FnKind::User(_)) {
                    return Ok(None);
                }
                let Some(k) = self.cur_spec.as_ref().and_then(|s| s.calls.get(&id(arg)).cloned()) else { return Ok(None) };
                let spec = self.spec(&k)?;
                if spec.params.len() != 1 || spec.params[0] != row_t || spec.ret != Ty::Bool {
                    return Ok(None);
                }
                let kind = if self.plan.entered.contains(&tfid) { Kind::Native } else { Kind::Plain };
                (self.request(&k, kind)?, Vec::new(), kind == Kind::Native)
            }
            _ => return Ok(None),
        };
        // where the rows come from: `⍳ n ¨ (k => row)` (written there or
        // in a sunk `let`), or a list held
        let sunk = match &args[0].kind {
            ExprKind::Path(p) if p.len() == 1 => self.sunk.iter().rposition(|(n, _)| *n == p[0]),
            _ => None,
        };
        // SAFETY: sunk expressions point into the Program's AST, which outlives codegen
        let src: &Expr = match sunk {
            Some(k) => unsafe { &*self.sunk[k].1 },
            None => &args[0],
        };
        let maker = match &src.kind {
            ExprKind::Prim { prim: Prim::Each, args: ma }
                if ma.len() == 2
                    && matches!(&ma[0].kind, ExprKind::Prim { prim: Prim::Iota, args: ia } if ia.len() == 1 && self.ty_of(&ia[0]) == Ty::I64)
                    && matches!(&ma[1].kind, ExprKind::Lambda { params, body } if params.len() == 1 && !mimic_ir::heavy_body(self.p, self.cur_mod, body))
                    && self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&ma[1]))).is_some_and(|(pts, rt)| pts.first() == Some(&Ty::I64) && (*rt == row_t || (sized_ok && same_rows(*rt, row_t)))) =>
            {
                Some(ma)
            }
            _ => None,
        };
        let load_caps = |cg: &mut Self, caps: &[(String, Ty)]| -> R<Vec<BasicMetadataValueEnum<'ctx>>> {
            let mut out = Vec::new();
            for (name, _) in caps {
                let l = cg.lookup(name).ok_or("internal compiler error: captured variable")?;
                let (slot, lt) = (l.slot, l.ty);
                out.push(cg.b.build_load(cg.repr(lt), slot, name).s()?.into());
            }
            Ok(out)
        };
        let i64t = self.ctx.i64_type();
        // (rows made here: the maker and its captures; else the list)
        let (n, made, held) = match maker {
            Some(ma) => {
                if let Some(k) = sunk {
                    self.sunk.remove(k);
                }
                let ExprKind::Prim { args: ia, .. } = &ma[0].kind else { unreachable!() };
                let ExprKind::Lambda { params, body } = &ma[1].kind else { unreachable!() };
                let caps = self.captures(params, body);
                let mt = self.cur_spec.as_ref().and_then(|s| s.lambdas.get(&id(&ma[1]))).map(|(_, rt)| *rt).unwrap_or(row_t);
                // (a row of a length known only when running: made in a stack
                // block handed to the maker, the test being pure)
                let cap = mimic_ir::escape::expr_len(body).unwrap_or(LEND_SHORT).min(LEND_SHORT);
                let stack_row = on_stack && fixed(mt).is_none() && matches!(body.kind, ExprKind::Prim { prim: Prim::Each, .. }) && matches!(mt, Ty::Arr(El::I64 | El::F64, _));
                if stack_row {
                    self.pending_stack = Some(cap);
                }
                let made_fn = self.lambda_fn_with(&ma[1], &caps);
                self.pending_stack = None;
                let (mf, _, _) = made_fn?;
                let buf = if stack_row { Some(self.stack_block(cap)?) } else { None };
                let nv = self.expr(&ia[0])?;
                let n = self.to_i64(nv)?;
                // (as ⍳ itself: a negative count stops the program)
                let neg = self.b.build_int_compare(IntPredicate::SLT, n, i64t.const_zero(), "").s()?;
                let bad_bb = self.ctx.append_basic_block(fun, "rows_test_negative");
                let ok_bb = self.ctx.append_basic_block(fun, "rows_test_count");
                self.b.build_conditional_branch(neg, bad_bb, ok_bb).s()?;
                self.b.position_at_end(bad_bb);
                let m = self.global_cstr("⍳ (iota) of a negative number");
                self.call_rt("mim_panic", &[m.into()])?;
                self.b.build_unreachable().s()?;
                self.b.position_at_end(ok_bb);
                let mut mcaps = load_caps(self, &caps)?;
                mcaps.extend(buf.map(BasicMetadataValueEnum::from));
                (n, Some((mf, mcaps, mt)), None)
            }
            None => {
                let v = self.expr(&args[0])?;
                let v = self.boxed(v)?;
                let (n, data) = self.vec_header(v, El::Rows(rid))?;
                (n, None, Some((v, data.into_pointer_value())))
            }
        };
        let tcapv = load_caps(self, &tcaps)?;
        let pre = self.b.get_insert_block().unwrap();
        let head = self.ctx.append_basic_block(fun, "rows_test");
        let step = self.ctx.append_basic_block(fun, "rows_test_step");
        let done = self.ctx.append_basic_block(fun, "rows_test_done");
        self.b.build_unconditional_branch(head).s()?;
        self.b.position_at_end(head);
        let ip = self.b.build_phi(i64t, "i").s()?;
        let i = ip.as_basic_value().into_int_value();
        let more = self.b.build_int_compare(IntPredicate::SLT, i, n, "").s()?;
        self.b.build_conditional_branch(more, step, done).s()?;
        self.b.position_at_end(step);
        let row = match (&made, &held) {
            (Some((mf, mcaps, mt)), _) => {
                let mut a: Vec<BasicMetadataValueEnum<'ctx>> = vec![i.into()];
                a.extend(mcaps.iter().copied());
                let r = self.b.build_call(*mf, &a, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: the function gave nothing")?;
                // (a row of a length the program states comes in registers:
                // put on the heap for the test, released after it)
                let r = match self.val_of(r, *mt, true) {
                    V::A(a, el) if on_stack => {
                        let buf = self.stack_block(a.get_type().len() as u64)?;
                        self.stacked(a, el, buf)?
                    }
                    V::A(a, el) => self.boxed_in_runs(a, el)?,
                    v => self.boxed(v)?,
                };
                self.basic(r).into_pointer_value()
            }
            (None, Some((_, data))) => {
                let p = unsafe { self.b.build_in_bounds_gep(self.ptr, *data, &[i], "").s()? };
                let x = self.b.build_load(self.ptr, p, "row").s()?;
                self.tbaa(x, "handle")?;
                x.into_pointer_value()
            }
            _ => unreachable!(),
        };
        let mut a: Vec<BasicMetadataValueEnum<'ctx>> = vec![row.into()];
        a.extend(tcapv.iter().copied());
        if native {
            a.push(self.ctx.i32_type().const_zero().into());
        }
        let r = self.b.build_call(test, &a, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: the test gave nothing")?;
        let r = self.val_of(r, Ty::Bool, false);
        let r = self.truth(r)?;
        if made.is_some() {
            self.release(row)?;
        }
        // all: on while true; any: on while false
        let on = if all { r } else { self.b.build_not(r, "").s()? };
        let i1 = self.b.build_int_add(i, i64t.const_int(1, false), "").s()?;
        let latch = self.b.get_insert_block().unwrap();
        self.b.build_conditional_branch(on, head, done).s()?;
        ip.add_incoming(&[(&i64t.const_zero(), pre), (&i1, latch)]);
        self.b.position_at_end(done);
        // reached the end: every row passed (all) / none did (any)
        let ended = self.b.build_int_compare(IntPredicate::SGE, i, n, "").s()?;
        let res = if all { ended } else { self.b.build_not(ended, "").s()? };
        // (a list of rows made here: its rows and itself given back inline)
        if let Some((v, _)) = held {
            match v {
                V::P(p, true) if sized_ok => self.release_typed(p, self.ty_of(&args[0]))?,
                _ => self.drop_tmp(v)?,
            }
        }
        Ok(Some(V::B(res)))
    }

    /// One character the general way: made (or shared), given to the
    /// function, its text appended, both released; the text and where the
    /// next character starts.
    #[allow(clippy::too_many_arguments)]
    fn chars_join_call(&mut self, at: FunctionValue<'ctx>, add: FunctionValue<'ctx>, f: FunctionValue<'ctx>, capv: &[BasicMetadataValueEnum<'ctx>], tp: PointerValue<'ctx>, i: IntValue<'ctx>, next: PointerValue<'ctx>, acc: PointerValue<'ctx>, sep: PointerValue<'ctx>, first: IntValue<'ctx>) -> R<(PointerValue<'ctx>, IntValue<'ctx>)> {
        let c = self.b.build_call(at, &[tp.into(), i.into(), next.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        let mut fargs: Vec<BasicMetadataValueEnum<'ctx>> = vec![c.into()];
        fargs.extend(capv.iter().copied());
        let r = self.b.build_call(f, &fargs, "").s()?.try_as_basic_value().basic().ok_or("internal compiler error: a character's function gave nothing")?.into_pointer_value();
        let a1 = self.b.build_call(add, &[acc.into(), r.into(), sep.into(), first.into()], "").s()?.try_as_basic_value().basic().unwrap().into_pointer_value();
        self.release(r)?;
        self.release(c)?;
        let i1 = self.b.build_load(self.ctx.i64_type(), next, "").s()?.into_int_value();
        Ok((a1, i1))
    }
}

/// `MIMIC_COUNT_RC=1` (read once): the inline release's fast path tells the
/// runtime, which counts every reference-count operation
/// (docs/design/ownership.md).
fn counting_rc() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_COUNT_RC").is_ok_and(|v| v == "1"))
}


/// A map whose key the typed entry points take as itself: `'i'` a whole
/// number, `'f'` a float, `'s'` a text (`mim_map_*_{i,f,s}…`).
fn map_key_class(t: Ty) -> Option<char> {
    match t {
        Ty::Map(id) => match mimic_check::types::map_kv(id).0 {
            Ty::I64 => Some('i'),
            Ty::F64 => Some('f'),
            Ty::Arr(El::Char, _) => Some('s'),
            _ => None,
        },
        _ => None,
    }
}

/// The kind of a number kept unboxed in a map (the runtime's MK_…): 1 an
/// i64, 2 an f64, 3 a bool.
fn word_kind(t: Ty) -> Option<u64> {
    match t {
        Ty::I64 => Some(1),
        Ty::F64 => Some(2),
        Ty::Bool => Some(3),
        _ => None,
    }
}

/// The kinds a map of this type keeps (key | value << 8), when it keeps
/// either side unboxed.
fn map_kinds(t: Ty) -> Option<u64> {
    let Ty::Map(id) = t else { return None };
    let (k, v) = mimic_check::types::map_kv(id);
    let kinds = word_kind(k).unwrap_or(0) | word_kind(v).unwrap_or(0) << 8;
    (kinds != 0).then_some(kinds)
}

/// A map's value type and its word kind, when its values are numbers or
/// truth values.
fn map_val_word(t: Ty) -> Option<(Ty, u64)> {
    let Ty::Map(id) = t else { return None };
    let v = mimic_check::types::map_kv(id).1;
    word_kind(v).map(|k| (v, k))
}

/// Where `m[k]` is read in place of a lookup (`map_cells`): the value's
/// place in the map (an update computing it there), or the value itself
/// (`if has(m, k) { … m[k] … }`, read once where the branch starts).
#[derive(Clone, Copy)]
enum Cell<'ctx> {
    At(PointerValue<'ctx>),
    Word(IntValue<'ctx>),
}

/// The expressions a statement holds directly.
fn stmt_exprs(s: &Stmt) -> Vec<&Expr> {
    match s {
        Stmt::Let { value, .. } | Stmt::LetTuple { value, .. } | Stmt::LetElse { value, .. } | Stmt::Expr(value) => vec![value],
        Stmt::Assign { index, value, .. } => index.iter().chain(std::iter::once(value)).collect(),
        Stmt::Return(x, _) => x.iter().collect(),
        Stmt::While { cond, .. } => vec![cond],
        Stmt::Break(_) => vec![],
    }
}

/// Whether nothing in `b` assigns or binds again any of `names`, and no
/// lambda (which could read them later) or `match` is there.
fn block_keeps(b: &Block, names: &[&str]) -> bool {
    let binds = |n: &str| names.contains(&n);
    for s in &b.stmts {
        let ok = match s {
            Stmt::Assign { name, .. } => !binds(name),
            Stmt::Let { name, .. } => !binds(name),
            Stmt::LetElse { name, els, .. } => !binds(name) && block_keeps(els, names),
            Stmt::LetTuple { names: ns, .. } => !ns.iter().any(|n| binds(n)),
            Stmt::While { body, .. } => block_keeps(body, names),
            Stmt::Return(..) | Stmt::Expr(_) | Stmt::Break(_) => true,
        };
        if !ok || !stmt_exprs(s).into_iter().all(|x| expr_keeps(x, names)) {
            return false;
        }
    }
    b.tail.as_deref().is_none_or(|t| expr_keeps(t, names))
}

fn expr_keeps(e: &Expr, names: &[&str]) -> bool {
    let mut ok = true;
    e.walk(&mut |x| match &x.kind {
        ExprKind::Lambda { .. } => ok = false,
        ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::If { then: b, .. } => ok &= block_keeps(b, names),
        // (a match's patterns bind names of their own)
        ExprKind::Match { .. } => ok = false,
        _ => {}
    });
    ok
}

/// Whether `k`'s type is the one the map's key class takes.
fn key_fits(class: char, k: Ty) -> bool {
    match class {
        'i' => k == Ty::I64,
        'f' => k == Ty::F64,
        _ => matches!(k, Ty::Arr(El::Char, _)),
    }
}

/// Two list types holding the same kind of element, whatever lengths they
/// state (`[i64 × 9]` made where `[i64]` is tested).
fn same_rows(a: Ty, b: Ty) -> bool {
    matches!((a, b), (Ty::Arr(x, _), Ty::Arr(y, _)) if x == y)
}

/// Where `e` reads `name`, through operators, calls, primitives and indexing
/// only: `Some(true)` on the right of an `and` / `or` (computed only when the
/// left side leaves it open), `Some(false)` elsewhere, `None` when not reached.
fn cond_use(e: &Expr, name: &str, cond: bool) -> Option<bool> {
    match &e.kind {
        ExprKind::Path(p) => (p.len() == 1 && p[0] == name).then_some(cond),
        ExprKind::Binary { op: BinOp::And | BinOp::Or, lhs, rhs } => cond_use(lhs, name, cond).or_else(|| cond_use(rhs, name, true)),
        ExprKind::Binary { lhs, rhs, .. } => cond_use(lhs, name, cond).or_else(|| cond_use(rhs, name, cond)),
        ExprKind::Unary { expr, .. } => cond_use(expr, name, cond),
        ExprKind::Call { callee, args } => cond_use(callee, name, cond).or_else(|| args.iter().find_map(|a| cond_use(a, name, cond))),
        ExprKind::Prim { args, .. } => args.iter().find_map(|a| cond_use(a, name, cond)),
        ExprKind::Index { base, index } => cond_use(base, name, cond).or_else(|| cond_use(index, name, cond)),
        _ => None,
    }
}

/// Whether a function's blocks form a loop (a block reaching itself).
fn has_cycle(f: inkwell::values::FunctionValue) -> bool {
    use inkwell::basic_block::BasicBlock;
    fn succs<'c>(b: BasicBlock<'c>) -> Vec<BasicBlock<'c>> {
        let Some(t) = b.get_terminator() else { return Vec::new() };
        (0..t.get_num_operands()).filter_map(|k| t.get_operand(k).and_then(|o| o.block())).collect()
    }
    // depth first, iteratively: 1 on the path, 2 done
    let blocks = f.get_basic_blocks();
    let mut state: std::collections::HashMap<BasicBlock, u8> = std::collections::HashMap::new();
    let Some(entry) = blocks.first().copied() else { return false };
    let mut stack = vec![(entry, succs(entry), 0usize)];
    state.insert(entry, 1);
    while let Some((b, ss, k)) = stack.last_mut() {
        if *k == ss.len() {
            state.insert(*b, 2);
            stack.pop();
            continue;
        }
        let n = ss[*k];
        *k += 1;
        match state.get(&n) {
            Some(1) => return true,
            Some(_) => {}
            None => {
                state.insert(n, 1);
                let ns = succs(n);
                stack.push((n, ns, 0));
            }
        }
    }
    false
}

/// The element kind (runtime dtype) and depth of a list of numbers a
/// declaration asks for (`[u8]`: U8, 1; `[[f64]]`: F64, 2), when a value of
/// type `from` bound there must be converted: its numbers of another kind
/// at the same depth, or of a type not known (`Dyn` anywhere in it).
pub(crate) fn list_conv(from: Ty, to: Ty) -> Option<(i32, u32)> {
    fn leaf(t: Ty) -> Option<(El, u32)> {
        match t {
            Ty::Arr(e @ (El::I64 | El::F64 | El::Bool | El::U8), _) => Some((e, 1)),
            Ty::Arr(El::Rows(r), _) => leaf(types::rows_of(r)).map(|(e, d)| (e, d + 1)),
            _ => None,
        }
    }
    fn shape(t: Ty) -> Option<(El, u32)> {
        match t {
            Ty::Arr(El::Rows(r), _) => shape(types::rows_of(r)).map(|(e, d)| (e, d + 1)),
            Ty::Arr(e, _) => Some((e, 1)),
            _ => None,
        }
    }
    if from == to {
        return None;
    }
    let (el, depth) = leaf(to)?;
    let dt = match el {
        El::I64 => 0,
        El::F64 => 1,
        El::Bool => 2,
        _ => 8,
    };
    if dynish(from) {
        return Some((dt, depth));
    }
    match shape(from) {
        Some((fe, fd)) if fd == depth && fe != el && matches!(fe, El::I64 | El::F64 | El::Bool | El::U8 | El::I32 | El::Int(_) | El::F32) => Some((dt, depth)),
        _ => None,
    }
}

/// A type whose lists' kinds are not known: `Dyn`, or a list holding it.
pub(crate) fn dynish(t: Ty) -> bool {
    match t {
        Ty::Dyn => true,
        Ty::Arr(El::Dyn, _) => true,
        Ty::Arr(El::Rows(r), _) => dynish(types::rows_of(r)),
        _ => false,
    }
}

/// Whether `a ⥊ dims` of a list the code owns reuses its storage
/// (`MIMIC_RESHAPE_TAKE=0`: copied, to compare).
fn reshape_in_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("MIMIC_RESHAPE_TAKE").as_deref() != Ok("0"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn suffixes_are_distinct() {
        use mimic_check::types::{El, Ty};
        assert_ne!(super::ty_suffix(&[Ty::I64]), super::ty_suffix(&[Ty::F64]));
        assert_ne!(super::ty_suffix(&[Ty::Arr(El::I64, 0)]), super::ty_suffix(&[Ty::Arr(El::F64, 0)]));
    }
}

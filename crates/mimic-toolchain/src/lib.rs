//! The linker (LLD) and C compiler (Clang) embedded in the `mimic` binary.
//!
//! Both run as `mimic` itself in a child process (`mimic ld.lld …`,
//! `mimic cc …`): each tool gets a fresh process, so its global state and
//! signal handlers never touch the compiler's.

pub mod bundle;
pub mod compiler_rt;
pub mod jobs;
pub mod mbedtls;
pub mod mingw;
pub mod musl;
pub mod wasi;

use std::ffi::{CString, c_char, c_int};

unsafe extern "C" {
    fn mimic_split_codegen(module: *mut std::ffi::c_void, tm: *mut std::ffi::c_void, n: c_int, threads: c_int, paths: *const *const c_char, passes: *const c_char, err: *mut c_char, errlen: usize) -> c_int;
    fn mimic_use_init_array(tm: *mut std::ffi::c_void);
    fn mimic_cached_codegen(
        module: *mut std::ffi::c_void,
        tm: *mut std::ffi::c_void,
        cache: *const c_char,
        fallback: *const c_char,
        salt: *const c_char,
        threads: c_int,
        objs: *mut *mut c_char,
        names: *mut *mut c_char,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
    fn mimic_run_passes_pgo(module: *mut std::ffi::c_void, tm: *mut std::ffi::c_void, passes: *const c_char, use_profile: c_int, profile: *const c_char, err: *mut c_char, errlen: usize) -> c_int;
    fn mimic_profdata_merge(n: c_int, inputs: *const *const c_char, out: *const c_char, err: *mut c_char, errlen: usize) -> c_int;
    fn mimic_lld_main(argc: c_int, argv: *const *const c_char) -> c_int;
    fn mimic_lld_link(argc: c_int, argv: *const *const c_char, msg: *mut *mut c_char) -> c_int;
    fn free(p: *mut std::ffi::c_void);
    fn mimic_write_archive(out: *const c_char, kind: c_int, n: c_int, members: *const *const c_char, err: *mut c_char, errlen: usize) -> c_int;
    fn mimic_list_cpus(
        triple: *const c_char,
        what: c_int,
        cb: extern "C" fn(*const c_char, *const c_char, *mut std::ffi::c_void),
        ud: *mut std::ffi::c_void,
    ) -> c_int;
    fn mimic_llvm_names(kind: c_int, cb: extern "C" fn(*const c_char, *const c_char, *mut std::ffi::c_void), ud: *mut std::ffi::c_void);
    fn mimic_llvm_triple(input: *const c_char, out: *mut c_char, outlen: usize);
    fn mimic_cpu_valid(triple: *const c_char, cpu: *const c_char) -> c_int;
    fn mimic_cpu_has(triple: *const c_char, cpu: *const c_char, features: *const c_char, want: *const c_char) -> c_int;
    fn mimic_clang_main(argc: c_int, argv: *const *mut c_char, self_path: *const c_char) -> c_int;
    fn mimic_sha256(data: *const u8, n: usize, out: *mut u8) -> c_int;
    fn mimic_tbd_exports(
        path: *const c_char,
        sdk: *const c_char,
        arch: *const c_char,
        cb: extern "C" fn(*const c_char, c_int, *mut std::ffi::c_void),
        ud: *mut std::ffi::c_void,
        info: *mut c_char,
        infolen: usize,
        err: *mut c_char,
        errlen: usize,
    ) -> c_int;
}

/// The LLVM install the compiler was built against (until its files are bundled).
pub const LLVM_PREFIX: &str = env!("MIMIC_LLVM_PREFIX");
/// Clang's major version, which names its resource directory.
pub const LLVM_MAJOR: &str = env!("MIMIC_LLVM_MAJOR");

/// Clang's resource directory (its own headers), unpacked from the binary.
pub fn resource_dir(cache: &std::path::Path) -> Result<std::path::PathBuf, String> {
    bundle::unpack(bundle::CLANG_INCLUDE, &cache.join(format!("clang-{LLVM_MAJOR}")))
}

/// Set on `mimic cc` processes that mimic starts itself (runtime, libc and
/// compiler-rt builds, target queries): they run Clang exactly as given and
/// never prepare a sysroot, which would recurse into building one.
pub const RAW_CC_ENV: &str = "MIMIC_CC_RAW";

/// True when this binary contains the real tools (not the stubs).
pub const EMBEDDED: bool = cfg!(mimic_toolchain_embedded);

/// LLD flavours, selected by the program name like the real tools.
pub const LLD_FLAVOURS: &[&str] = &["ld.lld", "ld64.lld", "lld-link", "wasm-ld"];

fn c_args(args: &[String]) -> Vec<CString> {
    args.iter().map(|a| CString::new(a.as_bytes()).unwrap_or_else(|_| CString::new("?").unwrap())).collect()
}

/// Run LLD in this process. `args[0]` is the flavour (`ld.lld`, `ld64.lld`, …).
pub fn lld_main(args: &[String]) -> i32 {
    let owned = c_args(args);
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    unsafe { mimic_lld_main(ptrs.len() as c_int, ptrs.as_ptr()) }
}

/// Link with LLD in this process, one link at a time (LLD keeps global
/// state): its exit code and what it printed.
pub fn lld_link(args: &[String]) -> (i32, String) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let owned = c_args(args);
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    let mut msg: *mut c_char = std::ptr::null_mut();
    let code = unsafe { mimic_lld_link(ptrs.len() as c_int, ptrs.as_ptr(), &mut msg) };
    let text = if msg.is_null() {
        String::new()
    } else {
        let t = unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy().into_owned();
        unsafe { free(msg.cast()) };
        t
    };
    (code, text)
}

/// Run the Clang driver in this process. `args[0]` is the program name.
pub fn clang_main(args: &[String]) -> i32 {
    let owned = c_args(args);
    let mut ptrs: Vec<*mut c_char> = owned.iter().map(|c| c.as_ptr() as *mut c_char).collect();
    ptrs.push(std::ptr::null_mut());
    let me = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "mimic".into());
    let me = CString::new(me).unwrap();
    unsafe { mimic_clang_main(owned.len() as c_int, ptrs.as_ptr(), me.as_ptr()) }
}

/// Archive formats for [`write_archive`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// ELF and WebAssembly targets.
    Gnu,
    /// Mach-O (Apple) targets.
    Darwin,
    /// Windows targets.
    Coff,
}

/// Write a static library (`.a`/`.lib`) with a symbol index, in-process.
pub fn write_archive(out: &std::path::Path, kind: ArchiveKind, members: &[std::path::PathBuf]) -> Result<(), String> {
    let out_c = CString::new(out.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let owned: Vec<CString> =
        members.iter().map(|m| CString::new(m.to_string_lossy().as_bytes())).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    let mut err = vec![0 as c_char; 1024];
    let k = match kind {
        ArchiveKind::Gnu => 0,
        ArchiveKind::Darwin => 1,
        ArchiveKind::Coff => 2,
    };
    let rc = unsafe { mimic_write_archive(out_c.as_ptr(), k, ptrs.len() as c_int, ptrs.as_ptr(), err.as_mut_ptr(), err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        Err(format!("cannot write {}: {msg}", out.display()))
    }
}

/// SHA-256 of `data` (LLVM's); `None` in a build without the real tools.
pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    (unsafe { mimic_sha256(data.as_ptr(), data.len(), out.as_mut_ptr()) } == 0).then_some(out)
}

/// What a dylib's text stub (`.tbd`) exports for one architecture.
pub struct TbdExports {
    /// The dylib's install name, current and compatibility versions.
    pub install_name: String,
    pub current_version: String,
    pub compatibility_version: String,
    /// Each symbol (as the linker names it, `_printf`) and its kind: 0
    /// plain, 1 weak, 2 thread-local.
    pub symbols: Vec<(String, u8)>,
}

/// What the text stub at `path` exports for `arch` (`arm64`, `x86_64`),
/// with the libraries it re-exports (found inlined in it, or in `sdk`).
pub fn tbd_exports(path: &std::path::Path, sdk: &std::path::Path, arch: &str) -> Result<TbdExports, String> {
    extern "C" fn push(name: *const c_char, kind: c_int, ud: *mut std::ffi::c_void) {
        let v = unsafe { &mut *(ud as *mut Vec<(String, u8)>) };
        v.push((unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned(), kind as u8));
    }
    let c = |p: &str| CString::new(p).map_err(|e| e.to_string());
    let (p, d, a) = (c(&path.to_string_lossy())?, c(&sdk.to_string_lossy())?, c(arch)?);
    let mut symbols: Vec<(String, u8)> = Vec::new();
    let mut info = vec![0 as c_char; 1024];
    let mut err = vec![0 as c_char; 1024];
    let rc = unsafe { mimic_tbd_exports(p.as_ptr(), d.as_ptr(), a.as_ptr(), push, &mut symbols as *mut _ as *mut std::ffi::c_void, info.as_mut_ptr(), info.len(), err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        return Err(unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned());
    }
    let info = unsafe { std::ffi::CStr::from_ptr(info.as_ptr()) }.to_string_lossy().into_owned();
    let mut parts = info.split('\t').map(String::from);
    let (install_name, current_version, compatibility_version) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    Ok(TbdExports { install_name, current_version, compatibility_version, symbols })
}

/// CPU models (`features = false`) or (feature, description) pairs that LLVM
/// knows for `triple`; `None` if there is no backend for it.
pub fn cpus(triple: &str, features: bool) -> Option<Vec<(String, String)>> {
    extern "C" fn push(k: *const c_char, d: *const c_char, ud: *mut std::ffi::c_void) {
        let v = unsafe { &mut *(ud as *mut Vec<(String, String)>) };
        let s = |p: *const c_char| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
        v.push((s(k), s(d)));
    }
    let t = CString::new(triple).ok()?;
    let mut v: Vec<(String, String)> = Vec::new();
    let rc = unsafe { mimic_list_cpus(t.as_ptr(), c_int::from(features), push, &mut v as *mut _ as *mut std::ffi::c_void) };
    (rc == 0).then_some(v)
}

extern "C" fn push_pair(k: *const c_char, d: *const c_char, ud: *mut std::ffi::c_void) {
    let v = unsafe { &mut *(ud as *mut Vec<(String, String)>) };
    let s = |p: *const c_char| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
    v.push((s(k), s(d)));
}

/// What LLVM knows, straight from the linked library.
#[derive(Clone, Copy)]
pub enum Names {
    Arches = 0,
    Vendors = 1,
    Oses = 2,
    Environments = 3,
    /// Code generators in this build: (name, description).
    Backends = 4,
}

pub fn llvm_names(kind: Names) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    unsafe { mimic_llvm_names(kind as c_int, push_pair, &mut v as *mut _ as *mut std::ffi::c_void) };
    v
}

/// A triple as LLVM's parser understands it.
#[derive(Clone, Debug, Default)]
pub struct Triple {
    /// Normalised: `x86_64-unknown-linux-musl`.
    pub triple: String,
    /// Empty fields are unknown to LLVM.
    pub arch: String,
    pub vendor: String,
    pub os: String,
    pub env: String,
    /// The code generator for it, if this build has one.
    pub backend: Option<String>,
}

pub fn llvm_triple(input: &str) -> Triple {
    let Ok(c) = CString::new(input) else { return Triple::default() };
    let mut buf = vec![0 as c_char; 512];
    unsafe { mimic_llvm_triple(c.as_ptr(), buf.as_mut_ptr(), buf.len()) };
    let s = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned();
    let f: Vec<&str> = s.split('\t').collect();
    let get = |i: usize| f.get(i).map(|x| x.to_string()).unwrap_or_default();
    Triple {
        triple: get(0),
        arch: get(1),
        vendor: get(2),
        os: get(3),
        env: get(4),
        backend: Some(get(5)).filter(|b| !b.is_empty()),
    }
}

/// Does LLVM accept `cpu` (a model or an alias) for `triple`?
/// `None` when this build has no code generator for it.
pub fn cpu_valid(triple: &str, cpu: &str) -> Option<bool> {
    let (t, c) = (CString::new(triple).ok()?, CString::new(cpu).ok()?);
    match unsafe { mimic_cpu_valid(t.as_ptr(), c.as_ptr()) } {
        -1 => None,
        v => Some(v == 1),
    }
}

/// Whether LLVM's model of `cpu` with `features` (as a target machine is
/// made for them) has every feature `want` names (`+crc,+lse`); `None`
/// when LLVM has no backend for the triple (or this mimic has no shim).
pub fn cpu_has(triple: &str, cpu: &str, features: &str, want: &str) -> Option<bool> {
    let cs = |s: &str| CString::new(s).ok();
    let (t, c, f, w) = (cs(triple)?, cs(cpu)?, cs(features)?, cs(want)?);
    match unsafe { mimic_cpu_has(t.as_ptr(), c.as_ptr(), f.as_ptr(), w.as_ptr()) } {
        -1 => None,
        v => Some(v == 1),
    }
}

/// Run the optimisation pipeline `passes` on a module with profile-guided
/// optimisation (see mimic_run_passes_pgo in shim.cpp): `profile` `None`
/// instruments it to count what runs, `Some(file)` optimises it with the
/// counts in that indexed profile. Returns how many functions of the
/// profile no longer match the code (it was made before they changed).
///
/// # Safety
/// `module` must be a live LLVMModuleRef and `tm` a live
/// LLVMTargetMachineRef, neither used elsewhere during the call.
pub unsafe fn run_passes_pgo(module: *mut std::ffi::c_void, tm: *mut std::ffi::c_void, passes: &str, profile: Option<&std::path::Path>) -> Result<usize, String> {
    let p = CString::new(passes).map_err(|e| e.to_string())?;
    let f = CString::new(profile.map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).map_err(|e| e.to_string())?;
    let mut err = vec![0 as c_char; 2048];
    let r = unsafe { mimic_run_passes_pgo(module, tm, p.as_ptr(), c_int::from(profile.is_some()), f.as_ptr(), err.as_mut_ptr(), err.len()) };
    if r < 0 {
        let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        return Err(msg);
    }
    Ok(r as usize)
}

/// Merge raw profiles (.profraw, as a profiled run writes them) into one
/// indexed profile (.profdata), as `llvm-profdata merge` does.
pub fn profdata_merge(inputs: &[std::path::PathBuf], out: &std::path::Path) -> Result<(), String> {
    let cs: Vec<CString> = inputs.iter().map(|p| CString::new(p.to_string_lossy().as_bytes()).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
    let o = CString::new(out.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let mut err = vec![0 as c_char; 2048];
    let r = unsafe { mimic_profdata_merge(ptrs.len() as c_int, ptrs.as_ptr(), o.as_ptr(), err.as_mut_ptr(), err.len()) };
    if r != 0 {
        let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        return Err(format!("merging the profile: {msg}"));
    }
    Ok(())
}

/// Constructors in `.init_array` on ELF, as Clang makes them, not `.ctors`
/// (LLVM's default for a target machine made through its C API), which LLD
/// does not run.
///
/// # Safety
/// `tm` must be a live LLVMTargetMachineRef, not used elsewhere meanwhile.
pub unsafe fn use_init_array(tm: *mut std::ffi::c_void) {
    unsafe { mimic_use_init_array(tm) }
}

/// Machine code cached per function (see mimic_cached_codegen in
/// shim.cpp): the module cut into parts of a few functions each (a large
/// one alone, `MIMIC_OBJECT_GROUP` on average) and one for its variables, each part's object taken from `cache` when a build made it
/// before (the key: a hash of the part's bitcode, the target machine and
/// `salt`), else made, on several threads, and kept there. Returns the
/// objects to link and the names of the parts compiled (first `!` and why,
/// when the cache could not be written and the objects went into
/// `fallback`, the build's folder), or `None` when the module holds
/// something the parts cannot (it is then left entirely as it was, and
/// compiled the usual way).
///
/// # Safety
/// `module` must be a live LLVMModuleRef and `tm` a live
/// LLVMTargetMachineRef, neither used elsewhere during the call. On
/// `Some`, the module's functions have been moved out of it.
pub unsafe fn cached_codegen(module: *mut std::ffi::c_void, tm: *mut std::ffi::c_void, cache: &std::path::Path, fallback: &std::path::Path, salt: &str) -> Result<Option<(Vec<std::path::PathBuf>, Vec<String>)>, String> {
    let c = CString::new(cache.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let fb = CString::new(fallback.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let s = CString::new(salt).map_err(|e| e.to_string())?;
    let threads = std::env::var("MIMIC_CODEGEN_THREADS").ok().and_then(|v| v.parse::<c_int>().ok()).unwrap_or(0);
    let mut objs: *mut c_char = std::ptr::null_mut();
    let mut names: *mut c_char = std::ptr::null_mut();
    let mut err = vec![0 as c_char; 2048];
    let r = unsafe { mimic_cached_codegen(module, tm, c.as_ptr(), fb.as_ptr(), s.as_ptr(), threads, &mut objs, &mut names, err.as_mut_ptr(), err.len()) };
    let take = |p: *mut c_char| -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated string the shim malloc'd, freed once here
        let t = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { free(p.cast()) };
        t
    };
    let (objs, names) = (take(objs), take(names));
    match r {
        0 => Ok(Some((objs.lines().map(std::path::PathBuf::from).collect(), names.lines().map(str::to_string).collect()))),
        2 => Ok(None),
        _ => Err(format!("machine code per function: {}", unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy())),
    }
}

/// Machine code for an optimised LLVM module in parts at once, one object
/// file per path (see mimic_split_codegen in shim.cpp). Returns how many of
/// the paths were written (a module may split into fewer parts; a small one
/// is one object). The parts depend on the module alone: the threads that
/// compile them (one per core, or `MIMIC_CODEGEN_THREADS`) change nothing
/// in the objects. `passes` (a pass pipeline, or empty) runs on each part,
/// on the part's thread, before its machine code.
///
/// # Safety
/// `module` must be a live LLVMModuleRef and `tm` a live
/// LLVMTargetMachineRef, neither used elsewhere during the call.
pub unsafe fn split_codegen(module: *mut std::ffi::c_void, tm: *mut std::ffi::c_void, paths: &[std::path::PathBuf], passes: &str) -> Result<usize, String> {
    let passes = std::ffi::CString::new(passes).map_err(|e| e.to_string())?;
    let cs: Vec<std::ffi::CString> = paths.iter().map(|p| std::ffi::CString::new(p.to_string_lossy().as_bytes()).unwrap()).collect();
    let ptrs: Vec<*const c_char> = cs.iter().map(|c| c.as_ptr()).collect();
    let mut err = vec![0 as c_char; 1024];
    let threads = std::env::var("MIMIC_CODEGEN_THREADS").ok().and_then(|v| v.parse::<c_int>().ok()).unwrap_or(0);
    let r = unsafe { mimic_split_codegen(module, tm, paths.len() as c_int, threads, ptrs.as_ptr(), passes.as_ptr(), err.as_mut_ptr(), err.len()) };
    if r > 0 {
        let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        return Err(format!("parallel code generation: {msg}"));
    }
    Ok((-r) as usize)
}

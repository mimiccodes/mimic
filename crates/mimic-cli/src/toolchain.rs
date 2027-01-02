//! Compiling C and linking with the tools embedded in `mimic` itself:
//! Clang (`mimic cc`) and LLD (`mimic ld64.lld`, `mimic ld.lld`, …), plus the
//! C libraries `mimic` builds from bundled sources.
//!
//! Every target LLVM can generate code for can be compiled to an object;
//! a complete executable also needs a C library, which `support` reports.

use crate::targets::Target;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Which toolchain builds and links for a target.
pub enum Toolchain {
    /// Clang and LLD inside this binary.
    Embedded(Sysroot),
    /// The system C compiler (host only, when nothing else is available).
    System,
}

/// What the embedded tools need to know about a target's libc.
pub enum Sysroot {
    /// Apple platforms: an SDK (headers and libSystem stubs) from Xcode.
    /// `platform` is ld64's name for it (`macos`, `ios-simulator`, …).
    Darwin { sdk: PathBuf, min_os: String, sdk_version: String, platform: &'static str },
    /// Linux with musl, built from the bundled sources: fully static executables.
    Musl { triple: String, root: PathBuf, compiler_rt: PathBuf },
    /// WebAssembly with WASI (preview 1): wasi-libc, a `.wasm` command module.
    Wasi { root: PathBuf, compiler_rt: PathBuf },
    /// Windows (x86_64, aarch64) with mingw-w64 and the UCRT: `.exe` files
    /// that need only Windows' own DLLs.
    Mingw(mimic_toolchain::mingw::Sysroot),
}

pub fn select(target: &Target) -> Result<Toolchain, String> {
    if mimic_toolchain::EMBEDDED
        && let Some(s) = embedded_sysroot(target)?
    {
        return Ok(Toolchain::Embedded(s));
    }
    if target.name.is_none() {
        return Ok(Toolchain::System);
    }
    Err(match support(target) {
        Support::NotYet(why) => format!("cannot build executables for `{}` yet: {why} (run `mimic targets`)", target.name()),
        _ => format!("cannot build executables for `{}`: this mimic was built without its embedded toolchain", target.name()),
    })
}

/// How well a target is proven. Kept in step with what the golden tests check.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Programs run on the development machine and pass every golden test.
    Stable,
    /// A program ran on the target (simulator), not the whole suite.
    Runs,
    /// Complete executables are built and checked, but not run yet.
    Links,
    /// Object files (or assembly) only: no bundled C library yet.
    Compiles,
    /// The architecture needs the GPU backend (roadmap F8).
    NotYet,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Stable => "stable",
            Tier::Runs => "runs",
            Tier::Links => "links",
            Tier::Compiles => "compiles",
            Tier::NotYet => "not yet",
        }
    }
    pub fn meaning(self) -> &'static str {
        match self {
            Tier::Stable => "programs run and pass every golden test",
            Tier::Runs => "a program ran on it (simulator); the full test suite not yet",
            Tier::Links => "complete executables are built and checked, not run yet",
            Tier::Compiles => "object files or assembly only; no C library bundled yet",
            Tier::NotYet => "GPU architecture: needs the GPU backend (roadmap F8)",
        }
    }
}

pub fn tier(target: &Target) -> Tier {
    if target.is_device_only() || target.backend_gap().is_some() {
        return Tier::NotYet;
    }
    let arch = target.arch.as_str();
    let apple_arm = matches!(arch, "aarch64" | "arm64");
    match (target.os.as_str(), target.env.as_str()) {
        // native builds, and the targets whose golden tests run (here and in
        // CI): macOS arm64 and x86_64 (Rosetta), Mac Catalyst, WASI (Node),
        // static Linux x86_64 and arm64, Windows x86_64 and arm64 (CI runs the
        // golden programs on a Windows arm64 machine)
        _ if target.name.is_none() => Tier::Stable,
        ("macosx", _) if apple_arm || arch == "x86_64" => Tier::Stable,
        ("ios", "macabi") if apple_arm => Tier::Stable,
        ("wasi" | "wasip1", _) if arch == "wasm32" => Tier::Stable,
        ("linux", "musl") if matches!(arch, "x86_64" | "aarch64") => Tier::Stable,
        ("windows", "gnu") if matches!(arch, "x86_64" | "aarch64") => Tier::Stable,
        ("ios", "simulator") if apple_arm => Tier::Runs,
        _ => match support(target) {
            Support::Bundled | Support::Sdk => Tier::Links,
            Support::NotYet(_) => Tier::Compiles,
        },
    }
}

/// How `mimic` provides the C library for a target.
pub enum Support {
    /// Built from sources bundled in `mimic` (musl, …).
    Bundled,
    /// The platform SDK found on this machine (macOS).
    Sdk,
    /// Not available yet; the reason.
    NotYet(String),
}

pub fn support(target: &Target) -> Support {
    let triple = target.llvm.clone().unwrap_or_default();
    if target.os == "linux" && target.env.starts_with("musl") {
        return if mimic_toolchain::musl::arch(&triple).is_some() || target.name.is_none() {
            Support::Bundled
        } else if target.arch == "riscv32" {
            Support::NotYet("musl's 128-bit long double needs quad-precision soft-float, not available for riscv32 yet".into())
        } else {
            Support::NotYet(format!("musl has no port for {}", target.arch))
        };
    }
    if let Some((sdk, _)) = apple_platform(target)
        && cfg!(target_os = "macos")
        && xcode_sdk(sdk).is_some()
    {
        return Support::Sdk;
    }
    if is_wasi(target) || is_mingw(target) {
        return Support::Bundled;
    }
    let os = if target.os.is_empty() { "unknown" } else { target.os.as_str() };
    let what = match (os, target.env.as_str()) {
        ("linux", e) if e.starts_with("gnu") => "glibc stubs are not bundled yet",
        ("linux", e) if e.starts_with("android") => "the Android NDK libc is not bundled yet",
        ("windows", _) => "mingw-w64 is not bundled yet",
        ("wasi", _) => "wasi-libc is not bundled yet",
        ("freebsd" | "netbsd" | "openbsd" | "dragonfly", _) => "BSD libc stubs are not bundled yet",
        ("macosx" | "ios" | "tvos" | "watchos" | "xros" | "driverkit", _) => "the Apple SDK for it is not installed (Xcode), and SDK stubs are not bundled yet",
        ("cuda" | "amdhsa" | "amdpal" | "mesa3d" | "nvcl" | "vulkan" | "opencl" | "shadermodel", _) => {
            "a GPU target: mimic produces device code, to be loaded by a host program"
        }
        ("unknown", _) => "no operating system: there is no C library for the runtime",
        _ => "no C library for this OS is bundled",
    };
    Support::NotYet(what.into())
}

fn embedded_sysroot(target: &Target) -> Result<Option<Sysroot>, String> {
    if let Some((sdk_name, platform)) = apple_platform(target)
        && cfg!(target_os = "macos")
    {
        let sdk = if crate::targets::system_c_off() { None } else { xcode_sdk(sdk_name) };
        // a Mac without the Command Line Tools: macOS itself, no SDK (the
        // link names libSystem through a stub made from the program's own
        // symbols, system_stub); other Apple platforms need theirs
        let Some(sdk) = sdk.or_else(|| (platform == "macos").then(no_sdk)) else { return Ok(None) };
        let sdk_version = sdk_version(&sdk)
            .or_else(|| if has_sdk(&sdk) { tool_output("xcrun", &["--sdk", sdk_name, "--show-sdk-version"]) } else { macos_version() })
            .unwrap_or_else(|| "11.0".into());
        // native builds target this machine's OS; cross builds the triple's minimum
        let min_os = match &target.llvm {
            Some(t) => t
                .split('-')
                .nth(2)
                .map(|os| os.trim_start_matches(|c: char| c.is_ascii_alphabetic()).to_string())
                .filter(|v| !v.is_empty()),
            // this machine's OS, major version (what Clang targets natively)
            None => macos_version().or_else(|| tool_output("sw_vers", &["-productVersion"])).map(|v| format!("{}.0", v.split('.').next().unwrap_or("11"))),
        }
        .unwrap_or_else(|| "11.0".into());
        return Ok(Some(Sysroot::Darwin { sdk, min_os, sdk_version, platform }));
    }
    if let Some(triple) = &target.llvm
        && target.os == "linux"
        && triple.rsplit('-').next().is_some_and(|abi| abi.starts_with("musl"))
        && mimic_toolchain::musl::arch(triple).is_some()
    {
        let cache = libc_cache();
        let musl = mimic_toolchain::musl::ensure(&cache, triple)?;
        let mut flags = mimic_toolchain::musl::target_flags(triple);
        flags.push(format!("--sysroot={}", musl.root.display()));
        flags.push("-resource-dir".into());
        flags.push(mimic_toolchain::resource_dir(&cache)?.display().to_string());
        let compiler_rt = mimic_toolchain::compiler_rt::ensure(&cache, triple, &flags)?;
        return Ok(Some(Sysroot::Musl { triple: triple.clone(), root: musl.root, compiler_rt }));
    }
    if is_mingw(target) {
        let triple = target.llvm.clone().unwrap_or_default();
        return Ok(Some(Sysroot::Mingw(mimic_toolchain::mingw::ensure(&libc_cache(), &triple)?)));
    }
    if is_wasi(target) {
        let cache = libc_cache();
        let w = mimic_toolchain::wasi::ensure(&cache, &mimic_toolchain::resource_dir(&cache)?)?;
        return Ok(Some(Sysroot::Wasi { root: w.root, compiler_rt: w.compiler_rt }));
    }
    Ok(None)
}

/// Mbed TLS for a static Linux target (built on first use), which the runtime's
/// TLS uses there instead of loading OpenSSL. `None` for other targets, or
/// when it cannot be built (TLS then reports that it is not available).
pub fn static_tls(tc: &Toolchain) -> Option<mimic_toolchain::mbedtls::Built> {
    let Toolchain::Embedded(Sysroot::Musl { triple, root, .. }) = tc else { return None };
    let cache = libc_cache();
    let mut flags = mimic_toolchain::musl::target_flags(triple);
    flags.push(format!("--sysroot={}", root.display()));
    flags.push("-resource-dir".into());
    flags.push(mimic_toolchain::resource_dir(&cache).ok()?.display().to_string());
    match mimic_toolchain::mbedtls::ensure(&cache, triple, &flags) {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!("note: {e}; TLS will not be available in this program");
            None
        }
    }
}

/// Windows with the GNU environment on x86_64 or aarch64: what the bundled
/// mingw-w64 covers.
fn is_mingw(target: &Target) -> bool {
    target.os == "windows"
        && target.env.starts_with("gnu")
        && target.llvm.as_deref().and_then(mimic_toolchain::mingw::arch).is_some()
}

/// WASI preview 1 on wasm32: what wasi-libc covers.
fn is_wasi(target: &Target) -> bool {
    target.arch == "wasm32" && matches!(target.os.as_str(), "wasi" | "wasip1")
}

/// Where target libraries (libc, compiler-rt, headers) are built and kept.
fn libc_cache() -> PathBuf {
    mimic_project::packages::cache_dir().join("libc")
}

/// The file that reads as empty and swallows writes.
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

fn tool_output(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

/// (Xcode SDK name, ld64 platform name) of an Apple target.
fn apple_platform(target: &Target) -> Option<(&'static str, &'static str)> {
    let sim = target.env == "simulator";
    Some(match target.os.as_str() {
        "macosx" | "darwin" => ("macosx", "macos"),
        "ios" if target.env == "macabi" => ("macosx", "mac-catalyst"),
        "ios" if sim => ("iphonesimulator", "ios-simulator"),
        "ios" => ("iphoneos", "ios"),
        "tvos" if sim => ("appletvsimulator", "tvos-simulator"),
        "tvos" => ("appletvos", "tvos"),
        "watchos" if sim => ("watchsimulator", "watchos-simulator"),
        "watchos" => ("watchos", "watchos"),
        "xros" if sim => ("xrsimulator", "xros-simulator"),
        "xros" => ("xros", "xros"),
        "driverkit" => ("driverkit", "driverkit"),
        _ => return None,
    })
}

/// The stand-in for the SDK on a Mac without one: an empty folder, so the
/// linker's system root holds nothing (and no header is found either).
fn no_sdk() -> PathBuf {
    let dir = libc_cache().join("no-sdk");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Whether `sdk` is a real SDK, not [`no_sdk`]'s stand-in.
pub fn has_sdk(sdk: &Path) -> bool {
    sdk.join("usr/lib/libSystem.tbd").is_file()
}

/// An Xcode SDK: `$SDKROOT` for macOS, else what `xcrun` reports. Without
/// a developer folder (no Xcode, no Command Line Tools) none, and `xcrun`
/// is not run: there it only offers to install them, in a dialog.
pub(crate) fn xcode_sdk(name: &str) -> Option<PathBuf> {
    if name == "macosx"
        && let Some(s) = std::env::var_os("SDKROOT").map(PathBuf::from).filter(|p| p.is_dir())
    {
        return Some(s);
    }
    // what xcrun said last time, while the same developer tools are selected
    // and their SDKs folder is unchanged (each run of xcrun costs ~25 ms)
    let dev = std::env::var_os("DEVELOPER_DIR").map(PathBuf::from).or_else(|| std::fs::read_link("/var/db/xcode_select_link").ok());
    if !dev.as_deref().unwrap_or(Path::new("/Library/Developer/CommandLineTools")).is_dir() {
        return None;
    }
    let memo = libc_cache().join(format!("sdk-{name}.txt"));
    if let Some(dev) = &dev
        && let Ok(text) = std::fs::read_to_string(&memo)
        && let [d, path, when] = text.lines().collect::<Vec<_>>()[..]
        && Path::new(d) == dev.as_path()
        && sdks_changed(Path::new(path)).as_deref() == Some(when)
    {
        return Some(PathBuf::from(path));
    }
    let sdk = tool_output("xcrun", &["--sdk", name, "--show-sdk-path"]).map(PathBuf::from).filter(|p| p.is_dir())?;
    if let Some(dev) = &dev
        && let Some(when) = sdks_changed(&sdk)
        && std::fs::create_dir_all(libc_cache()).is_ok()
    {
        let _ = mimic_toolchain::jobs::write_atomic(&memo, format!("{}\n{}\n{when}\n", dev.display(), sdk.display()).as_bytes());
    }
    Some(sdk)
}

/// When the folder holding an SDK last changed (an SDK added or removed),
/// or None if the SDK is gone.
fn sdks_changed(sdk: &Path) -> Option<String> {
    if !sdk.is_dir() {
        return None;
    }
    let t = std::fs::metadata(sdk.parent()?).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos().to_string())
}

/// An SDK's version, from its own SDKSettings.json (as `xcrun --show-sdk-version` reads it).
fn sdk_version(sdk: &Path) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(sdk.join("SDKSettings.json")).ok()?).ok()?;
    v["Version"].as_str().map(String::from).filter(|s| !s.is_empty())
}

/// This Mac's OS version, from the file `sw_vers` reads.
fn macos_version() -> Option<String> {
    let text = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let after = &text[text.find("<key>ProductVersion</key>")? + 25..];
    let start = after.find("<string>")? + 8;
    let end = after[start..].find("</string>")? + start;
    Some(after[start..end].trim().to_string()).filter(|s| !s.is_empty())
}

fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mimic"))
}

/// Clang's own headers (stddef.h, stdarg.h, arm_neon.h, …), bundled in the binary.
fn resource_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MIMIC_CLANG_RESOURCE_DIR") {
        return PathBuf::from(d);
    }
    mimic_toolchain::resource_dir(&libc_cache())
        .unwrap_or_else(|_| PathBuf::from(mimic_toolchain::LLVM_PREFIX).join("lib/clang").join(mimic_toolchain::LLVM_MAJOR))
}

/// Where [`resource_dir`] puts Clang's headers, without unpacking them: a
/// cache key made from a C compiler command (the runtime's) needs only the
/// path, and the runtime taken from its archive needs no headers at all
/// (unpacking them was 0.35 s of a first build).
fn resource_dir_path() -> PathBuf {
    if let Some(d) = std::env::var_os("MIMIC_CLANG_RESOURCE_DIR") {
        return PathBuf::from(d);
    }
    libc_cache().join(format!("clang-{}", mimic_toolchain::LLVM_MAJOR))
}

/// A C compiler command for `target`, ready for `-c src -o obj` and flags.
pub fn cc(tc: &Toolchain, target: &Target) -> Command {
    cc_with(tc, target, resource_dir)
}

/// The arguments of [`cc`]'s command, for a cache key: the same, but for
/// Clang's headers, which are not unpacked for it.
pub fn cc_key_args(tc: &Toolchain, target: &Target) -> Vec<String> {
    cc_with(tc, target, resource_dir_path).get_args().map(|a| a.to_string_lossy().into_owned()).collect()
}

fn cc_with(tc: &Toolchain, target: &Target, resource_dir: fn() -> PathBuf) -> Command {
    match tc {
        Toolchain::Embedded(sys) => {
            let mut c = Command::new(self_exe());
            c.env(mimic_toolchain::RAW_CC_ENV, "1").arg("cc").arg("-resource-dir").arg(resource_dir());
            if let Some(t) = &target.llvm
                && !matches!(sys, Sysroot::Musl { .. } | Sysroot::Wasi { .. })
            {
                c.arg(format!("--target={t}"));
            }
            match sys {
                Sysroot::Darwin { sdk, min_os, .. } => {
                    c.arg("-isysroot").arg(sdk);
                    // cross targets carry the minimum OS in the triple
                    if target.llvm.is_none() {
                        c.arg(format!("-mmacosx-version-min={min_os}"));
                    }
                }
                Sysroot::Musl { triple, root, .. } => {
                    c.args(mimic_toolchain::musl::target_flags(triple)).arg(format!("--sysroot={}", root.display()));
                }
                Sysroot::Wasi { root, .. } => {
                    c.args(mimic_toolchain::wasi::cflags(root));
                }
                Sysroot::Mingw(m) => {
                    c.args(m.cflags());
                }
            }
            c
        }
        // the host's own headers and libraries (Linux with glibc, …), compiled
        // by the embedded Clang when there is one: C code (the runtime, imported
        // headers) always sees Clang, whatever the system compiler is
        Toolchain::System if mimic_toolchain::EMBEDDED => {
            let mut c = Command::new(self_exe());
            c.env(mimic_toolchain::RAW_CC_ENV, "1").arg("cc").arg("-resource-dir").arg(resource_dir());
            c
        }
        Toolchain::System => Command::new("cc"),
    }
}

/// The main thread's stack a macOS executable asks for: 512 MB, reserved
/// and used as it grows, so deep recursion the net cannot take over (a
/// function giving back a list) runs as far as on Windows and Linux.
pub const MAC_STACK: u64 = 0x2000_0000;

/// After linking with the embedded LLD (which does not implement
/// `-stack_size`): `LC_MAIN`'s stack size set in the executable, which is
/// then signed again (Apple's arm64 code must be): the changed page's hash
/// in LLD's signature made again, or else by `codesign`, part of macOS
/// (an x86-64 executable, unsigned). Not on other hosts, nor when the executable is not a plain
/// 64-bit Mach-O one: it keeps the default 8 MB.
pub fn mac_main_stack(tc: &Toolchain, exe: &Path) -> Result<(), String> {
    let Toolchain::Embedded(Sysroot::Darwin { platform: "macos", .. }) = tc else { return Ok(()) };
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    let mut b = std::fs::read(exe).map_err(|e| format!("cannot read {}: {e}", exe.display()))?;
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    if b.len() < 32 || u32_at(&b, 0) != 0xfeed_facf {
        return Ok(());
    }
    let (ncmds, mut off) = (u32_at(&b, 16) as usize, 32usize);
    for _ in 0..ncmds {
        if off + 8 > b.len() {
            return Ok(());
        }
        let (cmd, size) = (u32_at(&b, off), u32_at(&b, off + 4) as usize);
        // LC_MAIN: cmd, cmdsize, entryoff (u64), stacksize (u64)
        if cmd == 0x8000_0028 && size >= 24 && off + 24 <= b.len() {
            b[off + 16..off + 24].copy_from_slice(&MAC_STACK.to_le_bytes());
            // the page changed hashed again in LLD's signature, in place
            // (`codesign`, a process of its own, took 50–70 ms of a build)
            if resign_page(&mut b, off + 16) {
                std::fs::write(exe, &b).map_err(|e| format!("cannot write {}: {e}", exe.display()))?;
                return Ok(());
            }
            std::fs::write(exe, &b).map_err(|e| format!("cannot write {}: {e}", exe.display()))?;
            let out = Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(exe).output().map_err(|e| format!("cannot run codesign: {e}"))?;
            if !out.status.success() {
                return Err(format!("signing {} failed: {}", exe.display(), String::from_utf8_lossy(&out.stderr)));
            }
            return Ok(());
        }
        off += size.max(8);
    }
    Ok(())
}

/// macOS: a stub of libSystem with only the symbols the objects use, in
/// place of `-lSystem`, whose stubs in the SDK (40 libraries' worth of
/// text) took LLD most of a link to read (`json`: 60 of 67 ms). libSystem's
/// exports are read once per SDK and architecture and kept in the cache
/// (`libc/macos-stubs`); the stub, written next to the output, names the
/// same library and versions, so the executable is the one `-lSystem`
/// gives. Not when the objects are not all Mach-O object files (an archive
/// may use anything), with libraries of the project's own to link, or with
/// `MIMIC_LIBSYSTEM_STUB=0`; nor when anything fails: `-lSystem` then.
fn system_stub(sdk: &Path, platform: &str, arch: &str, job: &LinkJob) -> Option<PathBuf> {
    if platform == "macos" && !has_sdk(sdk) {
        // no SDK: the stub is the only libSystem there is (objects that are
        // not Mach-O object files, archives, add nothing to it)
        let (mut undefined, mut defined) = (std::collections::BTreeSet::new(), std::collections::HashSet::new());
        for o in job.objects {
            let _ = macho_symbols(o, &mut undefined, &mut defined);
        }
        return Some(bare_system_stub(arch, job, &undefined, &defined));
    }
    if platform != "macos" || !job.libs.is_empty() || !job.search.is_empty() || std::env::var("MIMIC_LIBSYSTEM_STUB").is_ok_and(|v| v == "0") {
        return None;
    }
    let (mut undefined, mut defined) = (std::collections::BTreeSet::new(), std::collections::HashSet::new());
    for o in job.objects {
        macho_symbols(o, &mut undefined, &mut defined)?;
    }
    let tbd = sdk.join("usr/lib/libSystem.tbd");
    let meta = std::fs::metadata(&tbd).ok()?;
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (sdk, meta.len(), meta.modified().ok(), arch).hash(&mut h);
        h.finish()
    };
    let cache = libc_cache().join("macos-stubs").join(format!("libSystem-{arch}-{key:016x}.txt"));
    let text = match std::fs::read_to_string(&cache) {
        Ok(t) => t,
        Err(_) => {
            let e = mimic_toolchain::tbd_exports(&tbd, sdk, arch).ok()?;
            let mut t = format!("{}\t{}\t{}\n", e.install_name, e.current_version, e.compatibility_version);
            for (name, kind) in &e.symbols {
                t.push_str(&format!("{kind} {name}\n"));
            }
            let _ = std::fs::create_dir_all(cache.parent()?);
            let _ = mimic_toolchain::jobs::write_atomic(&cache, t.as_bytes());
            t
        }
    };
    let mut lines = text.lines();
    let mut head = lines.next()?.split('\t');
    let (install, current, compat) = (head.next()?, head.next()?, head.next()?);
    if install.is_empty() {
        return None;
    }
    let mut kinds: std::collections::HashMap<&str, u8> = std::collections::HashMap::new();
    for l in lines {
        let (k, name) = l.split_once(' ')?;
        kinds.insert(name, k.parse().ok()?);
    }
    // what the objects take from libSystem (and the binder dyld's lazy
    // stubs call, which LLD always wants)
    let mut lists: [Vec<&str>; 3] = Default::default();
    for name in undefined.iter().map(String::as_str).filter(|n| !defined.contains(*n)).chain(["dyld_stub_binder"]) {
        if let Some(&k) = kinds.get(name)
            && !lists[k as usize].contains(&name)
        {
            lists[k as usize].push(name);
        }
    }
    let quote = |v: &[&str]| v.iter().map(|n| format!("'{}'", n.replace('\'', "''"))).collect::<Vec<_>>().join(", ");
    let target = format!("{arch}-macos");
    let mut stub = format!("--- !tapi-tbd\ntbd-version:     4\ntargets:         [ {target} ]\ninstall-name:    '{install}'\ncurrent-version: {current}\ncompatibility-version: {compat}\nexports:\n  - targets:         [ {target} ]\n");
    for (key, list) in ["symbols", "weak-symbols", "thread-local-symbols"].iter().zip(&lists) {
        if !list.is_empty() {
            stub.push_str(&format!("    {key}: [ {} ]\n", quote(list)));
        }
    }
    stub.push_str("...\n");
    let path = job.output.with_file_name("libSystem.tbd");
    std::fs::write(&path, stub).ok()?;
    Some(path)
}

/// macOS without an SDK: a stub of libSystem naming every symbol the
/// objects need and do not define, with no list of libSystem's own to
/// check them against (a name it lacks is then reported when the program
/// starts, not at the link). Every symbol a plain one: libSystem's weak
/// and thread-local ones are not used by the runtime.
fn bare_system_stub(arch: &str, job: &LinkJob, undefined: &std::collections::BTreeSet<String>, defined: &std::collections::HashSet<String>) -> PathBuf {
    let names: Vec<String> = undefined.iter().filter(|n| !defined.contains(*n)).chain(std::iter::once(&"dyld_stub_binder".to_string())).map(|n| format!("'{}'", n.replace('\'', "''"))).collect();
    let target = format!("{arch}-macos");
    let stub = format!(
        "--- !tapi-tbd\ntbd-version:     4\ntargets:         [ {target} ]\ninstall-name:    '/usr/lib/libSystem.B.dylib'\ncurrent-version: 1351\ncompatibility-version: 1\nexports:\n  - targets:         [ {target} ]\n    symbols: [ {} ]\n...\n",
        names.join(", ")
    );
    let path = job.output.with_file_name("libSystem.tbd");
    let _ = std::fs::write(&path, stub);
    path
}

/// The external symbols a 64-bit Mach-O object file defines and those it
/// needs; `None` when it is not one.
fn macho_symbols(path: &Path, undefined: &mut std::collections::BTreeSet<String>, defined: &mut std::collections::HashSet<String>) -> Option<()> {
    let b = std::fs::read(path).ok()?;
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
    // MH_MAGIC_64, MH_OBJECT
    if u32_at(0)? != 0xfeed_facf || u32_at(12)? != 1 {
        return None;
    }
    let (ncmds, mut off) = (u32_at(16)? as usize, 32usize);
    for _ in 0..ncmds {
        let (cmd, size) = (u32_at(off)?, u32_at(off + 4)? as usize);
        // LC_SYMTAB: symbols at symoff, nsyms of them; their names at stroff
        if cmd == 2 {
            let (symoff, nsyms, stroff) = (u32_at(off + 8)? as usize, u32_at(off + 12)? as usize, u32_at(off + 16)? as usize);
            for k in 0..nsyms {
                let e = symoff + 16 * k;
                let (strx, ty) = (u32_at(e)? as usize, *b.get(e + 4)?);
                let value = u64::from_le_bytes(b.get(e + 8..e + 16)?.try_into().ok()?);
                // debugging entries; symbols not external
                if ty & 0xe0 != 0 || ty & 0x01 == 0 {
                    continue;
                }
                let start = stroff + strx;
                let end = start + b.get(start..)?.iter().position(|&c| c == 0)?;
                let name = String::from_utf8_lossy(&b[start..end]).into_owned();
                // undefined (N_UNDF, and not a common symbol)
                if ty & 0x0e == 0 && value == 0 {
                    undefined.insert(name);
                } else {
                    defined.insert(name);
                }
            }
        }
        off += size.max(8);
    }
    Some(())
}

/// In the ad hoc signature LLD wrote into the Mach-O executable `b`: the
/// hash of the page holding byte `at` made again, after a change there.
/// False (nothing changed) unless the signature is the one plain
/// SHA-256 code directory this expects.
fn resign_page(b: &mut [u8], at: usize) -> bool {
    let le = |b: &[u8], o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()) as usize);
    let be = |b: &[u8], o: usize| b.get(o..o + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap()) as usize);
    let Some(ncmds) = le(b, 16) else { return false };
    let mut off = 32;
    let mut sig = None;
    for _ in 0..ncmds {
        let (Some(cmd), Some(size)) = (le(b, off), le(b, off + 4)) else { return false };
        // LC_CODE_SIGNATURE: dataoff, datasize
        if cmd == 0x1d {
            sig = le(b, off + 8);
        }
        off += size.max(8);
    }
    let Some(sig) = sig else { return false };
    // a SuperBlob (0xfade0cc0) whose first entry is the CodeDirectory
    // (0xfade0c02): code slot k, the hash of page k, at hashOffset + k ×
    // hashSize; SHA-256 (hash type 2, 32 bytes) only
    if be(b, sig) != Some(0xfade_0cc0) || be(b, sig + 8).is_none_or(|n| n == 0) || be(b, sig + 12) != Some(0) {
        return false;
    }
    let Some(cd) = be(b, sig + 16).map(|o| sig + o) else { return false };
    if be(b, cd) != Some(0xfade_0c02) {
        return false;
    }
    let (Some(hash_off), Some(slots), Some(limit)) = (be(b, cd + 16), be(b, cd + 28), be(b, cd + 32)) else { return false };
    let (Some(&hash_size), Some(&hash_type), Some(&page_shift)) = (b.get(cd + 36), b.get(cd + 37), b.get(cd + 39)) else { return false };
    let page = 1usize << page_shift;
    let k = at / page;
    if hash_size != 32 || hash_type != 2 || page_shift == 0 || k >= slots || at >= limit {
        return false;
    }
    let end = ((k + 1) * page).min(limit);
    let Some(h) = mimic_toolchain::sha256(&b[k * page..end]) else { return false };
    let slot = cd + hash_off + k * 32;
    match b.get_mut(slot..slot + 32) {
        Some(s) => {
            s.copy_from_slice(&h);
            true
        }
        None => false,
    }
}

/// What to link into an executable.
pub struct LinkJob<'a> {
    pub objects: &'a [PathBuf],
    pub output: &'a Path,
    pub search: Vec<PathBuf>,
    pub libs: Vec<String>,
    pub debug: bool,
    /// Link with a faster linker where the system's is slow (debug builds
    /// on Linux: mold when installed, else the embedded LLD).
    pub fast_linker: bool,
    /// `--size`: the symbol table and debug sections left out.
    pub strip: bool,
}

/// The flags that make the system's compiler driver link with a faster
/// linker: mold when it is installed, else the LLD inside this binary (as
/// `ld.lld`, a link to it in the cache, found through `-B`); `None` when
/// neither is there. Once per process.
fn fast_linker_flags() -> Option<&'static [String]> {
    static FLAGS: std::sync::OnceLock<Option<Vec<String>>> = std::sync::OnceLock::new();
    FLAGS
        .get_or_init(|| {
            let on_path = |exe: &str| std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe).is_file()));
            if on_path("mold") {
                return Some(vec!["-fuse-ld=mold".to_string()]);
            }
            if !mimic_toolchain::EMBEDDED {
                return None;
            }
            #[cfg(unix)]
            {
                let dir = libc_cache().join("ld");
                let link = dir.join("ld.lld");
                let me = self_exe();
                if std::fs::read_link(&link).ok().as_deref() != Some(me.as_path()) {
                    std::fs::create_dir_all(&dir).ok()?;
                    let tmp = dir.join(format!("ld.lld.{}", std::process::id()));
                    let _ = std::fs::remove_file(&tmp);
                    std::os::unix::fs::symlink(&me, &tmp).ok()?;
                    std::fs::rename(&tmp, &link).ok()?;
                }
                Some(vec![format!("-B{}/", dir.display()), "-fuse-ld=lld".to_string()])
            }
            #[cfg(not(unix))]
            None
        })
        .as_deref()
}

/// The objects of `job` as arguments of the link `c`: many of them (machine
/// code cached per function) through a file of arguments next to the
/// output, `@<output>.objects`, as a command line has a limit (32 KB on
/// Windows). Each path in quotes: on Windows, where LLD reads the file by
/// Windows' rules, with `/` for `\` (a path holds no `"` there); elsewhere
/// by GNU's, `\` and `"` escaped.
fn objects_into(c: &mut Command, job: &LinkJob) {
    let quote = |o: &PathBuf| {
        let t = o.display().to_string();
        if cfg!(windows) { t.replace('\\', "/") } else { t.replace('\\', "\\\\").replace('"', "\\\"") }
    };
    let listed = (job.objects.len() > 64 && (!cfg!(windows) || job.objects.iter().all(|o| !o.to_string_lossy().contains('"'))))
        .then(|| {
            let rsp = PathBuf::from(format!("{}.objects", job.output.display()));
            let text: String = job.objects.iter().map(|o| format!("\"{}\"\n", quote(o))).collect();
            std::fs::write(&rsp, text).ok().map(|_| rsp)
        })
        .flatten();
    match listed {
        Some(rsp) => c.arg(format!("@{}", rsp.display())),
        None => c.args(job.objects),
    };
}

/// Whether `job` is linked with the faster linker (fast_linker_flags).
pub fn uses_fast_linker(tc: &Toolchain, target: &Target, job: &LinkJob) -> bool {
    job.fast_linker && matches!(tc, Toolchain::System) && target.os == "linux" && fast_linker_flags().is_some()
}

/// The command that links `job` for `target`.
pub fn link(tc: &Toolchain, target: &Target, job: &LinkJob) -> Command {
    match tc {
        Toolchain::Embedded(Sysroot::Darwin { sdk, min_os, sdk_version, platform }) => {
            let arch = match target.llvm.as_deref().map(|t| t.split('-').next().unwrap_or("")) {
                Some("x86_64") => "x86_64",
                Some("arm64_32" | "aarch64_32") => "arm64_32",
                Some(_) => "arm64",
                None if cfg!(target_arch = "x86_64") => "x86_64",
                None => "arm64",
            };
            let mut c = Command::new(self_exe());
            c.arg("ld64.lld")
                .args(["-arch", arch])
                .args(["-platform_version", platform, min_os, sdk_version])
                .arg("-syslibroot")
                .arg(sdk)
                .arg("-dead_strip")
                .arg("-o")
                .arg(job.output);
            // (`--size`: no local symbols, no debug notes)
            if job.strip {
                c.args(["-x", "-S"]);
            }
            objects_into(&mut c, job);
            // arm64 Apple code must be signed to run; LLD signs only macOS by default
            if arch != "x86_64" {
                c.arg("-adhoc_codesign");
            }
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            match system_stub(sdk, platform, arch, job) {
                Some(stub) => c.arg(stub),
                None => c.arg("-lSystem"),
            };
            c
        }
        Toolchain::Embedded(Sysroot::Musl { root, compiler_rt, .. }) => {
            let lib = root.join("usr/lib");
            let mut c = Command::new(self_exe());
            c.arg("ld.lld").arg("-static").arg("--gc-sections").arg("-o").arg(job.output);
            if job.strip {
                c.arg("--strip-all");
            }
            c.arg(lib.join("crt1.o")).arg(lib.join("crti.o")).args(job.objects);
            c.arg(format!("-L{}", lib.display()));
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            c.arg("--start-group");
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            c.arg(lib.join("libc.a")).arg(compiler_rt).arg("--end-group");
            c.arg(lib.join("crtn.o"));
            c
        }
        Toolchain::Embedded(Sysroot::Wasi { root, compiler_rt }) => {
            let lib = root.join("lib").join(mimic_toolchain::wasi::CLANG_TRIPLE);
            let mut c = Command::new(self_exe());
            // 8 MB C stack in linear memory, like a native thread (the default is 64 KB)
            c.arg("wasm-ld").args(["-m", "wasm32", "-z", "stack-size=8388608"]).arg("--gc-sections").arg("-o").arg(job.output);
            c.arg(lib.join("crt1-command.o")).args(job.objects);
            c.arg(format!("-L{}", lib.display()));
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            c.arg("-lc").arg(compiler_rt);
            c
        }
        Toolchain::Embedded(Sysroot::Mingw(m)) => {
            let lib = m.lib();
            let mut c = Command::new(self_exe());
            // a 512 MB main-thread stack, reserved and committed as it grows
            // (Windows' default is 1 MB): deep recursion the net cannot take
            // over (a function giving back a list) runs on it
            c.arg("ld.lld").args(["-m", m.emulation()]).args(["--subsystem", "console", "--stack", "536870912"]).arg("--gc-sections");
            // no link time in the header: the same program, the same bytes
            // (a build with a stored profile is repeatable too: pgo.rs)
            c.arg("--no-insert-timestamp");
            // release: no debug sections (MinGW's libraries carry DWARF,
            // 236 KB of a 372 KB hello world; Linux and macOS release
            // binaries never had it). The symbols stay: `mimic profile`
            // names the program's functions by them
            if job.strip {
                c.arg("--strip-all");
            } else if !job.debug {
                c.arg("--strip-debug");
            }
            c.arg("-o").arg(job.output);
            c.arg(lib.join("crt2.o")).arg(lib.join("crtbegin.o"));
            objects_into(&mut c, job);
            c.arg(format!("-L{}", lib.display()));
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            // the C runtime, threads, and the Windows DLLs the runtime uses;
            // mingw's libraries refer to each other, so they go in a group
            c.arg("--start-group");
            c.args(["-lmingw32", "-lmingwex", "-lucrt", "-lpthread", "-lkernel32", "-luser32", "-lws2_32", "-ladvapi32", "-lbcrypt", "-lsecur32", "-lcrypt32", "-lncrypt", "-lshell32", "-lntdll", "-lsynchronization"]);
            c.arg(m.builtins());
            c.arg("--end-group");
            c.arg(lib.join("crtend.o"));
            c
        }
        Toolchain::System => {
            // linked by the system compiler driver, which knows its C library
            let mut c = Command::new("cc");
            if uses_fast_linker(tc, target, job) {
                c.args(fast_linker_flags().unwrap_or_default());
            }
            objects_into(&mut c, job);
            c.arg("-o").arg(job.output);
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            if !target.is_apple() {
                // drop runtime code the program never reaches (and with it
                // references to what only Mimic programs define)
                c.arg("-Wl,--gc-sections").arg("-lm");
            }
            if target.os == "linux" {
                // no page of padding in the file between the headers, the
                // code and the constants (GNU ld's default on x86-64 since
                // 2.31; the pages are still mapped apart in memory)
                c.arg("-Wl,-z,noseparate-code");
                // the position-independent executable's relocations packed
                // (DT_RELR: 12 KB of `.rela.dyn` in `bsearch` to a few
                // hundred bytes), where the C library reads them (glibc 2.36)
                if glibc_reads_relr() {
                    c.arg("-Wl,-z,pack-relative-relocs");
                }
            }
            // a 512 MB main-thread stack on macOS (MAC_STACK)
            if matches!(target.os.as_str(), "macosx" | "darwin") && target.env != "macabi" {
                c.arg(format!("-Wl,-stack_size,{MAC_STACK:#x}"));
            }
            if job.debug {
                c.arg("-g");
            }
            if job.strip {
                c.arg(if target.is_apple() { "-Wl,-x,-S" } else { "-s" });
            }
            c
        }
    }
}

/// Whether this system's C library applies packed relative relocations
/// (DT_RELR): glibc 2.36 or later, the one this `mimic` runs on (a native
/// build's program runs on it too).
fn glibc_reads_relr() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn gnu_get_libc_version() -> *const std::ffi::c_char;
        }
        // SAFETY: glibc returns a static, NUL-terminated string
        let v = unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) }.to_string_lossy().into_owned();
        let mut p = v.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        let (major, minor) = (p.next().unwrap_or(0), p.next().unwrap_or(0));
        (major, minor) >= (2, 36)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    false
}

/// The file name of the shared library `name` for `target`.
pub fn shared_name(target: &Target, name: &str) -> String {
    if target.os == "windows" {
        format!("{name}.dll")
    } else if target.is_apple() {
        format!("lib{name}.dylib")
    } else {
        format!("lib{name}.so")
    }
}

/// The command that links `job` into a shared library exporting only
/// `exports` (C symbol names). Export lists are written into `dir`. On
/// Windows an import library `lib<name>.dll.a` is written next to the DLL.
pub fn link_shared(tc: &Toolchain, target: &Target, job: &LinkJob, exports: &[String], dir: &Path) -> Result<Command, String> {
    let write = |file: &str, text: String| -> Result<PathBuf, String> {
        let path = dir.join(file);
        std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(path)
    };
    let stem = job.output.file_stem().and_then(|s| s.to_str()).unwrap_or("lib").to_string();
    let file = job.output.file_name().and_then(|s| s.to_str()).unwrap_or("lib").to_string();
    match tc {
        Toolchain::Embedded(Sysroot::Darwin { .. }) => {
            let list = write("exports.list", exports.iter().map(|e| format!("_{e}\n")).collect())?;
            let mut c = link(tc, target, job);
            c.arg("-dylib").arg("-install_name").arg(format!("@rpath/{file}")).arg("-exported_symbols_list").arg(list);
            Ok(c)
        }
        Toolchain::Embedded(Sysroot::Mingw(m)) => {
            let def = write(&format!("{stem}.def"), format!("LIBRARY {file}\nEXPORTS\n{}", exports.iter().map(|e| format!("    {e}\n")).collect::<String>()))?;
            let implib = job.output.with_file_name(format!("lib{stem}.dll.a"));
            let lib = m.lib();
            let mut c = Command::new(self_exe());
            c.arg("ld.lld").args(["-m", m.emulation()]).arg("--shared").args(["--subsystem", "console"]).arg("--gc-sections").arg("--no-insert-timestamp");
            c.arg("-o").arg(job.output).arg(format!("--out-implib={}", implib.display()));
            c.arg(lib.join("dllcrt2.o")).arg(lib.join("crtbegin.o")).args(job.objects).arg(def);
            c.arg(format!("-L{}", lib.display()));
            for s in &job.search {
                c.arg(format!("-L{}", s.display()));
            }
            for l in &job.libs {
                c.arg(format!("-l{l}"));
            }
            c.arg("--start-group");
            c.args(["-lmingw32", "-lmingwex", "-lucrt", "-lpthread", "-lkernel32", "-luser32", "-lws2_32", "-ladvapi32", "-lbcrypt", "-lsecur32", "-lcrypt32", "-lncrypt", "-lshell32", "-lntdll", "-lsynchronization"]);
            c.arg(m.builtins());
            c.arg("--end-group");
            c.arg(lib.join("crtend.o"));
            Ok(c)
        }
        Toolchain::System if target.is_apple() => {
            let list = write("exports.list", exports.iter().map(|e| format!("_{e}\n")).collect())?;
            let mut c = link(tc, target, job);
            c.arg("-dynamiclib").arg(format!("-Wl,-install_name,@rpath/{file}")).arg(format!("-Wl,-exported_symbols_list,{}", list.display()));
            Ok(c)
        }
        Toolchain::System => {
            let script = write("exports.map", format!("{{\n  global:\n{}  local: *;\n}};\n", exports.iter().map(|e| format!("    {e};\n")).collect::<String>()))?;
            let mut c = link(tc, target, job);
            c.arg("-shared").arg(format!("-Wl,--version-script={}", script.display())).arg("-lpthread");
            Ok(c)
        }
        Toolchain::Embedded(Sysroot::Musl { .. }) => Err("shared libraries need a dynamic C library; static Linux targets (musl) build static libraries only: drop --shared, or build for the host".into()),
        Toolchain::Embedded(Sysroot::Wasi { .. }) => Err("WebAssembly has no shared libraries: drop --shared".into()),
    }
}

/// Write a static library (`.a`) containing `objects`.
pub fn archive(tc: &Toolchain, target: &Target, output: &Path, objects: &[PathBuf]) -> Result<(), String> {
    if mimic_toolchain::EMBEDDED {
        let kind = match target.os.as_str() {
            _ if target.is_apple() => mimic_toolchain::ArchiveKind::Darwin,
            "windows" | "uefi" => mimic_toolchain::ArchiveKind::Coff,
            _ => mimic_toolchain::ArchiveKind::Gnu,
        };
        return mimic_toolchain::write_archive(output, kind, objects);
    }
    let _ = tc;
    let mut c = Command::new("ar");
    c.arg("rcs").arg(output).args(objects);
    run_tool(c, "archiving")
}

pub fn run_tool(mut c: Command, what: &str) -> Result<(), String> {
    // LLD (this binary run as `ld.lld`, `ld64.lld`, …): in this process, which
    // saves starting a second one (~0.1 s)
    if c.get_program() == self_exe().as_os_str()
        && c.get_envs().next().is_none()
        && c.get_current_dir().is_none()
        && !crate::driver::debug_disabled("in-process-link")
    {
        let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        if args.first().is_some_and(|f| mimic_toolchain::LLD_FLAVOURS.contains(&f.as_str())) {
            let (code, text) = mimic_toolchain::lld_link(&args);
            return if code == 0 { Ok(()) } else { Err(format!("{what} failed:\n{text}")) };
        }
    }
    let out = c.output().map_err(|e| format!("cannot run {what}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{what} failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

/// A short name for messages and cache keys.
pub fn describe(tc: &Toolchain) -> &'static str {
    match tc {
        Toolchain::Embedded(_) => "embedded",
        Toolchain::System => "system",
    }
}

/// The CPU, features and ABI Clang uses for `triple` by default, so Mimic code
/// matches the C code (runtime, libc) it is linked with. Cached per triple.
pub fn clang_defaults(triple: &str) -> Option<(String, String, Option<String>)> {
    if !mimic_toolchain::EMBEDDED {
        return None;
    }
    let cache = libc_cache().join("targets");
    let file = cache.join(format!("{triple}.txt"));
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(_) => {
            let out = Command::new(self_exe())
                .env(mimic_toolchain::RAW_CC_ENV, "1")
                .args(["cc", &format!("--target={triple}"), "-###", "-c", "-x", "c", NULL_DEVICE, "-o", NULL_DEVICE])
                .output()
                .ok()?;
            let all = String::from_utf8_lossy(&out.stderr).into_owned();
            let line = all.lines().rev().find(|l| l.contains("\"-cc1\""))?.to_string();
            let words: Vec<String> = line.split("\" \"").map(|w| w.trim_matches([' ', '"']).to_string()).collect();
            let mut cpu = String::new(); // none named: LLVM's default
            let mut feats = Vec::new();
            let mut abi = String::new();
            for w in words.windows(2) {
                match w[0].as_str() {
                    "-target-cpu" => cpu = w[1].clone(),
                    // clang-only pseudo-feature; the float ABI comes from the triple
                    "-target-feature" if w[1] == "+soft-float-abi" => {}
                    "-target-feature" => feats.push(w[1].clone()),
                    "-target-abi" => abi = w[1].clone(),
                    _ => {}
                }
            }
            let t = format!("{cpu}\n{}\n{abi}\n", feats.join(","));
            let _ = std::fs::create_dir_all(&cache);
            let _ = mimic_toolchain::jobs::write_atomic(&file, t.as_bytes());
            t
        }
    };
    let mut l = text.lines();
    let cpu = l.next()?.to_string();
    let features = l.next().unwrap_or("").to_string();
    let abi = l.next().filter(|a| !a.is_empty()).map(String::from);
    Some((cpu, features, abi))
}

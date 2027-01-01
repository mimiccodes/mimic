//! The runtime shipped prebuilt: `mimic-runtime.tar.gz`, next to the
//! `mimic` executable in the release archives, holds the runtime compiled
//! for this system when the compiler was built (`mimic runtime-archive`,
//! run by the release and CI workflows): the debug build's object file, and
//! the release build's LLVM bitcode once for each CPU level this system's
//! machines may have. A first build on a machine copies the one it needs
//! into the cache and compiles no C (no C headers are needed either).
//!
//! The archive serves only the compiler that made it (its version, commit,
//! runtime sources and LLVM are in its `manifest`); any other, or a variant
//! it does not hold, and the runtime is compiled from source as before.

use std::io::Read;
use std::path::{Path, PathBuf};

pub const FILE: &str = "mimic-runtime.tar.gz";

/// What an archive must say to serve this compiler.
fn manifest() -> String {
    format!(
        "mimic {} {}\nruntime {}\nllvm {}\nhost {}-{}\n",
        env!("CARGO_PKG_VERSION"),
        env!("MIMIC_COMMIT"),
        env!("MIMIC_RUNTIME_HASH"),
        env!("MIMIC_LLVM_VERSION"),
        std::env::consts::ARCH,
        std::env::consts::OS
    )
}

/// The archive beside this executable (`MIMIC_RT_ARCHIVE=0`: never used).
fn archive() -> Option<PathBuf> {
    if std::env::var("MIMIC_RT_ARCHIVE").is_ok_and(|v| v == "0") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Some(exe.parent()?.join(FILE)).filter(|p| p.is_file())
}

/// The members of an archive, read up to the one named `want` (all of them
/// when `want` is `None`).
fn members(path: &Path, want: Option<&str>) -> Option<Vec<(String, Vec<u8>)>> {
    let f = std::fs::File::open(path).ok()?;
    let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(std::io::BufReader::new(f)));
    let mut out = Vec::new();
    for e in ar.entries().ok()? {
        let mut e = e.ok()?;
        let name = e.path().ok()?.to_string_lossy().into_owned();
        let mut bytes = Vec::new();
        e.read_to_end(&mut bytes).ok()?;
        let last = want == Some(name.as_str());
        out.push((name, bytes));
        if last {
            break;
        }
    }
    Some(out)
}

/// Copy the member `name` of the archive beside this executable to `to`
/// (written under another name and renamed into place). False when there
/// is no archive, it belongs to another compiler, or it lacks `name`.
pub fn take(name: &str, to: &Path) -> bool {
    let Some(path) = archive() else { return false };
    let Some(list) = members(&path, Some(name)) else { return false };
    // (the manifest is the archive's first member)
    if list.first().is_none_or(|(n, m)| n != "manifest" || m != manifest().as_bytes()) {
        return false;
    }
    match list.iter().find(|(n, _)| n == name) {
        Some((_, bytes)) => mimic_toolchain::jobs::write_atomic(to, bytes).is_ok(),
        None => false,
    }
}

/// The CPU levels the release runtime is shipped for on this system, from
/// the least to the most capable: each a CPU name Clang knows. None: the
/// runtime is compiled for the machine's own CPU.
pub fn levels() -> &'static [&'static str] {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", _) => &["x86-64-v2", "x86-64-v3", "x86-64-v4"],
        ("aarch64", "macos") => &["apple-m1"],
        _ => &[],
    }
}

/// The level the release runtime is compiled for on this machine: the most
/// capable one it has. The program's own code is still made for this very
/// CPU, and so is the runtime once linked into it as bitcode (its
/// functions take the program's CPU, rtlink.rs, and are optimised again
/// with it). `MIMIC_RT_NATIVE=1`: the runtime compiled for this CPU, from
/// source, as before 0.4.10.
pub fn cpu_level() -> Option<&'static str> {
    if std::env::var("MIMIC_RT_NATIVE").is_ok_and(|v| v == "1") {
        return None;
    }
    let levels = levels();
    if std::env::consts::ARCH != "x86_64" {
        return levels.last().copied();
    }
    let have = mimic_codegen::host_cpu_features();
    let has = |fs: &[&str]| fs.iter().all(|f| have.split(',').any(|h| h.strip_prefix('+') == Some(f)));
    // the x86-64 micro-architecture levels (psABI)
    let v2 = ["cx16", "popcnt", "sse3", "sse4.1", "sse4.2", "ssse3", "sahf"];
    let v3 = ["avx", "avx2", "bmi", "bmi2", "f16c", "fma", "lzcnt", "movbe", "xsave"];
    let v4 = ["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl"];
    if !has(&v2) {
        return None;
    }
    if !has(&v3) {
        return Some(levels[0]);
    }
    Some(if has(&v4) { levels[2] } else { levels[1] })
}

/// Write the archive for this system to `out`: the runtime compiled by this
/// compiler (`mimic runtime-archive <file>`, in the release and CI
/// workflows, after `cargo build`).
pub fn write(out: &Path, compile: impl Fn(Option<&str>) -> Result<(PathBuf, String), String>) -> Result<(), String> {
    let mut files: Vec<(String, Vec<u8>)> = vec![("manifest".into(), manifest().into_bytes())];
    let mut add = |level: Option<&str>| -> Result<(), String> {
        let (path, name) = compile(level)?;
        let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        files.push((name, bytes));
        Ok(())
    };
    add(None)?;
    for l in levels() {
        add(Some(l))?;
    }
    let f = std::fs::File::create(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let gz = flate2::write::GzEncoder::new(f, flate2::Compression::best());
    let mut t = tar::Builder::new(gz);
    for (name, bytes) in &files {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        t.append_data(&mut h, name, bytes.as_slice()).map_err(|e| e.to_string())?;
    }
    t.into_inner().and_then(|gz| gz.finish()).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    for (name, bytes) in &files[1..] {
        println!("{name:<24} {:>9} bytes", bytes.len());
    }
    Ok(())
}

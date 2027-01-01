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

/// The CPU levels the release runtime is shipped for on a system, from the
/// least to the most capable: each a CPU name Clang knows, with the
/// features (LLVM's names) the machine must have for it. Empty: the
/// runtime is compiled for the machine's own CPU.
///
/// A level's bitcode may hold instructions only it has (the runtime's CRC-32
/// uses arm64's when Clang says the CPU has them), and once linked into the
/// program its functions take the program's CPU (rtlink.rs): a level the
/// machine lacks a feature of fails to compile (`Cannot select: intrinsic
/// %llvm.aarch64.crc32x`, on a macOS virtual machine that reports no CRC).
fn levels_of(arch: &str, os: &str) -> &'static [(&'static str, &'static [&'static str])] {
    // the x86-64 micro-architecture levels (psABI), each with the one below
    const V2: &[&str] = &["cx16", "popcnt", "sse3", "sse4.1", "sse4.2", "ssse3", "sahf"];
    const V3: &[&str] = &["cx16", "popcnt", "sse3", "sse4.1", "sse4.2", "ssse3", "sahf", "avx", "avx2", "bmi", "bmi2", "f16c", "fma", "lzcnt", "movbe", "xsave"];
    const V4: &[&str] = &[
        "cx16", "popcnt", "sse3", "sse4.1", "sse4.2", "ssse3", "sahf", "avx", "avx2", "bmi", "bmi2", "f16c", "fma", "lzcnt", "movbe", "xsave", "avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl",
    ];
    // Apple silicon: the baseline every arm64 Mac has, and the M1's features
    const M1: &[&str] = &["neon", "fp-armv8", "crc", "lse", "rdm", "rcpc", "dotprod", "fullfp16", "aes", "sha2"];
    // arm64 Linux and Windows: any Armv8-A, and Neoverse N1's Armv8.2
    // (Graviton 2 on, Ampere, Cobalt, Snapdragon X; not a Raspberry Pi 4)
    const N1: &[&str] = &["neon", "fp-armv8", "crc", "lse", "rdm", "rcpc", "dotprod", "fullfp16", "aes", "sha2"];
    match (arch, os) {
        ("x86_64", _) => &[("x86-64-v2", V2), ("x86-64-v3", V3), ("x86-64-v4", V4)],
        ("aarch64", "macos") => &[("generic", &[]), ("apple-m1", M1)],
        ("aarch64", "linux" | "windows") => &[("generic", &[]), ("neoverse-n1", N1)],
        _ => &[],
    }
}

/// This system's levels (the archive holds one bitcode for each).
pub fn levels() -> Vec<&'static str> {
    levels_of(std::env::consts::ARCH, std::env::consts::OS).iter().map(|(l, _)| *l).collect()
}

/// The most capable level whose every feature the machine has (`has`: does
/// the target machine the program's code is made for have all of these?),
/// or none.
fn pick(arch: &str, os: &str, has: impl Fn(&[&str]) -> bool) -> Option<&'static str> {
    levels_of(arch, os).iter().rev().find(|(_, needs)| has(needs)).map(|(l, _)| *l)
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
    let (triple, cpu, features) = mimic_codegen::host_target();
    pick(std::env::consts::ARCH, std::env::consts::OS, |needs| {
        needs.is_empty() || mimic_toolchain::cpu_has(&triple, &cpu, &features, &needs.iter().map(|f| format!("+{f}")).collect::<Vec<_>>().join(",")) == Some(true)
    })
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

#[cfg(test)]
mod tests {
    use super::pick;

    /// A machine with exactly the features of `have` (`+crc,+lse`).
    fn machine(have: &str) -> impl Fn(&[&str]) -> bool + '_ {
        move |needs: &[&str]| needs.iter().all(|f| have.split(',').any(|h| h.strip_prefix('+') == Some(f)))
    }

    // a machine is never given a level it lacks a feature of: the macOS
    // virtual machines of CI have no CRC for LLVM, and an apple-m1 runtime
    // then failed to compile in every release build there (`Cannot select:
    // intrinsic %llvm.aarch64.crc32x`)
    #[test]
    fn a_level_needs_every_feature() {
        let m1 = "+neon,+fp-armv8,+crc,+lse,+rdm,+rcpc,+dotprod,+fullfp16,+aes,+sha2,+sve";
        assert_eq!(pick("aarch64", "macos", machine(m1)), Some("apple-m1"));
        assert_eq!(pick("aarch64", "macos", machine(&m1.replace("+crc", "-crc"))), Some("generic"));
        assert_eq!(pick("aarch64", "macos", machine("")), Some("generic"));
        let v3 = "+cx16,+popcnt,+sse3,+sse4.1,+sse4.2,+ssse3,+sahf,+avx,+avx2,+bmi,+bmi2,+f16c,+fma,+lzcnt,+movbe,+xsave";
        assert_eq!(pick("x86_64", "linux", machine(v3)), Some("x86-64-v3"));
        let v4 = format!("{v3},+avx512f,+avx512bw,+avx512cd,+avx512dq,+avx512vl");
        assert_eq!(pick("x86_64", "linux", machine(&v4)), Some("x86-64-v4"));
        assert_eq!(pick("x86_64", "windows", machine(&format!("{v3},+avx512f,-avx512bw"))), Some("x86-64-v3"));
        assert_eq!(pick("x86_64", "linux", machine(&v3.replace("+avx2", "-avx2"))), Some("x86-64-v2"));
        assert_eq!(pick("x86_64", "linux", machine("+sse2")), None);
        assert_eq!(pick("aarch64", "linux", machine(m1)), Some("neoverse-n1"));
        assert_eq!(pick("aarch64", "windows", machine("+neon,+fp-armv8,+crc")), Some("generic"));
        assert_eq!(pick("riscv64", "linux", machine(m1)), None);
    }

    // this machine: the level chosen is one LLVM's model of its CPU has
    // (asked of LLVM, as for a build)
    #[test]
    fn this_machine_has_its_level() {
        let (triple, cpu, features) = mimic_codegen::host_target();
        if let Some(l) = super::cpu_level()
            && let Some((_, needs)) = super::levels_of(std::env::consts::ARCH, std::env::consts::OS).iter().find(|(n, _)| *n == l)
            && !needs.is_empty()
        {
            let want: Vec<String> = needs.iter().map(|f| format!("+{f}")).collect();
            assert_eq!(mimic_toolchain::cpu_has(&triple, &cpu, &features, &want.join(",")), Some(true), "{cpu} {features}");
        }
        eprintln!("rtpack: {cpu} [{features}] → {:?}", super::cpu_level());
    }
}

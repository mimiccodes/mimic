//! What `mimic --version` prints besides the version: the commit it was
//! built from and the LLVM it links.

use std::process::Command;

fn output(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd).args(args).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

fn main() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    println!("cargo:rerun-if-changed={root}/.git/HEAD");
    println!("cargo:rerun-if-changed={root}/.git/refs/heads");
    println!("cargo:rerun-if-changed={root}/.git/packed-refs");
    let commit = output("git", &["-C", root, "rev-parse", "--short=9", "HEAD"]).unwrap_or_else(|| "unknown commit".into());
    // the LLVM inkwell links: LLVM_SYS_231_PREFIX when set (Windows CI), else `.llvm`
    println!("cargo:rerun-if-env-changed=LLVM_SYS_231_PREFIX");
    let prefix = std::env::var("LLVM_SYS_231_PREFIX").unwrap_or_else(|_| format!("{root}/.llvm"));
    let config = std::path::Path::new(&prefix).join("bin").join(format!("llvm-config{}", std::env::consts::EXE_SUFFIX));
    let llvm = output(&config.to_string_lossy(), &["--version"]).unwrap_or_else(|| "?".into());
    println!("cargo:rustc-env=MIMIC_COMMIT={commit}");
    println!("cargo:rustc-env=MIMIC_LLVM_VERSION={llvm}");
    manual(root);
    runtime_hash(root);
    switches();
    // macOS: `mimic` exports `main` and nothing else. Exported, the LLVM
    // inside it (some 58,000 symbols, thousands of them weak C++ definitions)
    // had the loader look each weak one up in every library at every start:
    // 265 M instructions before `main`, 58 M without (about 0.1 s of every
    // command)
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        println!("cargo:rustc-link-arg-bin=mimic=-Wl,-exported_symbol,_main");
        println!("cargo:rustc-link-arg-bin=mimic=-Wl,-exported_symbol,__mh_execute_header");
    }
}

/// The manual inside `mimic` (`mimic man`): every Markdown page under docs/
/// (the reference), docs/tutorial/ and docs/manual/, embedded in the binary.
fn manual(root: &str) {
    let docs = std::path::Path::new(root).join("docs");
    let mut pages = Vec::new();
    for sub in ["", "tutorial", "manual"] {
        let dir = docs.join(sub);
        println!("cargo:rerun-if-changed={}", dir.display());
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<_> = rd.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "md")).collect();
        files.sort();
        for f in files {
            println!("cargo:rerun-if-changed={}", f.display());
            let rel = if sub.is_empty() { f.file_name().unwrap().to_string_lossy().to_string() } else { format!("{sub}/{}", f.file_name().unwrap().to_string_lossy()) };
            let abs = f.canonicalize().unwrap_or(f);
            pages.push(format!("    ({rel:?}, include_str!({:?})),\n", abs.to_string_lossy()));
        }
    }
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("manual.rs");
    let code = format!("/// (path under docs/, text)\npub const PAGES: &[(&str, &str)] = &[\n{}];\n", pages.concat());
    std::fs::write(out, code).unwrap();
}

/// The runtime's sources (the files the driver embeds), hashed once here:
/// part of the key of the runtime cached for each target and set of flags.
/// Hashed at every build instead, they cost about 10 ms of a one-line
/// program's 0.3 s.
fn runtime_hash(root: &str) {
    let dir = std::path::Path::new(root).join("runtime");
    println!("cargo:rerun-if-changed={}", dir.display());
    // BLAKE3: part of the runtime's cache key, which may one day be shared
    let mut h = blake3::Hasher::new();
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "c" || e == "h")).collect();
    files.push(dir.join("third_party").join("wepoll.c"));
    files.sort();
    for f in files {
        println!("cargo:rerun-if-changed={}", f.display());
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let text = std::fs::read(&f).unwrap_or_default();
        for part in [name.as_bytes(), &text] {
            h.update(&(part.len() as u64).to_le_bytes());
            h.update(part);
        }
    }
    println!("cargo:rustc-env=MIMIC_RUNTIME_HASH={}", &h.finalize().to_hex()[..32]);
}

/// The switches that change the code made, one file each in `switches/`
/// (named after the variable): `CODE_SWITCHES`, sorted. A pull request that
/// adds a switch adds a file and edits no list, so two never conflict.
fn switches() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("switches");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir).expect("crates/mimic-cli/switches").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with("MIMIC_")).collect();
    names.sort();
    let list: String = names.iter().map(|n| format!("    {n:?},\n")).collect();
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("code_switches.rs");
    std::fs::write(out, format!("const CODE_SWITCHES: &[&str] = &[\n{list}];\n")).unwrap();
}

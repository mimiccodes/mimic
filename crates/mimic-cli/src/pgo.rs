//! Profile-guided builds: `mimic build --profile`.
//!
//! The program is built once instrumented (target/instrumented/: LLVM's IR
//! instrumentation counts every branch taken, every loop's trips and every
//! call, the runtime's bitcode included, since it is in the module), run on
//! sample input, and its counts merged into an indexed profile stored in
//! the project: `profile/<name>.profdata` (beside a single file:
//! `profile/<stem>.profdata`). The release build is then made again with
//! the counts, so LLVM knows the hot branches, the long loops and the calls
//! worth inlining. The profile is an input like the sources: every later
//! release build of this machine uses it, and the same sources with the
//! same profile give the same binary. When the code has changed since the
//! profile was made, LLVM ignores the counts of the functions that changed
//! and the build says the profile is out of date.

use crate::driver::{self, Input, Profile};
use crate::report::Report;
use crate::targets::Target;
use crate::toolchain::{self, Toolchain};
use mimic_project::packages;
use mimic_syntax::codes as C;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the profile of `input` is kept: `profile/<name>.profdata` in the
/// project, or `profile/<stem>.profdata` beside a single file.
pub fn stored(input: &Input) -> PathBuf {
    match input {
        Input::Project(p) => p.root.join("profile").join(format!("{}.profdata", input.exe_name())),
        Input::File(f) => {
            let stem = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "main".into());
            f.parent().unwrap_or(Path::new(".")).join("profile").join(format!("{stem}.profdata"))
        }
    }
}

/// `MIMIC_PGO=0`: release builds ignore the profile stored in the project.
pub fn stored_on() -> bool {
    !std::env::var("MIMIC_PGO").is_ok_and(|v| v == "0")
}

/// The stored profile a build optimises with (and its bytes, for the
/// build's key): a release build of an executable for this machine, when
/// the project has one.
pub fn to_use(input: &Input, profile: &Profile, target: &Target) -> Option<(PathBuf, Vec<u8>)> {
    if !profile.release || profile.opt == 0 || profile.instrument || profile.coverage || profile.no_stored_profile || target.name.is_some() || !stored_on() {
        return None;
    }
    // (its real path: `pgo.mim` and `./pgo.mim` are one build)
    let f = stored(input);
    let bytes = fs::read(&f).ok()?;
    Some((fs::canonicalize(&f).unwrap_or(f), bytes))
}

/// Say once that the stored profile no longer matches the code.
pub fn warn_stale(profile: &Path, n: usize) {
    if n > 0 {
        let s = if n == 1 { "" } else { "s" };
        eprintln!(
            "     warning: the profile {} is out of date: {n} function{s} changed since it was made (their counts are ignored); run `mimic build --profile` again",
            crate::shown(profile)
        );
    }
}

/// compiler-rt's profile runtime, built for `target` once and cached: the
/// object files an instrumented program is linked with (they write its
/// counts to `LLVM_PROFILE_FILE` when it ends). Linked as objects, not an
/// archive, so the part that registers the writer is always in.
pub fn profile_runtime(tc: &Toolchain, target: &Target) -> Result<Vec<PathBuf>, String> {
    let cache = packages::cache_dir();
    // (the sources' own hash in the path: after an LLVM upgrade the raw
    // counts must be written as the new reader reads them)
    let version = &blake3::hash(mimic_toolchain::bundle::PROFILE_RT).to_hex()[..16];
    let src = mimic_toolchain::bundle::unpack(mimic_toolchain::bundle::PROFILE_RT, &cache.join("src").join(format!("profile-rt-{version}")))?.join("profile");
    let windows = target.os.starts_with("windows") || target.os == "mingw32" || (target.name.is_none() && cfg!(windows));
    let mut flags: Vec<String> = ["-c", "-O2", "-w", "-fPIC", "-DCOMPILER_RT_HAS_ATOMICS=1"].map(String::from).to_vec();
    if !windows {
        flags.extend(["-DCOMPILER_RT_HAS_FCNTL_LCK=1", "-DCOMPILER_RT_HAS_UNAME=1"].map(String::from));
    }
    flags.push(format!("-I{}", src.join("include").display()));
    let mut files: Vec<&str> = vec![
        "InstrProfiling.c",
        "InstrProfilingInternal.c",
        "InstrProfilingBuffer.c",
        "InstrProfilingMerge.c",
        "InstrProfilingMergeFile.c",
        "InstrProfilingNameVar.c",
        "InstrProfilingVersionVar.c",
        "InstrProfilingWriter.c",
        "InstrProfilingPlatformDarwin.c",
        "InstrProfilingPlatformLinux.c",
        "InstrProfilingPlatformOther.c",
        "InstrProfilingPlatformWindows.c",
        "InstrProfilingFile.c",
        "InstrProfilingUtil.c",
        "InstrProfilingValue.c",
        // (registers the writer when the program starts: a C++ file with
        // one static initialiser, and nothing of the C++ library)
        "InstrProfilingRuntime.cpp",
    ];
    if windows {
        files.push("WindowsMMap.c");
    }
    let base = toolchain::cc(tc, target);
    let base_args: Vec<String> = base.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    let key = mimic_syntax::fnv1a(format!("{version}{}{base_args:?}{flags:?}{files:?}", target.name()).as_bytes());
    let dir = cache.join("profile-rt").join(format!("{}-{key:016x}", target.name()));
    let objects = |d: &Path| -> Vec<PathBuf> { files.iter().map(|f| d.join(Path::new(f).with_extension("o"))).collect() };
    const MARKER: &str = ".complete";
    if mimic_toolchain::jobs::intact(&dir, MARKER) {
        return Ok(objects(&dir));
    }
    // a private directory moved into place whole (other builds may be
    // making the same one)
    let work = cache.join("profile-rt").join(format!(".work-{}", std::process::id()));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    let mut c = toolchain::cc(tc, target);
    c.args(&flags).args(files.iter().map(|f| src.join("lib").join(f))).current_dir(&work);
    toolchain::run_tool(c, "compiling the profile runtime")?;
    mimic_toolchain::jobs::seal(&work, MARKER)?;
    if fs::rename(&work, &dir).is_err() {
        // another build was first: use its copy if it is whole, else this one
        if mimic_toolchain::jobs::intact(&dir, MARKER) {
            let _ = fs::remove_dir_all(&work);
            return Ok(objects(&dir));
        }
        return Ok(objects(&work));
    }
    Ok(objects(&dir))
}

/// How the sample run is made: the program's arguments, the file its
/// standard input reads (none: empty input), and the folder it runs in
/// (none: the current one).
pub struct Sample {
    pub args: Vec<String>,
    pub input: Option<PathBuf>,
    pub dir: Option<PathBuf>,
}

/// The sample run of build.mim (`sample { args = [...] input = "..." }`),
/// unless the command line gives one. build.mim's runs in the project's
/// folder, so its paths are the project's, wherever `mimic` is run from;
/// the command line's runs in the current folder, as its paths were typed.
pub fn sample_of(input: &Input, args: Vec<String>, stdin: Option<PathBuf>) -> Sample {
    if let Input::Project(p) = input
        && args.is_empty()
        && stdin.is_none()
    {
        return Sample { args: p.build.sample_args.clone(), input: p.build.sample_input.as_ref().map(|f| p.root.join(f)), dir: Some(p.root.clone()) };
    }
    Sample { args, input: stdin, dir: None }
}

/// `mimic build --profile`: build the program instrumented, run it on the
/// sample, and store the merged counts in the project. Returns the stored
/// profile's path; the release build made next optimises with it.
pub fn make(input: &Input, release: &Profile, target: &Target, sample: &Sample, quiet: bool) -> Result<PathBuf, Report> {
    let fail = |m: String| Report::plain(&C::BUILD, m);
    if !release.release || release.opt == 0 {
        return Err(fail("--profile makes a release build: it cannot be combined with --debug or opt = 0".into()));
    }
    if target.name.is_some() {
        return Err(fail("--profile runs the program on this machine: it cannot be combined with --target".into()));
    }
    if !input.is_bin() {
        return Err(fail("--profile runs the program: a library has no program to run".into()));
    }
    if !stored_on() {
        return Err(fail("MIMIC_PGO=0 is set: builds would ignore the profile --profile makes".into()));
    }
    let mut prof = release.clone();
    prof.instrument = true;
    if !quiet {
        crate::status("Compiling", format!("{} (instrumented, to count what runs)", input.name()));
    }
    let a = driver::build(input, &prof, target, false, false)?;
    // (a folder of this run's own: two runs at once never share one)
    let raw = a.path.parent().unwrap_or(Path::new(".")).join(format!("raw-{}", std::process::id()));
    let _ = fs::remove_dir_all(&raw);
    fs::create_dir_all(&raw).map_err(|e| fail(format!("cannot create {}: {e}", raw.display())))?;
    if !quiet {
        let shown_args = if sample.args.is_empty() { String::new() } else { format!(" {}", sample.args.join(" ")) };
        let from = sample.input.as_ref().map(|f| format!(" < {}", crate::shown(f))).unwrap_or_default();
        crate::status("Running", format!("{}{shown_args}{from} (the sample run)", crate::shown(&a.path)));
    }
    let stdin = match &sample.input {
        Some(f) => Stdio::from(fs::File::open(f).map_err(|e| fail(format!("cannot read the sample input {}: {e}", f.display())))?),
        None => Stdio::null(),
    };
    let mut cmd = Command::new(&a.path);
    if let Some(d) = &sample.dir {
        cmd.current_dir(d);
    }
    let mut child = cmd
        .args(&sample.args)
        .env("LLVM_PROFILE_FILE", raw.join("run-%p.profraw"))
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(format!("cannot run {}: {e}", a.path.display())))?;
    // the program's own errors shown; not the profile runtime's notes that
    // it kept no more targets of a call (the rest are still counted)
    // (read to the end as bytes: a line that is not UTF-8 is shown as it
    // can be, and the pipe stays open until the program ends)
    if let Some(mut err) = child.stderr.take() {
        use std::io::Read;
        let mut text = Vec::new();
        let _ = err.read_to_end(&mut text);
        for line in text.split(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(line);
            if !line.is_empty() && !line.starts_with("LLVM Profile Warning: Unable to track new values") {
                eprintln!("{line}");
            }
        }
    }
    let status = child.wait().map_err(|e| fail(format!("cannot run {}: {e}", a.path.display())))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&raw);
        return Err(fail(format!("the sample run failed ({status}); a profile is made from a run that succeeds")));
    }
    let mut runs: Vec<PathBuf> = fs::read_dir(&raw)
        .map_err(|e| fail(format!("cannot read {}: {e}", raw.display())))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "profraw"))
        .collect();
    runs.sort();
    if runs.is_empty() {
        let _ = fs::remove_dir_all(&raw);
        return Err(fail("the sample run wrote no counts (did the program end by itself?)".into()));
    }
    let out = stored(input);
    if let Some(d) = out.parent() {
        fs::create_dir_all(d).map_err(|e| fail(format!("cannot create {}: {e}", d.display())))?;
    }
    let tmp = mimic_toolchain::jobs::temp_beside(&out);
    let merged = mimic_toolchain::profdata_merge(&runs, &tmp).and_then(|()| fs::rename(&tmp, &out).map_err(|e| format!("cannot write {}: {e}", out.display())));
    let _ = fs::remove_dir_all(&raw);
    if let Err(e) = merged {
        let _ = fs::remove_file(&tmp);
        return Err(fail(e));
    }
    if !quiet {
        crate::status("Profile", format!("→ {} (keep it with the sources: builds use it)", crate::shown(&out)));
    }
    Ok(out)
}

/// `mimic build` as this command was given, without `--profile`, its
/// `--input` and the sample's arguments, in a new process: the build with
/// the profile just stored. Its report (the artifacts' JSON, when
/// `--emit-json` was given) is passed on as it is, and this process ends
/// with its exit status.
pub fn build_again() -> Result<std::convert::Infallible, Report> {
    // (as the system gave them: an argument need not be UTF-8)
    let mut args: Vec<std::ffi::OsString> = Vec::new();
    let mut it = std::env::args_os().skip(1);
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--profile") => {}
            Some("--input") => {
                it.next();
            }
            Some("--") => break,
            Some(s) if s.starts_with("--input=") => {}
            _ => args.push(a),
        }
    }
    let me = std::env::current_exe().map_err(|e| Report::plain(&C::BUILD, e.to_string()))?;
    let status = Command::new(me).args(&args).status().map_err(|e| Report::plain(&C::BUILD, format!("cannot build again with the profile: {e}")))?;
    std::process::exit(status.code().unwrap_or(1));
}

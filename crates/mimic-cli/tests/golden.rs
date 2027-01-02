//! Golden tests: every `tests/fixtures/run/*.mim` is compiled and run through the
//! real `mimic` binary and its stdout compared with the `.out` file next to it.
//! `tests/fixtures/fail/*.mim` must fail with the message in their first line.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixtures(kind: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(kind);
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "mim")).collect();
    v.sort();
    // MIMIC_FIXTURES=a,b: only the fixtures of those names (tools/quick-test)
    if let Ok(only) = std::env::var("MIMIC_FIXTURES") {
        let only: Vec<&str> = only.split(',').map(str::trim).collect();
        v.retain(|p| p.file_stem().is_some_and(|s| only.contains(&&*s.to_string_lossy())));
    }
    v
}

/// The items this run is responsible for: with `MIMIC_SHARD=k/n` in the
/// environment (CI splits the fixture tests across jobs), every n-th item
/// starting at k; all of them without it. `tools/shard-tests.py` runs the
/// tests that go through the fixtures in every shard and shares the others.
fn shard<T>(items: Vec<T>) -> Vec<T> {
    let Some((k, n)) = std::env::var("MIMIC_SHARD").ok().and_then(|s| {
        let (k, n) = s.split_once('/')?;
        Some((k.parse::<usize>().ok()?, n.parse::<usize>().ok()?))
    }) else {
        return items;
    };
    assert!(n > 0 && k < n, "MIMIC_SHARD is k/n with k < n");
    items.into_iter().enumerate().filter(|(i, _)| i % n == k).map(|(_, x)| x).collect()
}

/// A file's `file:` URI, as editors send it (no `\\?\` prefix on Windows).
fn file_uri(p: &Path) -> String {
    let s = p.canonicalize().unwrap().display().to_string();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
    if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
}

/// Stop a server that stops answering: after `secs` seconds it is killed,
/// so a read waiting for it fails instead of hanging the test run.
fn watchdog(child: std::process::Child, secs: u64) -> (std::sync::Arc<std::sync::Mutex<std::process::Child>>, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let child = Arc::new(Mutex::new(child));
    let done = Arc::new(AtomicBool::new(false));
    let (c, d) = (child.clone(), done.clone());
    std::thread::spawn(move || {
        for _ in 0..secs * 4 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if d.load(Ordering::SeqCst) {
                return;
            }
        }
        eprintln!("the server did not answer for {secs} s: stopping it");
        let _ = c.lock().unwrap().kill();
    });
    (child, done)
}

fn mimic() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mimic"));
    // keep the runtime cache and run directories out of the user's ~/.mimic
    c.env("MIMIC_HOME", std::env::temp_dir().join("mimic-golden-home"));
    c
}

/// Does a fixture depend on time, threads or the network (it sleeps,
/// times itself, serves on a port)? Those run one at a time, after the
/// others, with nothing else of run_fixtures beside them.
fn runs_alone(src: &str) -> bool {
    ["time::clock", "time::sleep", "time::now", "usleep", "thread", "tcp::", "udp::", "http::", "ws::", "tls::", "listen("].iter().any(|w| src.contains(w))
}

/// The run fixtures this CI shard runs (MIMIC_SHARD=k/n), shared by their
/// time: tests/fixtures/slow-fixtures.txt lists the slow ones (seconds, a
/// name), the others count as 8 s; those that run alone count whole, the
/// others a quarter (they run four at a time). Longest first, each goes to
/// the shard with the least so far: the same split on every machine.
fn shard_by_time(items: Vec<PathBuf>) -> Vec<PathBuf> {
    let Some((k, n)) = std::env::var("MIMIC_SHARD").ok().and_then(|s| {
        let (k, n) = s.split_once('/')?;
        Some((k.parse::<usize>().ok()?, n.parse::<usize>().ok()?))
    }) else {
        return items;
    };
    assert!(n > 0 && k < n, "MIMIC_SHARD is k/n with k < n");
    let listed = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/slow-fixtures.txt")).unwrap_or_default();
    let secs: std::collections::HashMap<&str, f64> = listed.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' ')).filter_map(|(s, name)| Some((name.trim(), s.parse().ok()?))).collect();
    let mut cost: Vec<(f64, PathBuf)> = items
        .into_iter()
        .map(|f| {
            let s = f.file_stem().and_then(|s| secs.get(&*s.to_string_lossy()).copied()).unwrap_or(8.0);
            let alone = runs_alone(&std::fs::read_to_string(&f).unwrap_or_default());
            (if alone { s } else { s / 4.0 }, f)
        })
        .collect();
    cost.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut load = vec![0.0f64; n];
    let mut mine = Vec::new();
    for (c, f) in cost {
        let to = (0..n).min_by(|&a, &b| load[a].total_cmp(&load[b]).then(a.cmp(&b))).unwrap();
        load[to] += c;
        if to == k {
            mine.push(f);
        }
    }
    mine.sort();
    mine
}

/// How many fixtures run at once: MIMIC_FIXTURE_JOBS, else one per core.
fn fixture_jobs() -> usize {
    std::env::var("MIMIC_FIXTURE_JOBS").ok().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Run `each` over the items, `fixture_jobs()` at a time (each item's own
/// runs in order), then the items `alone` picks one at a time, after the
/// rest. With MIMIC_FIXTURE_TIMES=<file>, each item's seconds are added to
/// that file (`<secs> <name>`), for balancing the shards.
fn run_pooled(items: Vec<PathBuf>, alone: impl Fn(&Path) -> bool, each: impl Fn(&Path) -> Vec<String> + Sync) -> Vec<String> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (solo, pooled): (Vec<_>, Vec<_>) = items.into_iter().partition(|f| alone(f));
    let failures = Mutex::new(Vec::new());
    let times = Mutex::new(Vec::new());
    let one = |f: &Path| {
        let t = std::time::Instant::now();
        let mut fails = each(f);
        times.lock().unwrap().push((t.elapsed().as_secs_f64(), f.file_name().unwrap().to_string_lossy().to_string()));
        failures.lock().unwrap().append(&mut fails);
    };
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..fixture_jobs().min(pooled.len()) {
            s.spawn(|| {
                while let Some(f) = pooled.get(next.fetch_add(1, Ordering::SeqCst)) {
                    one(f);
                }
            });
        }
    });
    for f in &solo {
        one(f);
    }
    if let Ok(path) = std::env::var("MIMIC_FIXTURE_TIMES") {
        use std::io::Write;
        let mut times = times.into_inner().unwrap();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        if let Ok(mut out) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            for (secs, name) in times {
                let _ = writeln!(out, "{secs:.1} {name}");
            }
        }
    }
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    failures
}

#[test]
fn run_fixtures() {
    // (one fixture per core at a time, those that depend on time, threads or
    // the network alone after them: each run sees the environment it did)
    let failures = run_pooled(shard_by_time(fixtures("run")), |f| runs_alone(&std::fs::read_to_string(f).unwrap_or_default()), |f| {
        let mut failures = Vec::new();
        // (profile, env): the third run forces every kernel through the thread pool, one element
        // per chunk, with the leak check on. The last runs everything natively:
        // nets and native code must agree on every program.
        type Run<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);
        let runs: [Run; 5] = [
            (&["--debug"], &[]),
            // (the Mimic IR verified after each of its passes: a pass that
            // leaves it ill-formed stops the build, naming the pass)
            (&["--release"], &[("MIMIC_IR_VERIFY", "1")]),
            (&["--debug"], &[("MIMIC_THREADS", "8"), ("MIMIC_PAR_GRAIN", "1")]),
            // (and every map the GPU can do on the GPU, where there is one)
            (&["--release"], &[("MIMIC_THREADS", "1"), ("MIMIC_GPU", "always")]),
            (&["--debug", "--no-net"], &[]),
        ];
        for (k, (profile, env)) in runs.into_iter().enumerate() {
            // each run gets its own temporary directory: file tests cannot collide
            let tmp = std::env::temp_dir().join(format!("mimic-golden-{}-{k}-{}", std::process::id(), f.file_stem().unwrap().to_string_lossy()));
            std::fs::create_dir_all(&tmp).unwrap();
            let out = mimic().arg("run").arg(f).args(profile).envs(env.iter().copied()).env("TMPDIR", &tmp).output().unwrap();
            let _ = std::fs::remove_dir_all(&tmp);
            let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
            let got = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() || got != want || stderr.contains("leak") {
                failures.push(format!("{} {profile:?} {env:?} ({})\n--- want\n{want}--- got\n{got}--- stderr\n{stderr}", f.display(), out.status));
            }
        }
        failures
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// tests/fixtures/llvm: programs whose optimised LLVM code is checked, a
/// release build's `--emit-ir`. Each `// llvm-moves: f` line names a
/// function (kept whole by MIMIC_LLVM_KEEP, every specialisation of it)
/// whose code must be moves between registers only: no call, load, store,
/// stack slot or branch, so no check either (swizzles, 0.4.7). The
/// program's output is its `.out`, as for run/. A `// llvm-has: f | text`
/// line wants `text` in the code of some function `f` or one of its kernels
/// (or in the metadata that code names)
/// (`urem <16 x i32>`: a remainder on 16 lanes); such a line stands alone
/// when the file has no `llvm-moves` line. A `// llvm-lacks: f | text` line
/// wants `text` in none of them (a call of the runtime inlined away).
#[test]
fn llvm_fixtures() {
    let mut failures = Vec::new();
    for f in shard(fixtures("llvm")) {
        let src = std::fs::read_to_string(&f).unwrap();
        let names: Vec<&str> = src.lines().filter_map(|l| l.strip_prefix("// llvm-moves: ")).map(str::trim).collect();
        let pairs = |prefix: &str| -> Vec<(String, String)> {
            src.lines().filter_map(|l| l.strip_prefix(prefix)).filter_map(|l| l.split_once('|')).map(|(a, b)| (a.trim().to_string(), b.trim().to_string())).collect()
        };
        let (has, lacks) = (pairs("// llvm-has: "), pairs("// llvm-lacks: "));
        assert!(!names.is_empty() || !has.is_empty() || !lacks.is_empty(), "{}: no `// llvm-moves: f`, `// llvm-has: f | text` or `// llvm-lacks: f | text` line", f.display());
        let keep: Vec<&str> = names.iter().copied().chain(has.iter().chain(&lacks).map(|h| h.0.as_str())).collect();
        let out = mimic().args(["build", "--release", "--emit-ir"]).arg(&f).env("MIMIC_LLVM_KEEP", keep.join(",")).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        let Some(exe) = text.lines().find_map(|l| l.split_once("Finished executable → ").map(|(_, p)| PathBuf::from(p.trim()))) else {
            failures.push(format!("{}: no executable\n{text}", f.display()));
            continue;
        };
        let ll = std::fs::read_to_string(exe.with_extension("ll")).unwrap_or_default();
        for name in &names {
            // `define … @<symbol>$<types>(…) … {` … `}`, the symbol ending in the name
            let mut found = 0;
            let mut lines = ll.lines();
            while let Some(l) = lines.next() {
                let Some(at) = l.strip_prefix("define ").and_then(|d| d.split_once('@')).map(|(_, r)| r.trim_start_matches('"')) else { continue };
                let sym = at.split('$').next().unwrap_or("");
                if !(sym == *name || sym.ends_with(&format!(".{name}")) || sym.ends_with(&format!("_{name}"))) || !at.contains('$') {
                    continue;
                }
                found += 1;
                for body in lines.by_ref().take_while(|b| *b != "}") {
                    let op = body.trim_start().split_once(" = ").map_or(body.trim_start(), |(_, r)| r);
                    let word = op.split_whitespace().find(|w| !matches!(*w, "tail" | "musttail" | "notail" | "fast" | "nnan" | "ninf" | "nsz" | "arcp" | "contract" | "afn" | "reassoc")).unwrap_or("");
                    if matches!(word, "call" | "invoke" | "load" | "store" | "alloca" | "br" | "switch" | "unreachable") {
                        failures.push(format!("{}: `{name}` is not register moves only: {}", f.display(), body.trim()));
                    }
                }
            }
            if found == 0 {
                failures.push(format!("{}: no function `{name}` in the LLVM code ({})", f.display(), exe.with_extension("ll").display()));
            }
        }
        for (want, (name, text)) in has.iter().map(|h| (true, h)).chain(lacks.iter().map(|h| (false, h))) {
            // (Windows on Arm aligns no block inside a function: its unwind
            // tables need each function's length when assembling, dispatch.rs)
            if text == "llvm.loop.align" && cfg!(all(windows, target_arch = "aarch64")) {
                continue;
            }
            // the defines whose symbol (before its first `$`) ends in the name, with their kernels
            // (and the metadata those functions name, `!llvm.loop !20` and
            // what `!20` names in turn: printed apart, after the functions)
            let mut seen = false;
            let mut found = false;
            let mut cur = false;
            let mut refs: Vec<String> = Vec::new();
            let md_refs = |l: &str, out: &mut Vec<String>| {
                for (k, _) in l.match_indices('!') {
                    let n: String = l[k + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
                    if !n.is_empty() && !out.contains(&n) {
                        out.push(n);
                    }
                }
            };
            for l in ll.lines() {
                if let Some(at) = l.strip_prefix("define ").and_then(|d| d.split_once('@')).map(|(_, r)| r.trim_start_matches('"')) {
                    let sym = at.split('$').next().unwrap_or("");
                    cur = sym == name || sym.ends_with(&format!(".{name}")) || sym.ends_with(&format!("_{name}"));
                    found |= cur;
                } else if l == "}" {
                    cur = false;
                } else if cur {
                    seen |= l.contains(text.as_str());
                    md_refs(l, &mut refs);
                }
            }
            let defs: std::collections::HashMap<String, &str> = ll.lines().filter_map(|l| l.strip_prefix('!')).filter_map(|l| l.split_once(" = ").map(|(n, d)| (n.to_string(), d))).filter(|(n, _)| n.chars().all(|c| c.is_ascii_digit())).collect();
            let mut k = 0;
            while !seen && k < refs.len() {
                if let Some(d) = defs.get(&refs[k]) {
                    seen = d.contains(text.as_str());
                    md_refs(d, &mut refs);
                }
                k += 1;
            }
            if !found {
                failures.push(format!("{}: no function `{name}` in the LLVM code ({})", f.display(), exe.with_extension("ll").display()));
            } else if want && !seen {
                failures.push(format!("{}: no `{text}` in `{name}`'s LLVM code ({})", f.display(), exe.with_extension("ll").display()));
            } else if !want && seen {
                failures.push(format!("{}: `{text}` still in `{name}`'s LLVM code ({})", f.display(), exe.with_extension("ll").display()));
            }
        }
        let run = std::process::Command::new(&exe).output().unwrap();
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
        if String::from_utf8_lossy(&run.stdout) != want {
            failures.push(format!("{}: output\n--- want\n{want}--- got\n{}", f.display(), String::from_utf8_lossy(&run.stdout)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A release build's LLVM code is the same byte for byte on one thread
/// and on many: the compiler's own threads (checking, inference, the
/// rewrites of each function) change how fast it is, never what it makes.
/// (Each program copied to a folder of its own first, so that no other test
/// builds into the same place meanwhile; `swizzle_moves` built more often,
/// as its swizzles once came out unrewritten on some builds in Windows.)
#[test]
fn builds_the_same_on_any_number_of_threads() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("mimic-golden-same-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    for (name, src, threads) in [
        ("swizzle_moves", "tests/fixtures/llvm/swizzle_moves.mim", &[1, 16, 4, 16, 16, 8, 16][..]),
        ("lu", "bench/lu/main.mim", &[1, 16, 4][..]),
        ("json", "bench/json/main.mim", &[1, 16, 4][..]),
        ("huffman", "bench/huffman/main.mim", &[1, 16, 4][..]),
    ] {
        // (named apart from the standard modules: a `json.mim` hides `json`)
        let f = dir.join(format!("same_{name}.mim"));
        std::fs::copy(root.join(src), &f).unwrap();
        let mut first: Option<(usize, String)> = None;
        for &t in threads {
            let out = mimic().args(["build", "--release", "--emit-ir"]).arg(&f).env("MIMIC_THREADS", t.to_string()).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
            let Some(exe) = text.lines().find_map(|l| l.split_once("Finished executable → ").map(|(_, p)| PathBuf::from(p.trim()))) else {
                failures.push(format!("{name} on {t} threads: no executable\n{text}"));
                break;
            };
            let ll = std::fs::read_to_string(exe.with_extension("ll")).unwrap();
            match &first {
                None => first = Some((t, ll)),
                Some((t0, ll0)) if *ll0 != ll => {
                    let (k, (a, b)) = ll0.lines().zip(ll.lines()).enumerate().find(|(_, (a, b))| a != b).unwrap_or((0, ("(a line less)", "")));
                    failures.push(format!("{name}: the LLVM code on {t} threads is not the one on {t0}: line {}\n  {a}\n  {b}", k + 1));
                }
                Some(_) => {}
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fail_fixtures() {
    let mut failures = Vec::new();
    for f in shard(fixtures("fail")) {
        let src = std::fs::read_to_string(&f).unwrap();
        let first = src.lines().next().unwrap();
        if let Some(w) = first.strip_prefix("// expect-panic: ") {
            // as built, and on 8 threads with one element per chunk: a stop
            // in a parallel pass names what one core meets first
            // (with a time limit: a stop waiting for chunks that will never
            // finish hangs, it does not fail)
            for (k, env) in [&[][..], &[("MIMIC_THREADS", "8"), ("MIMIC_PAR_GRAIN", "1")][..]].into_iter().enumerate() {
                let errf = std::env::temp_dir().join(format!("mimic-golden-panic-{}-{k}-{}", std::process::id(), f.file_stem().unwrap().to_string_lossy()));
                let mut child = mimic()
                    .arg("run")
                    .arg(&f)
                    .envs(env.iter().copied())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::fs::File::create(&errf).unwrap())
                    .spawn()
                    .unwrap();
                let start = std::time::Instant::now();
                let status = loop {
                    if let Some(s) = child.try_wait().unwrap() {
                        break Some(s);
                    }
                    if start.elapsed() > std::time::Duration::from_secs(120) {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                };
                let stderr = std::fs::read_to_string(&errf).unwrap_or_default();
                let _ = std::fs::remove_file(&errf);
                match status {
                    None => failures.push(format!("{} {env:?}: still running after 120 s (a stop that hangs)\n{stderr}", f.display())),
                    Some(s) if s.success() || !stderr.contains(w) => {
                        failures.push(format!("{} {env:?}: expected a panic containing {w:?}, got status {:?}\n{stderr}", f.display(), s.code()))
                    }
                    _ => {}
                }
            }
            continue;
        }
        let w = first.strip_prefix("// expect-error: ").unwrap_or_else(|| panic!("{}: missing `// expect-error:` or `// expect-panic:` header", f.display()));
        let (code, msg) = w.split_once(' ').unwrap();
        assert!(code.starts_with('E'), "{}: the expect-error header starts with the error code", f.display());
        // human output: `error[E0123]: message`
        let out = mimic().arg("check").arg(&f).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || !stderr.contains(&format!("error[{code}]")) || !stderr.contains(msg) {
            failures.push(format!("{}: expected error[{code}] containing {msg:?}, got status {:?}\n{stderr}", f.display(), out.status.code()));
        }
        // JSON output: the same diagnostic, with a location inside the file
        let out = mimic().args(["check", "--emit-json"]).arg(&f).output().unwrap();
        let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
            Ok(v) => v,
            Err(e) => {
                failures.push(format!("{}: --emit-json is not JSON ({e}): {}", f.display(), String::from_utf8_lossy(&out.stdout)));
                continue;
            }
        };
        let found = v["diagnostics"].as_array().unwrap().iter().any(|d| {
            d["code"] == code && d["message"].as_str().unwrap().contains(msg) && d["location"]["start"]["line"].as_u64().unwrap_or(0) > 0
        });
        if out.status.success() || v["success"] != false || v["schema"] != 1 || !found {
            failures.push(format!("{}: JSON lacks {code} {msg:?}: {v}", f.display()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `--verify-opt`: the run fixtures of bytes, views, slices and narrow
/// numbers print the same in a release build whose optimisations check
/// what they assume (none of them is wrong there).
#[test]
fn verify_opt_fixtures() {
    let mut failures = Vec::new();
    for f in shard(fixtures("run")) {
        let name = f.file_stem().unwrap().to_string_lossy().to_string();
        if !["byte", "view", "slice", "narrow", "sized"].iter().any(|k| name.contains(k)) {
            continue;
        }
        let out = mimic().arg("run").arg(&f).arg("--verify-opt").output().unwrap();
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
        let got = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || got != want {
            failures.push(format!("{} --verify-opt\n--- want\n{want}--- got\n{got}--- stderr\n{}", f.display(), String::from_utf8_lossy(&out.stderr)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `--verify-opt` catches a wrong decision: with every map writing bytes
/// taken as proven on purpose (MIMIC_DEBUG_BREAK=bytes), a release build
/// stores 299 as 43 and prints a wrong sum; `--verify-opt` stops at the
/// first number that is not a byte, naming the optimisation and the line.
#[test]
fn verify_opt_names_a_wrong_narrowing() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-verify-opt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("main.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n    let n = parse_int(\"40\") else { 0 }\n    let b: [u8] = ⍳ n ¨ (i => i * 13 % 300)\n    print(+/ b)\n}\n").unwrap();
    let right = mimic().arg("run").arg(&f).arg("--release").output().unwrap();
    assert!(!right.status.success() && String::from_utf8_lossy(&right.stderr).contains("byte"), "a number that is not a byte stops the program: {}", String::from_utf8_lossy(&right.stderr));
    let broken = mimic().arg("run").arg(&f).arg("--verify-opt").env("MIMIC_DEBUG_BREAK", "bytes").output().unwrap();
    let err = String::from_utf8_lossy(&broken.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!broken.status.success() && err.contains("--verify-opt: byte narrowing") && err.contains("main::main`") && err.contains("line 5"), "{err}");
}

/// A crash says where it happened, in debug and release builds: a panic
/// as `file:line: message` with the values (the index and the length, the
/// message given to `panic`), a stack overflow with the function it was in.
#[test]
fn crash_messages() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-crash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "oob.mim",
            "module main\n\nfn pick(xs: [i64], i: i64) -> i64 {\n    xs[i]\n}\n\nfn main() {\n    let n = parse_int(\"3\") else { 0 }\n    print(pick(⍳ n, n + 2))\n}\n",
            &["mimic panic: oob.mim:4: index 5 out of bounds for length 3"],
        ),
        (
            "div.mim",
            "module main\n\nfn ratio(a: i64, b: i64) -> i64 {\n    a div b\n}\n\nfn main() {\n    let n = parse_int(\"0\") else { 1 }\n    print(ratio(10, n))\n}\n",
            &["mimic panic: div.mim:4: integer division by zero"],
        ),
        (
            "told.mim",
            "module main\n\nfn main() {\n    let n = parse_int(\"7\") else { 0 }\n    if n > 5 {\n        panic(\"too big: {n}\")\n    }\n    print(n)\n}\n",
            &["mimic panic: told.mim:6: too big: 7"],
        ),
        (
            "deep.mim",
            "module main\n\nfn down(n: i64) -> i64 {\n    if n == 0 { 0 } else {\n        let r = down(n - 1)\n        r ^ (r >> 1) + n\n    }\n}\n\nfn main() {\n    let n = parse_int(\"1000000000\") else { 0 }\n    print(down(n))\n}\n",
            &["stack overflow", "main::down (deep.mim:3)"],
        ),
    ];
    let mut failures = Vec::new();
    for (name, src, want) in cases {
        std::fs::write(dir.join(name), src).unwrap();
        for release in [false, true] {
            let mut c = mimic();
            c.current_dir(&dir).arg("run").arg(name);
            if release {
                c.arg("--release");
            }
            let out = c.output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            // (Windows: a release build's stack overflow is only known to
            // fail, not yet to say so)
            let want: Vec<&&str> = want.iter().filter(|_| !(cfg!(windows) && release && *name == "deep.mim")).collect();
            if out.status.success() || !want.iter().all(|w| err.contains(**w)) {
                failures.push(format!("{name} (release: {release}): want {want:?}, got status {:?}\n{err}", out.status.code()));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `mimic explain E0401` prints the code's long explanation (the manual's
/// page), exactly as tests/fixtures/explain/E0401.txt holds it.
#[test]
fn explain_golden() {
    let out = mimic().args(["explain", "E0401"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    let want = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/explain/E0401.txt")).unwrap();
    assert_eq!(text.replace("\r\n", "\n"), want.replace("\r\n", "\n"), "mimic explain E0401");
    let bad = mimic().args(["explain", "E9999"]).output().unwrap();
    assert!(String::from_utf8_lossy(&bad.stderr).contains("no error code"));
}

/// `xs[k ‥ k + 3]` is `xs[(k ‥ k) + 3]`, an empty slice: a warning where
/// it is written (E0215), none for the bound or the range in parentheses
/// (tests/fixtures/run/slice_range_sum.mim runs all three).
#[test]
fn slice_range_sum_warns() {
    let f = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/run/slice_range_sum.mim");
    let out = mimic().arg("check").arg(&f).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(err.matches("warning[E0215]").count(), 1, "one warning, at `xs[k ‥ k + 3]`: {err}");
    assert!(err.contains("a ‥ (b + c)") && err.contains(":13:"), "{err}");
}

/// `mimic check --fix` applies machine-applicable fixes and leaves the rest.
#[test]
fn check_fix() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-fix-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("fixme.mim");
    std::fs::write(
        &f,
        "module main\n\nmodule util {\n    fn double(x) { x * 2 }\n}\n\nextern \"C\" { fn puts(s: cstr) -> i32 }\n\nfn main() {\n    let n = 1\n    n = util::double(n)\n    c::puts(\"hi\")\n    print(n)\n}\n",
    )
    .unwrap();
    let out = mimic().args(["check", "--fix", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["fixed"], 3, "{v}");
    let fixed = std::fs::read_to_string(&f).unwrap();
    assert!(fixed.contains("    pub fn double(x)"), "{fixed}");
    assert!(fixed.contains("    let mut n = 1"), "{fixed}");
    assert!(fixed.contains("    unsafe { c::puts(\"hi\") }"), "{fixed}");
    let out = mimic().arg("run").arg(&f).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n2\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Fix suggestions carry exact edits in the JSON output.
#[test]
fn json_fix_suggestions() {
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fail/unresolved_suggest.mim");
    let out = mimic().args(["check", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let d = &v["diagnostics"][0];
    assert_eq!(d["name"], "unresolved-name");
    assert_eq!(d["location"]["text"], "totl");
    let fx = &d["fixes"][0];
    assert_eq!(fx["applicability"], "maybe-incorrect");
    assert_eq!(fx["edits"][0]["replacement"], "total");
    assert_eq!(fx["edits"][0]["location"]["text"], "totl");
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fail/arg_type.mim");
    let out = mimic().args(["check", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let d = &v["diagnostics"][0];
    assert_eq!(d["location"]["text"], "\"ten\"", "errors point at the argument");
    assert_eq!(d["labels"][0]["location"]["text"], "x", "and label the parameter");
}

/// The Workbench engine (`mimic query`): names, references, effects, C
/// headers, and edits sent through `--serve` that override the disk.
#[test]
fn query_engine() {
    use std::io::{BufRead, BufReader, Write};
    let dir = std::env::temp_dir().join(format!("mimic-golden-query-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("q.mim");
    let src = "module main\n\ntrusted extern \"C\" pure include \"math.h\"\n\n// twice the value\nfn double(x: f64) -> f64 { x × 2.0 }\n\nfn main() {\n    let y = double(3.0)\n    print(y + c::sqrt(y))\n    print(double(y))\n}\n";
    std::fs::write(&f, src).unwrap();
    let q = |args: &[&str]| -> serde_json::Value {
        let out = mimic().arg("query").arg("--in").arg(&f).args(args).output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
    };
    let file = format!("file={}", f.display());
    let v = q(&["check"]);
    assert_eq!(v["success"], true, "{v}");
    // `double` on line 9, column 13: its definition, with its comment
    let v = q(&["definition", &file, "line=9", "column=13"]);
    assert_eq!(v["path"], "double", "{v}");
    assert_eq!(v["doc"], "twice the value");
    assert_eq!(v["signature"], "fn double(x: f64) -> f64");
    assert_eq!(v["location"]["line"], 6);
    assert_eq!(v["location"]["column"], 4);
    let v = q(&["references", "name=double"]);
    assert_eq!(v.as_array().unwrap().len(), 2, "{v}");
    let v = q(&["hover", &file, "line=9", "column=13"]);
    assert_eq!(v["effects"], "pure", "{v}");
    // a local: `y` used on line 10 is the `let y` of line 9
    let v = q(&["hover", &file, "line=10", "column=11"]);
    assert_eq!(v["kind"], "local", "{v}");
    assert_eq!(v["location"]["line"], 9);
    assert_eq!(v["location"]["column"], 9);
    // a C function knows its header
    let v = q(&["hover", &file, "line=10", "column=20"]);
    assert_eq!(v["header"], "math.h", "{v}");
    let v = q(&["symbols", "query=dou", "package=q"]);
    assert_eq!(v["total"], 1, "{v}");
    let v = q(&["frobnicate"]);
    assert!(v["error"].as_str().unwrap().contains("unknown method"), "{v}");

    // the editor's text wins over the disk; the last good index stays
    let mut child = mimic()
        .args(["query", "--serve", "--in"])
        .arg(&f)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |req: serde_json::Value| -> serde_json::Value {
        writeln!(input, "{req}").unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let path = f.display().to_string();
    let r = ask(serde_json::json!({ "id": 1, "method": "check" }));
    assert_eq!(r["id"], 1);
    assert_eq!(r["result"]["success"], true, "{r}");
    let broken = src.replace("print(double(y))", "print(dubble(y))");
    let r = ask(serde_json::json!({ "id": 2, "method": "change", "params": { "file": path, "text": broken } }));
    assert_eq!(r["result"]["success"], false, "{r}");
    assert_eq!(r["result"]["stale_index"], true);
    assert_eq!(r["result"]["diagnostics"][0]["code"], "E0303", "{r}");
    let r = ask(serde_json::json!({ "id": 3, "method": "definition", "params": { "file": path, "line": 9, "column": 13 } }));
    assert_eq!(r["result"]["path"], "double", "lookups still work: {r}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), src, "the disk is never written");
    let r = ask(serde_json::json!({ "id": 4, "method": "close", "params": { "file": path } }));
    assert_eq!(r["result"]["success"], true, "{r}");
    writeln!(input, "{{\"method\": \"exit\"}}").unwrap();
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Libraries from git: pinned to a tag (`rev`), several versions installed
/// side by side, and `mimic install` in a project restoring the commit
/// mod.mim locked when mim.mim pins none.
#[test]
fn git_dependencies() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-git-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let home = dir.join("home");
    let m = || {
        let mut c = mimic();
        c.env("MIMIC_HOME", &home);
        c
    };
    let git = |args: &[&str], cwd: &Path| {
        let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).current_dir(cwd).output().unwrap();
        assert!(ok.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&ok.stderr));
    };
    // a library with three versions: v1.0.0 and v2.0.0 tagged, then one more commit
    let lib = dir.join("greet");
    assert!(m().args(["create", "greet", "--lib"]).current_dir(&dir).status().unwrap().success());
    git(&["init", "-q", "-b", "main"], &lib);
    for (word, tag) in [("hello", Some("v1.0.0")), ("howdy", Some("v2.0.0")), ("hey", None)] {
        std::fs::write(lib.join("src/lib.mim"), format!("module lib\n\npub fn hello() {{\n    print(\"{word} from greet\")\n}}\n")).unwrap();
        git(&["add", "-A"], &lib);
        git(&["commit", "-qm", word], &lib);
        if let Some(t) = tag {
            git(&["tag", t], &lib);
        }
    }
    let app = dir.join("app");
    assert!(m().args(["create", "app"]).current_dir(&dir).status().unwrap().success());
    std::fs::write(app.join("src/main.mim"), "module main\n\nfn main() { greet::hello() }\n").unwrap();
    let url = lib.display().to_string().replace('\\', "/");
    let manifest = std::fs::read_to_string(app.join("mim.mim")).unwrap();
    let with_dep = |rev: Option<&str>| {
        let dep = match rev {
            Some(r) => format!("dependencies {{\n    greet = {{ git = \"{url}\", rev = \"{r}\" }}\n}}"),
            None => format!("dependencies {{\n    greet = {{ git = \"{url}\" }}\n}}"),
        };
        let start = manifest.find("dependencies {").unwrap();
        let end = start + manifest[start..].find('}').unwrap() + 1;
        std::fs::write(app.join("mim.mim"), format!("{}{dep}{}", &manifest[..start], &manifest[end..])).unwrap();
    };
    let run = || {
        let out = m().arg("run").current_dir(&app).output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout), if out.status.success() { String::new() } else { String::from_utf8_lossy(&out.stderr).to_string() })
    };
    // pinned to v1.0.0: missing until `mimic install`
    with_dep(Some("v1.0.0"));
    assert!(run().contains("mimic install"), "the error says how to get it");
    assert!(m().arg("install").current_dir(&app).status().unwrap().success());
    assert_eq!(run(), "hello from greet\n");
    // v2.0.0 next to it
    with_dep(Some("v2.0.0"));
    assert!(m().arg("install").current_dir(&app).status().unwrap().success());
    assert_eq!(run(), "howdy from greet\n");
    assert!(home.join("libraries/greet@v1.0.0").is_dir() && home.join("libraries/greet@v2.0.0").is_dir());
    // no pin: `mimic install` takes the commit mod.mim locked (v2), not the branch's newest
    with_dep(None);
    assert!(m().arg("install").current_dir(&app).status().unwrap().success());
    assert_eq!(run(), "howdy from greet\n");
    // `mimic update` moves it to the newest commit of the branch
    assert!(m().args(["update", "greet"]).status().unwrap().success());
    assert_eq!(run(), "hey from greet\n");
    // a commit, by URL
    let out = m().args(["install", &format!("{url}@v1.0.0")]).output().unwrap();
    assert!(!out.status.success(), "already installed");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A workspace: commands at its root run in every member, members build
/// into the workspace's one `target/`, and a member uses another by path.
#[test]
fn workspace() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("mim.mim"), "module mim\n\nworkspace {\n    members = [\"app\", \"greet\"]\n}\n").unwrap();
    assert!(mimic().args(["create", "greet", "--lib"]).current_dir(&dir).status().unwrap().success());
    assert!(mimic().args(["create", "app"]).current_dir(&dir).status().unwrap().success());
    let manifest = std::fs::read_to_string(dir.join("app/mim.mim")).unwrap();
    let start = manifest.find("dependencies {").unwrap();
    let end = start + manifest[start..].find('}').unwrap() + 1;
    let manifest = format!("{}dependencies {{\n    greet = {{ path = \"../greet\" }}\n}}{}", &manifest[..start], &manifest[end..]);
    std::fs::write(dir.join("app/mim.mim"), manifest).unwrap();
    std::fs::write(dir.join("app/src/main.mim"), "module main\n\nfn main() { greet::hello() }\n\ntest \"adds\" { expect(1 + 1 == 2) }\n").unwrap();
    let out = mimic().arg("check").current_dir(&dir).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("Checked `app`") && err.contains("Checked `greet`") && err.contains("2 member(s)"), "{err}");
    let out = mimic().arg("test").current_dir(&dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // `run` needs one member
    let out = mimic().arg("run").current_dir(&dir).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("is a workspace: run this inside one of its members (app, greet)"));
    let out = mimic().arg("run").current_dir(dir.join("app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello from greet\n");
    assert!(dir.join("target/debug/app").exists() || dir.join("target/debug/app.exe").exists(), "the workspace's target/");
    assert!(!dir.join("app/target/debug").exists(), "nothing built in the member's own target/");
    // a broken member fails the whole command, and says which
    std::fs::write(dir.join("greet/src/lib.mim"), "module lib\n\npub fn hello() { print(nope) }\n").unwrap();
    let out = mimic().arg("check").current_dir(&dir).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed in app, greet"), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic man`: a page for every standard function, glyph and error code;
/// lookups by name, number, glyph, digraph and word; search; examples run.
#[test]
fn manual() {
    let man = |args: &[&str]| {
        let out = mimic().arg("man").args(args).env("NO_COLOR", "1").output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let (ok, text, _) = man(&["fs::read"]);
    assert!(ok && text.contains("fn read(path: str) -> Result[str, str]") && text.contains("concurrent"), "{text}");
    let (ok, keep, _) = man(&["⌿"]);
    assert!(ok && keep.contains("keep") && keep.contains("\\k"), "{keep}");
    assert_eq!(man(&["keep"]).1, keep, "the word finds the glyph's page");
    assert_eq!(man(&["\\k"]).1, keep, "and so does the digraph");
    let (ok, text, _) = man(&["E0303"]);
    assert!(ok && text.contains("unresolved-name"), "{text}");
    let (ok, text, _) = man(&["4"]);
    assert!(ok && text.starts_with("Loops and loop words"), "chapter 4: {text}");
    let (ok, text, _) = man(&["json"]);
    assert!(ok && text.contains("json::decode"), "the module, not the chapter: {text}");
    let (ok, text, _) = man(&["coming-from-python"]);
    assert!(ok && text.contains("Coming from Python"), "{text}");
    let (ok, _, err) = man(&["frobnicate"]);
    assert!(!ok && err.contains("--search"), "{err}");
    let (ok, text, _) = man(&["--search", "high minus"]);
    assert!(ok && text.contains("mimic man"), "{text}");
    // every function, glyph and error code has a page
    let out = mimic().args(["man", "--list", "--json"]).output().unwrap();
    let pages: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let names: Vec<&str> = pages.as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    let out = mimic().args(["explain", "--emit-json"]).output().unwrap();
    let codes: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for c in codes.as_array().unwrap() {
        assert!(names.contains(&c["code"].as_str().unwrap()), "no page for {}", c["code"]);
    }
    for f in ["sort_by", "fs::write", "json::decode", "http::serve", "time::format", "math::sqrt"] {
        assert!(names.contains(&f), "no page for {f}");
    }
    // a page's examples run
    let (ok, text, _) = man(&["--run", "coming-from-c"]);
    assert!(ok && text.contains("0 failed"), "{text}");
    // an error points to its page
    let f = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/fail/arity.mim");
    let out = mimic().arg("check").arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("`mimic man E0705`"));
}

/// Examples in `//` comments (`// > expression`, then the value) run as tests.
/// Recursion the net cannot take over (a function giving back a list and a
/// number, called other than last) runs 1,000,000 deep: the main thread's
/// stack is 512 MB on macOS (LC_MAIN), Windows (the linker's reservation)
/// and Linux (the stack limit raised at start).
#[test]
fn deep_recursion_on_a_big_stack() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-deep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("deep.mim");
    std::fs::write(
        &f,
        "module main\nfn count_down(n: i64, acc: [i64]) -> ([i64], i64) {\n    if n == 0 { (acc, 0) } else {\n        let (a, k) = count_down(n - 1, acc)\n        (a, k + 1)\n    }\n}\nfn main() {\n    let n = parse_int(os::args()[0]) else { 10 }\n    let (xs, k) = count_down(n, [7])\n    print(\"{k} {xs}\")\n}\n",
    )
    .unwrap();
    let out = mimic().args(["build", "--release", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let exe = v["artifacts"][0]["path"].as_str().unwrap().to_string();
    let run = Command::new(&exe).arg("1000000").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "1000000 [7]\n", "{}", String::from_utf8_lossy(&run.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Output printed before a C call that replaces the process (`execl`) is
/// written first: buffered when not to a terminal, it was lost (reported by
/// a user)
#[cfg(unix)]
#[test]
fn output_flushed_before_exec() {
    let dir = std::env::temp_dir().join(format!("mimic-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("ex.mim");
    std::fs::write(&f, "module main\n\nextern \"C\" {\n    fn execl(path: cstr, arg0: cstr, ...) -> i32\n}\n\npub fn main() {\n    print(\"before exec\")\n    let r = unsafe { c::execl(\"/bin/echo\", \"echo\", \"from echo\", 0) }\n    print(r)\n}\n").unwrap();
    let out = mimic().args(["build", "--release", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let exe = v["artifacts"][0]["path"].as_str().unwrap().to_string();
    let run = Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "before exec\nfrom echo\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic check --copies` gives the same answer with the build cached: its
/// notes come from compiling, and a reused build said "none left"
/// (reported by a user)
/// A pure function of small integer arguments keeps a table of its results
/// (codegen memo.rs); one with effects, or random numbers, or arguments of
/// no known range, does not
#[test]
fn pure_functions_of_small_arguments_remembered() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("mimic-memo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("memo_pure.mim");
    // (a text of its own: a cached build would say nothing)
    let src = std::fs::read_to_string(root.join("tests/fixtures/run/memo_pure.mim")).unwrap();
    std::fs::write(&f, format!("{src}\n// {}\n", std::process::id())).unwrap();
    let out = mimic().args(["build", "--release"]).arg(&f).env("MIMIC_MEMO", "1").output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    for name in ["work", "mix", "fib"] {
        assert!(err.contains(&format!("::main::{name} [")), "{name} not remembered:\n{err}");
    }
    for name in ["noisy", "draw", "fib2"] {
        assert!(!err.contains(&format!("::main::{name} [")), "{name} remembered:\n{err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The prelude's parse, kept on disk once per compiler, changes nothing: a
/// check gives the same errors (also those about the prelude's own
/// functions) and a program the same output, with the cache and without it
/// (`MIMIC_PRELUDE_CACHE=0`), from a fresh cache and from one written
/// before; a damaged cache file is parsed again, not believed.
/// A program of `lines` lines (about) made of the corpus's programs, each in a
/// module of its own (the same program again under another name once they
/// run out), and a `main` calling each one's.
fn corpus_program(lines: usize) -> String {
    let bench = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bench");
    let mut progs: Vec<(String, String)> = Vec::new();
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&bench).unwrap().map(|e| e.unwrap().path()).collect();
    dirs.sort();
    for d in dirs {
        let name = d.file_name().unwrap().to_string_lossy().to_string();
        let Ok(src) = std::fs::read_to_string(d.join("main.mim")) else { continue };
        // (the held-out programs are never used; programs naming other modules or C cannot be moved)
        if name == "heldout" || src.lines().any(|l| l.starts_with("use ") || l.starts_with("extern ") || l.starts_with("trusted ")) {
            continue;
        }
        let body = src.split_once('\n').map_or("", |(_, b)| b).replace("\nfn main()", "\npub fn main()");
        progs.push((name, body));
    }
    let mut out = String::from("module main\n\n");
    let (mut n, mut k, mut mains) = (2, 0, Vec::new());
    while n < lines {
        let (name, body) = &progs[k % progs.len()];
        let m = format!("{name}_{}", k / progs.len());
        out.push_str(&format!("module {m} {{\n{body}\n}}\n"));
        n += body.lines().count() + 2;
        mains.push(m);
        k += 1;
    }
    out.push_str("fn main() {\n");
    for m in mains {
        out.push_str(&format!("    {m}::main()\n"));
    }
    out.push_str("}\n");
    out
}

/// `--timings`: the table names the phases and the caches, and
/// `--timings=json` is one line of JSON with the same phases, in order,
/// code generation's steps (level 1) before it (docs/cli.md#timings).
#[test]
fn timings_table_and_json() {
    let dir = std::env::temp_dir().join(format!("mimic-timings-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("t.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n    print(\"hi\")\n}\n").unwrap();
    let out = mimic().arg("check").arg("--timings").arg(&f).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    for p in ["Timings (ms)", "read and parse", "resolve", "check", "types", "total", "caches: prelude"] {
        assert!(err.contains(p), "no `{p}` in:\n{err}");
    }
    let out = mimic().arg("build").arg("--debug").arg("--timings=json").arg(&f).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    let line = err.lines().find(|l| l.starts_with("{\"timings\"")).unwrap_or_else(|| panic!("no JSON line in:\n{err}"));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    let phases: Vec<(String, u64)> = v["timings"]["phases"].as_array().unwrap().iter().map(|p| (p["phase"].as_str().unwrap().to_string(), p["level"].as_u64().unwrap())).collect();
    let at = |name: &str| phases.iter().position(|(p, _)| p == name).unwrap_or_else(|| panic!("no phase `{name}` in {phases:?}"));
    assert!(at("read and parse") < at("check") && at("check") < at("machine code") && at("machine code") < at("code generation") && at("code generation") < at("link"), "{phases:?}");
    assert_eq!(phases[at("machine code")].1, 1);
    assert_eq!(phases[at("link")].1, 0);
    assert!(v["timings"]["total_ms"].as_f64().unwrap() > 0.0);
    assert!(v["timings"]["caches"]["runtime"].is_string(), "{v}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The standard library is read from the cache this compiler made, and
/// only the modules a program names are loaded and checked: a second build
/// of hello world reads the prelude's parse (`prelude cached`) and leaves
/// most standard modules out; a program naming `http` has it (and `json`,
/// which `http` names). A program with an error is loaded with every
/// module, so a suggestion can still name one it does not use
/// (docs/cli.md#timings).
#[test]
fn std_read_once_and_only_what_is_named() {
    let dir = std::env::temp_dir().join(format!("mimic-std-trim-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let caches = |src: &str| {
        let f = dir.join("t.mim");
        std::fs::write(&f, src).unwrap();
        let out = mimic().arg("check").arg("--timings=json").arg(&f).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{err}");
        let line = err.lines().find(|l| l.starts_with("{\"timings\"")).unwrap_or_else(|| panic!("no JSON line in:\n{err}"));
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let c = &v["timings"]["caches"];
        let kept = c["standard modules"].as_str().unwrap_or_else(|| panic!("no standard modules note in {v}")).to_string();
        let (k, n) = kept.split_once(" of ").unwrap();
        (c["prelude"].as_str().unwrap_or("").to_string(), k.parse::<usize>().unwrap(), n.parse::<usize>().unwrap())
    };
    let hello = "module main\n\nfn main() {\n    print(\"hi\")\n}\n";
    caches(hello);
    let (prelude, k, n) = caches(hello);
    assert_eq!(prelude, "cached");
    assert!(k * 2 < n, "hello world keeps {k} of {n} standard modules");
    let (_, web, _) = caches("module main\n\nfn main() {\n    print(http::ok(\"hi\").status)\n}\n");
    assert!(web > k, "a program naming http keeps {web}, hello world {k}");
    // (an error: the whole library, for the suggestion)
    let f = dir.join("e.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n    print(jsn::encode(1))\n}\n").unwrap();
    let out = mimic().arg("check").arg(&f).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success() && text.contains("json::encode"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// mod.mim lists every standard function whichever command wrote it: a
/// build (which loads only the standard modules the program names) and
/// `mimic mod update` (which loads them all) write the same file, and
/// `mimic check` counts the same functions with and without the trimming.
#[test]
fn mod_file_same_after_a_trimmed_build() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-modtrim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().args(["create", "app"]).current_dir(&dir).status().unwrap().success());
    let app = dir.join("app");
    let created = std::fs::read_to_string(app.join("mod.mim")).unwrap();
    let out = mimic().args(["build", "--debug"]).current_dir(&app).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let built = std::fs::read_to_string(app.join("mod.mim")).unwrap();
    assert_eq!(built, created, "a build rewrote mod.mim");
    let out = mimic().args(["mod", "update"]).current_dir(&app).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("Fresh"), "{text}");
    assert_eq!(std::fs::read_to_string(app.join("mod.mim")).unwrap(), created);
    let count = |trim: &str| {
        let out = mimic().args(["check", "--emit-json"]).env("MIMIC_STD_TRIM", trim).current_dir(&app).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stdout)));
        v["functions"].as_u64().unwrap()
    };
    assert_eq!(count("1"), count("0"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Machine code cached per function (docs/cli.md#profiles): a debug build
/// after a change to one function compiles that function alone (each
/// function a part of its own, `MIMIC_OBJECT_GROUP=1`), every other part
/// reused, as `--timings=json` says; and the program still does what its
/// source says after each kind of change: a function's body, a constant, a
/// text (held in the variables' part), a type another function uses, a
/// function becoming one that prints (no longer pure), and lines added
/// above the functions (their debug information's line numbers change, so
/// each is compiled again). Then the same with the usual groups of
/// functions. A cache of its own (`MIMIC_HOME`), empty at first.
#[test]
fn debug_build_compiles_only_the_function_changed() {
    let dir = std::env::temp_dir().join(format!("mimic-objcache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("t.mim");
    let build = |src: &str, group: Option<&str>| -> (String, String) {
        std::fs::write(&f, src).unwrap();
        let mut c = mimic();
        // (a program this small is otherwise compiled as one object)
        c.env("MIMIC_HOME", dir.join("home")).env("MIMIC_OBJECT_MIN", "0");
        match group {
            Some(g) => c.env("MIMIC_OBJECT_GROUP", g),
            None => c.env_remove("MIMIC_OBJECT_GROUP"),
        };
        let out = c.arg("build").arg("--debug").arg("--no-net").arg("--timings=json").arg(&f).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(out.status.success(), "{err}");
        let line = err.lines().find(|l| l.starts_with("{\"timings\"")).unwrap_or_else(|| panic!("no JSON line in:\n{err}"));
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let note = v["timings"]["caches"]["machine code"].as_str().unwrap_or_else(|| panic!("no machine code note in {v}")).to_string();
        let exe = err.lines().find_map(|l| l.split_once("Finished executable → ").map(|(_, p)| p.trim().to_string())).unwrap_or_else(|| panic!("no executable in:\n{err}"));
        let run = Command::new(&exe).output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        (note, String::from_utf8_lossy(&run.stdout).trim().to_string())
    };
    // (`pad` blank lines above the functions)
    let program = |pad: usize, scale: &str, area: &str, ty: &str, point: &str, shout: &str, text: &str| {
        format!(
            "module main\n\ntype P = {{ {ty} }}\n{}\nfn area(p: P) -> i64 {{\n    {area}\n}}\n\nfn scale(n: i64) -> i64 {{\n    {scale}\n}}\n\nfn shout(n: i64) -> i64 {{\n    {shout}\n}}\n\nfn main() {{\n    let p = {point}\n    print(\"{text}{{area(p)}} {{scale(4)}} {{shout(2) + shout(2)}}\")\n}}\n",
            "\n".repeat(pad)
        )
    };
    let compiled = |note: &str| -> (usize, Vec<String>) {
        let n = note.split(' ').next().and_then(|n| n.parse().ok()).unwrap_or_else(|| panic!("{note}"));
        let names = note.split_once(" (").and_then(|(_, r)| r.split_once(')')).map_or("", |(n, _)| n);
        (n, names.split(", ").filter(|n| !n.is_empty()).map(str::to_string).collect())
    };
    let alone = |note: &str, f: &str| {
        let (n, names) = compiled(note);
        assert!(n == 1 && names == [f], "only {f} compiled: {note}");
    };
    let g = Some("1");
    let v0 = program(0, "n * 3", "p.x * p.y", "x: i64, y: i64", "P { x: 2, y: 5 }", "n + 1", "");
    let (_, out) = build(&v0, g);
    assert_eq!(out, "10 12 6");
    // the same code again (a comment at the end): every part reused
    let (note, _) = build(&format!("{v0}// again\n"), g);
    assert_eq!(compiled(&note).0, 0, "{note}");
    // a function's body: that function alone (`--no-net`: a pure
    // function's interaction net is data, its part would come with it)
    let (note, out) = build(&program(0, "n * 3 + 7", "p.x * p.y", "x: i64, y: i64", "P { x: 2, y: 5 }", "n + 1", ""), g);
    alone(&note, "main::scale");
    assert_eq!(out, "10 19 6");
    // a constant in another function
    let (note, out) = build(&program(0, "n * 3 + 7", "p.x * p.y + 4", "x: i64, y: i64", "P { x: 2, y: 5 }", "n + 1", ""), g);
    alone(&note, "main::area");
    assert_eq!(out, "14 19 6");
    // a text: the part holding the variables
    let (note, out) = build(&program(0, "n * 3 + 7", "p.x * p.y + 4", "x: i64, y: i64", "P { x: 2, y: 5 }", "n + 1", "is "), g);
    assert!(compiled(&note).1.contains(&"data".to_string()), "{note}");
    assert_eq!(out, "is 14 19 6");
    // a type two functions use: both made again, the output right
    let (note, out) = build(&program(0, "n * 3 + 7", "p.x * p.y * p.z + 4", "x: i64, y: i64, z: i64", "P { x: 2, y: 5, z: 3 }", "n + 1", "is "), g);
    assert!(compiled(&note).0 > 0, "{note}");
    assert_eq!(out, "is 34 19 6");
    // a pure function made one that prints: called twice, it prints twice
    let v1 = |pad: usize| program(pad, "n * 3 + 7", "p.x * p.y * p.z + 4", "x: i64, y: i64, z: i64", "P { x: 2, y: 5, z: 3 }", "print(\"s\")\n    n + 1", "is ");
    let (note, out) = build(&v1(0), g);
    assert!(compiled(&note).0 > 0, "{note}");
    assert_eq!(out, "s\ns\nis 34 19 6");
    // lines added above the functions: all four compiled again (their line
    // numbers moved), the output the same
    let (note, out) = build(&v1(2), g);
    assert!(compiled(&note).0 >= 4, "{note}");
    assert_eq!(out, "s\ns\nis 34 19 6");
    // the usual groups of functions: built, then nothing compiled for the
    // same code, and a change compiles one part
    let (_, out) = build(&v1(2), None);
    assert_eq!(out, "s\ns\nis 34 19 6");
    let (note, _) = build(&format!("{}// again\n", v1(2)), None);
    assert_eq!(compiled(&note).0, 0, "{note}");
    let (note, out) = build(&program(2, "n * 5 + 7", "p.x * p.y * p.z + 4", "x: i64, y: i64, z: i64", "P { x: 2, y: 5, z: 3 }", "print(\"s\")\n    n + 1", "is "), None);
    assert_eq!(compiled(&note).0, 1, "{note}");
    assert_eq!(out, "s\ns\nis 34 27 6");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The CPU time (user and system, seconds) `c` took to run, and whether it
/// succeeded: the work it did, whatever else the machine was doing.
fn cpu_time(mut c: Command) -> (bool, f64) {
    let child = c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: a rusage is plain data, filled by wait4 for our own child
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::wait4(pid, &mut status, 0, &mut ru) };
        assert_eq!(r, pid, "wait4");
        drop(child);
        let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 * 1e-6;
        (libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, secs(ru.ru_utime) + secs(ru.ru_stime))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::FILETIME;
        let mut child = child;
        let ok = child.wait().unwrap().success();
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the child's handle stays open until `child` is dropped, below
        let r = unsafe { windows_sys::Win32::System::Threading::GetProcessTimes(child.as_raw_handle() as _, &mut created, &mut exited, &mut kernel, &mut user) };
        assert!(r != 0, "GetProcessTimes");
        let secs = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 * 1e-7;
        (ok, secs(kernel) + secs(user))
    }
}

/// Checking time grows about as the program does: a program of 10,000
/// lines checks in at most 12 times the time of one of 1,000 (about 5
/// times when this was written, 10 before type inference stopped walking
/// every function in each of its rounds). The work is what grows: the CPU
/// time of a check on one thread (`MIMIC_THREADS=1`), the fastest of five,
/// the two sizes taken in turns. (Wall time depended on the tests running
/// beside it: on a 3-core CI runner the 10,000 lines took 0.41 to 0.80 s in
/// a run, 0.10 to 0.14 s alone.)
#[test]
fn check_time_grows_linearly() {
    let dir = std::env::temp_dir().join(format!("mimic-scaling-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<(usize, PathBuf)> = [1_000, 10_000]
        .into_iter()
        .map(|lines| {
            let f = dir.join(format!("p{lines}.mim"));
            std::fs::write(&f, corpus_program(lines)).unwrap();
            (lines, f)
        })
        .collect();
    let mut best = [f64::INFINITY; 2];
    for _ in 0..5 {
        for (k, (lines, f)) in files.iter().enumerate() {
            let mut c = mimic();
            c.env("MIMIC_THREADS", "1").arg("check").arg(f);
            let (ok, t) = cpu_time(c);
            if !ok {
                let out = mimic().env("MIMIC_THREADS", "1").arg("check").arg(f).output().unwrap();
                panic!("{lines} lines: {}", String::from_utf8_lossy(&out.stderr));
            }
            best[k] = best[k].min(t);
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    let [small, large] = best;
    assert!(large <= 12.0 * small, "10,000 lines took {large:.2} s of CPU, {:.1} times the {small:.2} s of 1,000 (at most 12)", large / small);
}

/// Checking on many threads says what it says on one, in the same order:
/// a 10,000-line program, and the same program with errors in two of its
/// modules (messages of checking and of the checks of purity; then only
/// type errors),
/// checked with `MIMIC_THREADS=1` and `MIMIC_THREADS=8` (type inference on
/// one thread and, with `MIMIC_PAR_INFER=1`, on all).
#[test]
fn check_is_the_same_on_any_number_of_threads() {
    let dir = std::env::temp_dir().join(format!("mimic-threads-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let good = corpus_program(10_000);
    let errors = "module bad_a {\n    pub fn f(n: i64) -> i64 {\n        let s: str = n + 1\n        undefined_name(s)\n    }\n    pub fn g() -> [i64] {\n        [1, \"two\"]\n    }\n}\nmodule bad_b {\n    fn noisy(x: i64) -> i64 {\n        print(x)\n        x\n    }\n    pub fn h() {\n        let fs = [noisy]\n        let t: bool = 3\n        print(also_undefined)\n    }\n}\n";
    let bad = good.replacen("module main\n\n", &format!("module main\n\n{errors}"), 1);
    // (type errors only: those of inference, in two modules)
    let typed = "module ty_a {\n    pub fn f(n: i64) -> i64 {\n        let s: str = n + 1\n        n\n    }\n}\nmodule ty_b {\n    pub fn g(x: f64) -> bool {\n        x * 2.0\n    }\n}\n";
    let typed = good.replacen("module main\n\n", &format!("module main\n\n{typed}"), 1);
    for (name, text, ok) in [("good", good, true), ("bad", bad, false), ("typed", typed, false)] {
        let f = dir.join(format!("{name}.mim"));
        std::fs::write(&f, text).unwrap();
        let run = |threads: &str, par_infer: &str| {
            let out = mimic().env("MIMIC_THREADS", threads).env("MIMIC_PAR_INFER", par_infer).arg("check").arg(&f).output().unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
        };
        let one = run("1", "0");
        assert_eq!(one.0 == Some(0), ok, "{name}: {}", one.2);
        assert_eq!(one, run("8", "0"), "{name}: checking on 8 threads said something else than on 1");
        assert_eq!(one, run("8", "1"), "{name}: checking on 8 threads, inference too (MIMIC_PAR_INFER), said something else than on 1");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn prelude_cache_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("mimic-prelude-cache-{}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&dir).unwrap();
    // a prelude function's argument left out; one misspelled (a "did you
    // mean" found among the prelude's names); a wrong type given to one
    let bad = [
        "fn main() {\n    let o: Option[i64] = Some(1)\n    print(unwrap_or(o))\n}\n",
        "fn main() {\n    print(sortt([2, 1]))\n}\n",
        "fn main() {\n    let s: str = len([1, 2])\n    print(s)\n}\n",
    ];
    let good = dir.join("good.mim");
    std::fs::write(&good, "module main\n\nfn main() {\n    print(sort([3, 1, 2]))\n    print(join([\"a\", \"b\"], \"-\"))\n    print(unwrap_or(None, 7))\n}\n").unwrap();
    let run = |cache: &str, cmd: &str, f: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_mimic")).env("MIMIC_HOME", &home).env("MIMIC_PRELUDE_CACHE", cache).arg(cmd).arg(f).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let cached = || -> Vec<PathBuf> { std::fs::read_dir(home.join("cache/prelude")).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default() };
    for (i, text) in bad.iter().enumerate() {
        let f = dir.join(format!("bad{i}.mim"));
        std::fs::write(&f, format!("module main\n\n{text}")).unwrap();
        let _ = std::fs::remove_dir_all(home.join("cache/prelude"));
        let plain = run("0", "check", &f);
        assert_ne!(plain.0, Some(0), "the program has errors:\n{}", plain.2);
        assert!(plain.2.contains("error["), "{}", plain.2);
        assert!(cached().is_empty(), "MIMIC_PRELUDE_CACHE=0 wrote the cache");
        let first = run("1", "check", &f);
        assert_eq!(cached().len(), 1, "the first build keeps the prelude's parse");
        let second = run("1", "check", &f);
        assert_eq!(plain, first, "a check that wrote the cache said something else");
        assert_eq!(plain, second, "a check that read the cache said something else");
        let file = cached().remove(0);
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        assert_eq!(plain, run("1", "check", &f), "a damaged cache file changed the check");
    }
    let ran = run("0", "run", &good);
    assert_eq!(ran.0, Some(0), "{}", ran.2);
    assert_eq!(ran.1, run("1", "run", &good).1, "the program's output changed with the cache");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic run --watch`: the program runs, an edit builds and runs it
/// again (the run before stopped first), a compile error is shown and the
/// watch goes on, and the fix after it runs.
#[test]
fn run_watch_rebuilds_on_change() {
    use std::io::BufRead;
    let dir = std::env::temp_dir().join(format!("mimic-golden-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("w.mim");
    // the first run waits on its input, so it is still running at the edit
    std::fs::write(&f, "module main\n\nfn main() {\n    print(\"first\")\n    io::flush()\n    print(io::read_line())\n}\n").unwrap();
    let mut child = mimic()
        .args(["run", "--watch"])
        .arg(&f)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let out = std::io::BufReader::new(child.stdout.take().unwrap());
    let err = std::io::BufReader::new(child.stderr.take().unwrap());
    let _stdin = child.stdin.take();
    let (child, done) = watchdog(child, 300);
    // both streams as one list of lines, read on threads of their own
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let tx2 = tx.clone();
    std::thread::spawn(move || out.lines().map_while(Result::ok).for_each(|l| drop(tx.send(format!("out: {l}")))));
    std::thread::spawn(move || err.lines().map_while(Result::ok).for_each(|l| drop(tx2.send(format!("err: {l}")))));
    // each step waits for all of its lines, in any order (the program's
    // output and mimic's own come on two streams), after the step before
    let mut seen: Vec<String> = Vec::new();
    let mut from = 0;
    let mut wait_for = |wants: &[&str]| {
        loop {
            if wants.iter().all(|w| seen[from..].iter().any(|l| l.contains(w))) {
                from = seen.len();
                return;
            }
            match rx.recv_timeout(std::time::Duration::from_secs(240)) {
                Ok(l) => seen.push(l),
                Err(_) => panic!("no {wants:?} from mimic run --watch; it printed:\n{}", seen.join("\n")),
            }
        }
    };
    wait_for(&["out: first", "Watching"]);
    // (a different length: seen as a change even where file times are coarse)
    std::fs::write(&f, "module main\n\nfn main() {\n    print(\"second run\")\n}\n").unwrap();
    wait_for(&["Changed", "out: second run", "Watching"]);
    std::fs::write(&f, "module main\n\nfn main() {\n    print(undefined_name)\n}\n").unwrap();
    wait_for(&["error[", "Watching"]);
    std::fs::write(&f, "module main\n\nfn main() {\n    print(\"fixed\")\n}\n").unwrap();
    wait_for(&["out: fixed"]);
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = child.lock().unwrap().kill();
    let _ = child.lock().unwrap().wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copies_report_does_not_depend_on_the_cache() {
    // (field_take's `both` keeps one copy on purpose: bwt's `double`, which
    // kept one, is now inlined into its loop and copies nothing)
    // (a copy of its own: field_take_copies_nothing checks the same file,
    // and the two would share its cached build)
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("mimic-copies-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("copies_cache.mim");
    std::fs::copy(root.join("tests/fixtures/run/field_take.mim"), &f).unwrap();
    let count = || {
        let out = mimic().args(["check", "--copies", "--emit-json"]).arg(&f).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        v["count"].as_u64().unwrap()
    };
    let (first, second) = (count(), count());
    assert!(first >= 1, "field_take keeps one copy to report");
    assert_eq!(first, second, "the second run (the build cached) reported differently");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `term::poll_key(ms)`: a key when one is there, None when none comes in
/// time, so a real-time program reads keys without stopping (reported by a
/// user's game); read here from a pipe
#[cfg(unix)]
#[test]
fn poll_key_waits_at_most_its_time() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("mimic-pollkey-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("pollkey.mim");
    std::fs::write(&f, "module main\n\npub fn main() {\n    print(term::poll_key(100))\n    print(term::read_key())\n    print(term::poll_key(0))\n}\n").unwrap();
    let out = mimic().args(["build", "--release", "--emit-json"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let exe = v["artifacts"][0]["path"].as_str().unwrap().to_string();
    // nothing typed: None after 100 ms (read_key, waiting next, writes it
    // out first); then a key, then none left
    use std::io::{BufRead, Read};
    let mut child = Command::new(&exe).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    output.read_line(&mut first).unwrap();
    assert_eq!(first, "None\n");
    input.write_all(b"k").unwrap();
    drop(input);
    let mut rest = String::new();
    output.read_to_string(&mut rest).unwrap();
    child.wait().unwrap();
    assert_eq!(rest, "Some(\"k\")\nNone\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn doc_tests() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-doctest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("dt.mim");
    std::fs::write(&f, "module main\n\n// > larger(3, 7)\n// 7\n// > [larger(¯2, ¯5)]\n// [-2]\nfn larger(a: i64, b: i64) -> i64 { a ⌈ b }\n\n// > \"{1 + 1}\"\n// 2\nfn main() { print(larger(1, 2)) }\n").unwrap();
    let out = mimic().arg("test").arg(&f).output().unwrap();
    let err = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && err.contains("3 passed"), "{err}");
    std::fs::write(&f, "module main\n\n// > larger(3, 7)\n// 3\nfn larger(a: i64, b: i64) -> i64 { a ⌈ b }\n\nfn main() { print(larger(1, 2)) }\n").unwrap();
    let out = mimic().arg("test").arg(&f).output().unwrap();
    let err = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success() && err.contains("example on line 3") && err.contains("\"7\""), "{err}");
    // and they are not part of the program
    let out = mimic().arg("run").arg(&f).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The grammars (editors/syntax) know the whole language: every glyph, its
/// word and digraph, and every keyword are highlighted as such, every test
/// program and example tokenizes with no unrecognised text, and the
/// tree-sitter grammar parses them with no error. Needs the
/// submodule and `npm ci` in it (CI does both); skipped otherwise, except in CI.
#[test]
fn grammar_knows_the_language() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let syntax = root.join("editors/syntax");
    if !syntax.join("node_modules/vscode-textmate").is_dir() {
        assert!(std::env::var_os("CI").is_none(), "CI must check the grammars: run `npm ci` in editors/syntax");
        eprintln!("skipped: no editors/syntax/node_modules (git submodule update --init; npm ci in editors/syntax)");
        return;
    }
    let mut words: Vec<String> = Vec::new();
    for p in mimic_syntax::glyphs::PRIMS {
        words.push(p.glyph.to_string());
        words.push(p.word.to_string());
        words.extend(p.digraph.map(String::from));
        words.extend(p.ascii.map(String::from));
    }
    for g in mimic_syntax::glyphs::SYNTAX_GLYPHS {
        words.push(g.glyph.to_string());
        words.extend(g.digraph.map(String::from));
    }
    for k in ["module", "fn", "let", "mut", "pub", "if", "else", "return", "use", "as", "extern", "unsafe", "trusted", "type", "match", "arms", "with", "true", "false", "and", "or", "not", "div", "|>", "->", "=>"] {
        words.push(k.to_string());
    }
    let dir = std::env::temp_dir().join(format!("mimic-golden-grammar-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let list = dir.join("words.mim");
    std::fs::write(&list, words.join("\n") + "\n").unwrap();
    let node = |args: &[&Path]| {
        let out = Command::new("node").arg("test/highlight.mjs").args(args).current_dir(&syntax).output().expect("node");
        (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string())
    };
    let (ok, text) = node(&[Path::new("--words"), &list]);
    assert!(ok, "{text}");
    let (ok, text) = node(&[&root.join("tests/fixtures"), &root.join("tests/nets"), &root.join("examples"), &syntax.join("samples")]);
    assert!(ok, "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
    // the tree-sitter grammar parses every test program and example (it
    // compiles its parser with the system's C compiler; not on Windows)
    if cfg!(windows) {
        return;
    }
    let ts = syntax.join("tree-sitter-mimic");
    if !ts.join("node_modules/tree-sitter-cli").is_dir() {
        assert!(std::env::var_os("CI").is_none(), "CI must check the tree-sitter grammar: run `npm ci` in editors/syntax/tree-sitter-mimic");
        return;
    }
    let out = Command::new("node")
        .arg("../test/tree-sitter-parse.mjs")
        .args([root.join("tests/fixtures/run"), root.join("tests/fixtures/window"), root.join("examples"), root.join("bench")])
        .current_dir(&ts)
        .output()
        .expect("node");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
}

/// `mimic lsp` speaks the Language Server Protocol: errors as you type with
/// the compiler's fixes, hover, go to definition (into the standard library),
/// glyph input, formatting that keeps glyphs, and names from C coloured.
#[test]
fn language_server() {
    use std::io::{BufRead, BufReader, Read, Write};
    let dir = std::env::temp_dir().join(format!("mimic-golden-lsp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("t.mim");
    let text = "module main\n\ntrusted extern \"C\" pure include \"math.h\"\n\n// twice\nfn double(x: f64) -> f64 { x × 2.0 }\n\nfn main() {\n    let y = double(3.0)\n    print(c::sqrt(y) ⌿ 1)\n    print(sort_by([3 1], v => v))\n}\n";
    std::fs::write(&f, text).unwrap();
    let uri = file_uri(&f);
    let mut child = mimic().arg("lsp").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (child, done) = watchdog(child, 180);
    let mut send = |v: serde_json::Value| {
        let b = v.to_string();
        write!(input, "Content-Length: {}\r\n\r\n{b}", b.len()).unwrap();
        input.flush().unwrap();
    };
    let mut notes: Vec<serde_json::Value> = Vec::new();
    let mut read = |notes: &mut Vec<serde_json::Value>, id: Option<i64>| -> serde_json::Value {
        loop {
            let mut len = 0;
            loop {
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            output.read_exact(&mut body).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            match id {
                Some(i) if v["id"] == i => return v["result"].clone(),
                None if v["method"] == "textDocument/publishDiagnostics" => return v,
                _ => notes.push(v),
            }
        }
    };
    let pos = |line: u32, ch: u32| serde_json::json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": ch } });
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "processId": null, "capabilities": {} } }));
    let caps = read(&mut notes, Some(1));
    assert!(caps["capabilities"]["hoverProvider"] == true, "{caps}");
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didOpen", "params": { "textDocument": { "uri": uri, "languageId": "mimic", "version": 1, "text": text } } }));
    let d = read(&mut notes, None);
    assert_eq!(d["params"]["diagnostics"], serde_json::json!([]), "{d}");
    // hover: signature, effects, comment; a C function's header; a glyph
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": pos(8, 14) }));
    let h = read(&mut notes, Some(2))["contents"]["value"].as_str().unwrap().to_string();
    assert!(h.contains("fn double(x: f64) -> f64") && h.contains("pure") && h.contains("twice"), "{h}");
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "textDocument/hover", "params": pos(9, 14) }));
    let h = read(&mut notes, Some(3))["contents"]["value"].as_str().unwrap().to_string();
    assert!(h.contains("math.h"), "{h}");
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 4, "method": "textDocument/hover", "params": pos(9, 21) }));
    let h = read(&mut notes, Some(4))["contents"]["value"].as_str().unwrap().to_string();
    assert!(h.contains("keep") && h.contains("\\k"), "{h}");
    // definition: in the file, and in the standard library
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 5, "method": "textDocument/definition", "params": pos(8, 14) }));
    let r = read(&mut notes, Some(5));
    assert_eq!(r["range"]["start"], serde_json::json!({ "line": 5, "character": 3 }), "{r}");
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 6, "method": "textDocument/definition", "params": pos(10, 10) }));
    let r = read(&mut notes, Some(6));
    let std_file = r["uri"].as_str().unwrap().to_string();
    assert!(std_file.contains("/std/std-"), "{r}");
    // `c::` and `sqrt` get the foreign colour
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 7, "method": "textDocument/semanticTokens/full", "params": { "textDocument": { "uri": uri } } }));
    let r = read(&mut notes, Some(7));
    assert_eq!(r["data"], serde_json::json!([9, 10, 1, 0, 1, 0, 3, 4, 1, 1]), "{r}");
    // an error as you type, and its fix
    let broken = text.replace("    let y = double(3.0)\n", "    let y = double(3.0)\n    y = 2.0\n");
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": uri, "version": 2 }, "contentChanges": [{ "text": broken }] } }));
    let d = read(&mut notes, None);
    assert_eq!(d["params"]["diagnostics"][0]["code"], "E0601", "{d}");
    let range = d["params"]["diagnostics"][0]["range"].clone();
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 8, "method": "textDocument/codeAction", "params": { "textDocument": { "uri": uri }, "range": range, "context": { "diagnostics": [] } } }));
    let r = read(&mut notes, Some(8));
    let edit = r[0]["edit"]["changes"][&uri][0].clone();
    assert_eq!(edit["newText"], "mut ", "{r}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), text, "the server never writes the file");
    // glyph input: `\i` becomes `⍳`
    let typing = format!("{broken}\\i");
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": uri, "version": 3 }, "contentChanges": [{ "text": typing }] } }));
    let last = typing.lines().count() as u32 - 1;
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 9, "method": "textDocument/completion", "params": pos(last, 2) }));
    let r = read(&mut notes, Some(9));
    let items = if r.is_array() { r.clone() } else { r["items"].clone() };
    assert_eq!(items[0]["textEdit"]["newText"], "⍳", "{r}");
    // formatting keeps glyphs in a file written with glyphs
    let messy = "module main\n\nfn main() {\n        let xs = ⍳ 5\n  print(xs ▷ +/)\n}\n";
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "textDocument/didChange", "params": { "textDocument": { "uri": uri, "version": 4 }, "contentChanges": [{ "text": messy }] } }));
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 10, "method": "textDocument/formatting", "params": { "textDocument": { "uri": uri }, "options": { "tabSize": 4, "insertSpaces": true } } }));
    let r = read(&mut notes, Some(10));
    assert_eq!(r[0]["newText"], "§ main\n\nƒ main() {\n    xs ← ⍳ 5\n    ⎕(xs ▷ +/)\n}\n", "{r}");
    send(serde_json::json!({ "jsonrpc": "2.0", "id": 11, "method": "shutdown", "params": null }));
    read(&mut notes, Some(11));
    send(serde_json::json!({ "jsonrpc": "2.0", "method": "exit", "params": null }));
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(child.lock().unwrap().wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic dap`: an editor's debug session (through LLVM's lldb-dap) stops
/// at a breakpoint on a `.mim` line and shows every variable as Mimic prints
/// it: lists, text, records, maps and options. Skipped where lldb-dap is not
/// installed (macOS has it with Xcode).
#[test]
fn debugger() {
    use std::io::{BufRead, BufReader, Read, Write};
    let have = Command::new("xcrun").args(["-f", "lldb-dap"]).output().is_ok_and(|o| o.status.success())
        || std::env::var_os("MIMIC_LLDB_DAP").is_some();
    if !have {
        eprintln!("skipped: no lldb-dap");
        return;
    }
    let dir = std::env::temp_dir().join(format!("mimic-golden-dap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("dbg.mim");
    std::fs::write(&f, "module main\n\ntype Point = { x: f64, y: f64 }\n\nfn show(xs: [i64], name: str, p: Point, m: [str: i64], o: Option[i64]) -> i64 {\n    let total = +/ xs\n    print(\"{name} {total} {p.x} {≢ m} {o}\")\n    total\n}\n\nfn main() {\n    let xs = [3 1 4 1 5]\n    let p = Point { x: 1.5, y: 2.0 }\n    let m = [\"a\": 1, \"b\": 2]\n    print(show(xs, \"hi\", p, m, Some(7)))\n}\n").unwrap();
    let mut child = mimic().arg("dap").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut seq = 0;
    let mut send = |cmd: &str, args: serde_json::Value| -> i64 {
        seq += 1;
        let b = serde_json::json!({ "seq": seq, "type": "request", "command": cmd, "arguments": args }).to_string();
        write!(input, "Content-Length: {}\r\n\r\n{b}", b.len()).unwrap();
        input.flush().unwrap();
        seq
    };
    let mut wait = |pred: &dyn Fn(&serde_json::Value) -> bool| -> serde_json::Value {
        loop {
            let mut len = 0;
            loop {
                let mut line = String::new();
                assert!(output.read_line(&mut line).unwrap() > 0, "the adapter stopped");
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            output.read_exact(&mut body).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            if pred(&v) {
                return v;
            }
        }
    };
    let reply = |s: i64| move |v: &serde_json::Value| v["type"] == "response" && v["request_seq"] == s;
    let s = send("initialize", serde_json::json!({ "adapterID": "mimic", "linesStartAt1": true, "columnsStartAt1": true, "pathFormat": "path" }));
    assert_eq!(wait(&reply(s))["success"], true);
    send("launch", serde_json::json!({ "program": f.display().to_string() }));
    wait(&|v| v["event"] == "initialized");
    let s = send("setBreakpoints", serde_json::json!({ "source": { "path": f.display().to_string() }, "breakpoints": [{ "line": 7 }] }));
    assert_eq!(wait(&reply(s))["body"]["breakpoints"][0]["verified"], true);
    let s = send("configurationDone", serde_json::json!({}));
    wait(&reply(s));
    let stop = wait(&|v| v["event"] == "stopped");
    let s = send("stackTrace", serde_json::json!({ "threadId": stop["body"]["threadId"] }));
    let frames = wait(&reply(s))["body"]["stackFrames"].clone();
    assert_eq!(frames[0]["name"], "dbg::main::show", "{frames}");
    assert_eq!(frames[0]["line"], 7);
    let s = send("scopes", serde_json::json!({ "frameId": frames[0]["id"] }));
    let scopes = wait(&reply(s))["body"]["scopes"].clone();
    let s = send("variables", serde_json::json!({ "variablesReference": scopes[0]["variablesReference"] }));
    let vars = wait(&reply(s))["body"]["variables"].clone();
    let get = |n: &str| vars.as_array().unwrap().iter().find(|v| v["name"] == n).map(|v| v["value"].as_str().unwrap().to_string()).unwrap_or_default();
    assert_eq!(get("xs"), "[3 1 4 1 5]", "{vars}");
    assert_eq!(get("name"), "\"hi\"", "{vars}");
    assert_eq!(get("p"), "Point { x: 1.5, y: 2.0 }", "{vars}");
    assert_eq!(get("m"), "[\"a\": 1, \"b\": 2]", "{vars}");
    assert_eq!(get("o"), "Some(7)", "{vars}");
    assert_eq!(get("total"), "14", "{vars}");
    let s = send("disconnect", serde_json::json!({ "terminateDebuggee": true }));
    wait(&reply(s));
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic mcp`: an agent checks, fixes, runs and tests a program through the
/// MCP tools alone, and stays inside the project and off the network.
#[test]
fn mcp_server() {
    use std::io::{BufRead, BufReader, Write};
    let dir = std::env::temp_dir().join(format!("mimic-golden-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().args(["create", "app"]).current_dir(&dir).status().unwrap().success());
    let app = dir.join("app");
    let session = |extra: &[&str]| {
        let mut child = mimic().arg("mcp").args(extra).current_dir(&app).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        (child, input, output)
    };
    let (mut child, mut input, mut output) = session(&[]);
    let mut id = 0;
    let mut call = |method: &str, params: serde_json::Value| -> serde_json::Value {
        id += 1;
        writeln!(input, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], id);
        v["result"].clone()
    };
    let r = call("initialize", serde_json::json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }));
    assert_eq!(r["serverInfo"]["name"], "mimic");
    assert!(r["instructions"].as_str().unwrap().contains("mimic://manual/agents"));
    let tools: Vec<String> = call("tools/list", serde_json::json!({}))["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    for t in ["check", "run", "test", "manual", "symbol", "write_file"] {
        assert!(tools.contains(&t.to_string()), "{tools:?}");
    }
    assert!(!tools.contains(&"install".to_string()), "install is off by default");
    let mut tool = |name: &str, args: serde_json::Value| -> (bool, String) {
        let r = call("tools/call", serde_json::json!({ "name": name, "arguments": args }));
        (r["isError"] == true, r["content"][0]["text"].as_str().unwrap().to_string())
    };
    // write a program with an error; check finds it with its fix
    tool("write_file", serde_json::json!({ "path": "src/main.mim", "text": "module main\n\nfn main() {\n    let x = 1\n    x = 2\n    print(x)\n}\n" }));
    let (_, t) = tool("check", serde_json::json!({}));
    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
    assert_eq!(v["success"], false);
    assert_eq!(v["diagnostics"][0]["code"], "E0601");
    assert_eq!(v["diagnostics"][0]["fixes"][0]["message"], "make `x` mutable");
    // fixed, run, tested
    tool("write_file", serde_json::json!({ "path": "src/main.mim", "text": "module main\n\n// > double(2)\n// 4\nfn double(x: i64) -> i64 { x × 2 }\n\nfn main() {\n    print(⍳ 5 ¨ double)\n}\n" }));
    let (_, t) = tool("check", serde_json::json!({}));
    assert!(t.contains("\"success\": true"), "{t}");
    let (err, t) = tool("run", serde_json::json!({}));
    assert!(!err && t.contains("[0 2 4 6 8]"), "{t}");
    let (err, t) = tool("test", serde_json::json!({}));
    assert!(!err && t.contains("1 passed"), "{t}");
    let (_, t) = tool("symbol", serde_json::json!({ "name": "double" }));
    assert!(t.contains("fn double(x: i64) -> i64") && t.contains("pure"), "{t}");
    let (_, t) = tool("manual", serde_json::json!({ "topic": "keep" }));
    assert!(t.contains("⌿"), "{t}");
    // outside the project, and the network: off
    let (err, t) = tool("write_file", serde_json::json!({ "path": "../outside.txt", "text": "x" }));
    assert!(err && t.contains("outside the project"), "{t}");
    assert!(!dir.join("outside.txt").exists());
    tool("write_file", serde_json::json!({ "path": "src/main.mim", "text": "module main\n\nfn main() {\n    print(http::fetch(\"https://example.com\"))\n}\n" }));
    let (err, t) = tool("run", serde_json::json!({}));
    assert!(err && t.contains("--allow-network") && t.contains("http::fetch"), "{t}");
    let r = call("resources/read", serde_json::json!({ "uri": "mimic://manual/agents" }));
    assert!(r["contents"][0]["text"].as_str().unwrap().contains("Writing Mimic for agents"));
    let r = call("prompts/get", serde_json::json!({ "name": "port_to_mimic", "arguments": { "code": "x = 1", "language": "Python" } }));
    assert!(r["messages"][0]["content"]["text"].as_str().unwrap().contains("coming-from-python"));
    drop(input);
    assert!(child.wait().unwrap().success());
    // read-only: no writing tools at all
    let (mut child, mut input, mut output) = session(&["--read-only"]);
    writeln!(input, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert!(!line.contains("write_file") && !line.contains("\"run\"") && line.contains("\"check\""), "{line}");
    drop(input);
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Guides: Markdown pages in docs/ join `mimic doc` (with Mimic code
/// coloured and glyphs explained), their examples run under `mimic test`,
/// and agents write them through `mimic mcp` with the examples checked.
#[test]
fn doc_guides() {
    use std::io::{BufRead, BufReader, Write};
    let dir = std::env::temp_dir().join(format!("mimic-golden-guides-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().args(["create", "app"]).current_dir(&dir).status().unwrap().success());
    let app = dir.join("app");
    std::fs::write(app.join("src/main.mim"), "module main\n\n// The larger of two numbers.\npub fn larger(a: i64, b: i64) -> i64 { a ⌈ b }\n\npub fn smaller(a: i64, b: i64) -> i64 { a ⌊ b }\n\nfn main() { print(larger(1, 2)) }\n").unwrap();
    std::fs::create_dir_all(app.join("docs")).unwrap();
    let guide = "# Comparing\n\n```mimic run\nmodule main\n\nfn main() {\n    print(⍳ 3 ▷ +/)\n}\n```\n\n```output\n3\n```\n";
    std::fs::write(app.join("docs/comparing.md"), guide).unwrap();
    let out = mimic().arg("test").current_dir(&app).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("✓ docs/comparing.md: example 1"), "{text}");
    std::fs::write(app.join("docs/comparing.md"), guide.replace("```output\n3\n", "```output\n4\n")).unwrap();
    let out = mimic().arg("test").current_dir(&app).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success() && text.contains("✗ docs/comparing.md: example 1") && text.contains("expected:"), "{text}");
    std::fs::write(app.join("docs/comparing.md"), guide).unwrap();
    // the site: the guide, coloured code, glyph tooltips
    let out = mimic().args(["doc", "--json"]).current_dir(&app).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["guides"][0]["name"], "comparing", "{v}");
    assert_eq!(v["guides"][0]["examples"], 1);
    assert!(mimic().arg("doc").current_dir(&app).status().unwrap().success());
    let html = std::fs::read_to_string(app.join("target/doc/index.html")).unwrap();
    assert!(html.contains("id=\"guide-comparing\""));
    assert!(html.contains("title=\"iota: ⍳ n → [0 1 … n-1]\""), "glyph tooltips");
    assert!(html.contains("<span class=\"k\">fn</span>"), "coloured code");
    // an agent through MCP: what is undocumented, and a guide checked as it is written
    let mut child = mimic().arg("mcp").current_dir(&app).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut id = 0;
    let mut tool = |name: &str, args: serde_json::Value| -> (bool, String) {
        id += 1;
        writeln!(input, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } })).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        (v["result"]["isError"] == true, v["result"]["content"][0]["text"].as_str().unwrap().to_string())
    };
    let (_, t) = tool("docs_status", serde_json::json!({}));
    assert!(t.contains("main::smaller") && !t.contains("main::larger"), "{t}");
    let (err, t) = tool("docs_write", serde_json::json!({ "name": "more", "markdown": guide.replace("```output\n3\n", "```output\n5\n") }));
    assert!(err && t.contains("\"expected\": \"5\\n\"") && t.contains("\"got\": \"3\\n\""), "{t}");
    let (err, _) = tool("docs_write", serde_json::json!({ "name": "../escape", "markdown": "x" }));
    assert!(err);
    drop(tool);
    drop(input);
    assert!(child.wait().unwrap().success());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic why`: where code runs, as the compiler decides it: in parallel
/// (`¨` on all cores, fork-join recursion), fused, as a task, in order; and
/// every run fixture's decisions can be explained.
#[test]
fn where_code_runs() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-why-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("w.mim");
    std::fs::write(&f, "module main\n\nfn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\n\nfn square(x: i64) -> i64 { x * x }\n\nfn shout(x: i64) -> i64 {\n    print(x)\n    x\n}\n\nfn load(path: str) -> Result[str, str] { fs::read(path) }\n\nfn main() {\n    let xs = ⍳ 1000\n    print(xs × 2 ▷ +/)\n    print(xs ¨ square ▷ +/)\n    print([1 2] ¨ (n => upper(\"x{fib(n)}\")))\n    print(xs ¨ (n => \"v{n}\") ▷ len)\n    print([1 2] ¨ shout)\n    let text = load(\"w.mim\")\n    print(fib(20))\n    print(text)\n}\n").unwrap();
    let out = mimic().args(["why", "--in"]).arg(&f).arg("--json").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let has = |func: &str, kind: &str, code: &str| v.as_array().unwrap().iter().any(|d| d["function"] == func && d["kind"] == kind && d["code"].as_str().unwrap().contains(code));
    assert!(has("fib", "parallel", "fib(n - 1)"), "fork-join: {v}");
    assert!(has("main", "fused", "xs ¨ square") && has("main", "simd", "square"), "fused, with SIMD across elements: {v}");
    assert!(has("main", "parallel", "upper"), "¨ on all cores: {v}");
    assert!(has("main", "fused", "(n => \"v{n}\")"), "text from numbers by a light function: one fused loop: {v}");
    assert!(has("main", "ordered", "shout"), "¨ with printing stays in order: {v}");
    assert!(has("main", "task", "load("), "an implicit task: {v}");
    assert!(has("main", "fused", "xs × 2"), "fused: {v}");
    let out = mimic().args(["why", "shout", "--in"]).arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("nothing to decide"), "{}", String::from_utf8_lossy(&out.stdout));
    let out = mimic().args(["why", "main", "--in"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("∥ parallel") && text.contains("→ ordered") && text.contains("would run on all cores"), "{text}");
    // why a map stays off the GPU, not only which go there (reported by a
    // user; GPU kernels are made on macOS)
    if cfg!(target_os = "macos") {
        let g = dir.join("g.mim");
        std::fs::write(&g, "module main\n\nfn main() {\n    let n = parse_int(\"100000\") else { 0 }\n    let w: [f32] = ⍳ n ¨ (i => i × 0.5)\n    let a = ⍳ n ¨ (i => i × 0.25)\n    let c: [f32] = w ¨ (x => x × x)\n    print(+/ a + +/ c)\n}\n").unwrap();
        let out = mimic().args(["why", "--json", "--in"]).arg(&g).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let has = |kind: &str, code: &str, why: &str| v.as_array().unwrap().iter().any(|d| d["kind"] == kind && d["code"].as_str().unwrap().contains(code) && d["why"].as_str().unwrap().contains(why));
        assert!(has("cpu", "i × 0.25", "computes in f64"), "the reason a map stays on the CPU: {v}");
        assert!(has("gpu", "x × x", "GPU"), "an f32 map goes to the GPU: {v}");
    }
    // a matrix product, of record fields too: how it runs ("nothing to
    // decide" before, reported by a user)
    let m = dir.join("m.mim");
    // (the field declared a matrix: `[f64]` was a warning in 0.4.6, an
    // error since 0.4.7)
    std::fs::write(&m, "module main\n\ntype L = { w: [f64 × _ × _], b: [f64] }\n\nfn forward(l: L, x) {\n    l.w ⊠ x\n}\n\nfn main() {\n    let l = L { w: ⍳ 4 ¨ (i => 1.0 * i) ⥊ [2 2], b: [0.0 0.0] }\n    print(forward(l, ⍳ 4 ¨ (i => 2.0 * i) ⥊ [2 2]))\n}\n").unwrap();
    let out = mimic().args(["why", "forward", "--in"]).arg(&m).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("l.w ⊠ x") && text.contains("matrix product") && text.contains("BLAS"), "{text}");
    // a matrix in a field declared `[f64]`: an error (a warning in 0.4.6)
    let ml = dir.join("ml.mim");
    std::fs::write(&ml, "module main\n\ntype L = { w: [f64], b: [f64] }\n\nfn main() {\n    let l = L { w: ⍳ 4 ¨ (i => 1.0 * i) ⥊ [2 2], b: [0.0 0.0] }\n    print(l.b)\n}\n").unwrap();
    let out = mimic().arg("check").arg(&ml).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("error[E0401]") && err.contains("declare it `[f64 × _ × _]`"), "{err}");
    // a transposed operand, written in place or through a `let` used once
    // by the product: read in place, the transposed copy never made
    let t = dir.join("t.mim");
    std::fs::write(&t, "module main\n\nfn grad(x, dy) {\n    let xt = ⍉ x\n    xt ⊠ dy\n}\n\nfn main() {\n    let x = ⍳ 6 ¨ (i => 1.0 * i) ⥊ [3 2]\n    print(grad(x, x))\n    print(x ⊠ ⍉ x)\n}\n").unwrap();
    let out = mimic().args(["why", "--json", "--in"]).arg(&t).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let read_in_place = |code: &str| v.as_array().unwrap().iter().any(|d| d["code"].as_str().unwrap().contains(code) && d["why"].as_str().unwrap().contains("transposed copy never made"));
    assert!(read_in_place("xt ⊠ dy") && read_in_place("x ⊠ ⍉ x"), "{v}");
    // where code falls back to dynamic types, with the reason
    let d = dir.join("d.mim");
    std::fs::write(&d, "module main\n\nfn main() {\n    let seen = []\n    let mixed = [1 \"two\" 3]\n    print(\"{≢ seen} {≢ mixed}\")\n}\n").unwrap();
    let out = mimic().args(["why", "--json", "--in"]).arg(&d).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let dynamic = |code: &str, why: &str| v.as_array().unwrap().iter().any(|x| x["kind"] == "dynamic" && x["code"].as_str().unwrap().contains(code) && x["why"].as_str().unwrap().contains(why));
    assert!(dynamic("let seen = []", "⍬[i64]") && dynamic("let mixed", "different kinds"), "{v}");
    // every run fixture's decisions are explained
    let mut failed = Vec::new();
    for fx in fixtures("run") {
        let out = mimic().args(["why", "--json", "--in"]).arg(&fx).output().unwrap();
        if !out.status.success() || serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err() {
            failed.push(format!("{}: {}", fx.display(), String::from_utf8_lossy(&out.stderr)));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic audit`: every rule finds its failing fixture and not its passing
/// one (tests/audit), the gate fails on new findings only (baseline), SARIF
/// for code scanning, and dependencies that follow a branch.
#[test]
fn audit_rules() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/audit");
    let audit = |f: &Path| -> std::collections::BTreeSet<String> {
        let out = mimic().args(["audit", "--format", "json", "--fail-on", "never", "--in"]).arg(f).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}: {}", f.display(), String::from_utf8_lossy(&out.stderr)));
        v["findings"].as_array().unwrap().iter().map(|x| x["rule"].as_str().unwrap().to_string()).collect()
    };
    let mut problems = Vec::new();
    let mut rules = std::collections::BTreeSet::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let f = e.unwrap().path();
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let Some((rule, kind)) = name.trim_end_matches(".mim").split_once('_') else { continue };
        let rule = rule.to_uppercase();
        rules.insert(rule.clone());
        let found = audit(&f);
        match kind {
            "fail" if !found.contains(&rule) => problems.push(format!("{name}: {rule} not found ({found:?})")),
            "pass" if found.contains(&rule) => problems.push(format!("{name}: {rule} found")),
            _ => {}
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(rules.len() >= 14, "a fixture pair for every rule: {rules:?}");
    // the gate: a security finding fails; once in the baseline, it does not
    let tmp = std::env::temp_dir().join(format!("mimic-golden-audit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let f = tmp.join("a.mim");
    std::fs::copy(dir.join("s01_fail.mim"), &f).unwrap();
    let gate = |extra: &[&str]| mimic().arg("audit").args(extra).arg("--in").arg(&f).output().unwrap().status.success();
    assert!(!gate(&[]), "a new security finding fails");
    let base = tmp.join("base.json");
    assert!(gate(&["--update-baseline", "--baseline", base.to_str().unwrap()]), "{}", base.display());
    assert!(gate(&["--baseline", base.to_str().unwrap()]), "known findings pass");
    std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("print(os::shell(\"ls {dir}\"))", "print(os::shell(\"ls {dir}\"))\n    print(os::shell(\"rm {dir}\"))")).unwrap();
    assert!(!gate(&["--baseline", base.to_str().unwrap()]), "a new one fails again");
    assert!(gate(&["--fail-on", "never"]));
    // SARIF
    let out = mimic().args(["audit", "--format", "sarif", "--fail-on", "never", "--in"]).arg(&f).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["version"], "2.1.0");
    assert_eq!(v["runs"][0]["results"][0]["ruleId"], "S01");
    // S07: a dependency following a branch
    assert!(mimic().args(["create", "app"]).current_dir(&tmp).status().unwrap().success());
    let app = tmp.join("app");
    let m = std::fs::read_to_string(app.join("mim.mim")).unwrap();
    let start = m.find("dependencies {").unwrap();
    let end = start + m[start..].find('}').unwrap() + 1;
    let deps = "dependencies {\n    lib_a = { git = \"github.com/x/a.git\" }\n    lib_b = { git = \"github.com/x/b.git\", rev = \"v1.2.0\" }\n}";
    std::fs::write(app.join("mim.mim"), format!("{}{deps}{}", &m[..start], &m[end..])).unwrap();
    // (the dependencies need not exist for the manifest rule: audit only the manifest's view)
    let out = mimic().args(["audit", "--format", "json", "--fail-on", "never"]).current_dir(&app).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    // (the libraries are not installed: the code does not load, the manifest's rule still speaks)
    assert!(!out.status.success() && err.contains("S07") && err.contains("`lib_a` follows the default branch") && !err.contains("branch-dependency: `lib_b`"), "{text}{err}");
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// Contracts: `requires` and `ensures` are checked in debug builds and tests
/// (an early `return` too), cost nothing in release builds, appear in
/// signatures and keep their place under `mimic fmt`.
#[test]
fn contracts() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-contracts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("c.mim");
    let src = "module main\n\n// The whole square root of n.\nfn isqrt(n: i64) -> i64\n    requires n >= 0\n    ensures result * result <= n and (result + 1) * (result + 1) > n\n{\n    if n < 2 { return n }\n    let r = isqrt(n div 4) * 2\n    if (r + 1) * (r + 1) <= n { r + 1 } else { r }\n}\n\nfn wrong(n: i64) -> i64\n    ensures result > n\n{\n    if n > 5 { return n }\n    n + 1\n}\n\nfn main() {\n    print(isqrt(1000000))\n    print(wrong(3))\n    print(wrong(9))\n}\n";
    std::fs::write(&f, src).unwrap();
    let out = mimic().arg("run").arg(&f).output().unwrap();
    assert_eq!(out.status.code(), Some(101));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1000\n4\n");
    assert!(String::from_utf8_lossy(&out.stderr).contains("contract broken: `wrong` ensures result > n (line 14), but it returned 9"), "{}", String::from_utf8_lossy(&out.stderr));
    let out = mimic().args(["run", "--release"]).arg(&f).output().unwrap();
    assert!(out.status.success(), "release builds leave contracts out");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1000\n4\n9\n");
    std::fs::write(&f, src.replace("print(isqrt(1000000))", "print(isqrt(¯4))")).unwrap();
    let out = mimic().arg("run").arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("`isqrt` requires n >= 0 (line 5), and the call broke it"));
    std::fs::write(&f, src).unwrap();
    let out = mimic().args(["query", "--in"]).arg(&f).args(["docs", "name=isqrt"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["signature"], "fn isqrt(n: i64) -> i64\n    requires n >= 0\n    ensures result * result <= n and (result + 1) * (result + 1) > n");
    assert!(mimic().args(["fmt", "--check"]).arg(&f).status().unwrap().success(), "contract lines stay indented");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program's arguments arrive as they were given: spaces, quotes,
/// backslashes (on Windows the runtime splits the command line itself, by
/// the system's rules), letters past ASCII and an empty one.
#[test]
fn program_arguments() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-args-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n    os::args() ¨ (a => print(\"[{a}]\"))\n}\n").unwrap();
    let given = ["plain", "two words", "say \"hi\"", "back\\slash", "end\\", "tab\there", "", "héllo 日本", "a\\\"b", "\"\""];
    let out = mimic().arg("run").arg(&f).arg("--").args(given).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let want: String = given.iter().map(|a| format!("[{a}]\n")).collect();
    assert_eq!(String::from_utf8_lossy(&out.stdout), want);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Property tests: `test "…" for xs: [i64]` runs generated inputs, and a
/// failure is shrunk to the smallest case, the same on every run.
#[test]
fn property_tests() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-props-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("p.mim");
    std::fs::write(&f, "module main\n\nfn main() { print(1) }\n\ntest \"sorting keeps the length\" for xs: [i64] {\n    expect(≢ sort(xs) == ≢ xs)\n}\n\ntest \"reverse twice\" for s: str, xs: [str] {\n    expect(⌽ ⌽ xs == xs)\n    expect(≢ s >= 0)\n}\n\ntest \"every list is short\" for xs: [i64] {\n    expect(≢ xs < 3)\n}\n\ntest \"small numbers\" for x: i64 {\n    expect(x < 10)\n}\n").unwrap();
    let run = || {
        let out = mimic().arg("test").arg(&f).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let (ok, text) = run();
    assert!(!ok, "{text}");
    assert!(text.contains("✓ sorting keeps the length") && text.contains("✓ reverse twice"), "{text}");
    assert!(text.contains("the smallest failing case: xs = [0 0 0]"), "{text}");
    assert!(text.contains("the smallest failing case: x = 10"), "{text}");
    assert!(text.contains("left:  10") && text.contains("right: 10"), "the failed expect shows its sides: {text}");
    assert_eq!(run().1.lines().filter(|l| l.contains("smallest")).collect::<Vec<_>>(), text.lines().filter(|l| l.contains("smallest")).collect::<Vec<_>>(), "the same cases every run");
    std::fs::write(&f, "module main\n\nfn main() { print(1) }\n\ntest \"no\" for m: [str: i64] {\n    expect(true)\n}\n").unwrap();
    let out = mimic().arg("check").arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("property tests generate i64, f64, bool, str and lists of them"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn explain_codes() {
    let out = mimic().args(["explain", "E0401"]).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("E0401 (type-mismatch)"));
    let out = mimic().args(["explain", "--emit-json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v.as_array().unwrap().len() >= 50);
    let out = mimic().args(["explain", "E9999"]).output().unwrap();
    assert!(!out.status.success());
}

#[test]
fn create_build_cross() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-create-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ok = mimic().current_dir(&dir).args(["create", "demo", "--bin", "--lib"]).status().unwrap();
    assert!(ok.success());
    let proj = dir.join("demo");
    for f in ["mim.mim", "build.mim", "mod.mim", "src/main.mim", "src/lib.mim"] {
        assert!(proj.join(f).is_file(), "missing {f}");
    }
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[0 1 2 3 4 5 6 7 8 9]\n45\n[9 8 7]\n285\nhello from demo\n");
    // `mimic build` with no flags produces the fastest (release) binary
    let out = mimic().current_dir(&proj).arg("build").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(proj.join(format!("target/release/demo{}", std::env::consts::EXE_SUFFIX)).is_file(), "build must default to the release profile");
    // complete static Linux executables, built only with the tools inside mimic
    for (t, machine) in [("aarch64-linux-musl", 183u16), ("x86_64-linux-musl", 62)] {
        let out = mimic().current_dir(&proj).args(["build", "--target", t]).output().unwrap();
        assert!(out.status.success(), "{t}: {}", String::from_utf8_lossy(&out.stderr));
        let elf = std::fs::read(proj.join(format!("target/release/{t}/demo"))).unwrap();
        assert_eq!(&elf[..4], b"\x7fELF", "{t}");
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), machine, "{t}: e_machine");
        assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), 2, "{t}: ET_EXEC (static)");
    }
    // a target without a bundled C library still gets its object file
    let out = mimic().current_dir(&proj).args(["build", "--target", "x86_64-windows"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let coff = std::fs::read(proj.join("target/release/x86_64-windows-gnu/demo.o")).unwrap();
    assert_eq!(&coff[..2], &[0x64, 0x86], "x86-64 COFF object");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn nets() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/nets");
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "mnet")).collect();
    v.sort();
    v
}

/// Every `tests/nets/*.mnet` reduces to the value in its `.out` file:
/// sequentially, in parallel (with the node/array leak check on), and optimised.
#[test]
fn net_fixtures() {
    let mut failures = Vec::new();
    for f in shard(nets()) {
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
        for args in [&["--debug", "--threads", "1"][..], &["--debug", "--threads", "8"], &["--release"]] {
            let out = mimic().args(["net", "run"]).arg(&f).args(args).output().unwrap();
            let got = String::from_utf8_lossy(&out.stdout);
            if !out.status.success() || got != want {
                failures.push(format!("{} {args:?}: want {want:?} got {got:?}\n{}", f.display(), String::from_utf8_lossy(&out.stderr)));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Hammer the lock-free reducer: many parallel runs must all agree and leak nothing.
#[test]
fn net_parallel_stress() {
    let dir = std::env::temp_dir().join(format!("mimic-net-stress-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/nets/fib.mnet")).unwrap();
    let f = dir.join("fib24.mnet");
    std::fs::write(&f, src.replace("#20 r", "#24 r")).unwrap();
    for threads in ["2", "5", "12"] {
        for _ in 0..8 {
            let out = mimic().args(["net", "run", "--debug", "--threads", threads]).arg(&f).output().unwrap();
            assert!(out.status.success(), "threads={threads}: {}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), "46368\n", "threads={threads}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn targets_listing() {
    let out = mimic().args(["targets", "--json"]).output().unwrap();
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // everything comes from the linked LLVM
    let arches = v["arches"].as_array().unwrap();
    assert!(arches.len() > 50, "LLVM knows more than 50 architectures");
    let with_backend: Vec<&str> = arches.iter().filter(|a| !a["backend"].is_null()).map(|a| a["name"].as_str().unwrap()).collect();
    assert!(with_backend.len() >= 40, "{with_backend:?}");
    assert!(v["backends"].as_array().unwrap().iter().any(|b| b["name"] == "riscv64"));
    assert!(v["oses"].as_array().unwrap().iter().any(|o| o == "linux"));
    assert!(v["environments"].as_array().unwrap().iter().any(|e| e == "musleabihf"));
    assert!(v["executables"].as_array().unwrap().iter().any(|t| t == "x86_64-linux-musl"));
    let out = mimic().args(["targets", "--cpus", "x86_64"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).lines().any(|l| l == "znver4"));
    let out = mimic().args(["targets", "--check", "aarch64-linux", "--json"]).output().unwrap();
    let c: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(c["llvm"], "aarch64-unknown-linux-musl");
    let f = fixtures("run").into_iter().next().unwrap();
    let out = mimic().arg("build").arg(&f).args(["--target", "bogus-linux"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown architecture"));
}

/// Every CPU architecture with an LLVM backend in this build compiles Mimic
/// programs; GPU architectures explain that they need the GPU backend.
#[test]
fn every_backend_compiles() {
    let out = mimic().args(["targets", "--json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let f = fixtures("run").into_iter().find(|p| p.ends_with("basics.mim")).unwrap();
    let mut failures = Vec::new();
    // GPU backends take kernels, not whole programs (roadmap F8: GPU backend)
    const DEVICE: &[&str] = &["amdgcn", "amdgpu", "r600", "spirv", "spirv32", "spirv64", "dxil"];
    for a in v["arches"].as_array().unwrap().iter().filter(|a| !a["backend"].is_null()) {
        let name = a["name"].as_str().unwrap();
        let t = format!("{name}-unknown-unknown");
        // backends LLVM ships that cannot compile Mimic code yet say so
        if name == "arc" {
            let out = mimic().arg("build").arg(&f).args(["--target", &t]).output().unwrap();
            assert!(String::from_utf8_lossy(&out.stderr).contains("experimental ARC backend"), "{t}");
            continue;
        }
        if DEVICE.contains(&name) {
            let out = mimic().arg("build").arg(&f).args(["--target", &t]).output().unwrap();
            assert!(String::from_utf8_lossy(&out.stderr).contains("GPU target"), "{t}");
            continue;
        }
        let out = mimic().arg("build").arg(&f).args(["--target", &t]).output().unwrap();
        if !out.status.success() {
            failures.push(format!("{t}: {}", String::from_utf8_lossy(&out.stderr)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `mimic cc` is Clang with the target's C library filled in.
#[test]
fn mimic_cc() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let c = dir.join("hello.c");
    std::fs::write(&c, "#include <stdio.h>\n#include <math.h>\nint main(void){printf(\"%.3f\\n\", sqrt(2.0));return 0;}\n").unwrap();
    // native: compile, link with the embedded LLD, run
    let exe = dir.join("hello");
    let out = mimic().current_dir(&dir).args(["cc", "-O2", "hello.c", "-o"]).arg(&exe).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // (C's stdout in text mode writes \r\n on Windows)
    assert_eq!(String::from_utf8_lossy(&std::process::Command::new(&exe).output().unwrap().stdout).replace("\r\n", "\n"), "1.414\n");
    // cross: a static Linux executable with no flags beyond --target
    let out = mimic().current_dir(&dir).args(["cc", "--target=aarch64-linux", "hello.c", "-lm", "-o", "hello-linux"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let elf = std::fs::read(dir.join("hello-linux")).unwrap();
    assert_eq!(&elf[..4], b"\x7fELF");
    assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), 183, "aarch64");
    assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), 2, "static executable");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every run fixture, compiled to WebAssembly (WASI) and run in Node's WASI
/// implementation, prints exactly what the native build prints.
#[test]
fn wasi_fixtures() {
    // Node's WASI on Windows lacks parts of preview 1 (listing directories)
    // and its engine faults there; WASI programs are checked on Linux and macOS
    if cfg!(windows) {
        eprintln!("skipping: Node's WASI is incomplete on Windows");
        return;
    }
    let Ok(node) = std::process::Command::new("node").arg("--version").output() else {
        eprintln!("skipping: node is not installed");
        return;
    };
    assert!(node.status.success());
    let dir = std::env::temp_dir().join(format!("mimic-golden-wasi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runner = dir.join("run.mjs");
    std::fs::write(
        &runner,
        "import { WASI } from 'node:wasi';\nimport { readFileSync } from 'node:fs';\nconst f = process.argv[2];\n\
         const wasi = new WASI({ version: 'preview1', args: [f], env: {}, returnOnExit: true, preopens: { '/tmp': process.argv[3] } });\n\
         const m = await WebAssembly.compile(readFileSync(f));\n\
         process.exitCode = wasi.start(await WebAssembly.instantiate(m, wasi.getImportObject()));\n",
    )
    .unwrap();
    // programs that recurse deeper than a WebAssembly engine's call stack
    // allows (Node's is far smaller than a native thread's), one name a line
    let skip: Vec<String> = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/run/not-yet-wasi.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    let mut failures = Vec::new();
    for f in fixtures("run") {
        let stem = f.file_stem().unwrap().to_string_lossy().to_string();
        if skip.contains(&stem) {
            continue;
        }
        let out = mimic().arg("build").arg(&f).args(["--target", "wasm32-wasi", "--emit-json"]).output().unwrap();
        let v: serde_json::Value = match serde_json::from_slice(&out.stdout) {
            Ok(v) => v,
            Err(_) => {
                failures.push(format!("{stem}: build failed\n{}", String::from_utf8_lossy(&out.stderr)));
                continue;
            }
        };
        let Some(wasm) = v["artifacts"][0]["path"].as_str() else {
            failures.push(format!("{stem}: {v}"));
            continue;
        };
        // A WebAssembly program cannot crash its host: a signal kills Node only
        // through an engine fault (seen ~1-3% of runs on deep recursion under
        // load). Those runs are retried; wrong output or a trap fails at once.
        // the program's /tmp: a fresh host directory per fixture
        let tmp = dir.join(format!("tmp-{stem}"));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut run = std::process::Command::new("node").arg("--no-warnings").arg(&runner).arg(wasm).arg(&tmp).output().unwrap();
        for _ in 0..2 {
            let Some(sig) = signal_of(run.status) else { break };
            eprintln!("{stem}: node died from signal {sig} (engine fault); retrying");
            run = std::process::Command::new("node").arg("--no-warnings").arg(&runner).arg(wasm).arg(&tmp).output().unwrap();
        }
        let status = run.status;
        let mut probe = String::new();
        {
            if signal_of(status).is_some() {
                // still crashing: which engine settings avoid it (diagnostics)
                let sh = |c: &str| std::process::Command::new("sh").arg("-c").arg(c).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
                probe.push_str(&format!("ulimit -s: {}; node: {}\n", sh("ulimit -s"), sh("node --version")));
                for flags in [&["--liftoff-only"][..], &["--no-liftoff"], &["--stack-size=400"], &["--stack-size=4000"], &["--no-wasm-tier-up"], &["--no-wasm-lazy-compilation"], &["--no-wasm-trap-handler"], &["--single-threaded"]] {
                    let r = std::process::Command::new("node").arg("--no-warnings").args(flags).arg(&runner).arg(wasm).arg(&tmp).output().unwrap();
                    let ok = String::from_utf8_lossy(&r.stdout) == std::fs::read_to_string(f.with_extension("out")).unwrap_or_default();
                    probe.push_str(&format!("  node {flags:?}: {} ({})\n", if ok { "ok" } else { "differs" }, r.status));
                    if !r.status.success() {
                        let e = String::from_utf8_lossy(&r.stderr);
                        probe.push_str(&format!("    {}\n", e.lines().rev().take(3).collect::<Vec<_>>().join(" | ")));
                    }
                }
            }
        }
        // a fixture may expect different output under WASI (no processes, …)
        let wasi_out = f.with_extension("wasi.out");
        let want = std::fs::read_to_string(if wasi_out.is_file() { wasi_out } else { f.with_extension("out") }).unwrap();
        let got = String::from_utf8_lossy(&run.stdout);
        if got != want {
            failures.push(format!(
                "{stem} ({status}, {wasm})\n--- want\n{want}--- got\n{got}--- stderr\n{}{probe}",
                String::from_utf8_lossy(&run.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    if !failures.is_empty() {
        let _ = std::fs::write(std::env::temp_dir().join("mimic-wasi-failures.log"), failures.join("\n"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Apple platforms with an installed SDK: every variant links, with the right
/// platform in the binary; Mac Catalyst builds run here and must match.
#[test]
fn apple_platforms() {
    if !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return;
    }
    let f = fixtures("run").into_iter().find(|p| p.ends_with("basics.mim")).unwrap();
    for t in ["aarch64-ios-simulator", "aarch64-ios", "aarch64-tvos", "arm64_32-watchos", "aarch64-xros-simulator", "aarch64-ios-macabi", "x86_64-macos"] {
        let probe = std::process::Command::new("xcrun").args(["--sdk", sdk_of(t), "--show-sdk-path"]).output();
        if !probe.is_ok_and(|o| o.status.success()) {
            eprintln!("skipping {t}: SDK not installed");
            continue;
        }
        let out = mimic().arg("build").arg(&f).args(["--target", t, "--emit-json"]).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{t}: {}", String::from_utf8_lossy(&out.stderr)));
        assert_eq!(v["artifacts"][0]["kind"], "executable", "{t}: {v}");
        let exe = v["artifacts"][0]["path"].as_str().unwrap().to_string();
        let bytes = std::fs::read(&exe).unwrap();
        assert!(bytes[..4] == [0xcf, 0xfa, 0xed, 0xfe] || bytes[..4] == [0xce, 0xfa, 0xed, 0xfe], "{t}: Mach-O");
        // x86_64 macOS runs under Rosetta, when it is installed
        if t == "x86_64-macos" {
            if std::process::Command::new("arch").args(["-x86_64", "/usr/bin/true"]).status().is_ok_and(|s| s.success()) {
                let run = std::process::Command::new("arch").arg("-x86_64").arg(&exe).output().unwrap();
                assert_eq!(String::from_utf8_lossy(&run.stdout), std::fs::read_to_string(f.with_extension("out")).unwrap(), "{t}");
            }
            continue;
        }
        if t.ends_with("macabi") {
            let run = std::process::Command::new(&exe).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&run.stdout), std::fs::read_to_string(f.with_extension("out")).unwrap(), "{t}");
        }
    }
}

fn sdk_of(t: &str) -> &'static str {
    match t {
        t if t.ends_with("macos") => "macosx",
        t if t.ends_with("macabi") => "macosx",
        t if t.contains("ios-simulator") => "iphonesimulator",
        t if t.contains("ios") => "iphoneos",
        t if t.contains("tvos") => "appletvos",
        t if t.contains("watchos") => "watchos",
        t if t.contains("xros-simulator") => "xrsimulator",
        _ => "xros",
    }
}

/// `--cpu` tunes for a model LLVM knows; unknown names get a suggestion.
#[test]
fn cpu_flag() {
    let f = fixtures("run").into_iter().find(|p| p.ends_with("basics.mim")).unwrap();
    let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        let out = mimic().arg("run").arg(&f).args(["--release", "--cpu", "apple-m1"]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{}", String::from_utf8_lossy(&out.stderr));
    }
    let out = mimic().arg("build").arg(&f).args(["--target", "riscv64-linux", "--cpu", "sifive-u74"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = mimic().arg("build").arg(&f).args(["--target", "x86_64-linux", "--cpu", "znver44"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown CPU `znver44`") && err.contains("did you mean `znver4`?"), "{err}");
}

/// `mimic doc`: public items with their signatures and the comments above
/// them; private ones left out; HTML page and JSON.
#[test]
fn doc_command() {
    let dir = std::env::temp_dir().join(format!("mimic-doc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("shapes.mim");
    std::fs::write(
        &f,
        "module main\n\n// A point on the plane.\npub type Point = { x: f64, y: f64 }\n\n// Distance between two points, `a` and `b`.\npub fn dist(a: Point, b: Point, scale: f64 = 1.0) -> f64 {\n    scale * math::sqrt((a.x - b.x) * (a.x - b.x) + (a.y - b.y) * (a.y - b.y))\n}\n\nfn hidden() -> i64 { 1 }\n\nfn main() {\n    print(dist(Point { x: 0.0, y: 0.0 }, Point { x: 3.0, y: 4.0 }))\n}\n",
    )
    .unwrap();
    let out = mimic().arg("doc").arg(&f).arg("--json").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    let items = &v["modules"][0]["items"];
    assert_eq!(items[0]["signature"], "type Point = {\n    x: f64,\n    y: f64\n}");
    assert_eq!(items[0]["doc"], "A point on the plane.");
    assert_eq!(items[1]["signature"], "fn dist(a: Point, b: Point, scale: f64 = 1.0) -> f64");
    assert_eq!(items[1]["doc"], "Distance between two points, `a` and `b`.");
    assert_eq!(items.as_array().unwrap().len(), 2, "{v}");
    let html = mimic().arg("doc").arg(&f).arg("--out").arg(dir.join("out")).output().unwrap();
    assert!(html.status.success(), "{}", String::from_utf8_lossy(&html.stderr));
    let page = std::fs::read_to_string(dir.join("out/index.html")).unwrap();
    // (the signature is coloured: keywords and types in spans)
    assert!(page.contains("<code>a</code>") && page.contains("<span class=\"k\">fn</span> dist(a: <span class=\"t\">Point</span>") && !page.contains("hidden"), "{page}");
    let std = mimic().arg("doc").arg("--std").arg("--json").output().unwrap();
    let s: serde_json::Value = serde_json::from_slice(&std.stdout).unwrap();
    let paths: Vec<&str> = s["modules"].as_array().unwrap().iter().map(|m| m["path"].as_str().unwrap()).collect();
    assert!(paths.contains(&"fs") && paths.contains(&"http") && paths.contains(&"json"), "{paths:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Debug builds carry DWARF: the functions under their Mimic names, the
/// source file, line tables, as a debugger finds them (in the executable,
/// or on macOS in the object files its debug map names); release builds
/// carry none. Also with the machine code cut into parts and cached
/// (`MIMIC_OBJECT_MIN=0`: this small program is otherwise one object).
#[test]
fn debug_info() {
    let dir = std::env::temp_dir().join(format!("mimic-dwarf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("dwarfy.mim");
    std::fs::write(&f, "module main\n\nfn area(w: f64, h: f64) -> f64 {\n    let a = w * h\n    a\n}\n\nfn main() {\n    print(area(3.0, 4.0))\n}\n").unwrap();
    let has = |release: bool, parts: bool| -> (bool, bool, bool) {
        let mut c = mimic();
        if parts {
            c.env("MIMIC_OBJECT_MIN", "0").env("MIMIC_HOME", dir.join("home"));
        }
        let out = c.arg("build").arg(&f).arg(if release { "--release" } else { "--debug" }).arg("--emit-json").output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        let exe = std::path::PathBuf::from(v["artifacts"][0]["path"].as_str().unwrap());
        let mut bytes = std::fs::read(&exe).unwrap();
        // (the object files the executable names, as its debug map does on
        // macOS: paths ending in `.o` among its strings)
        let named: Vec<std::path::PathBuf> = bytes
            .split(|b| *b == 0)
            .filter_map(|s| std::str::from_utf8(s).ok())
            .filter(|s| s.ends_with(".o") && std::path::Path::new(s).is_absolute())
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
            .collect();
        for p in named {
            bytes.extend(std::fs::read(&p).unwrap());
        }
        let find = |s: &str| bytes.windows(s.len()).any(|w| w == s.as_bytes());
        (find("debug_line"), find("main::area"), find("dwarfy.mim"))
    };
    assert_eq!(has(false, false), (true, true, true));
    assert_eq!(has(false, true), (true, true, true));
    let release = has(true, false);
    assert!(!release.0 && !release.1, "{release:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--fast-math` and `--strict-math`: every fixture of numbers gives its
/// expected output either way (their float results are exact), and the two
/// flags exclude each other.
#[test]
fn math_flags() {
    for name in ["fusion.mim", "sized_numbers.mim", "gpu_map.mim", "each_kernels.mim"] {
        let f = fixtures("run").into_iter().find(|p| p.ends_with(name)).unwrap();
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap();
        for flag in ["--fast-math", "--strict-math"] {
            let out = mimic().arg("run").arg(&f).args(["--release", flag]).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name} {flag}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
    let f = fixtures("run").into_iter().find(|p| p.ends_with("basics.mim")).unwrap();
    let out = mimic().arg("build").arg(&f).args(["--fast-math", "--strict-math"]).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("cannot be used with"));
}

/// A real C library with no binding code: SQLite's header is imported, its
/// handles are opaque `cptr` values, out-parameters are one-element arrays.
#[test]
fn c_import_sqlite() {
    if !cfg!(target_os = "macos") {
        return; // macOS ships SQLite (header in the SDK, library in the OS)
    }
    let dir = std::env::temp_dir().join(format!("mimic-golden-sqlite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "sq"]).status().unwrap().success());
    let proj = dir.join("sq");
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "link = [\"sqlite3\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        r#"module main

extern "C" include "sqlite3.h"

fn main() {
    let mut db_out = [0]
    print(unsafe { c::sqlite3_open(":memory:", db_out) })
    let db = db_out[0]
    let mut stmt_out = [0]
    let mut tail = [0]
    print(unsafe { c::sqlite3_prepare_v2(db, "select 'mimic', 40 + 2", ¯1, stmt_out, tail) })
    let stmt = stmt_out[0]
    print(unsafe { c::sqlite3_step(stmt) })
    print(unsafe { c::sqlite3_column_text(stmt, 0) })
    print(unsafe { c::sqlite3_column_int64(stmt, 1) })
    print(unsafe { c::sqlite3_finalize(stmt) } + unsafe { c::sqlite3_close(db) })
}
"#,
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n0\n100\nmimic\n42\n0\n", "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C sources listed in mim.mim are compiled for the target and linked in;
/// their header is imported directly.
#[test]
fn c_sources_in_project() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-csrc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "cv"]).status().unwrap().success());
    let proj = dir.join("cv");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(proj.join("c/vec.h"), "double dot(const double *a, const double *b, int n);\nconst char *greeting(void);\n").unwrap();
    std::fs::write(
        proj.join("c/vec.c"),
        "#include \"vec.h\"\ndouble dot(const double *a, const double *b, int n) { double s = 0; for (int i = 0; i < n; i++) s += a[i] * b[i]; return s; }\nconst char *greeting(void) { return \"hello from C\"; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/vec.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"vec.h\"\n\nfn main() {\n    print(c::dot([1.0 2.0 3.0], [4.0 5.0 6.0], 3))\n    print(c::greeting())\n}\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "32.0\nhello from C\n", "{}", String::from_utf8_lossy(&out.stderr));
    // the same project, cross-compiled: the C file is built for the target too
    let out = mimic().current_dir(&proj).args(["build", "--target", "aarch64-linux"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A project's C source may define a function with the name of one of the
/// runtime's own helpers (`static` there: `expand`, `geti`, `reduce`), used
/// by its C code only (a name the program declares is told apart when the
/// runtime's bitcode is linked in). A release build writes the module in
/// parts, which makes those helpers global symbols (hidden): each gets a
/// suffix of its own (shim.cpp's mimic_split_codegen), so they no longer
/// clash with the C source's, which failed to link in release builds only.
#[test]
fn c_sources_share_names_with_the_runtime() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-csame-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "same"]).status().unwrap().success());
    let proj = dir.join("same");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(proj.join("c/same.h"), "long api(long x);\n").unwrap();
    std::fs::write(
        proj.join("c/same.c"),
        "#include \"same.h\"\nlong expand(long x) { return x * 2; }\nlong geti(long x) { return x + 1; }\nlong reduce(long x) { return x - 1; }\nlong api(long x) { return expand(x) + geti(x) + reduce(x); }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/same.c\"]\n    include = [\"c\"]")).unwrap();
    // (lists made and freed, texts, a map: the runtime's allocator and its
    // helpers in the program, enough code for the module to be split)
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"same.h\"\n\nfn main() {\n    let n = parse_int(\"20\") else { 0 }\n    let xs = ⍳ n ¨ (i => c::api(i))\n    let m: [str: i64] = [\"a\": +/ xs]\n    print(\"{+/ xs} {m}\")\n    print(join(xs ¨ (x => \"{x}\"), \",\"))\n}\n",
    )
    .unwrap();
    let want = "760 [\"a\": 760]\n0,4,8,12,16,20,24,28,32,36,40,44,48,52,56,60,64,68,72,76\n";
    for profile in ["--release", "--debug"] {
        let out = mimic().current_dir(&proj).args(["run", profile]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{profile}: {}", String::from_utf8_lossy(&out.stderr));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C structs by value, both ways, nested and anonymous-typedef'd: the
/// importer turns them into records and generates wrappers Clang compiles.
#[test]
fn c_structs_by_value() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cstruct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "geo"]).status().unwrap().success());
    let proj = dir.join("geo");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/geo.h"),
        "struct vec2 { double x, y; };\ntypedef struct { int w; int h; } size2;\ntypedef struct rect { struct vec2 origin; size2 size; unsigned char flags; } rect_t;\n\
         double vlen(struct vec2 v);\nstruct vec2 vadd(struct vec2 a, struct vec2 b);\nrect_t mkrect(double x, double y, int w, int h);\nint area(rect_t r);\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("c/geo.c"),
        "#include <math.h>\n#include \"geo.h\"\ndouble vlen(struct vec2 v) { return sqrt(v.x * v.x + v.y * v.y); }\n\
         struct vec2 vadd(struct vec2 a, struct vec2 b) { struct vec2 r = { a.x + b.x, a.y + b.y }; return r; }\n\
         rect_t mkrect(double x, double y, int w, int h) { rect_t r; r.origin.x = x; r.origin.y = y; r.size.w = w; r.size.h = h; r.flags = 7; return r; }\n\
         int area(rect_t r) { return r.size.w * r.size.h; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/geo.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"geo.h\"\n\nfn main() {\n    print(c::vlen(c::Vec2 { x: 3.0, y: 4.0 }))\n    print(c::vadd(c::Vec2 { x: 3.0, y: 4.0 }, c::Vec2 { x: 1.0, y: 1.0 }))\n\
         \n    let r = c::mkrect(1.5, 2.5, 640, 480)\n    print(r)\n    print(c::area(r))\n}\n",
    )
    .unwrap();
    let want = "5.0\nVec2 { x: 4.0, y: 5.0 }\nRect { origin: Vec2 { x: 1.5, y: 2.5 }, size: Size2 { w: 640, h: 480 }, flags: 7 }\n307200\n";
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{}", String::from_utf8_lossy(&out.stderr));
    for t in ["aarch64-linux", "x86-linux", "wasm32-wasi"] {
        let out = mimic().current_dir(&proj).args(["build", "--target", t]).output().unwrap();
        assert!(out.status.success(), "{t}: {}", String::from_utf8_lossy(&out.stderr));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C names keep their spelling under `c::`, keywords and glyph words too
/// (`c::div` from stdlib.h, a field `t.type`, `c::sum`), next to Mimic's own.
#[test]
fn c_reserved_names() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-creserved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "kw"]).status().unwrap().success());
    let proj = dir.join("kw");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/kw.h"),
        "struct token { int type; int match; };
struct token next(int type);
int sum(int a, int b);
int take(int n);
",
    )
    .unwrap();
    std::fs::write(
        proj.join("c/kw.c"),
        "#include \"kw.h\"\nstruct token next(int type) { struct token t = { type + 1, 7 }; return t; }\n\
         int sum(int a, int b) { return a + b; }\nint take(int n) { return n * 2; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/kw.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"kw.h\"\ntrusted extern \"C\" include \"stdlib.h\"\n\n\
         fn main() {\n    let t = c::next(4)\n    print((t.type, t.match))\n    print(c::sum(2, 3))\n    print(c::take(21))\n\
             let d = c::div(17, 5)\n    print((d.quot, d.rem))\n    print(c::abs(¯3))\n    print([1 2 3] ▷ sum)\n}\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "(5, 7)\n5\n42\n(3, 2)\n3\n6\n", "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Constants and globals from C: `#define` numbers, text and floats, enum
/// values (counted), `extern` globals read live, expression macros
/// (`c::stdout`, `c::errno`), from a project header and system headers.
#[test]
fn c_constants() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cconst-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "kc"]).status().unwrap().success());
    let proj = dir.join("kc");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/kc.h"),
        "#define ANSWER 42\n#define TWICE (ANSWER * 2)\n#define HALF (0.5f)\n#define GREETING \"hi\\tthere\"\n\
         #define ALL_BITS 0xFFFFFFFFFFFFFFFFULL\nenum color { RED, GREEN = 5, BLUE };\nextern int counter;\nint bump(void);\n",
    )
    .unwrap();
    std::fs::write(proj.join("c/kc.c"), "#include \"kc.h\"\nint counter = 7;\nint bump(void) { return ++counter; }\n").unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/kc.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"kc.h\"\ntrusted extern \"C\" include \"stdio.h\"\n\
         trusted extern \"C\" include \"errno.h\"\ntrusted extern \"C\" include \"math.h\"\n\n\
         fn main() {\n    print((c::ANSWER, c::TWICE, c::HALF, c::GREETING, c::ALL_BITS))\n    print((c::RED, c::GREEN, c::BLUE))\n\
             print(c::counter)\n    c::bump()\n    print(c::counter)\n    print((c::SEEK_END, c::EOF, c::M_PI > 3.14))\n\
             print(c::fflush(c::stdout))\n    print(c::errno >= 0)\n}\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "(42, 84, 0.5, \"hi\tthere\", -1)\n(0, 5, 6)\n7\n8\n(2, -1, true)\n0\ntrue\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // the same program for Windows: its getters link against mingw-w64
    let out = mimic().current_dir(&proj).args(["build", "--target", "x86_64-windows"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Structs with array fields, `c::T { … }` with fields left out (zero, as
/// `= {0}`), plain structs through pointers (`const`: copied in; otherwise
/// copied in and back out, in a tuple with the result), termios, and
/// `mimic check --fix` adding `c::` to old code.
#[test]
fn c_struct_pointers() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cptr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "ka"]).status().unwrap().success());
    let proj = dir.join("ka");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/ka.h"),
        "struct buf { char data[4]; int len; };\nstruct pt { double xy[2]; };\nstruct box { struct pt corner; int tags[3]; };\n\
         int sum_buf(struct buf b);\nstruct buf make_buf(int n);\nvoid fill_box(struct box *b);\ndouble box_area(const struct box *b);\n\
         int scale(struct pt *p, double k);\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("c/ka.c"),
        "#include \"ka.h\"\nint sum_buf(struct buf b) { int s = 0; for (int i = 0; i < 4; i++) s += b.data[i]; return s + b.len; }\n\
         struct buf make_buf(int n) { struct buf b = {{1, 2, 3, 4}, n}; return b; }\n\
         void fill_box(struct box *b) { b->corner.xy[0] = 3; b->corner.xy[1] = 4; b->tags[2] = 9; }\n\
         double box_area(const struct box *b) { return b->corner.xy[0] * b->corner.xy[1]; }\n\
         int scale(struct pt *p, double k) { p->xy[0] *= k; p->xy[1] *= k; return 7; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/ka.c\"]\n    include = [\"c\"]")).unwrap();
    // termios is a Unix header: the Windows run checks the rest
    let (tio_inc, tio_use) = if cfg!(unix) {
        (
            "trusted extern \"C\" include \"termios.h\"\n",
            "    let (got, t) = c::tcgetattr(0, c::Termios {})\n    print((got == 0 or got == ¯1, ≢ t.c_cc == c::NCCS))\n",
        )
    } else {
        ("", "    print((true, true))\n")
    };
    std::fs::write(
        proj.join("src/main.mim"),
        format!(
            "module main\n\ntrusted extern \"C\" include \"ka.h\"\n{tio_inc}\n\
             fn main() {{\n    print(c::sum_buf(c::Buf {{ data: [1 2 3 4], len: 10 }}))\n    print(c::make_buf(5))\n    print(c::Buf {{ len: 2 }})\n\
                 let b = c::fill_box(c::Box {{}})\n    print(b)\n    print(c::box_area(b))\n\
                 let (rc, p) = c::scale(c::Pt {{ xy: [1.0 2.0] }}, 3.0)\n    print((rc, p))\n{tio_use}}}\n"
        ),
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").stdin(std::process::Stdio::null()).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "20\nBuf { data: [1 2 3 4], len: 5 }\nBuf { data: [0 0 0 0], len: 2 }\nBox { corner: Pt { xy: [3.0 4.0] }, tags: [0 0 9] }\n12.0\n(7, Pt { xy: [3.0 6.0] })\n(true, true)\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // old code without `c::`: `mimic check --fix` adds it, functions and constants alike
    let old = dir.join("old.mim");
    std::fs::write(&old, "module main\n\ntrusted extern \"C\" include \"math.h\"\ntrusted extern \"C\" include \"stdio.h\"\n\nfn main() {\n    print(floor(2.7) + ceil(4.0))\n    print(SEEK_END)\n}\n").unwrap();
    assert!(mimic().args(["check", "--fix"]).arg(&old).status().unwrap().success());
    let fixed = std::fs::read_to_string(&old).unwrap();
    assert!(fixed.contains("c::floor(2.7) + c::ceil(4.0)") && fixed.contains("print(c::SEEK_END)"), "{fixed}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C unions: a record with one field per member; from C every member is
/// filled in, to C the members that are not zero are written (so the one
/// set wins); by value, in structs, through pointers, with array members.
#[test]
fn c_unions() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cunion-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "ku"]).status().unwrap().success());
    let proj = dir.join("ku");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/ku.h"),
        "union num { int i; float f; };\ntypedef union { long long whole; unsigned char bytes[8]; } word;\nstruct tagged { int kind; union num value; };\n\
         int kind_of(union num n);\nunion num make_float(float x);\ndouble read(struct tagged t);\nvoid bump(struct tagged *t);\nlong long low_byte(word w);\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("c/ku.c"),
        "#include \"ku.h\"\nint kind_of(union num n) { return n.i; }\nunion num make_float(float x) { union num n; n.f = x; return n; }\n\
         double read(struct tagged t) { return t.kind == 0 ? t.value.i : t.value.f; }\n\
         void bump(struct tagged *t) { if (t->kind == 0) t->value.i += 1; else t->value.f += 1.0f; }\n\
         long long low_byte(word w) { return w.bytes[0]; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/ku.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\ntrusted extern \"C\" include \"ku.h\"\n\nfn main() {\n    print(c::kind_of(c::Num { i: 42 }))\n\
             let n = c::make_float(2.5)\n    print((n.f, c::kind_of(n) == 1075838976))\n\
             print(c::read(c::Tagged { kind: 0, value: c::Num { i: 7 } }))\n    print(c::read(c::Tagged { kind: 1, value: c::Num { f: 1.5 } }))\n\
             let t = c::bump(c::Tagged { kind: 1, value: c::Num { f: 1.5 } })\n    print(t.value.f)\n\
             print((c::low_byte(c::Word { whole: 258 }), c::low_byte(c::Word { bytes: [9 0 0 0 0 0 0 0] })))\n    print(c::Num {})\n}\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "42\n(2.5, true)\n7.0\n1.5\n2.5\n(2, 9)\nNum { i: 0, f: 0.0 }\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 3000 WebSocket connections open at the same time against one server
/// (0.2.2): each client holds its connection for half a second, so this
/// passes in seconds only when they all wait at once on the event loop
/// (`¨` over a function that waits: a task per element), on every OS.
#[test]
fn websocket_scale() {
    let start = 12000 + (std::process::id() as u16 % 6000) + 500;
    let port = (start..start + 1000).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).expect("a free port");
    let dir = std::env::temp_dir().join(format!("mimic-golden-wsscale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("scale.mim");
    std::fs::write(
        &src,
        format!(
            "module main\n\nfn echo(sock: ws::Socket) -> i64 {{\n    match ws::receive(sock) {{\n        Ok(ws::Text(t)) => {{\n            ws::send(sock, t)\n            1\n        }}\n        _ => 0,\n    }}\n}}\n\n\
             fn client(port: i64, i: i64) -> i64 {{ attempt(port, i, 5) }}\n\n\
             fn attempt(port: i64, i: i64, left: i64) -> i64 {{\n    match ws::connect(\"ws://127.0.0.1:{{port}}/\") {{\n        Ok(s) => {{\n            time::sleep(500ms)\n            ws::send(s, \"hi {{i}}\")\n\
                         let back = match ws::receive(s) {{\n                Ok(ws::Text(t)) => if t == \"hi {{i}}\" {{ 1 }} else {{ 0 }},\n                _ => 0,\n            }}\n            ws::close(s)\n            back\n        }}\n\
                         Err(e) => if left > 0 {{\n            time::sleep(200ms)\n            attempt(port, i, left - 1)\n        }} else {{ 0 }},\n    }}\n}}\n\n\
             fn server(port: i64, n: i64) -> Result[i64, str] {{ ws::serve_connections(port, echo, n) }}\n\n\
             fn main() {{\n    let n = 3000\n    let port = {port}\n    let served = server(port, n)\n    time::sleep(300ms)\n    let start = time::clock()\n\
                 let ok = +/ (⍳ n ¨ (i => client(port, i)))\n    print(\"{{ok}} of {{n}} echoed\")\n    print(served)\n    print((time::clock() - start) < 30s)\n}}\n"
        ),
    )
    .unwrap();
    // built first, then run with a deadline: a connection lost for good
    // would leave the server waiting for it forever
    let built = mimic().args(["build", "--release"]).arg(&src).output().unwrap();
    let log = String::from_utf8_lossy(&built.stdout).to_string() + &String::from_utf8_lossy(&built.stderr);
    let exe = log.lines().find_map(|l| l.split_once("→ ").map(|(_, p)| p.trim().to_string())).unwrap_or_else(|| panic!("no executable built:\n{log}"));
    let mut child = Command::new(&exe).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("websocket_scale: still running after 120 s (a connection never served)");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3000 of 3000 echoed\nOk(3000)\ntrue\n", "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Mimic called from C: `extern "C" fn` exports, `--emit-header`, a C program
/// linked against the Mimic library (the runtime starts itself).
#[test]
fn export_to_c() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-export-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "mm", "--lib"]).status().unwrap().success());
    let proj = dir.join("mm");
    std::fs::write(
        proj.join("src/lib.mim"),
        "module lib\n\ntrusted extern \"C\" include \"math.h\"\n\n\
         pub extern \"C\" fn mm_hypot(a: f64, b: f64) -> f64 { c::sqrt(a * a + b * b) }\n\
         pub extern \"C\" fn mm_sum_to(n: i64) -> i64 { ⍳ n ▷ +/ }\n\
         pub extern \"C\" fn mm_is_even(n: i64) -> bool { n % 2 == 0 }\n\
         pub extern \"C\" fn mm_greet(name: cstr) -> cstr { \"hello, {name}\" }\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).args(["build", "--emit-header"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let h = std::fs::read_to_string(proj.join("target/release/mm.h")).unwrap();
    assert!(h.contains("double mm_hypot(double a, double b);") && h.contains("char * mm_greet(const char * name);"), "{h}");
    std::fs::write(
        proj.join("main.c"),
        "#include <stdio.h>\n#include <stdlib.h>\n#include \"mm.h\"\nint main(void) {\n  printf(\"%.1f %lld %d%d\\n\", mm_hypot(3, 4), (long long)mm_sum_to(1000), mm_is_even(10), mm_is_even(7));\n  char *g = mm_greet(\"C\"); printf(\"%s\\n\", g); free(g); return 0;\n}\n",
    )
    .unwrap();
    let mut cc = mimic();
    cc.current_dir(&proj).args(["cc", "main.c", "-Itarget/release", "target/release/libmm.a", "-o", "main_c"]);
    if cfg!(target_os = "linux") {
        // glibc keeps maths and threads in their own libraries
        cc.args(["-lm", "-lpthread"]);
    }
    let out = cc.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let run = std::process::Command::new(proj.join("main_c")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"), "5.0 499500 10\nhello, C\n");

    // the same library shared (.dll, .so, .dylib): linked against, and loaded at run time
    let out = mimic().current_dir(&proj).args(["build", "--shared", "--emit-json"]).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(v["artifacts"][0]["kind"], "shared-library", "{v}");
    let (shared, link_with) = if cfg!(windows) {
        ("mm.dll", "target/release/libmm.dll.a")
    } else if cfg!(target_os = "macos") {
        ("libmm.dylib", "target/release/libmm.dylib")
    } else {
        ("libmm.so", "target/release/libmm.so")
    };
    assert!(v["artifacts"][0]["path"].as_str().unwrap().ends_with(shared), "{v}");
    let mut cc = mimic();
    cc.current_dir(&proj).args(["cc", "main.c", "-Itarget/release", link_with, "-o", "main_shared"]);
    if !cfg!(windows) {
        cc.arg("-Wl,-rpath,target/release");
    }
    let out = cc.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let mut run = std::process::Command::new(proj.join("main_shared"));
    run.current_dir(&proj);
    if cfg!(windows) {
        // Windows finds DLLs on PATH
        run.env("PATH", format!("{};{}", proj.join("target/release").display(), std::env::var("PATH").unwrap_or_default()));
    }
    let run = run.output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"), "5.0 499500 10\nhello, C\n", "{}", String::from_utf8_lossy(&run.stderr));
    // only the `extern "C" fn`s are exported
    std::fs::write(
        proj.join("load.c"),
        "#include <stdio.h>\n#ifdef _WIN32\n#include <windows.h>\n#define OPEN(p) LoadLibraryA(p)\n#define SYM(h, n) (void *)GetProcAddress(h, n)\n\
         #else\n#include <dlfcn.h>\n#define OPEN(p) dlopen(p, RTLD_NOW)\n#define SYM(h, n) dlsym(h, n)\n#endif\n\
         int main(int argc, char **argv) {\n  void *h = OPEN(argv[1]);\n  if (!h) { puts(\"no library\"); return 1; }\n\
           long long (*sum_to)(long long) = (long long (*)(long long))SYM(h, \"mm_sum_to\");\n\
           printf(\"%lld %d\\n\", sum_to ? sum_to(10) : -1LL, SYM(h, \"mim_rt_init\") == 0);\n  return 0;\n}\n",
    )
    .unwrap();
    let mut cc = mimic();
    cc.current_dir(&proj).args(["cc", "load.c", "-o", "load_c"]);
    if cfg!(target_os = "linux") {
        cc.arg("-ldl");
    }
    let out = cc.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let run = std::process::Command::new(proj.join("load_c")).arg(proj.join("target/release").join(shared)).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"), "45 1\n", "{}", String::from_utf8_lossy(&run.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C ABI conformance: struct shapes whose passing rules differ by platform
/// (1-byte, float/double HFAs, int+float, 64-byte, padded, nested, stack
/// spill) round-trip exactly on every stable target.
#[test]
fn abi_conformance() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/abi");
    let want = std::fs::read_to_string(src.join("expected.out")).unwrap();
    let dir = std::env::temp_dir().join(format!("mimic-golden-abi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "abi"]).status().unwrap().success());
    let proj = dir.join("abi");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    for f in ["abi.h", "abi.c"] {
        std::fs::copy(src.join(f), proj.join("c").join(f)).unwrap();
    }
    std::fs::copy(src.join("main.mim"), proj.join("src/main.mim")).unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/abi.c\"]\n    include = [\"c\"]")).unwrap();

    let build = |t: Option<&str>| -> String {
        let mut c = mimic();
        c.current_dir(&proj).args(["build", "--emit-json"]);
        if let Some(t) = t {
            c.args(["--target", t]);
        }
        let out = c.output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{t:?}: {}", String::from_utf8_lossy(&out.stderr)));
        v["artifacts"][0]["path"].as_str().unwrap_or_else(|| panic!("{t:?}: {v}")).to_string()
    };
    let check = |name: &str, out: std::process::Output| {
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name}: {}", String::from_utf8_lossy(&out.stderr));
    };
    // native
    check("native", std::process::Command::new(build(None)).output().unwrap());
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        check("catalyst", std::process::Command::new(build(Some("aarch64-ios-macabi"))).output().unwrap());
        if std::process::Command::new("arch").args(["-x86_64", "/usr/bin/true"]).status().is_ok_and(|s| s.success()) {
            check("x86_64 (Rosetta)", std::process::Command::new("arch").arg("-x86_64").arg(build(Some("x86_64-macos"))).output().unwrap());
        }
    }
    // WebAssembly, when node is available
    if std::process::Command::new("node").arg("--version").output().is_ok() {
        let wasm = build(Some("wasm32-wasi"));
        let runner = dir.join("run.mjs");
        std::fs::write(
            &runner,
            "import { WASI } from 'node:wasi';\nimport { readFileSync } from 'node:fs';\nconst wasi = new WASI({ version: 'preview1', args: [process.argv[2]], env: {}, returnOnExit: true });\n\
             const m = await WebAssembly.compile(readFileSync(process.argv[2]));\nprocess.exitCode = wasi.start(await WebAssembly.instantiate(m, wasi.getImportObject()));\n",
        )
        .unwrap();
        check("wasm32-wasi", std::process::Command::new("node").arg("--no-warnings").arg(&runner).arg(wasm).output().unwrap());
    }
    // links for the other ABIs
    for t in ["aarch64-linux", "x86_64-linux", "riscv64-linux", "arm-linux", "x86-linux", "powerpc64le-linux"] {
        build(Some(t));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// C callbacks: Mimic functions, lambdas and closures passed to C as
/// function pointers through generated trampolines (nested calls included).
#[test]
fn c_callbacks() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-cb-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "cbp"]).status().unwrap().success());
    let proj = dir.join("cbp");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(
        proj.join("c/cb.h"),
        "typedef double (*real_fn)(double);\ndouble integrate(real_fn f, double a, double b, int n);\n\
         long long apply_twice(long long (*f)(long long), long long x);\nvoid count_up(int n, void (*visit)(int i, void *ud), void *ud);\n\
         int sum_mapped(int n, int (*f)(int));\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("c/cb.c"),
        "#include \"cb.h\"\ndouble integrate(real_fn f, double a, double b, int n) { double h = (b - a) / n, s = 0; for (int i = 0; i < n; i++) s += f(a + (i + 0.5) * h) * h; return s; }\n\
         long long apply_twice(long long (*f)(long long), long long x) { return f(f(x)); }\n\
         void count_up(int n, void (*visit)(int, void *), void *ud) { for (int i = 0; i < n; i++) visit(i, ud); }\n\
         int sum_mapped(int n, int (*f)(int)) { int s = 0; for (int i = 1; i <= n; i++) s += f(i); return s; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/cb.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\nextern \"C\" include \"cb.h\"\n\nfn square(x: f64) -> f64 { x × x }\n\nfn main() {\n\
         \x20   let area = unsafe { c::integrate(x => 2.0 × x, 0.0, 1.0, 10) }\n    print(\"{area:.6}\")\n    let k = 10\n    print(unsafe { c::apply_twice(x => x + k, 1) })\n\
         \x20   unsafe { c::count_up(3, (i, ud) => print(\"visit {i}\"), 0) }\n    print(unsafe { c::sum_mapped(4, i => unsafe { c::apply_twice(j => j × 2, i) }) })\n\
         \x20   print(unsafe { c::integrate(square, 0.0, 1.0, 4) })\n}\n",
    )
    .unwrap();
    let out = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1.000000\n21\nvisit 0\nvisit 1\nvisit 2\n40\n0.328125\n", "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The memory check of debug builds: a value released, retained or read
/// after it was freed stops the program with what was done and what the
/// value was (here C code does it through the runtime's own functions: a
/// Mimic program cannot, unless the compiler is wrong).
#[test]
fn memory_check() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-memcheck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "mcp"]).status().unwrap().success());
    let proj = dir.join("mcp");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(proj.join("c/uaf.h"), "int freed_then(int how);\n").unwrap();
    std::fs::write(
        proj.join("c/uaf.c"),
        "#include \"uaf.h\"\nvoid *mim_alloc_vec(int dtype, long long n);\nvoid mim_release(void *v);\nvoid mim_retain(void *v);\n\
         void *mim_int(long long x);\nvoid *mim_index(void *xs, void *i);\n\
         int freed_then(int how) { void *v = mim_alloc_vec(0, 4); mim_release(v);\n\
         if (how == 0) mim_release(v); else if (how == 1) mim_retain(v); else mim_index(v, mim_int(0));\n\
         return 0; }\n",
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/uaf.c\"]\n    include = [\"c\"]")).unwrap();
    for (how, done) in [(0, "released"), (1, "retained"), (2, "read")] {
        std::fs::write(
            proj.join("src/main.mim"),
            format!("module main\n\nextern \"C\" include \"uaf.h\"\n\nfn main() {{\n    print(\"before\")\n    print(unsafe {{ c::freed_then({how}) }})\n}}\n"),
        )
        .unwrap();
        let out = mimic().current_dir(&proj).args(["run", "--debug"]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n", "{err}");
        assert!(!out.status.success(), "{err}");
        assert!(err.contains(&format!("memory check: a value ([i64], 4 elements) was {done} after it was freed")), "{err}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic build --web`: the page's own loader (taken from its index.html)
/// starts the program in node, then each line of `<name>.events` is sent as
/// the page would send it; what comes back must match `<name>.out`.
#[test]
fn web_pages() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipping: node is not installed");
        return;
    }
    let dir = std::env::temp_dir().join(format!("mimic-golden-web-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let driver = dir.join("drive.cjs");
    std::fs::write(
        &driver,
        r#"const fs = require('fs'), path = require('path')
const [page, events] = process.argv.slice(2)
let html = fs.readFileSync(path.join(page, 'index.html'), 'utf8')
let js = html.slice(html.indexOf('<script type="module">') + 22, html.indexOf('</script>'))
js = js.slice(0, js.indexOf('if (!ex.mim_ui_script)'))
js = js.replace("await WebAssembly.instantiateStreaming(fetch('app.wasm'), imports)", "await WebAssembly.instantiate(fs.readFileSync(path.join(page, 'app.wasm')), imports)")
js += `
const start = JSON.parse(call(''))
console.log('title: ' + start.title + ', timers (ms): ' + JSON.stringify(start.every))
console.log(start.html)
for (const e of fs.readFileSync(events, 'utf8').split(String.fromCharCode(10)).filter(l => l)) console.log(call(e))
`
new Function('fs', 'path', 'page', 'events', 'return (async () => {' + js.replace('const { instance }', 'var { instance }') + '})()')(fs, path, page, events)
"#,
    )
    .unwrap();
    let mut failures = Vec::new();
    for f in fixtures("web") {
        let out = mimic().arg("build").arg("--web").arg(&f).arg("--emit-json").output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        let page = v["artifacts"][0]["path"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
        let run = Command::new("node").arg(&driver).arg(&page).arg(f.with_extension("events")).output().unwrap();
        let got = String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n");
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap_or_default();
        if got != want {
            failures.push(format!("{}\n--- want\n{want}--- got\n{got}--- stderr\n{}", f.display(), String::from_utf8_lossy(&run.stderr)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Native windows (AppKit, Win32, GTK 3): each tests/fixtures/window/*.mim is
/// driven by its .steps through the real controls (MIMIC_UI_TEST) and prints
/// its views; that must match its .out on every system. It opens windows on
/// the screen, so it only runs with MIMIC_TEST_WINDOWS=1 (CI: Linux under a
/// virtual display).
#[test]
fn windows() {
    if std::env::var_os("MIMIC_TEST_WINDOWS").is_none() {
        eprintln!("skipping: set MIMIC_TEST_WINDOWS=1 to open test windows");
        return;
    }
    let mut failures = Vec::new();
    for f in fixtures("window") {
        let out = mimic().arg("build").arg(&f).arg("--emit-json").output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        let exe = v["artifacts"][0]["path"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
        let run = Command::new(&exe).env("MIMIC_UI", "window").env("MIMIC_UI_TEST", f.with_extension("steps")).output().unwrap();
        let got = String::from_utf8_lossy(&run.stdout).to_string();
        let want = std::fs::read_to_string(f.with_extension("out")).unwrap_or_default();
        if got != want {
            failures.push(format!("{}\n--- want\n{want}--- got\n{got}--- stderr\n{}", f.display(), String::from_utf8_lossy(&run.stderr)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}


/// `http::serve` keeps connections open (HTTP/1.1): pipelined requests,
/// bodies between them, answered in order; `Connection: close` ends it.
#[test]
fn http_keep_alive() {
    use std::io::{Read, Write};
    // a free port below the ones the OS hands out (32768+), so no outgoing
    // connection of a parallel test takes it between this check and the
    // server's bind (12000-18999: apart from the fixtures' 20000-31999)
    let start = 12000 + std::process::id() as u16 % 6000;
    let port = (start..start + 1000).find(|p| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok()).expect("a free port");
    let dir = std::env::temp_dir().join(format!("mimic-golden-keepalive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("ka.mim");
    std::fs::write(&src, format!("module main\n\nfn handle(req: http::Request) -> http::Response {{ http::ok(\"{{req.path}}:{{req.body}}\") }}\n\nfn main() {{ http::serve({port}, handle) }}\n")).unwrap();
    let out = mimic().args(["build", "--emit-json"]).arg(&src).output().unwrap();
    let json = String::from_utf8_lossy(&out.stdout);
    let at = json.find("\"path\":\"").expect("an artifact path") + 8;
    let exe = &json[at..at + json[at..].find('"').unwrap()];
    let mut server = Command::new(exe).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut conn = None;
    // up to 30 s: under the whole suite's load, a new binary can take
    // seconds to start (the OS checks every freshly built executable)
    for _ in 0..1200 {
        if let Ok(c) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            conn = Some(c);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // three requests in one write, the second with a body, the third closing;
    // then the same split into pieces (each read separately by the server)
    let msg: &[u8] = b"GET /a HTTP/1.1\r\nHost: x\r\n\r\nPOST /b HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nxyzGET /c HTTP/1.1\r\nConnection: close\r\n\r\n";
    let exchange = |c: &mut std::net::TcpStream, cuts: &[usize]| -> std::io::Result<String> {
        c.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
        let mut at = 0;
        for &cut in cuts.iter().chain([msg.len()].iter()) {
            c.write_all(&msg[at..cut])?;
            c.flush()?;
            std::thread::sleep(std::time::Duration::from_millis(5));
            at = cut;
        }
        let mut got = String::new();
        c.read_to_string(&mut got)?;
        Ok(got)
    };
    if conn.is_none() {
        // say why: the server stopped (and what it printed), or is still starting
        let state = match server.try_wait() {
            Ok(Some(status)) => {
                let mut err = String::new();
                let _ = server.stderr.take().map(|mut e| e.read_to_string(&mut err));
                format!("it exited with {status}: {err}")
            }
            _ => "it is still running".to_string(),
        };
        let _ = server.kill();
        let _ = server.wait();
        panic!("the server does not listen on port {port} after 30 s: {state}");
    }
    let first = conn.ok_or("the server does not listen").and_then(|mut c| exchange(&mut c, &[]).map_err(|_| "no answer"));
    let split = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(|_| "no second connection").and_then(|mut c| exchange(&mut c, &[7, 32, 51, 71, 78, 93]).map_err(|_| "no answer (split)"));
    let _ = server.kill(); // before any assertion: never leave it running
    let _ = server.wait();
    let got = first.unwrap();
    assert_eq!(split.unwrap(), got, "the same answers when the requests arrive in pieces");
    let bodies: Vec<&str> = got.split("\r\n\r\n").skip(1).map(|s| s.split("HTTP/1.1").next().unwrap()).collect();
    assert_eq!(bodies, ["/a:", "/b:xyz", "/c:"], "{got}");
    assert_eq!(got.matches("Connection: close").count(), 1, "{got}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic test`: `test "…" { }` blocks (in any file, and src/test.mim) run
/// each in a process of its own; failures show both sides of a comparison,
/// a panic fails only its test, words filter by name, builds leave tests out.
#[test]
fn test_command() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "tt"]).status().unwrap().success());
    let proj = dir.join("tt");
    std::fs::write(
        proj.join("src/main.mim"),
        "module main\n\npub fn square(x: i64) -> i64 { x * x }\n\nfn main() { print(square(3)) }\n\n\
         test \"square\" {\n    expect(square(3) == 9)\n    expect(⍳ 4 ¨ square ▷ +/ == 14)\n}\n\n\
         test \"wrong\" {\n    let test = 2\n    expect(square(test) == 5)\n    expect([1 2] == [1 3])\n}\n\n\
         test \"crash\" { print([1 2][5]) }\n",
    )
    .unwrap();
    std::fs::write(proj.join("src/test.mim"), "module test\n\ntest \"from test.mim\" { expect(main::square(4) == 16) }\n").unwrap();
    let out = mimic().current_dir(&proj).arg("test").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    for want in [
        "  ✓ square",
        "  ✗ wrong",
        "line 14: expect(square(test) == 5)",
        "left:  4",
        "right: 5",
        "right: [1 3]",
        "  ✗ crash",
        "index 5 out of bounds",
        "  ✓ test › from test.mim",
        "2 passed, 2 failed",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
    let only = mimic().current_dir(&proj).args(["test", "square"]).output().unwrap();
    assert!(only.status.success() && String::from_utf8_lossy(&only.stdout).contains("1 passed, 0 failed"), "{}", String::from_utf8_lossy(&only.stdout));
    // one file of the project: its tests only (it was refused, E0903), from
    // anywhere
    let one = mimic().arg("test").arg(proj.join("src/test.mim")).output().unwrap();
    let t = String::from_utf8_lossy(&one.stdout);
    assert!(one.status.success() && t.contains("✓ test › from test.mim") && t.contains("1 passed, 0 failed") && !t.contains("square"), "{t}{}", String::from_utf8_lossy(&one.stderr));
    let run = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "9\n");
    // a module of the project with its own `fn main`, run by itself from
    // anywhere (E0903 before): it reaches the project's other modules
    std::fs::write(proj.join("src/util.mim"), "module util\n\npub fn inc(x: i64) -> i64 { x + 1 }\n").unwrap();
    std::fs::write(proj.join("src/probe.mim"), "module probe\n\nfn main() { print(util::inc(49)) }\n").unwrap();
    let probe = mimic().arg("run").arg(proj.join("src/probe.mim")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout), "50\n", "{}", String::from_utf8_lossy(&probe.stderr));
    let again = mimic().current_dir(&proj).arg("run").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&again.stdout), "9\n", "the project's own main is unchanged");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic fmt`: words by default, glyphs on request, indentation and
/// whitespace; `--check` changes nothing and reports.
#[test]
fn fmt_command() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-fmt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("f.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n  // sum of squares\nprint(⍳ 4 ¨ (x ⇒ x × x) ▷ +/)   \n\n\n}\n").unwrap();
    let check = mimic().args(["fmt", "--check"]).arg(&f).output().unwrap();
    assert_eq!(check.status.code(), Some(1));
    assert!(std::fs::read_to_string(&f).unwrap().contains("⍳"), "--check changes nothing");
    assert!(mimic().arg("fmt").arg(&f).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "module main\n\nfn main() {\n    // sum of squares\n    print(iota 4 each (x => x * x) |> sum)\n}\n");
    assert!(mimic().args(["fmt", "--glyphs"]).arg(&f).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "§ main\n\nƒ main() {\n    ⍝ sum of squares\n    ⎕(⍳ 4 ¨ (x ⇒ x × x) ▷ +/)\n}\n");
    let run = mimic().arg("run").arg(&f).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "14\n");
    // the syntax glyphs `§ ƒ ← ↩ ⍝` and the code in comments, both ways;
    // a file mixing the two forms fails `--check` in either
    let g = "§ main\n\n⍝ the `+/` of `xs × 2`\nƒ main() {\n    xs ← ⍳ 4\n    mut n ← 0\n    n ↩ +/ (xs × 2)\n    n +↩ 1\n    ⎕(n)\n}\n";
    let w = "module main\n\n// the `sum` of `xs * 2`\nfn main() {\n    let xs = iota 4\n    let mut n = 0\n    n = sum (xs * 2)\n    n += 1\n    print(n)\n}\n";
    std::fs::write(&f, g).unwrap();
    assert!(mimic().args(["fmt", "--glyphs", "--check"]).arg(&f).status().unwrap().success(), "all glyphs: formatted");
    assert!(mimic().arg("fmt").arg(&f).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), w);
    assert!(mimic().args(["fmt", "--glyphs"]).arg(&f).status().unwrap().success());
    assert_eq!(std::fs::read_to_string(&f).unwrap(), g);
    let run = mimic().arg("run").arg(&f).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "13\n");
    let mixed = g.replace("ƒ main", "fn main");
    std::fs::write(&f, &mixed).unwrap();
    assert_eq!(mimic().args(["fmt", "--glyphs", "--check"]).arg(&f).status().unwrap().code(), Some(1), "`fn` among glyphs");
    assert_eq!(mimic().args(["fmt", "--check"]).arg(&f).status().unwrap().code(), Some(1), "glyphs among words");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic mod update` writes mod.mim's signatures in the form the project's
/// files use: glyphs (`ƒ`, `→`) in a project written in glyphs, words in
/// one written in words; their hashes the same in both.
#[test]
fn mod_signatures_in_the_projects_form() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-modsig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "demo", "--bin"]).status().unwrap().success());
    let proj = dir.join("demo");
    let main = proj.join("src/main.mim");
    std::fs::write(&main, "§ main\n\nƒ twice(xs: [i64]) → [i64] { xs × 2 }\n\nƒ main() {\n    ⎕(twice(⍳ 4) ▷ +/)\n}\n").unwrap();
    assert!(mimic().current_dir(&proj).args(["mod", "update"]).status().unwrap().success());
    let m = std::fs::read_to_string(proj.join("mod.mim")).unwrap();
    assert!(m.contains("\"ƒ twice(xs: [i64]) → [i64]\""), "{m}");
    let hash = |m: &str| m.lines().find(|l| l.contains("main::twice")).and_then(|l| l.split("hash = ").nth(1)).map(str::to_string);
    let h = hash(&m);
    assert!(h.is_some(), "{m}");
    assert!(mimic().current_dir(&proj).arg("fmt").status().unwrap().success());
    assert!(mimic().current_dir(&proj).args(["mod", "update"]).status().unwrap().success());
    let m = std::fs::read_to_string(proj.join("mod.mim")).unwrap();
    assert!(m.contains("\"fn twice(xs: [i64]) -> [i64]\""), "{m}");
    assert_eq!(hash(&m), h);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The signal that ended a process (Unix; never on Windows).
fn signal_of(s: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        s.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = s;
        None
    }
}

/// `mimic repl` from a pipe: values, `let`s, definitions over several lines,
/// errors that are not kept, and the session as a program.
#[test]
fn repl_session() {
    use std::io::Write;
    let mut child = mimic().arg("repl").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let input = "⍳ 10 ▷ +/\nlet xs = [3 1 4]\nxs × 2\nfn sq(x: i64) -> i64 {\n    x * x\n}\nxs ¨ sq\nnope(1)\nprint(\"hi\")\n\\i 3\n:show\n:reset\n:show\n";
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let want = "45\n[6 2 8]\n[9 1 16]\nerror[E0303]: cannot find `nope` in this scope\nhi\n[0 1 2]\nmodule main\n\nfn sq(x: i64) -> i64 {\n    x * x\n}\n\nfn main() {\n    let xs = [3 1 4]\n}\n(the session is empty)\nmodule main\n\nfn main() {\n}\n";
    assert_eq!(text, want);
}

/// `mimic profile`: the samples name the program's functions, the busy one
/// first, with where the compiler runs it; threads, GPU and memory are there.
#[test]
fn profile_names_functions() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-profile-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("busy.mim");
    // a long sequential chain: one function holds nearly all the time
    // (long enough for 20 samples on a fast machine: 50,000,000 steps took
    // 0.24 s on one, 16 samples)
    std::fs::write(
        &f,
        "module main\n\nfn spin(n: i64, acc: i64) -> i64 {\n    if n == 0 { acc } else { spin(n - 1, (acc * 31 + n) % 1000003) }\n}\n\nfn main() {\n    print(spin(300000000, 1) > 0)\n}\n",
    )
    .unwrap();
    let out = mimic().args(["profile", "--json"]).arg(&f).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["samples"].as_u64().unwrap() >= 20, "{v}");
    let top = &v["functions"][0];
    assert!(top["function"].as_str().unwrap().ends_with("spin") || top["function"] == "main::main", "{v}");
    assert!(top["self"].as_f64().unwrap() > 0.5, "{v}");
    assert!(!v["threads"].as_array().unwrap().is_empty());
    assert!(v["memory"]["allocations"].is_number() && v["gpu"]["kernels"].is_number());
    // every frame with its place, and the stacks of them (an editor's
    // inline view and a flame graph): a stack's indices are frames, each
    // sample with a Mimic frame in one stack, a frame's total its stacks'
    let frames = v["frames"].as_array().unwrap();
    let spin = frames.iter().position(|x| x["function"].as_str().unwrap().ends_with("spin")).expect("spin is a frame");
    assert_eq!(frames[spin]["location"]["line"], 3, "{v}");
    assert_eq!(frames[spin]["location"]["file"].as_str().unwrap().rsplit(['/', '\\']).next(), Some("busy.mim"), "{v}");
    assert!(Path::new(frames[spin]["location"]["path"].as_str().unwrap()).is_absolute(), "{v}");
    let stacks = v["stacks"].as_array().unwrap();
    let in_stacks: u64 = stacks.iter().map(|x| x["samples"].as_u64().unwrap()).sum();
    let outside = (v["outside_mimic"].as_f64().unwrap() * v["samples"].as_f64().unwrap()).round() as u64;
    assert_eq!(in_stacks + outside, v["samples"].as_u64().unwrap(), "{v}");
    for st in stacks {
        assert!(st["frames"].as_array().unwrap().iter().all(|k| (k.as_u64().unwrap() as usize) < frames.len()), "{v}");
    }
    let with_spin: u64 = stacks.iter().filter(|x| x["frames"].as_array().unwrap().iter().any(|k| k.as_u64() == Some(spin as u64))).map(|x| x["samples"].as_u64().unwrap()).sum();
    assert_eq!(frames[spin]["total_samples"].as_u64().unwrap(), with_spin, "{v}");
    // the program's own output goes to stderr with --json
    assert!(String::from_utf8_lossy(&out.stderr).contains("true"));
    // a program that never ends (a server): `--for` stops it and still profiles it
    let g = dir.join("forever.mim");
    std::fs::write(&g, "module main\n\nfn tick(n: i64) -> i64 {\n    time::sleep(20ms)\n    tick(n + 1)\n}\n\nfn main() {\n    print(\"started\")\n    print(tick(0))\n}\n").unwrap();
    let t0 = std::time::Instant::now();
    let out = mimic().args(["profile", "--json", "--for", "1"]).arg(&g).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(t0.elapsed().as_secs() < 60, "stopped after about a second");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["wall_seconds"].as_f64().unwrap() >= 0.9, "{v}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("started"), "the program's output is kept");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic profile` of code that uses the frame pointer register for
/// something else (C built without frame pointers, a system library): the
/// walk up the frames stays inside the thread's stack. C code here holds
/// -8 in it while it loops; the walk took -8 + 16 for 8, inside the stack,
/// and read address 0xfffffffffffffff8 (an access violation in the sampler
/// on Windows, a crash in its signal handler elsewhere; `lu` met it once).
#[test]
fn profile_walks_no_frame_outside_the_stack() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-profwalk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(mimic().current_dir(&dir).args(["create", "walk"]).status().unwrap().success());
    let proj = dir.join("walk");
    std::fs::create_dir_all(proj.join("c")).unwrap();
    std::fs::write(proj.join("c/spin.h"), "long long spin(long long n);\n").unwrap();
    std::fs::write(
        proj.join("c/spin.c"),
        r#"#include "spin.h"
/* n steps of a loop with -8 in the frame pointer register */
long long spin(long long n) {
#if defined(__x86_64__)
    long long left = n;
    __asm__ volatile("movq %%rbp, %%r11\n\tmovq $-8, %%rbp\n1:\n\tdecq %%rcx\n\tjnz 1b\n\tmovq %%r11, %%rbp" : "+c"(left) : : "r11", "cc", "memory");
    return n - left;
#elif defined(__aarch64__)
    register long long left __asm__("x10") = n;
    __asm__ volatile("mov x9, x29\n\tmov x29, #-8\n1:\n\tsubs %0, %0, #1\n\tb.ne 1b\n\tmov x29, x9" : "+r"(left) : : "x9", "cc", "memory");
    return n - left;
#else
    long long left = n;
    while (left > 0) {
        __asm__ volatile("" : "+r"(left));
        left--;
    }
    return n - left;
#endif
}
"#,
    )
    .unwrap();
    let manifest = std::fs::read_to_string(proj.join("mim.mim")).unwrap();
    std::fs::write(proj.join("mim.mim"), manifest.replace("link = []", "sources = [\"c/spin.c\"]\n    include = [\"c\"]")).unwrap();
    std::fs::write(proj.join("src/main.mim"), "module main\n\ntrusted extern \"C\" include \"spin.h\"\n\nfn main() {\n    let n = parse_int(\"1500000000\") else { 0 }\n    print(c::spin(n))\n}\n").unwrap();
    // (at 5000 samples a second, some thousands of them in the loop)
    let out = mimic().current_dir(&proj).args(["profile", "--json", "--hz", "5000"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["samples"].as_u64().unwrap() > 0, "{v}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("1500000000"), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic net show` and `mimic net trace`: a program's nets as graphs, and
/// a call reduced round by round with the runtime's result.
#[test]
fn net_show_and_trace() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = mimic().args(["net", "show", "--json"]).arg(dir.join("bench/fib/main.mim")).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let f = &v["functions"][0];
    assert_eq!(f["function"], "main::fib");
    assert_eq!(f["entered"], true);
    let g = &f["defs"][0]["graph"];
    assert!(g["nodes"].as_array().unwrap().len() > 5 && g["root"].is_number(), "{g}");
    // a call, traced
    let out = mimic().args(["net", "trace", "--json", "--frames", "20"]).arg(dir.join("bench/fib/main.mim")).args(["--fn", "fib", "15"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let t: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(t["result"], "610");
    assert!(t["widest"].as_u64().unwrap() > 50, "fib's calls run side by side: {}", t["widest"]);
    assert_eq!(t["frames"].as_array().unwrap().len(), 20);
    // a .mnet file's @main, as the runtime computes it
    let out = mimic().args(["net", "trace"]).arg(dir.join("tests/nets/church.mnet")).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("@main = 9"), "{}", String::from_utf8_lossy(&out.stdout));
}

/// `mimic lsp`, finding one's way: signature help, rename (the program's
/// own names, not the standard library's), the call hierarchy, smart
/// selection, inferred types as inlay hints and as a code action.
#[test]
fn language_server_navigation() {
    use std::io::{BufRead, BufReader, Read, Write};
    let dir = std::env::temp_dir().join(format!("mimic-golden-lsp-nav-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("nav.mim");
    let text = "module main\n\n// adds one\nfn inc(x: i64) -> i64 { x + 1 }\n\nfn twice(x: i64) -> i64 { inc(inc(x)) }\n\nfn main() {\n    let a = twice(3)\n    let xs = [1 2 3]\n    print(a + inc(1))\n}\n";
    std::fs::write(&f, text).unwrap();
    let uri = file_uri(&f);
    let mut child = mimic().arg("lsp").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let (child, done) = watchdog(child, 180);
    let mut send = |v: serde_json::Value| {
        let b = v.to_string();
        write!(input, "Content-Length: {}\r\n\r\n{b}", b.len()).unwrap();
        input.flush().unwrap();
    };
    let mut read = |id: i64| -> serde_json::Value {
        loop {
            let mut len = 0;
            loop {
                let mut line = String::new();
                output.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                    len = n.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            output.read_exact(&mut body).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            if v["id"] == id {
                return if v.get("error").is_some() { serde_json::json!({ "error": v["error"] }) } else { v["result"].clone() };
            }
        }
    };
    let pos = |line: u32, ch: u32| serde_json::json!({ "textDocument": { "uri": uri }, "position": { "line": line, "character": ch } });
    let mut id = 0;
    // a request (its answer), or a notification (`tell`: no answer)
    let mut rpc = |method: &str, params: serde_json::Value, tell: bool| {
        if tell {
            send(serde_json::json!({ "jsonrpc": "2.0", "method": method, "params": params }));
            return serde_json::Value::Null;
        }
        id += 1;
        send(serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        read(id)
    };

    let caps = rpc("initialize", serde_json::json!({ "processId": null, "capabilities": {} }), false);
    assert!(caps["capabilities"]["renameProvider"]["prepareProvider"] == true && caps["capabilities"]["callHierarchyProvider"] == true, "{caps}");
    rpc("initialized", serde_json::json!({}), true);
    rpc("textDocument/didOpen", serde_json::json!({ "textDocument": { "uri": uri, "languageId": "mimic", "version": 1, "text": text } }), true);
    // signature help inside `inc(` on line 10
    let h = rpc("textDocument/signatureHelp", pos(10, 18), false);
    assert_eq!(h["signatures"][0]["label"], "fn inc(x: i64) -> i64", "{h}");
    assert_eq!(h["activeParameter"], 0);
    assert_eq!(h["signatures"][0]["parameters"][0]["label"], serde_json::json!([7, 13]), "{h}");
    // rename: inc everywhere; print is the standard library's
    let p = rpc("textDocument/prepareRename", pos(10, 15), false);
    assert_eq!(p["placeholder"], "inc", "{p}");
    assert!(rpc("textDocument/prepareRename", pos(10, 5), false).is_null(), "print is not renamed");
    let mut rp = pos(10, 15);
    rp["newName"] = "bump".into();
    let e = rpc("textDocument/rename", rp, false);
    let edits = e["changes"][&uri].as_array().unwrap_or_else(|| panic!("{e}"));
    assert_eq!(edits.len(), 4, "the definition and three calls: {e}");
    assert!(edits.iter().all(|x| x["newText"] == "bump"));
    // the call hierarchy of inc: called from twice (twice) and main; twice calls inc
    let items = rpc("textDocument/prepareCallHierarchy", pos(3, 4), false);
    assert_eq!(items[0]["name"], "inc", "{items}");
    let inc = items[0].clone();
    let incoming = rpc("callHierarchy/incomingCalls", serde_json::json!({ "item": inc }), false);
    let mut callers: Vec<(String, usize)> = incoming.as_array().unwrap().iter().map(|c| (c["from"]["name"].as_str().unwrap().to_string(), c["fromRanges"].as_array().unwrap().len())).collect();
    callers.sort();
    assert_eq!(callers, vec![("main".to_string(), 1), ("twice".to_string(), 2)], "{incoming}");
    let twice = rpc("textDocument/prepareCallHierarchy", pos(5, 4), false)[0].clone();
    let outgoing = rpc("callHierarchy/outgoingCalls", serde_json::json!({ "item": twice }), false);
    assert_eq!(outgoing[0]["to"]["name"], "inc", "{outgoing}");
    assert_eq!(outgoing[0]["fromRanges"].as_array().unwrap().len(), 2, "{outgoing}");
    // smart selection: x, inc(x)'s brackets, … the whole file
    let s = rpc("textDocument/selectionRange", serde_json::json!({ "textDocument": { "uri": uri }, "positions": [{ "line": 5, "character": 34 }] }), false);
    let mut depth = 0;
    let mut r = &s[0];
    while r.is_object() {
        depth += 1;
        r = &r["parent"];
    }
    assert!(depth >= 4, "{s}");
    // inferred types: hints after the names, and a code action that writes one in
    let hints = rpc("textDocument/inlayHint", serde_json::json!({ "textDocument": { "uri": uri }, "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 12, "character": 0 } } }), false);
    let labels: Vec<String> = hints.as_array().unwrap().iter().filter(|h| h["kind"] == 1).map(|h| format!("{}:{}", h["position"]["line"], h["label"].as_str().unwrap())).collect();
    assert!(labels.contains(&"8:: i64".to_string()) && labels.contains(&"9:: [i64]".to_string()), "{labels:?}");
    let acts = rpc("textDocument/codeAction", serde_json::json!({ "textDocument": { "uri": uri }, "range": { "start": { "line": 8, "character": 0 }, "end": { "line": 8, "character": 0 } }, "context": { "diagnostics": [] } }), false);
    assert!(acts.as_array().unwrap().iter().any(|a| a["title"] == "Write the type of `a`: i64"), "{acts}");
    // a selected expression into a function: `a + inc(1)` uses `a` from main
    let ex = rpc("textDocument/codeAction", serde_json::json!({ "textDocument": { "uri": uri }, "range": { "start": { "line": 10, "character": 10 }, "end": { "line": 10, "character": 20 } }, "context": { "diagnostics": [] } }), false);
    let ex = ex.as_array().unwrap().iter().find(|a| a["title"].as_str().is_some_and(|t| t.starts_with("Extract into a function"))).unwrap_or_else(|| panic!("{ex}")).clone();
    let edits = ex["edit"]["changes"][&uri].as_array().unwrap().clone();
    assert_eq!(edits[0]["newText"], "extracted(a)", "{ex}");
    assert_eq!(edits[1]["newText"], "\n\nfn extracted(a) {\n    a + inc(1)\n}", "{ex}");
    rpc("shutdown", serde_json::Value::Null, false);
    rpc("exit", serde_json::Value::Null, true);
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(child.lock().unwrap().wait().unwrap().success());
}

/// `mimic test --coverage`: each line of the program's code the tests ran,
/// and how often; lines of functions nobody called count as not run.
#[test]
fn test_coverage() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-coverage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("cov.mim");
    std::fs::write(
        &f,
        "module main\n\nfn classify(x: i64) -> str {\n    if x < 0 {\n        \"negative\"\n    } else if x == 0 {\n        \"zero\"\n    } else {\n        \"positive\"\n    }\n}\n\nfn never(x: i64) -> i64 {\n    let y = x * 2\n    y + 1\n}\n\nfn main() { print(classify(1)) }\n\ntest \"positive\" {\n    expect(classify(5) == \"positive\")\n}\n\ntest \"zero\" {\n    expect(classify(0) == \"zero\")\n}\n",
    )
    .unwrap();
    let out = mimic().args(["test", "--coverage"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("(3 of 7 lines); not run: 5, 14, 15, 18"), "{text}");
    let err = String::from_utf8_lossy(&out.stderr);
    let saved = err.lines().find_map(|l| l.trim().strip_prefix("Saved ")).unwrap_or_else(|| panic!("{err}"));
    let json = saved.trim_end_matches(" and lcov.info");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();
    assert_eq!(v["files"][0]["lines"], serde_json::json!([[4, 2], [5, 0], [7, 1], [9, 1], [14, 0], [15, 0], [18, 0]]), "{v}");
    let lcov = std::fs::read_to_string(std::path::Path::new(json).with_file_name("lcov.info")).unwrap();
    assert!(lcov.contains("DA:4,2") && lcov.contains("LF:7"), "{lcov}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic check --copies`: a record's list read through a `let` and an
/// `if` on its way back into the record is taken out of it, not copied;
/// the one copy left is `both`'s, which reads the field again after
/// changing the record (line 21, on purpose)
#[test]
fn field_take_copies_nothing() {
    let f = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/run/field_take.mim");
    let out = mimic().args(["check", "--copies", "--emit-json"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"));
    assert_eq!(v["count"], 1, "{v}");
    assert_eq!(v["copies"][0]["line"], 21, "{v}");
}

/// `let out = if c { concat(s.out, xs) } else { s.out }` in a loop's step:
/// the list taken out of the record, the concat in place. Copied each
/// step, 20,000 steps allocated 3.1 GB; in place, well under a megabyte.
#[test]
fn concat_taken_field_in_place() {
    let f = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/run/concat_taken_field.mim");
    let out = mimic().args(["profile", "--json"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let j = &text[text.find('{').unwrap_or_else(|| panic!("no report: {text}"))..];
    let v: serde_json::Value = serde_json::from_str(j.trim()).unwrap_or_else(|e| panic!("{e}: {j}"));
    let bytes = v["memory"]["allocated_bytes"].as_f64().unwrap();
    assert!(bytes < 64e6, "allocated {bytes} bytes: {v}");
}

/// A loop's state a tuple holding a list, `let (i, out) = s` then a push:
/// the tuple is taken over and the list grows in place. Copied each step,
/// 20,000 steps allocated 1.6 GB; in place, well under a megabyte.
#[test]
fn tuple_state_push_in_place() {
    let f = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/run/tuple_state_push.mim");
    let out = mimic().args(["profile", "--json"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let j = &text[text.find('{').unwrap_or_else(|| panic!("no report: {text}"))..];
    let v: serde_json::Value = serde_json::from_str(j.trim()).unwrap_or_else(|e| panic!("{e}: {j}"));
    let bytes = v["memory"]["allocated_bytes"].as_f64().unwrap();
    assert!(bytes < 64e6, "allocated {bytes} bytes: {v}");
}

/// `mimic check --copies`: an argument copied because the callee builds its
/// result from it says so, with the line that reuses it (two calls deep),
/// not that the callee "changes" it (values never change; reported by a
/// user whose pure function was blamed)
#[test]
fn copies_names_where_the_callee_reuses_its_argument() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-copies-reuse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("reuse.mim");
    std::fs::write(
        &f,
        "module main\n\nfn add(xs: [i64], n: i64) -> [i64] {\n    if n == 0 { xs } else { add(push(xs, n), n - 1) }\n}\n\nfn pilot(xs: [i64]) -> [i64] {\n    add(xs, 3)\n}\n\n\
         fn twice(k: i64) -> i64 {\n    let xs = ⍳ 1000 ¨ (i => i * k)\n    let ys = pilot(xs)\n    ≢ ys + xs[0]\n}\n\nfn main() {\n    print(twice(2) + twice(3))\n}\n",
    )
    .unwrap();
    let out = mimic().args(["check", "--copies", "--emit-json"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"));
    let c = v["copies"].as_array().unwrap().iter().find(|c| c["line"] == 13).unwrap_or_else(|| panic!("{v}"));
    let m = c["message"].as_str().unwrap();
    assert!(m.contains("`pilot` builds its result from argument 1 (`push(xs, n)` in `add`, line 4)") && m.contains("used again after this (line 14)"), "{m}");
    assert!(!m.contains("changes"), "{m}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic check --copies`: a change that cannot be made in place is listed
/// with its reason; one handed its value is not.
#[test]
fn check_copies() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-copies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("cp.mim");
    std::fs::write(
        &f,
        "module main\n\nfn grown(xs: [i64]) -> i64 {\n    let ys = push(xs, 1)\n    ≢ ys + xs[0]\n}\n\nfn last(xs: [i64]) -> i64 {\n    let ys = push(xs, 1)\n    ≢ ys\n}\n\nfn main() {\n    print(grown(⍳ 1000 ¨ (i => i * 2)) + last(⍳ 1000 ¨ (i => i * 3)))\n}\n",
    )
    .unwrap();
    let out = mimic().args(["check", "--copies", "--emit-json"]).arg(&f).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"));
    let copies: Vec<&serde_json::Value> = v["copies"].as_array().unwrap().iter().filter(|c| c["message"].as_str().unwrap().contains("copies the list")).collect();
    assert_eq!(copies.len(), 1, "{v}");
    assert_eq!(copies[0]["line"], 4, "{v}");
    assert!(copies[0]["message"].as_str().unwrap().contains("`xs` is used again after this (line 5)"), "{v}");
    assert_eq!(v["count"], 1, "{v}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `mimic build --profile`: the program run once on sample input (its
/// arguments and standard input), the counts kept beside it in
/// profile/<stem>.profdata; the profiled build prints what the plain one
/// does, the stored profile makes the build repeatable (the same bytes
/// twice), and a change to the code since makes it say the profile is out
/// of date.
#[test]
fn profile_guided_build() {
    let dir = std::env::temp_dir().join(format!("mimic-golden-pgo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("pgo.mim");
    let src = "module main\n\nfn collatz(n: i64) -> i64 {\n    let mut x = n\n    let mut k = 0\n    while x != 1 {\n        x = if x % 2 == 0 { x / 2 } else { 3 * x + 1 }\n        k += 1\n    }\n    k\n}\n\nfn main() {\n    let n = if len(os::args()) > 0 { 30000 } else { 10 }\n    let line = io::read_line() else { \"\" }\n    let mut total = 0\n    for i in 1 ‥ n {\n        total += collatz(i)\n    }\n    print(\"{line}: {total}\")\n}\n";
    std::fs::write(&f, src).unwrap();
    std::fs::write(dir.join("in.txt"), "sample\n").unwrap();
    let exe_of = |out: &std::process::Output| -> PathBuf {
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        PathBuf::from(v["artifacts"][0]["path"].as_str().unwrap())
    };
    let run = |exe: &Path| -> String {
        let mut c = Command::new(exe);
        c.arg("go").stdin(std::fs::File::open(dir.join("in.txt")).unwrap());
        String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned()
    };
    let plain = exe_of(&mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap());
    let want = run(&plain);
    assert_eq!(want, "sample: 2864133\n");
    // (a plain build made again from nothing, for comparison below)
    let plain_bytes = std::fs::read(&plain).unwrap();
    std::fs::remove_dir_all(plain.parent().unwrap()).unwrap();
    let plain_again = std::fs::read(exe_of(&mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap())).unwrap();
    let out = mimic().args(["build", "--emit-json", "--profile", "--input"]).arg(dir.join("in.txt")).arg(&f).args(["--", "go"]).output().unwrap();
    let guided = exe_of(&out);
    let stored = dir.join("profile").join("pgo.profdata");
    assert!(stored.is_file(), "no profile at {}", stored.display());
    assert_eq!(run(&guided), want);
    let first = std::fs::read(&guided).unwrap();
    // built again from nothing with the stored profile: the same bytes
    std::fs::remove_dir_all(guided.parent().unwrap()).unwrap();
    let out = mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("out of date"), "{}", String::from_utf8_lossy(&out.stderr));
    let again = exe_of(&out);
    let second = std::fs::read(&again).unwrap();
    std::fs::remove_dir_all(again.parent().unwrap()).unwrap();
    let third = std::fs::read(exe_of(&mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap())).unwrap();
    let diff: Vec<usize> = (0..first.len().min(second.len())).filter(|&i| first[i] != second[i]).collect();
    assert!(
        second == first && third == second,
        "a build with the same profile differs: {} and {} bytes, {} differ, first at {:?}; a third build the same as the second: {}; a plain build the same twice: {}",
        first.len(),
        second.len(),
        diff.len(),
        &diff[..diff.len().min(8)],
        third == second,
        plain_bytes == plain_again
    );
    // the code changed since (a branch more): the build says so, and works
    std::fs::write(&f, src.replace("        k += 1", "        if x % 3 == 0 { k += 2 } else { k += 1 }")).unwrap();
    let out = mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("out of date"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(run(&exe_of(&out)), "sample: 2874124\n");
    // a build reused says it again
    let out = mimic().args(["build", "--emit-json"]).arg(&f).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("out of date"), "reused: {}", String::from_utf8_lossy(&out.stderr));
    // with stored profiles turned off, --profile refuses rather than make
    // one no build would use
    let out = mimic().args(["build", "--profile"]).arg(&f).env("MIMIC_PGO", "0").output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("MIMIC_PGO=0"), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Machine code written in parts at once gives the same executable whatever
/// the number of threads: the parts depend on the module alone (shim.cpp's
/// mimic_split_codegen), each built in its own LLVM context, and linked in
/// one order. A corpus program, large enough to split, in both profiles.
#[test]
fn parallel_code_generation_is_deterministic() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = std::env::temp_dir().join(format!("mimic-parts-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // (not `json.mim`: a file of that name hides the standard `json`)
    let f = dir.join("parts.mim");
    let src = std::fs::read_to_string(root.join("bench/json/main.mim")).unwrap();
    std::fs::write(&f, format!("{src}\n// {}\n", std::process::id())).unwrap();
    for profile in ["--release", "--debug"] {
        let mut exes = Vec::new();
        for threads in ["1", "3", "8"] {
            let out = mimic().args(["build", profile, "--emit-json"]).arg(&f).env("MIMIC_CODEGEN_THREADS", threads).output().unwrap();
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
            let exe = v["artifacts"][0]["path"].as_str().unwrap_or_else(|| panic!("{profile}, {threads} threads: no executable\n{}", String::from_utf8_lossy(&out.stdout))).to_string();
            exes.push(std::fs::read(&exe).unwrap());
        }
        assert!(exes.windows(2).all(|w| w[0] == w[1]), "{profile}: the executable changes with the number of threads");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// macOS: linking against a stub of libSystem with only the symbols the
/// objects use gives the executable `-lSystem` gives, byte for byte, and
/// it runs (toolchain.rs, system_stub; the stack size set after linking
/// re-signed in place). A C function of libSystem's called by the program
/// too.
#[cfg(target_os = "macos")]
#[test]
fn libsystem_stub_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("mimic-stub-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("stub.mim");
    std::fs::write(&f, "module main\n\nextern \"C\" {\n    fn abs(x: i32) -> i32\n}\n\nfn main() {\n    let xs = ⍳ 10 ¨ (i => i * i)\n    print(\"{+/ xs} {unsafe { c::abs(-7) }}\")\n}\n").unwrap();
    for profile in ["--release", "--debug"] {
        let mut exes = Vec::new();
        for stub in ["0", "1"] {
            let out = mimic().args(["build", profile, "--emit-json"]).arg(&f).env("MIMIC_LIBSYSTEM_STUB", stub).output().unwrap();
            let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
            let exe = v["artifacts"][0]["path"].as_str().unwrap_or_else(|| panic!("{profile}: no executable\n{}", String::from_utf8_lossy(&out.stdout))).to_string();
            let run = Command::new(&exe).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&run.stdout), "285 7\n", "{profile}, stub {stub}: {}", String::from_utf8_lossy(&run.stderr));
            exes.push(std::fs::read(&exe).unwrap());
        }
        assert!(exes[0] == exes[1], "{profile}: the stub of libSystem changes the executable");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Executables only as big as what they use (docs/cli.md#profiles): hello
/// world built with `--size` has under 40 KB of code, as `mimic build
/// --size` reports it (by section, in the artifact's JSON); its release
/// build under 64 KB. Both print what they should.
#[test]
fn hello_world_code_is_small() {
    let dir = std::env::temp_dir().join(format!("mimic-size-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("hello.mim");
    std::fs::write(&f, "module main\n\nfn main() {\n    print(\"hello\")\n}\n").unwrap();
    for (profile, limit) in [("--size", 40 * 1024), ("--release", 64 * 1024)] {
        let out = mimic().args(["build", profile, "--emit-json"]).arg(&f).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        let a = &v["artifacts"][0];
        let exe = a["path"].as_str().unwrap_or_else(|| panic!("{profile}: no executable\n{v}")).to_string();
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&run.stdout), "hello\n", "{profile}: {}", String::from_utf8_lossy(&run.stderr));
        // (the code: every section of machine code, as --size counts it)
        let bytes = std::fs::read(&exe).unwrap();
        let file = object::File::parse(&*bytes).unwrap();
        let code: u64 = object::Object::sections(&file).filter(|s| object::ObjectSection::kind(s) == object::SectionKind::Text).map(|s| object::ObjectSection::size(&s)).sum();
        assert!(code < limit, "{profile}: hello world has {code} bytes of code, over {limit}");
        if profile == "--size" {
            let s = &a["size"];
            assert_eq!(s["file"].as_u64(), Some(bytes.len() as u64), "{v}");
            assert_eq!(s["code"].as_u64(), Some(code), "{v}");
            assert!(s["sections"].as_array().is_some_and(|x| x.iter().any(|x| x["group"] == "code")), "{v}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

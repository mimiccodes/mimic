//! The background compiler: one process that stays, keeping what every
//! build of a session needs loaded between builds, and `mimic run --watch`,
//! which builds and runs a program again each time one of its files changes.
//!
//! What stays loaded: the prelude's parse (read from its disk cache once,
//! then kept in memory), the parse of every unchanged file, LLVM's targets
//! (set up once per process), and the compiler's own code warm in memory.
//! The language server keeps the same state through [`warm`].
//!
//! Files are watched by asking for their size and time every 100 ms: no
//! dependency, the same on every system, and nothing to set up. A change is
//! acted on once the files have been still for 100 ms (an editor saving
//! several files, or writing one in parts, gives one build).

use crate::driver::{self, Input, sources};
use crate::report::Report;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant, SystemTime};

/// Keep parses for the life of the process, and read the prelude's parse
/// now, so the first build or check after this finds it in memory.
/// `background`: on a thread of its own (the caller goes on at once).
pub fn warm(background: bool) {
    sources::keep_parses();
    if background {
        if let Ok(t) = std::thread::Builder::new().name("mimic-warm".into()).spawn(|| drop(driver::prelude_file())) {
            mimic_syntax::par::let_run(t);
        }
    } else {
        drop(driver::prelude_file());
    }
}

/// How often the files are looked at, and how long they must be still.
const POLL: Duration = Duration::from_millis(100);

/// What a build of the program depends on that an edit changes: each
/// file's size and time.
type Stamp = Vec<(PathBuf, u64, Option<SystemTime>)>;

/// The files to watch for `input`: a file alone, or a project's manifest,
/// build settings and everything under `src/`, with the same of each
/// dependency on disk.
pub fn files_of(input: &Input) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match input {
        Input::File(f) => out.push(f.clone()),
        Input::Project(p) => project_files(p, &mut out, &mut Vec::new()),
    }
    out
}

fn project_files(p: &mimic_project::Project, out: &mut Vec<PathBuf>, seen: &mut Vec<PathBuf>) {
    if seen.contains(&p.root) {
        return;
    }
    seen.push(p.root.clone());
    out.push(p.root.join(mimic_project::MANIFEST));
    out.push(p.root.join(mimic_project::BUILD_FILE));
    walk(&p.root.join("src"), out);
    for d in &p.manifest.dependencies {
        if let Ok(dir) = p.dep_dir(d)
            && let Ok(dp) = mimic_project::Project::load(&dir)
        {
            project_files(&dp, out, seen);
        }
    }
}

/// Every file under `dir` (C sources and headers beside the `.mim` files too).
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn stamp(files: &[PathBuf]) -> Stamp {
    let mut s: Stamp = files
        .iter()
        .map(|f| match std::fs::metadata(f) {
            Ok(m) => (f.clone(), m.len(), m.modified().ok()),
            Err(_) => (f.clone(), u64::MAX, None),
        })
        .collect();
    s.sort();
    s
}

/// The files that differ between two stamps (shown when building again).
fn changed(before: &Stamp, now: &Stamp) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = now.iter().filter(|e| !before.contains(e)).map(|e| e.0.clone()).collect();
    out.extend(before.iter().filter(|e| !now.iter().any(|n| n.0 == e.0)).map(|e| e.0.clone()));
    out.sort();
    out.dedup();
    out
}

/// What `mimic run --watch` was asked: how to load the input (again after
/// each change: the manifest may have changed), how to build it, and how to
/// start the program.
pub struct Watch<'a> {
    /// The file named on the command line, if any.
    pub file: Option<&'a Path>,
    pub input: &'a dyn Fn() -> Result<Input, String>,
    pub build: &'a dyn Fn(&Input) -> Result<driver::Artifact, Report>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub shown: &'a dyn Fn(&Path) -> String,
}

/// Build and run, then again after every change, until stopped (Ctrl-C).
pub fn run(w: Watch) -> Result<ExitCode, String> {
    warm(false);
    let status = |verb: &str, msg: String| eprintln!("{verb:>12} {msg}");
    let mut child: Option<Child> = None;
    let mut first = true;
    loop {
        let t = Instant::now();
        let input = (w.input)();
        // the files to watch come from the input as it now is (a new file
        // in src/, a dependency added to mim.mim)
        let files = match &input {
            Ok(i) => files_of(i),
            Err(_) => Vec::new(),
        };
        // nothing to watch (the project could not be read): its manifest,
        // or the file, is still worth watching
        let files = if files.is_empty() { fallback_files(w.file) } else { files };
        // taken before building: an edit made while building builds again
        let before = stamp(&files);
        let built = input.map_err(|e| Report::from_text(&mimic_syntax::codes::BUILD, &e)).and_then(|i| (w.build)(&i));
        match built {
            Ok(a) => {
                if !first {
                    status("Rebuilt", format!("in {:.2} s", t.elapsed().as_secs_f64()));
                }
                status("Running", (w.shown)(&a.path));
                let mut c = Command::new(&a.path);
                c.args(&w.args);
                for (k, v) in &w.env {
                    c.env(k, v);
                }
                match c.spawn() {
                    Ok(ch) => child = Some(ch),
                    Err(e) => eprintln!("cannot run {}: {e}", a.path.display()),
                }
            }
            Err(r) => eprint!("{}", r.human()),
        }
        first = false;
        status("Watching", format!("{} file{} for changes (Ctrl-C stops)", files.len(), if files.len() == 1 { "" } else { "s" }));
        let mut reported = false;
        let now = loop {
            std::thread::sleep(POLL);
            if !reported
                && let Some(c) = child.as_mut()
                && let Ok(Some(st)) = c.try_wait()
            {
                reported = true;
                if !st.success() {
                    status("Exited", format!("with {st}"));
                }
            }
            // new files under src/ count as a change too
            let files = match (w.input)() {
                Ok(i) => files_of(&i),
                Err(_) => files.clone(),
            };
            let now = stamp(&files);
            if now != before {
                break settle(&files, now);
            }
        };
        if let Some(mut c) = child.take() {
            // the old run stops before the new one starts
            if matches!(c.try_wait(), Ok(None)) {
                let _ = c.kill();
            }
            let _ = c.wait();
        }
        let names: Vec<String> = changed(&before, &now).iter().map(|p| (w.shown)(p)).collect();
        status("Changed", names.join(", "));
    }
}

/// Wait until the files have been still for one interval.
fn settle(files: &[PathBuf], mut last: Stamp) -> Stamp {
    loop {
        std::thread::sleep(POLL);
        let now = stamp(files);
        if now == last {
            return now;
        }
        last = now;
    }
}

/// The file given, or the manifest of the project here.
fn fallback_files(file: Option<&Path>) -> Vec<PathBuf> {
    if let Some(f) = file {
        return vec![f.to_path_buf()];
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    match mimic_project::find_root(&cwd) {
        Some(root) => vec![root.join(mimic_project::MANIFEST), root.join(mimic_project::BUILD_FILE)],
        None => Vec::new(),
    }
}

//! Project model: `mim.mim` (manifest), `build.mim` (build settings),
//! project scaffolding and the global package store at `~/.mimic/libraries`.

pub mod packages;

use mimic_syntax::config::{self, Table, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "mim.mim";
pub const BUILD_FILE: &str = "build.mim";
pub const MOD_FILE: &str = "mod.mim";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DepSource {
    /// Installed globally under ~/.mimic/libraries/<name>.
    Installed,
    Path(PathBuf),
    Git { url: String, rev: Option<String> },
}

#[derive(Clone, Debug)]
pub struct Dependency {
    pub name: String,
    pub source: DepSource,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub authors: Vec<String>,
    pub description: String,
    pub readme: Option<String>,
    pub license: Option<String>,
    pub repository: Option<String>,
    pub edition: String,
    pub bin: bool,
    pub lib: bool,
    pub dependencies: Vec<Dependency>,
    /// C libraries to link (`-l<name>`).
    pub ffi_link: Vec<String>,
    /// Extra library search paths (`-L<dir>`).
    pub ffi_search: Vec<String>,
    /// Header search paths for `extern "C" include` (`-I<dir>`), relative to the project.
    pub ffi_include: Vec<String>,
    /// C source files compiled into the program, relative to the project.
    pub ffi_sources: Vec<String>,
    /// Extra flags for compiling `ffi_sources`.
    pub ffi_cflags: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub opt: u8,
    pub debug: bool,
    pub leak_check: bool,
    /// floating point exactly as written (no fused multiply-add): the same
    /// results on every CPU and the GPU (`--strict-math`)
    pub strict_math: bool,
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub debug: Profile,
    pub release: Profile,
    /// Default cross targets (LLVM triples) built by `mimic build --all-targets`.
    pub targets: Vec<String>,
    /// `sample { args = [...] input = "..." }`: how `mimic build --profile`
    /// runs the program (its arguments, and the file its standard input
    /// reads, relative to the project).
    pub sample_args: Vec<String>,
    pub sample_input: Option<String>,
}

impl Default for BuildConfig {
    fn default() -> Self {
        BuildConfig {
            debug: Profile { opt: 0, debug: true, leak_check: true, strict_math: false },
            release: Profile { opt: 3, debug: false, leak_check: false, strict_math: false },
            targets: Vec::new(),
            sample_args: Vec::new(),
            sample_input: None,
        }
    }
}

pub struct Project {
    pub root: PathBuf,
    pub manifest: Manifest,
    pub build: BuildConfig,
    /// The workspace this project is a member of: its root folder.
    pub workspace: Option<PathBuf>,
    /// `mimic run src/probe.mim`: the module whose `fn main` the program
    /// starts at, instead of `main`'s (the executable named after it too).
    pub entry: Option<String>,
}

/// The members of a workspace manifest (`workspace { members = [...] }`), as
/// folders; `None` when `path` declares no workspace.
pub fn workspace_members(path: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let src = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let cfg = config::parse(&src).map_err(|d| err_at(path, &src, d))?;
    let Some(ws) = cfg.root.table("workspace") else { return Ok(None) };
    let dir = path.parent().unwrap_or(Path::new("."));
    let members: Vec<PathBuf> = strings(ws.get("members")).iter().map(|m| dir.join(m)).collect();
    for m in &members {
        if !m.join(MANIFEST).is_file() {
            return Err(format!("{}: workspace member {} has no {MANIFEST}", path.display(), m.display()));
        }
    }
    Ok(Some(members))
}

/// A workspace whose root manifest declares no project of its own: the
/// folder `start` is in (or above), and its members.
pub fn workspace_root(start: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    let root = find_root(start)?;
    let src = fs::read_to_string(root.join(MANIFEST)).ok()?;
    let cfg = config::parse(&src).ok()?;
    if cfg.root.table("project").is_some() {
        return None;
    }
    let members = workspace_members(&root.join(MANIFEST)).ok()??;
    Some((root, members))
}

fn err_at(path: &Path, src: &str, d: mimic_syntax::Diag) -> String {
    d.render(path, src)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_list)
        .map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

pub fn parse_manifest(path: &Path) -> Result<Manifest, String> {
    let src = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let cfg = config::parse(&src).map_err(|d| err_at(path, &src, d))?;
    let bad = |msg: String, key: &str, t: &Table| {
        let d = mimic_syntax::Diag::new(&mimic_syntax::codes::PROJECT, msg, t.span_of(key).unwrap_or_default());
        err_at(path, &src, d)
    };
    if cfg.header != "mim" {
        return Err(format!("{}: the manifest must start with `module mim`", path.display()));
    }
    let root = &cfg.root;
    if root.table("project").is_none() && root.table("workspace").is_some() {
        return Err(format!(
            "{} declares a workspace, not a project: run `mimic check`, `build`, `test` or `install` there for every member, or the command inside one member",
            path.display()
        ));
    }
    let proj = root.table("project").ok_or_else(|| format!("{}: missing `project {{ … }}` block", path.display()))?;
    let name = proj.str("name").ok_or_else(|| bad("project.name is required".into(), "project", root))?.to_string();
    if !valid_ident(&name) {
        return Err(bad(format!("project name `{name}` must be a valid identifier (letters, digits, _)"), "project", root));
    }
    let kinds = strings(proj.get("kind"));
    let (bin, lib) = if kinds.is_empty() {
        (true, false)
    } else {
        for k in &kinds {
            if k != "bin" && k != "lib" {
                return Err(bad(format!("unknown project kind `{k}` (expected bin or lib)"), "kind", proj));
            }
        }
        (kinds.iter().any(|k| k == "bin"), kinds.iter().any(|k| k == "lib"))
    };
    let mut deps = Vec::new();
    if let Some(t) = root.table("dependencies") {
        for (dname, v, _) in &t.entries {
            let (source, version) = match v {
                Value::Str(ver) => (DepSource::Installed, Some(ver.clone())),
                Value::Table(dt) => {
                    let version = dt.str("version").map(String::from);
                    if let Some(p) = dt.str("path") {
                        (DepSource::Path(PathBuf::from(p)), version)
                    } else if let Some(g) = dt.str("git") {
                        (DepSource::Git { url: g.into(), rev: dt.str("rev").map(String::from) }, version)
                    } else {
                        (DepSource::Installed, version)
                    }
                }
                _ => return Err(bad(format!("dependency `{dname}`: expected \"version\" or {{ path/git = … }}"), dname, t)),
            };
            deps.push(Dependency { name: dname.clone(), source, version });
        }
    }
    let ffi = root.table("ffi");
    Ok(Manifest {
        name,
        version: proj.str("version").unwrap_or("0.1.0").into(),
        authors: strings(proj.get("authors")),
        description: proj.str("description").unwrap_or("").into(),
        readme: proj.str("readme").map(String::from),
        license: proj.str("license").map(String::from),
        repository: proj.str("repository").map(String::from),
        edition: proj.str("edition").unwrap_or("2026").into(),
        bin,
        lib,
        dependencies: deps,
        ffi_link: strings(ffi.and_then(|f| f.get("link"))),
        ffi_search: strings(ffi.and_then(|f| f.get("search"))),
        ffi_include: strings(ffi.and_then(|f| f.get("include"))),
        ffi_sources: strings(ffi.and_then(|f| f.get("sources"))),
        ffi_cflags: strings(ffi.and_then(|f| f.get("cflags"))),
    })
}

pub fn parse_build(path: &Path) -> Result<BuildConfig, String> {
    let mut b = BuildConfig::default();
    if !path.exists() {
        return Ok(b);
    }
    let src = fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let cfg = config::parse(&src).map_err(|d| err_at(path, &src, d))?;
    if let Some(profiles) = cfg.root.table("profile") {
        for (name, v, _) in &profiles.entries {
            let Value::Table(t) = v else { continue };
            let p = match name.as_str() {
                "debug" => &mut b.debug,
                "release" => &mut b.release,
                other => return Err(format!("{}: unknown profile `{other}` (debug or release)", path.display())),
            };
            // every field known and of its kind: a misspelt or guessed one
            // was silently ignored (reported by a user)
            for (key, val, _) in &t.entries {
                match (key.as_str(), val) {
                    ("opt", Value::Int(o)) if (0..=3).contains(o) => p.opt = *o as u8,
                    ("debug", Value::Bool(d)) => p.debug = *d,
                    ("leak_check", Value::Bool(l)) => p.leak_check = *l,
                    ("strict_math", Value::Bool(m)) => p.strict_math = *m,
                    ("opt", _) => return Err(format!("{}: profile {name}: `opt` is a whole number from 0 to 3", path.display())),
                    (k @ ("debug" | "leak_check" | "strict_math"), _) => return Err(format!("{}: profile {name}: `{k}` is `true` or `false`", path.display())),
                    (other, _) => return Err(unknown_field(path, &format!("profile {name}"), other, PROFILE_FIELDS)),
                }
            }
        }
    }
    if let Some(t) = cfg.root.table("sample") {
        for (key, val, _) in &t.entries {
            match (key.as_str(), val) {
                ("args", Value::List(_)) => b.sample_args = strings(Some(val)),
                ("input", Value::Str(f)) => b.sample_input = Some(f.clone()),
                ("args", _) => return Err(format!("{}: sample: `args` is a list of texts", path.display())),
                ("input", _) => return Err(format!("{}: sample: `input` is a file name, as a text", path.display())),
                (other, _) => return Err(unknown_field(path, "sample", other, &["args", "input"])),
            }
        }
    }
    for (key, _, _) in &cfg.root.entries {
        if !matches!(key.as_str(), "profile" | "targets" | "sample") {
            return Err(unknown_field(path, "build.mim", key, &["profile", "targets", "sample"]));
        }
    }
    b.targets = strings(cfg.root.get("targets"));
    Ok(b)
}

const PROFILE_FIELDS: &[&str] = &["opt", "debug", "leak_check", "strict_math"];

/// An unknown setting, with the nearest known one when it is close.
fn unknown_field(path: &Path, place: &str, got: &str, known: &[&str]) -> String {
    let dist = |a: &str, b: &str| {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for i in 1..=a.len() {
            let mut prev = row[0];
            row[0] = i;
            for j in 1..=b.len() {
                let cur = row[j];
                row[j] = (row[j] + 1).min(row[j - 1] + 1).min(prev + usize::from(a[i - 1] != b[j - 1]));
                prev = cur;
            }
        }
        row[b.len()]
    };
    let near = known.iter().map(|k| (dist(got, k), *k)).min().filter(|(d, _)| *d <= 3);
    let hint = match near {
        Some((_, k)) => format!(" (did you mean `{k}`?)"),
        None => String::new(),
    };
    format!("{}: {place}: unknown setting `{got}`{hint}; the settings are {}", path.display(), known.iter().map(|k| format!("`{k}`")).collect::<Vec<_>>().join(", "))
}

pub fn valid_ident(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Walk up from `start` to find the directory containing `mim.mim`.
pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(c) = cur {
        if c.join(MANIFEST).is_file() {
            return Some(c.to_path_buf());
        }
        cur = c.parent();
    }
    None
}

impl Project {
    pub fn load(root: &Path) -> Result<Project, String> {
        let manifest = parse_manifest(&root.join(MANIFEST))?;
        let build = parse_build(&root.join(BUILD_FILE))?;
        // a member of a workspace above it (one level or more)
        let real = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let workspace = real.ancestors().skip(1).find_map(|dir| {
            let ws = dir.join(MANIFEST);
            let members = workspace_members(&ws).ok().flatten()?;
            members.iter().any(|m| m.canonicalize().is_ok_and(|m| m == real)).then(|| dir.to_path_buf())
        });
        Ok(Project { root: root.to_path_buf(), manifest, build, workspace, entry: None })
    }

    /// Where builds go: the workspace's `target/` for its members, else the project's.
    pub fn target_dir(&self) -> PathBuf {
        self.workspace.as_deref().unwrap_or(&self.root).join("target")
    }

    /// All `.mim` sources under `src/`, sorted for determinism.
    pub fn sources(&self) -> Result<Vec<PathBuf>, String> {
        sources_in(&self.root.join("src"))
    }

    /// Resolve a dependency to the directory of its project.
    pub fn dep_dir(&self, d: &Dependency) -> Result<PathBuf, String> {
        let dir = match &d.source {
            DepSource::Path(p) => self.root.join(p),
            DepSource::Installed => packages::dir_for(&d.name, None),
            DepSource::Git { rev, .. } => packages::dir_for(&d.name, rev.as_deref()),
        };
        if !dir.join(MANIFEST).is_file() {
            let hint = match &d.source {
                DepSource::Git { rev: Some(r), .. } => format!("run `mimic install` in the project, or `mimic install <git-url>@{r}`"),
                DepSource::Git { .. } => "run `mimic install` in the project".into(),
                DepSource::Installed => format!("run `mimic install <git-url>` to install `{}`", d.name),
                DepSource::Path(_) => "check the `path` in mim.mim".into(),
            };
            return Err(format!("dependency `{}` not found at {} ({hint})", d.name, dir.display()));
        }
        Ok(dir)
    }
}

pub fn sources_in(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    fn walk(d: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for e in fs::read_dir(d)? {
            let p = e?.path();
            if p.is_dir() {
                walk(&p, out)?;
            } else if p.extension().is_some_and(|x| x == "mim") {
                out.push(p);
            }
        }
        Ok(())
    }
    walk(dir, &mut out).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    out.sort();
    Ok(out)
}

// ---- scaffolding ---------------------------------------------------------------

pub fn manifest_template(name: &str, bin: bool, lib: bool) -> String {
    let mut kinds = Vec::new();
    if bin {
        kinds.push("bin");
    }
    if lib {
        kinds.push("lib");
    }
    format!(
        r#"module mim

// Project settings. See docs/manifest.md for every field.
project {{
    name = "{name}"
    version = "0.1.0"
    authors = []
    description = ""
    readme = "README.md"
    license = "MIT"
    edition = "2026"
    kind = [{kinds}]
}}

// Libraries declared here are usable from every file as `name::item`
// without an import (`use name::item` also works).
//   speech = {{ git = "github.com/harcorp/speech.git" }}
//   util   = {{ path = "../util" }}
dependencies {{
}}

// C libraries for `extern "C"` blocks.
ffi {{
    link = []
}}
"#,
        kinds = kinds.join(", ")
    )
}

pub const BUILD_TEMPLATE: &str = r#"module build

// Build profiles used by `mimic build|run --debug|--release`.
profile debug {
    opt = 0
    debug = true
    leak_check = true
}

profile release {
    opt = 3
    debug = false
    leak_check = false
}

// Extra cross-compilation targets (LLVM triples, e.g. "aarch64-linux"), built with `mimic build --all-targets`.
targets = []
"#;

pub const MAIN_TEMPLATE: &str = r#"module main

// `main` is the only item that is public by default.
fn main() {
    let xs = ⍳ 10              // iota 10 → [0 1 2 … 9]
    print(xs)
    print(xs ▷ +/)             // xs |> sum → 45
    print(xs ⌽ ↑ 3)            // reverse, take 3 → [9 8 7]
    print(xs ¨ (x => x × x) ▷ +/)  // sum of squares → 285
}
"#;

pub fn lib_template(name: &str) -> String {
    format!(
        r#"module lib

// Items of `module lib` are the library's public API: `{name}::hello()`.
pub fn hello() {{
    print("hello from {name}")
}}
"#
    )
}

/// Create the standard project layout in `dir` (which may already exist but must not contain mim.mim).
pub fn scaffold(dir: &Path, name: &str, bin: bool, lib: bool) -> Result<Vec<PathBuf>, String> {
    if !valid_ident(name) {
        // `mimic-ls` → `mimic_ls`: the name as it would be written in code
        let mut fixed: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
        if !fixed.starts_with(|c: char| c.is_ascii_alphabetic()) {
            fixed.insert(0, 'p');
        }
        let hint = if valid_ident(&fixed) { format!(" (try `{fixed}`)") } else { String::new() };
        return Err(format!("`{name}` is not a valid project name: use letters, digits and `_`, starting with a letter{hint}"));
    }
    if dir.join(MANIFEST).exists() {
        return Err(format!("{} already contains a mimic project", dir.display()));
    }
    let io = |e: std::io::Error| e.to_string();
    fs::create_dir_all(dir.join("src")).map_err(io)?;
    fs::create_dir_all(dir.join("target")).map_err(io)?;
    let mut written = Vec::new();
    let mut put = |rel: &str, body: String| -> Result<(), String> {
        let p = dir.join(rel);
        if p.exists() {
            return Ok(());
        }
        fs::write(&p, body).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
        written.push(p);
        Ok(())
    };
    put(MANIFEST, manifest_template(name, bin, lib))?;
    put(BUILD_FILE, BUILD_TEMPLATE.into())?;
    if bin {
        let main = if lib {
            MAIN_TEMPLATE.replace("    print(xs ¨ (x => x × x) ▷ +/)  // sum of squares → 285\n", &format!("    print(xs ¨ (x => x × x) ▷ +/)  // sum of squares → 285\n    {name}::hello()\n"))
        } else {
            MAIN_TEMPLATE.into()
        };
        put("src/main.mim", main)?;
    }
    if lib {
        put("src/lib.mim", lib_template(name))?;
    }
    put(".gitignore", "/target\n".into())?;
    put("README.md", format!("# {name}\n\nA [Mimic](https://mimic.codes) project.\n"))?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// build.mim: every setting known and of its kind (a misspelt one was
    /// silently ignored); `strict_math` read
    #[test]
    fn build_settings_are_checked() {
        let dir = std::env::temp_dir().join(format!("mimic-build-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("build.mim");
        let parse = |src: &str| {
            std::fs::write(&path, format!("module build\n\n{src}\n")).unwrap();
            parse_build(&path)
        };
        let b = parse("profile release { opt = 2, strict_math = true }").unwrap();
        assert_eq!((b.release.opt, b.release.strict_math, b.debug.strict_math), (2, true, false));
        let e = parse("profile release { strict_mth = true }").unwrap_err();
        assert!(e.contains("unknown setting `strict_mth` (did you mean `strict_math`?)"), "{e}");
        assert!(parse("profile release { zzz_not_a_field = 42 }").unwrap_err().contains("unknown setting `zzz_not_a_field`"));
        assert!(parse("profile release { opt = 7 }").unwrap_err().contains("whole number from 0 to 3"));
        assert!(parse("profile debug { leak_check = 1 }").unwrap_err().contains("`true` or `false`"));
        assert!(parse("colour = 3").unwrap_err().contains("unknown setting `colour`"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn templates_parse() {
        let dir = std::env::temp_dir().join(format!("mimic-scaffold-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        scaffold(&dir, "demo", true, true).unwrap();
        let p = Project::load(&dir).unwrap();
        assert_eq!(p.manifest.name, "demo");
        assert!(p.manifest.bin && p.manifest.lib);
        assert_eq!(p.build.release.opt, 3);
        assert_eq!(p.sources().unwrap().len(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}

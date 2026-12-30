# Project layout and config files

```
myproject/
├── mim.mim        project manifest (you edit)
├── build.mim      build settings (you edit)
├── mod.mim        module index + dependency lock (generated; commit it)
├── profile/       <name>.profdata: counts of a sample run (mimic build --profile; commit it)
├── src/
│   ├── main.mim   entry point of a binary  (module main, fn main)
│   ├── lib.mim    entry point of a library (module lib)
│   ├── test.mim   tests (optional; not compiled into builds)
│   └── *.mim      any other modules, any depth
└── target/
    ├── debug/     mimic build / run
    └── release/   … --release   (cross builds go in target/<profile>/<triple>/)
```

All three config files use the same declarative Mimic syntax. Each one starts with a `module` header. A block is written as `key { … }`, and a value as `key = value`. Lists use `[ … ]`, inline tables use `{ k = v }`, and comments use `//`.

## mim.mim

```mimic
module mim

project {
    name = "ai"                      // required; a valid identifier
    version = "0.1.0"
    authors = ["Ada <ada@example.com>"]
    description = "speech + vision toolkit"
    readme = "README.md"
    license = "MIT"
    repository = "https://github.com/harcorp/ai"
    edition = "2026"
    kind = [bin, lib]                // bin, lib, or both (default: bin)
}

dependencies {
    speech = {}                                       // installed in ~/.mimic/libraries
    vision = { git = "github.com/harcorp/vision.git" } // `mimic install` in the project fetches it
    audio  = { git = "github.com/harcorp/audio.git", rev = "v1.2.0" } // a tag, branch or commit
    util   = { path = "../util" }                     // local project
    tensor = "1.2"                                    // version string (registry: planned)
}

ffi {
    link = ["m", "portaudio"]   // -l flags
    search = ["vendor/lib"]     // -L flags, relative to the project root
    include = ["c", "vendor"]   // where `extern "C" include "x.h"` looks (-I)
    sources = ["c/vec.c"]       // C files compiled into the program, for every target
    cflags = ["-DFAST=1"]       // extra flags for those C files
}
```

Every declared dependency is in scope in every file of the project as `name::…`, so files do not need imports. `use name::item` is also available.

### Dependencies from git

* `{ git = "…" }`: the library at its default branch, installed in `~/.mimic/libraries/<name>`.
* `{ git = "…", rev = "v1.2.0" }`: a tag, branch or commit, installed in `~/.mimic/libraries/<name>@v1.2.0`, so projects pinned to different versions each find their own.
* `{}`: a library installed by hand with `mimic install <git-url>`.
* `"1.2"`: a version from the registry (planned).

`mimic install` with no URL, run in the project, installs every missing dependency that has a `git` URL, at its `rev`, or (with no `rev`) at the commit `mod.mim` locked. `mimic update <name>` moves a library to the newest commit of its branch; one installed at a tag or commit stays there.

### Workspaces

A folder whose `mim.mim` holds only a workspace groups several projects:

```mimic
module mim

workspace {
    members = ["app", "money", "tools/gen"]
}
```

`mimic check`, `build`, `test`, `fmt`, `install` and `mod update` in that folder run in every member, in order, and fail if one fails. Every member builds into the workspace's `target/`. Members use each other by path (`money = { path = "../money" }`), and `run`, `doc` and `lldb` run inside one member.

### Planned fields

| Field | Purpose |
|---|---|
| `bin { name, path }` | Multiple binaries. |
| `features { simd = [], gpu = ["dep/gpu"] }` | Conditional compilation. |
| `dev-dependencies` | Test-only dependencies. |
| `targets` per project | Platform-specific dependencies. |

## build.mim

```mimic
module build

profile debug   { opt = 0, debug = true,  leak_check = true }
profile release { opt = 3, debug = false, leak_check = false }

targets = ["x86_64-linux-musl", "aarch64-linux", "x86_64-apple-macosx"]   // mimic build --all-targets

sample { args = ["data/sample.csv"], input = "data/sample.txt" }   // mimic build --profile
```

* **`opt`** is the LLVM optimisation level, 0 to 3.
* **`leak_check`** makes the program verify at exit that every array was freed.
* **`strict_math`** (`true` or `false`) computes floating point exactly as written, with no fused multiply-add: the same results on every CPU and on the GPU, as `--strict-math` does (`--fast-math` overrides it).
* Any other setting is an error, with the nearest known name: a misspelt one is never silently ignored.
* **`targets`** are LLVM target triples (vendor optional). Every architecture with an LLVM backend can be used; see [targets.md](targets.md).
* **`sample`** is how `mimic build --profile` runs the program to count what runs: `args`, its arguments, and `input`, a file (relative to the project) its standard input reads. It runs in the project's folder, wherever `mimic` is started, so relative paths in `args` are the project's. Arguments after `--` or `--input` on the command line replace it. The counts go to `profile/<name>.profdata`, which every later release build for this machine uses; see [cli.md](cli.md).

## mod.mim (generated)

`mod.mim` is managed by mimic. `check`, `build` and `run` rewrite it whenever the module tree changes. `mimic mod update` regenerates it explicitly. The file lists:

* **`modules`:** every module in the project *and its dependencies*, with its file, line and visibility.
* **`functions`:** every function, with its kind (`fn`/`extern`), visibility, location, signature and a stable **signature hash**. The incremental compiler will use the hashes to skip re-checking dependents when only a function body changed.
* **`lock`:** each dependency's source (`git`, and `at` for the `rev` asked for) and the exact commit it resolved to (`rev`). `mimic install` in a fresh clone installs that commit for a dependency that pins no `rev`.

The related CLI commands are `mimic mod init | update | list [--all] | delete <module> [--yes]`.

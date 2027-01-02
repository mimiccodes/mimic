# The `mimic` command

`mimic --help` lists the commands, and `mimic <command> --help` shows the details of one.

| Command | What it does |
|---|---|
| `mimic create <name> [--bin] [--lib]` | Create a project in `./<name>`. The default kind is `--bin`; pass both flags for a combined binary and library. A project's name is a name in code, so `-` becomes `_`: `mimic create mimic-ls` makes the folder `mimic-ls` with the project `mimic_ls`. |
| `mimic init [--name N] [--bin] [--lib]` | Turn the current directory into a project. |
| `mimic run [file.mim] [--debug\|--release] [--emit-json] [--timings[=json]] [-- args…]` | Build and run the project, or a single standalone file that declares `module main`. A file of a project (`mimic run src/probe.mim`) whose module has its own `fn main` runs with its project from that `main`, as the executable `<name>-probe`, from any folder. With `--emit-json`, compile errors go to stderr as JSON. `--timings`: see [Timings](#timings). |
| `mimic run --watch [file.mim] [-- args…]` | Build and run, then watch the program's files (a file alone; or a project's `src/`, `mim.mim`, `build.mim` and its dependencies on disk) and build and run it again each time one changes: the run before is stopped first, a compile error is shown and the watch goes on, and edits made together (an editor saving several files) give one build. The compiler stays loaded between builds, with the prelude's parse, the parse of every unchanged file and LLVM's targets kept, so a rebuild after a one-line edit takes about 0.15 s. Ctrl-C stops it. |
| `mimic run --terminal [file.mim]`, `mimic run --window [file.mim]` | Show a `ui` program in the terminal, or in a native window, instead of the browser (sets `MIMIC_UI`). |
| `mimic run --web [file.mim] [--port 8080]` | Build a `ui` program as a web page (WebAssembly) and serve it at `http://localhost:8080/`. |
| `mimic lldb [file.mim] [-- args]` | Debug build, then lldb with Mimic's values shown as Mimic prints them (numbers, text, lists, maps, records, variants): breakpoints on `.mim` lines, stepping, `frame variable`, backtraces. |
| `mimic doc [file.mim] [--std] [--json] [--out DIR]` | Documentation: the public modules, functions and types with full signatures and the `//` comments above them, and the project's guides (Markdown pages in `docs/`, whose `mimic run` examples run under `mimic test`), on one page (`target/doc/index.html` in a project, `<name>-doc/` for a file): a sidebar, search, Mimic code coloured, glyphs explained on hover, light and dark. `--std` documents the standard library with the manual's guides; `--json` prints it all as JSON. |
| `mimic build --web [file.mim]` | Write the web page: `<name>-web/index.html` and `app.wasm`, ready for any static web server. |
| `mimic build [file.mim] [--debug\|--release\|--size] [--target T] [--all-targets] [--emit-ir] [--emit-net] [--no-net] [--cpu CPU] [--strict-math\|--fast-math] [--verify-opt] [--emit-json] [--timings[=json]]` | Compile. A binary produces `target/<profile>/<name>`; a library produces `lib<name>.a`. `--emit-net` writes the generated interaction nets; `--no-net` compiles everything natively; `--strict-math` turns off fused multiply-add (on by default, as in C compilers) for bit-identical float results on every CPU; `--fast-math` lets float sums and products be regrouped (so vectorised), divisions use reciprocals and math functions approximate, results changing in the last bits (never assuming no NaN or infinity: bounds checks stay). `--timings` prints where the build's time went (see [Timings](#timings)). `--size` makes a release build optimised for size (see [Profiles](#profiles)) and shows the executable's size by section. `--verify-opt` (also for `run`; or `MIMIC_VERIFY_OPT=1`) is a release build for CI and fuzzing, not everyday use: the same optimisation decisions, each checking what it assumes where that is cheap, and the Mimic IR verified after each of its passes, so a wrong decision stops the program with the optimisation and the line named (`--verify-opt: byte narrowing: …`) instead of printing a wrong result. It covers the bytes the compiler proves (a map's result stored as bytes, a number written into a list as a proven byte) and slices read in place across calls (each one handed to a function lies inside its list). |
| `mimic build --profile [file.mim] [--input FILE] [-- args]` | A profile-guided build: the program is built instrumented, run once on sample input (the arguments after `--`, standard input from `--input`, or build.mim's `sample { args = [...] input = "..." }`, which runs in the project's folder; empty input otherwise), and its counts of branches, loop trips and calls are kept in `profile/<name>.profdata` (beside a single file: `profile/<stem>.profdata`). The release build is then made again knowing the hot branches, the long loops and the calls worth inlining, the runtime's code included. Keep the profile with the sources: every later release build for this machine uses it (`--no-profile` or `MIMIC_PGO=0` leave it out; `--profile` refuses to run with `MIMIC_PGO=0`), and the same sources with the same profile give the same binary. When code changed since the profile was made, the build says it is out of date (the changed functions' counts are ignored). |
| `mimic check [file.mim] [--emit-json] [--fix] [--copies] [--timings[=json]]` | Parse, resolve and check everything without generating code. `--emit-json` prints the result as JSON for editors and agents; `--fix` applies the machine-applicable fixes; `--copies` also builds the program as `mimic build --release` does and lists every copy of a list or record it still makes, and why. See [diagnostics.md](diagnostics.md). `--timings`: see [Timings](#timings). |
| `mimic test [file.mim] [words…] [--release]` | Run the tests: every `test "name" { … }` block of the project (or file), plus `src/test.mim`. A file of a project (in its `src/`) runs that file's tests only, built with its project. Each test runs in a process of its own, many at once; a failed `expect(a == b)` shows both sides, and a crash fails only its own test. Words keep the tests whose names contain one of them. Exit code 1 when a test fails. Tests are never part of a build. Examples in comments (`// > expression`, then the expected value as `print` shows it) and the examples of the guides in `docs/` run as tests too. `--coverage` counts the lines of the program the tests ran (native code; interaction nets are off for it): a summary per file with the lines not run, and `coverage.json` and `lcov.info` in `target/coverage/`. |
| `mimic fmt [files…] [--glyphs] [--check]` | Format the project's `.mim` files (or the given ones): primitives and operators as words (`iota`, `each`, `\|>`, `!=`, `and`), or as glyphs with `--glyphs` (`⍳ ¨ ▷ ≠ ∧`), with the syntax glyphs too: `module` `§`, `fn` `ƒ`, `let x = v` `x ← v` (`let mut x = v`, `mut x ← v`; a `let` with a type, a tuple or an `else` keeps its words), a reassignment's `=` `↩` (`+=` `+↩`), `//` `⍝`, and the code between backticks in comments; without `--glyphs`, all of these as words. Indentation of 4 spaces per level of nesting; no trailing spaces, at most one blank line in a row. Comments and line breaks stay as written, and the result always parses to the same program. `--check` changes nothing, lists the files that are not formatted (a file mixing words and glyphs is not, in either form), and exits with 1 if there are any. |
| `mimic man [topic] [--search TEXT] [--run] [--list [KIND]] [--json]` | The manual: the tutorial (`mimic man 4`), the reference and guides, and a page for every standard function (`mimic man fs::read`), module, glyph (`mimic man ⌿`, `keep`, `\k`) and error code (`mimic man E0303`). `--search` finds every line that mentions a text; `--run` runs a page's examples and compares their output; `--list` lists the pages. Shown through a pager when longer than the terminal (`MIMIC_PAGER`, or `PAGER`; empty for none). |
| `mimic dap` | Debugging from editors, over the Debug Adapter Protocol (stdin and stdout): a `launch` with `program` (a `.mim` file or a project folder) builds it with debug information and runs it under LLVM's `lldb-dap` (with Xcode on macOS, the `lldb` package on Linux; or `MIMIC_LLDB_DAP`), with variables shown as Mimic prints them. |
| `mimic mcp [--project DIR] [--allow-outside] [--allow-install] [--allow-network] [--read-only] [--no-run]` | Tools for AI agents over the Model Context Protocol (stdin and stdout): check, build, run, test, format, the manual, symbols, files; resources (the guide for agents, the glyph table, the manual) and prompts. Full access inside the project; outside it only what the flags allow. Set-up for each app: `mimic man mcp`. |
| `mimic edit [file\|folder]` | Mimic's own terminal editor: highlighting from Mimic's lexer, glyph input (`\i` → `⍳`) and a glyph palette (Ctrl-G), errors as you type, panes for problems (F7), the audit (F8), where code runs (F9, also as labels beside the code), the manual (F1 on a word), a REPL (F4, or Ctrl-E on a line or selection) and run and test output (F5, F6); tabs, a file tree, find and replace, undo, the mouse. Ctrl-S saves, Ctrl-Q quits. Everything is clickable: a toolbar, folders that open and close, tabs, pane tabs, `file:line` in the output; F2 lists every command. |
| `mimic profile [file.mim] [--json] [--hz N] [--top N] [--for SECONDS] [--stop-file FILE] [-- args…]` | Run the program (a release build with frame pointers, in `target/profiling/`) and show where its time goes: the share per function (self, and with what it calls) beside where the compiler runs it (`∥ parallel`, `⇶ fused`, `≋ SIMD`, `▣ GPU`, …), the runtime functions that took it, each thread's share of time working, GPU time and bytes moved, and memory allocated and copied. The runtime samples every thread about 1000 times a second. The report is saved as `target/profiling/<name>.profile.json`; `--json` prints it. `--for SECONDS` profiles a program that does not end by itself (a server): after that long, timed by the program from when it starts, the profile is written and the program stops. Ctrl-C (or the file `--stop-file` names appearing) stops it the same way, with the report of the time it ran. Waiting (for work, the network, a lock in a channel, `time::sleep`) counts as waiting, not working. Every frame is named: the code the compiler makes inside a function under that function and its line (`main::scale::lambda@12`, `main::scale::kernel@14`; `part` in the JSON, whose `location` is then that line), library code without a symbol as that library's; the JSON's `unnamed` lists any frame that is not (CI checks the corpus has none). `mimic man profile` explains it. |
| `mimic repl` | Type Mimic a line at a time: an expression shows its value (`⍳ 10 ▷ +/` → `45`), a `let` keeps a value, a `fn` or `type` stays defined; a line with an open bracket continues on the next. Glyph input as you type (`\i` → `⍳`), Up and Down for earlier lines. `:show` prints the session as a program, `:reset` forgets it, `:man X` shows a manual page, `:glyphs` the glyph table, `:quit` (or Ctrl-D) leaves. Each line is compiled to native code and run (debug build); an input that does not compile is not kept. Reads lines from a pipe too (`echo '⍳ 5' \| mimic repl`). `--json` is for notebooks and tools: one request per line on stdin (`{"code": "…"}`, which may hold several lines and inputs, or `{"reset": true}`), one answer per line on stdout (`{"ok": true, "output": "…"}` or `{"ok": false, "error": "…"}`); the VS Code extension's notebooks (`.mimnb`) run on it. |
| `mimic lsp` | The language server, over stdin and stdout: errors as you type with quick fixes, hover, go to definition and references (into the standard library), glyph input (`\i` → `⍳`), completion, formatting, the outline, and names from C as their own semantic tokens. Set-up for each editor: `mimic man editors`. |
| `mimic why [name] [--in file.mim] [--json]` | Where code runs and why, as a release build decides it: in parallel (`¨` on all cores, fork-join recursion, interaction nets), fused into one loop, SIMD, on the GPU, as a task, in order, or waiting for tasks; for the program or one function, with the reason and what would change it. On macOS, a map that could run on the GPU but stays on the CPU says why (`· cpu`): it computes in f64, reads another list, or calls a function with no GPU version. Code that falls back to dynamic types (`? dynamic`) is listed where its type is lost, with the reason: an untyped `[]`, a list of mixed kinds, a parameter given values of different kinds, a C function returning `any`; editors show the same labels. |
| `mimic audit [--in file.mim] [--format text\|json\|sarif] [--fail-on error\|warning\|note\|never] [--baseline FILE] [--update-baseline]` | Quality and security findings (rules Q01–Q09, S01–S07, each with a manual page: `mimic man S01`). Exits with 1 on a new finding at `--fail-on` or worse (default `error`); a baseline counts only new findings; SARIF for code scanning; each run's counts are kept for trends. See `mimic man audit`. |
| `mimic query [method] [key=value…] [--in file.mim] [--serve]` | Ask the analysis engine about the project, as JSON: `check`, `symbols`, `definition`, `hover`, `references`, `outline`, `docs`, `effects`, `stats`. `--serve` keeps it running, answering one JSON request per line on stdin. For scripts, CI and editors; see [workbench.md](workbench.md). |
| `mimic explain [code] [--emit-json]` | Explain an error code (`mimic explain E0401`, or by its name, `mimic explain unresolved-name`): what it means, an example, the usual fix (the manual's page for it); without a code, list them all. |
| `mimic mod init` | Create `mod.mim`. |
| `mimic mod update` | Regenerate `mod.mim`. |
| `mimic mod list [--all]` | List the project's modules. `--all` adds functions and dependencies. |
| `mimic mod delete <module> [--yes]` | Remove a module. A nested module's block is deleted; a file module's file is deleted. This is a dry run unless you pass `--yes`. |
| `mimic upgrade [--check] [--version X.Y.Z] [--force] [--editors] [--preview \| --nightly \| --stable]` | Install the latest Mimic over this one (from its GitHub release, checked against `SHA256SUMS`), as `curl -fsSL https://mimic.codes/install.sh \| sh` does (`irm https://mimic.codes/install.ps1 \| iex` on Windows). `--check` only says whether a newer one exists; `--version` picks a release; `--editors` also installs or updates the extension in VS Code, Cursor, Windsurf and VSCodium. `--preview` switches to previews of the next version (the newest preview, or stable when it is newer) and `--nightly` to the nightly build of the development branch; the channel is remembered for later upgrades, and `--stable` goes back. (`mimic update` updates libraries.) |
| `mimic install <git-url>[@ref]` | Clone a library into `~/.mimic/libraries/<name>`, e.g. `mimic install github.com/harcorp/ai.git`. With `@v1.2.0` (a tag, branch or commit) it goes into `<name>@v1.2.0`, next to other versions. |
| `mimic install` | In a project: install every dependency with a `git` URL in `mim.mim` that is missing (and theirs), at its `rev`, or at the commit `mod.mim` locked. |
| `mimic list` | List the installed libraries. |
| `mimic update [library]` | Move every installed library, or one, to the newest commit of its branch; libraries installed at a tag or commit stay. |
| `mimic uninstall <library>` | Remove an installed library (`ai`, or `ai@v1.2.0`). |
| `mimic glyphs` | Print the glyph ↔ word ↔ digraph table. |
| `mimic clean` | Delete what builds keep in the cache (`~/.mimic/cache`): the machine code kept per function (`objects`, see [Profiles](#profiles)) and the programs `mimic run file.mim` built (`run`). The next build makes them again. |
| `mimic targets [--cpus ARCH] [--features ARCH] [--check TARGET] [--json]` | List what the linked LLVM can target (architectures, OSes, environments, code generators) and which targets build complete executables. See [targets.md](targets.md). |
| `mimic cc …`, `mimic c++ …` | The embedded Clang C/C++ compiler. |
| `mimic ld.lld …`, `mimic ld64.lld …`, `mimic lld-link …`, `mimic wasm-ld …` | The embedded LLD linker, in its ELF, Mach-O, COFF and WebAssembly flavours. |
| `mimic net run <file.mnet> [--release] [--stats] [--threads N]` | Reduce a raw interaction net and print the value of `@main`. This is a runtime developer tool; see [net.md](net.md). |
| `mimic net fmt <file.mnet>` | Print a net back in canonical form. |
| `mimic net show <file.mnet\|file.mim> [--fn NAME] [--before] [--json]` | The interaction nets of a `.mnet` file, or of a program's pure functions: each function with its definitions, node counts (and before compile-time reduction), and whether native code enters it through the net. `--json` gives each definition as a graph (nodes, ports, wires, active pairs) for editors; `--before` shows the nets as compiled from the code. |
| `mimic net trace <file> [--fn NAME ARGS…] [--before] [--frames N] [--json]` | Reduce a net round by round (`@main` of a `.mnet` file, or a call such as `--fn fib 20`), with the runtime's rules: the result, the interactions, how many redexes each round had (the parallelism the net offers) and which rules fired. `--frames N` keeps the net before each round while it is small, for drawing. |

## Workspaces

In a folder whose `mim.mim` declares `workspace { members = [...] }` and no project, `check`, `build`, `test`, `fmt`, `install` and `mod update` run in every member, and every member builds into that folder's `target/`. Other project commands ask you to run them inside a member. See [manifest.md](manifest.md#workspaces).

## Profiles

* **Builds that change nothing are skipped.** A build records what its output depends on (every source file, the C declarations imported from headers, C sources, flags, target, the compiler itself) in `<name>.stamp` next to it; when all of that is unchanged, `mimic build` and `mimic run` reuse the program as it is (about 0.2 s). Otherwise large programs get their machine code generated on several threads at once (the optimised module split into parts, one object each).
* **`mimic build` produces the fastest binary by default** (the release profile). It uses `opt = 3`, the host CPU's full instruction set for both the program and the runtime, the runtime optimised together with the program (its LLVM bitcode linked in first: only what the program reaches is kept, and its small functions inline into the program's code), and interaction nets for parallelism. Pass `--debug` for a debug build, which also carries debug information (DWARF) for debuggers such as lldb and gdb: breakpoints on `.mim` lines, stepping, numeric parameters and `let`s, backtraces with file and line.
* **`mimic run` defaults to `--debug`**, for fast compiles, the memory check (a freed value used again stops the program) and the leak check at exit. Pass `--release` to run the fast build.
* **`--debug`** builds at `opt = 0`, includes debug info, and checks for leaks at exit.
* **Machine code kept per function** (`--debug` builds and `mimic run` of executables, for this machine): the program's code is cut into small parts, a few functions each (a large function alone), and each part's machine code kept in `~/.mimic/cache/objects` under a hash of its code (with the target, the CPU and the compiler), so the next build compiles only the parts whose code changed and takes the rest from the cache; `--timings` says how many (`machine code 1 compiled (main::scale), 240 reused`). A small program (under 8,000 LLVM instructions, `MIMIC_OBJECT_MIN`), which compiles faster as one object than cut into parts, is compiled whole each time. The debug information's line numbers are part of each function's code: an edit that keeps every line where it was (or is in another file) compiles only its own function's part, while an edit that adds or removes lines also compiles the parts of the functions below it in that file. The cache keeps what builds used in the last 30 days (a list of them per program and day in `objects/used`; the objects themselves are never touched, as a macOS debugger checks their times), 2 GB at most (the least recently used go first), pruned after a link, once a day, never of objects a build noted in the last hour (a build notes its objects before it links); a link that fails with objects from the cache removes them from it and builds once more, and a cache that cannot be written (full, read-only) keeps the build's objects in its own folder, with a warning; `mimic clean` empties it. `MIMIC_DEBUG_DISABLE=object-cache` turns it off (every function compiled each time).
* **A faster linker for debug builds on Linux**: mold when it is installed, else the LLD inside `mimic` (through the system's `cc`, as `-fuse-ld=lld`); if it fails, the system's own linker. macOS and Windows already link with the embedded LLD. `MIMIC_DEBUG_DISABLE=fast-linker` links with the system's linker.
* **`--release`** builds at `opt = 3`.
* **`--size`** is a release build optimised for size instead of speed: every function of the program and the runtime compiled for size (LLVM's `Oz`), no padding between functions (release builds align each to 64 bytes), the symbol table stripped. `mimic build --size` then shows the executable's size by section: code, read-only data, data, unwinding tables, what is left (headers, symbols, page padding) and the memory zeroed at start, which is not in the file (with `--emit-json`, the same as `"size"` in the artifact). Hello world has under 40 KB of code. Its output is in `target/size/`.
* **Every release build keeps only what the program uses**: the runtime's generic entries (printing, a primitive picked by number) are specialised for the constants each call passes, and the code no call reaches is left out. A program that only prints texts has no number formatter. The sampling profiler is only in the builds `mimic profile` makes.
* **A profile stored in the project** (`profile/<name>.profdata`, made by `mimic build --profile`) guides every release build for this machine: the profile is an input of the build like the sources (part of its key), so a new profile makes a new build and the same one the same binary. `mimic profile` is something else: a report of where the time goes, for you to read.

Native builds target the host CPU in both profiles; cross builds (`--target`) use a generic CPU for that triple.

Each profile can be tuned in `build.mim`.

## Timings

`--timings` (on `build`, `run` and `check`) prints where the command's time
went on standard error, after the build (before the program runs, for
`run`): each phase of the compiler in milliseconds and as a share of the
whole, the steps of code generation indented under it, and what the caches
held.

```
Timings (ms)
  read and parse              0.4   0.3%
  ...
  code generation            95.1  71.0%
    llvm set up               0.3   0.2%
    ...
  total                     134.0
  caches: prelude cached, runtime cached
```

The phases, in order: `read and parse` (the program's files), `C headers`
(`extern "C" include`), `prelude` (the standard prelude's parse), `resolve`
(names, modules), `normalize` (named and default arguments), `check`,
`types` (type inference), `lower glyphs`; for a build, `copies` (functions
given functions, copied for their callers), `toolchain`, `runtime` (the
runtime's bitcode, a release build), `code generation` with its steps
(`llvm set up`, `specialisations`, `analyses`, `lower to llvm ir`,
`runtime linked`, `llvm passes`, `llvm late passes`, `light passes` (optimised builds: the functions that run once, optimised lightly), `unreached code dropped`
(release builds), `machine code`),
`runtime object`, `C sources` and `link`. A phase that did not run is not
listed; `other` is what no phase covers. The caches: `prelude` (`cached`
or `parsed`: the standard library's parse, made once per compiler version),
`standard modules` (`K of N`: `check`, `build`, `run` and `test` load only
the standard modules the program names, by a path such as `math::sqrt` or
a `use`, and those they name in turn; a program with an error is loaded
again with all of them, so its messages can name any), `runtime` (`cached`, `prebuilt`: taken from the runtime
shipped beside `mimic`, or `compiled`) and `build` (`reused`: nothing
changed, the program built last time is kept), and `machine code` for an
unoptimised native build (`N compiled (names), M reused`: the parts of
machine code compiled, named when three or fewer, and those taken from the
cache; an edit that adds or removes lines compiles the parts below it in
its file too, see [Profiles](#profiles)).

`--timings=json` prints the same as one line of JSON instead, for tools:

```json
{"timings":{"version":1,"phases":[{"phase":"read and parse","level":0,"ms":0.412}, …],"caches":{"prelude":"cached","runtime":"cached"},"total_ms":134.021}}
```

`level` is 0 for the compiler's phases and 1 for the steps of the level-0
phase that follows them (`code generation`). Fields may be added; `version`
changes when one is removed or changes meaning.

CI counts the instructions of each phase (valgrind, one thread) for fixed
programs with the compiler a pull request changes and the one it makes;
a phase that takes more than 10% more fails it (`tools/compile-time.py`).

## Cross-compilation

`--target` takes an LLVM target triple; the vendor may be left out:
* `x86_64-linux-musl` (the ABI defaults to musl on Linux, so `x86_64-linux` is the same)
* `aarch64-linux`
* `x86_64-apple-macosx13.0`
* `riscv64-unknown-linux-musl`
* `wasm32-wasi`, `nvptx64-nvidia-cuda`, `avr-unknown-unknown`, …

LLVM generates the code for that triple. If `mimic` has a C library for the target, the runtime is compiled for the same triple by the embedded Clang (cached in `~/.mimic/cache/runtime`) and the embedded LLD links a complete executable. Otherwise the object file (or assembly, for NVPTX) is produced. `mimic targets` lists everything; see [targets.md](targets.md).

## Environment

| Variable | Effect |
|---|---|
| `MIMIC_HOME` | Overrides `~/.mimic`, which holds the libraries, the runtime cache and the build directories for single-file runs. |
| `MIMIC_RT_BITCODE` | `0` links the runtime into an executable's release build as a separate object file, as before 0.4.9, instead of optimising it with the program (its LLVM bitcode, made once per runtime and target in `~/.mimic/cache/runtime`, linked into the program's code first). Debug builds and `mimic run` always link the object file, which is quicker to build. |
| `MIMIC_RT_ARCHIVE` | `0` does not use the runtime prebuilt for this system (`mimic-runtime.tar.gz`, installed beside `mimic`), and compiles the runtime from source at the first build on a machine, as before 0.4.10. With the archive, a first build compiles no C and needs no C headers for the runtime: it takes the debug build's object file, or the release build's bitcode, into `~/.mimic/cache/runtime`. The archive serves only the `mimic` it came with. |
| `MIMIC_SYSTEM_C` | `0` does not use the system's C compiler, C headers or SDK even when the machine has them, and builds as on a machine without: on Linux native programs are linked with the bundled musl (static), on macOS without the SDK. Such a machine needs none of them (see [targets.md](targets.md)). |
| `MIMIC_RT_NATIVE` | `1` compiles a native release build's runtime for this machine's own CPU, from source, as before 0.4.10. By default it is made for the most capable CPU level the machine has (x86-64-v2, v3 or v4; apple-m1 on Apple silicon, or the arm64 baseline where LLVM does not see an M1's features, as on some virtual machines; neoverse-n1 or the arm64 baseline on arm64 Linux and Windows), as LLVM models the machine's CPU, the levels the archive ships; the program's code, and the runtime optimised with it, are still made for this very CPU. |
| `MIMIC_THREADS` | **Runtime:** the number of worker threads (default: all CPUs; `1` runs sequentially). **Compiler:** the threads `mimic check` and `mimic build` split checking over, one function or module per task (default: all CPUs; `1`: one thread). What the compiler says and makes is the same whatever the number. |
| `MIMIC_PAR_INFER` | **Compiler:** `0` infers types, and lexes and parses a long file, on one thread. By default (since 0.4.10) those run on the threads `MIMIC_THREADS` gives too: type inference tries each wave of walks at once and takes them in order, a file's top-level blocks are lexed each on its own, and its `module … { }` blocks parsed each on its own. The answers, messages and program are the same as on one thread. |
| `MIMIC_PAR_GRAIN` | **Runtime:** the number of elements per parallel chunk (default 16384). |
| `MIMIC_GPU` | **Runtime:** `0` (or `off`) never uses the GPU; `1` (or `on`) runs every map of 65,536 elements or more that the GPU can compute there; `always` every such map whatever its size (for testing); unset or `auto`: only maps with a lot of work (macOS). Any other value stops the program with a message. `MIMIC_GPU_DEBUG=1` reports each GPU kernel, `2` also prints its Metal source. |
| `MIMIC_NET_NODES` | **Runtime:** the interaction-net capacity in nodes (default 16M). |

## Planned commands

* `mimic ffi bind`
* `mimic doc`
* a package registry for `mimic install <name>`

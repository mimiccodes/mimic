Added
- Debug builds and `mimic run` of executables keep their machine code per function: the program's code is cut into small parts (a few functions each, a large function alone), each part's machine code kept in `~/.mimic/cache/objects` under a hash of its code, the target, the CPU and the compiler, so the next build compiles only the parts whose code changed. `--timings` says how many were compiled and reused (`machine code 1 compiled (main::scale), 240 reused`). The cache keeps what builds used in the last 30 days, 2 GB at most. See [docs/cli.md](docs/cli.md#profiles).
- `mimic clean`: deletes what builds keep in the cache (the machine code per function, and the programs `mimic run file.mim` built).

Changed
- Debug builds on Linux link with mold when it is installed, else with the LLD inside `mimic`, instead of the system's linker (which is used again if they fail). Release builds link as before.
- Debug builds on arm64 (Apple silicon, arm64 Linux and Windows) choose machine instructions with LLVM's fast instruction selector, as on x86-64, not GlobalISel: 7% less work to build the generated 10,000-line program. Release builds are unchanged.
- Constructors in code Mimic makes for Linux go in `.init_array`, as Clang puts them, not `.ctors`, which LLD does not run: `mimic test --coverage` linked by LLD counted nothing.
- The names a rewrite of glyphs gives the values it binds are counted within each function, not across the program: since checking runs on all threads, they differed from one build to the next, and so did the debug information of the functions holding them.

Gaps
- add gaps | Build time | A debug build or `mimic run` compiled every function's machine code again after any change | Machine code kept per part (a few functions, a large one alone) under a hash of its code: an edit that keeps every line where it was compiles only its part. The debug information's line numbers are in each part's code, so an edit that adds or removes lines compiles the parts of the functions below it in that file again too; lowering to LLVM IR is still done for the whole program | **Now:** part done in 0.4.10: machine code kept per part of a few functions; lines added recompile the parts below, LLVM IR lowering not cached.<br>🟡 0.4.10 (fast-debug-0410)
